//! Rank structural readings using the desktop training output. Keep the
//! generated weights as a single source of truth for both clients.
use super::*;
use std::collections::{BTreeSet, HashSet};

const SOURCE: &str = include_str!("../../../../BlackPearl.Core/FilenameModel.Weights.cs");
static WEIGHTS: LazyLock<HashMap<&'static str, [f64; 4]>> = LazyLock::new(|| {
    let mut result = HashMap::new();
    for line in SOURCE.lines() {
        let Some(rest) = line.trim().strip_prefix("[\"") else {
            continue;
        };
        let (name, value) = rest.split_once("\"] = ").expect("filename weight");
        let value = value
            .trim_end_matches([',', 'f'])
            .parse::<f32>()
            .expect("filename score");
        let (slot, feature) = match name.split_once(':') {
            Some(("open", f)) => (1, f),
            Some(("movies", f)) => (2, f),
            Some(("series", f)) => (3, f),
            _ => (0, name),
        };
        result.entry(feature).or_insert([0.; 4])[slot] = f64::from(value);
    }
    result
});
pattern!(DIGITS, r"[0-9]+");
pattern!(
    YEAR_TOKEN,
    r"(?:^|[^\pL\pN.])(?:19|20)[0-9]{2}(?:[^\pL\pN]|$)"
);
pattern!(
    RANGE,
    r"(?i)(?:^|[^\pL\pN.])(?:ep?)?\s?([0-9]{1,4})\s?[-~–—]\s?(?:ep?\s?)?([0-9]{1,4})\b"
);
pattern!(
    PART,
    r"(?i)(?:^|[\s(\[-])(?:part|pt|vol|volume|chapter|ch|disc|disk|cd|book|file|stage|act|arc|no|number|phase|level|round|jukebox|fight|часть|том|глава|выпуск|day|night|version|ver|jump)\s*[.:#-]*$"
);
pattern!(
    BARE,
    r"(?i)([0-9]{1,4})(\.[0-9])?(\s?v[0-9]+)?(?:(?:[-+]|\s?~\s?)(?:e|ep)?([0-9]{1,4})(?:v[0-9]+)?)?"
);
pattern!(
    KIND,
    r"(?i)^(?:\[[^\]]+\]\s*)*\[(?:tv(?: series)?|ova|movie|film|specials?)\]"
);
pub(super) fn kind_tag(raw: &str) -> bool {
    KIND.is_match(raw)
}
pattern!(DASH_AFTER, r"^\s+-\s+[0-9]{1,4}(?:v[0-9]+)?(?:\s*$|\s+-)");
pattern!(AFTER_YEAR, r"\b(?:19|20)\d\d\W*$");
pattern!(THEN_YEAR, r"^[(\[]?\s*(?:19|20)\d\d\b");
pattern!(
    CLIP,
    r"(?i)\b(?:NC[ -]?(?:OP|ED)|OP|ED|PV|CM|SPOT|creditless|textless|opening|ending|recap|preview|trailers?|teasers?|promos?|art gallery|outtakes|bloopers|featurette|music video|extras?|bonus|gallery|interviews?|specials?|menu|ova|oad|oav|ona|sp)(?:[ -]?\d{1,2})?\b"
);
pattern!(
    FILM,
    r"(?i)\b(?:(?:the[ -]+)?(?:movie|film)(?:[ #-]*\d{1,2})?|gekijou-?ban|劇場版)\b"
);
pattern!(SEASON, r"(?i)(?:^|[ ._-])(?:s|season|tv)[ ._-]*(\d{1,2})\b");

#[derive(Default, Clone, Copy)]
struct Slot {
    varies: bool,
    plain: bool,
    packed: bool,
}
#[derive(Default)]
pub(in crate::library) struct Alignment {
    ordered: usize,
    slots: HashMap<String, HashMap<usize, Slot>>,
}
struct Member {
    text: String,
    runs: Vec<(usize, usize, i32)>,
}

impl Alignment {
    pub(super) fn has_run(&self) -> bool {
        self.ordered >= 2
    }
    /// Shared prefixes align digit positions, including a constant number
    /// inside a title. Stop at the first varying episode slot in a family.
    pub(in crate::library) fn collect(paths: &[PathBuf]) -> Self {
        let mut out = Self::default();
        let entries = paths
            .iter()
            .filter(|p| video(p))
            .map(|p| {
                let text = prepare(stem(p));
                let runs = DIGITS
                    .find_iter(&text)
                    .map(|m| (m.start(), m.end(), m.as_str().parse().unwrap_or(0)))
                    .collect();
                Member { text, runs }
            })
            .collect::<Vec<_>>();
        let mut pending = vec![(0usize, entries.iter().collect::<Vec<_>>())];
        while let Some((i, members)) = pending.pop() {
            let mut by_gap = HashMap::<String, Vec<&Member>>::new();
            for m in members {
                let Some((start, ..)) = m.runs.get(i) else {
                    continue;
                };
                let previous = if i == 0 { 0 } else { m.runs[i - 1].1 };
                by_gap
                    .entry(m.text[previous..*start].to_lowercase())
                    .or_default()
                    .push(m);
            }
            for (gap, rows) in by_gap.into_iter().filter(|(_, rows)| rows.len() > 1) {
                let values = rows.iter().map(|r| r.runs[i].2).collect::<BTreeSet<_>>();
                let distinct = values.len();
                let span = values.last().unwrap() - values.first().unwrap();
                let own_years = distinct > 1
                    && rows.iter().all(|r| {
                        let (_, end, _) = r.runs[i];
                        r.runs.get(i + 1).is_some_and(|&(start, _, year)| {
                            (1900..=2099).contains(&year)
                                && r.text[end..start]
                                    .trim_matches([' ', '.', '_', '(', '[', '-'])
                                    .is_empty()
                        })
                    })
                    && rows
                        .iter()
                        .map(|r| r.runs[i + 1].2)
                        .collect::<HashSet<_>>()
                        .len()
                        > 1;
                let titled = gap.trim_matches([' ', '.', '_']).is_empty()
                    && (distinct < 3 || (i64::from(span) + 1) * 2 > distinct as i64 * 3)
                    && rows.iter().all(|r| {
                        let (start, end, _) = r.runs[i];
                        !r.text[start..].starts_with('0')
                            && r.text[end..].chars().any(char::is_alphabetic)
                    });
                let packed = packed(&values);
                let varies = distinct >= 2
                    && !own_years
                    && !titled
                    && distinct * 2 >= rows.len()
                    && ((span as usize) < 3 * distinct + 20 || distinct >= 3 && packed);
                let plain = varies
                    && (distinct >= 100
                        || rows.iter().any(|r| {
                            let (start, end, _) = r.runs[i];
                            let digits = &r.text[start..end];
                            digits.len() == 1
                                || matches!(digits.len(), 3 | 4)
                                    && digits[..digits.len() - 2].trim_matches('0').is_empty()
                        }));
                if varies || own_years || distinct == 1 {
                    for r in &rows {
                        out.slots.entry(r.text.clone()).or_default().insert(
                            r.runs[i].0,
                            Slot {
                                varies,
                                plain,
                                packed: varies && packed,
                            },
                        );
                    }
                }
                if varies {
                    out.ordered = out.ordered.max(distinct);
                } else if !own_years {
                    pending.push((i + 1, rows));
                }
            }
        }
        out
    }
}

fn packed(values: &BTreeSet<i32>) -> bool {
    let mut seasons = HashSet::new();
    let mut width = None;
    for &n in values {
        if !(101..4100).contains(&n)
            || (1900..=2099).contains(&n)
            || !(1..=60).contains(&(n % 100))
            || width.replace(n.ilog10()).is_some_and(|i| i != n.ilog10())
            || (seasons.insert(n / 100) && n % 100 > 3)
        {
            return false;
        }
    }
    values.len() >= 2 && seasons.len() * 2 <= values.len()
}

pub(super) struct Context<'a> {
    pub raw: &'a str,
    pub folder: &'a Path,
    pub named: bool,
    pub series: bool,
    pub movies: bool,
    pub season: Option<i32>,
    pub siblings: &'a Alignment,
}

#[derive(Default, Clone, Copy)]
struct Candidate<'a> {
    form: &'static str,
    start: usize,
    end: usize,
    season_start: Option<usize>,
    season: Option<i32>,
    episode: i32,
    last: Option<i32>,
    digits: &'a str,
    version: bool,
    half: bool,
    glued: bool,
    conflict: bool,
}

struct Shape<'a> {
    s: &'a str,
    context: Context<'a>,
    slots: Option<&'a HashMap<usize, Slot>>,
    numbers: HashSet<i32>,
    ranges: Vec<(i32, i32)>,
    titles: Vec<String>,
    year: bool,
    tagged: bool,
    group: bool,
    tail: bool,
    spaced: bool,
}
impl<'a> Shape<'a> {
    fn new(s: &'a str, c: Context<'a>) -> Self {
        let mut numbers = HashSet::new();
        let mut ranges = Vec::new();
        let mut titles = Vec::new();
        for dir in c.folder.ancestors().take(3) {
            let part = name(dir);
            for m in RANGE.captures_iter(part) {
                let lo = number(&m, 1).unwrap_or_default();
                let hi = number(&m, 2).unwrap_or_default();
                if lo < hi && !((1900..=2099).contains(&lo) && (1900..=2099).contains(&hi)) {
                    ranges.push((lo, hi));
                }
            }
            if !GENERIC.is_match(part) {
                let cleaned = prepare(part);
                let (title, _) = title_and_year(&cleaned);
                titles.push(normalized(&title));
                numbers.extend(
                    DIGITS
                        .find_iter(&cleaned)
                        .filter_map(|m| m.as_str().parse::<i32>().ok()),
                );
            }
        }
        Self {
            s,
            slots: c.siblings.slots.get(s),
            numbers,
            ranges,
            titles,
            year: YEAR_TOKEN.is_match(&s.replace(['.', '_'], " ")),
            tagged: KIND.is_match(c.raw),
            group: c.raw.starts_with('['),
            tail: RELEASE.is_match(c.raw),
            spaced: c.raw.contains(' '),
            context: c,
        }
    }
    fn slot(&self, at: usize) -> Option<Slot> {
        self.slots.and_then(|slots| slots.get(&at)).copied()
    }
    fn names_folder(&self, title: &str) -> bool {
        !title.is_empty() && self.titles.contains(&normalized(title))
    }
    fn score(&self, h: Candidate, all: &[Candidate]) -> f64 {
        let c = &self.context;
        let scope = if c.series {
            3
        } else if c.movies {
            2
        } else {
            1
        };
        let mut score = 0.;
        let mut add = |feature: &str, enabled: bool| {
            if enabled && let Some(row) = WEIGHTS.get(feature) {
                score += row[0] + row[scope];
            }
        };
        let s = self.s;
        let title = clean(&s[..h.season_start.unwrap_or(h.start)]);
        let words = title.split_whitespace().count();
        let before = s[..h.start].trim_end_matches([' ', '.', '_']);
        let after = &s[h.end..];
        let rest = after.trim_start_matches([' ', '.', '_']);
        let last = clean(rest).is_empty();
        let varies = |n| self.slot(n).is_some_and(|slot| slot.varies);
        let bare = all.iter().filter(|v| v.form == "Bare").collect::<Vec<_>>();
        let varying = bare.iter().any(|v| varies(v.start));
        let marked = all
            .iter()
            .any(|v| matches!(v.form, "SeasonEpisode" | "CrossForm" | "SeasonWords"));
        add(&format!("form:{}", h.form), true);
        add("group", self.group);
        add("seasonFolder", c.season.is_some());
        add("hasFolder", c.named);
        add(
            "allBrackets",
            self.group && GROUPS.replace_all(c.raw, "").trim().is_empty(),
        );
        add("scene", !self.spaced);
        add("tail", self.tail);
        add("kindTag", self.tagged);
        if matches!(h.form, "None" | "Film") {
            add("none:year", self.year);
            add("none:noNumbers", bare.is_empty());
            add("none:numbers", !bare.is_empty());
            add("none:varyingNumber", varying);
            add("none:noTitle", words == 0);
            add("none:orderedFolder", c.siblings.ordered > 0);
            if h.form == "Film" {
                add("film:last", last);
                add("film:first", words == 0);
                add("film:marked", marked);
            }
            return score;
        }
        let bracket = before.ends_with('(') || before.ends_with('[');
        if h.form == "Date" {
            add("date:noTitle", words == 0);
            add("date:bracket", bracket);
            add("date:afterNumber", bare.iter().any(|v| v.end <= h.start));
            add("date:subtitle", !last);
            if !h.digits.is_empty() {
                add(&format!("date:{}", h.digits), true);
            }
            return score;
        }
        if h.form == "Clip" {
            let clip = &s[h.start..h.end];
            let short = clip.len() <= 6
                && clip
                    .chars()
                    .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit());
            let special = SPECIAL.is_match(clip);
            add(if short { "clip:short" } else { "clip:word" }, true);
            add("clip:specialWord", special);
            add("clip:slot", before.ends_with('-') || before.is_empty());
            add(
                if last {
                    "clip:last"
                } else if rest.len() < 40 && rest.starts_with('-') {
                    "clip:thenDash"
                } else {
                    "clip:thenText"
                },
                true,
            );
            add("clip:noTitle", words == 0);
            add("clip:bracket", bracket);
            add("clip:numbers", !bare.is_empty());
            add("clip:specialVarying", special && varying);
            add(
                "clip:afterNumber",
                bare.iter()
                    .any(|v| v.end <= h.start && h.start - v.end <= 3),
            );
            add("clip:varyingNumber", varying);
            return score;
        }
        let n = h.episode;
        let in_range = self.ranges.iter().any(|&(l, r)| (l..=r).contains(&n));
        add("num:kindTag", self.tagged);
        add("num:inBracket", bracket && h.form != "Bare");
        add("num:noTitle", words == 0);
        add("num:oneWord", words == 1);
        add("bare:season", h.form == "Bare" && h.season.is_some());
        add("num:conflict", h.conflict);
        if h.form == "Pair" {
            add("pair:inRange", in_range);
            add("pair:folderSeason", c.season == h.season);
            add("pair:bracket", bracket);
            add("pair:firstVaries", varies(h.start));
            add("pair:series", c.series);
            let hyphen = s[h.start..h.end].contains('-');
            add(
                "pair:dotInSpacedName",
                self.spaced && s[h.start..h.end].contains('.'),
            );
            add("pair:hyphen", hyphen);
            add(
                "pair:longSpan",
                hyphen && n - h.season.unwrap_or_default() > 6,
            );
            add("pair:seasonMark", h.glued);
            add("pair:leading", words == 0);
            add("pair:group", self.group);
            return score;
        }
        if !matches!(h.form, "Bare" | "Compact") {
            add("label:dash", h.form == "Label" && before.ends_with('-'));
            add(
                "label:year",
                h.form == "Label" && (1900..=2099).contains(&n),
            );
            add("num:inFolderRange", in_range);
            return score;
        }
        let leading = words == 0 || before.is_empty();
        let digits = h.digits;
        let padded = digits.starts_with('0');
        let zero = padded && digits.len() > 1;
        if bracket {
            let square = before.ends_with('[');
            let only = rest.starts_with([')', ']']);
            add(
                match (square, only) {
                    (true, true) => "bare:square",
                    (true, false) => "bare:inSquare",
                    (false, true) => "bare:round",
                    _ => "bare:inRound",
                },
                true,
            );
        }
        if before.ends_with(" -") || before.ends_with("]-") {
            add("bare:dash", true);
        } else if before.ends_with('-') {
            add("bare:tightDash", true);
        } else if leading {
            add("bare:leading", true);
        } else if !bracket {
            add("bare:space", true);
        }
        add(
            if last {
                "bare:last"
            } else if rest.starts_with('-') && after.starts_with(' ') {
                "bare:thenDash"
            } else if after.starts_with('.') {
                "bare:thenDot"
            } else if rest.starts_with('(') {
                "bare:thenParen"
            } else {
                "bare:thenText"
            },
            true,
        );
        add("bare:thenYear", THEN_YEAR.is_match(rest));
        add("bare:afterYear", AFTER_YEAR.is_match(before));
        add(if zero { "bare:zero" } else { "bare:noZero" }, true);
        add("bare:glued", h.glued);
        let plain = !padded && !self.group && !self.tail && !bracket && !before.ends_with('-');
        add("bare:plain", plain);
        add("bare:plainLong", plain && digits.len() >= 3);
        add(
            "bare:listEntry",
            leading && self.spaced && after.starts_with(". "),
        );
        add("bare:ownFolder", name(c.folder).eq_ignore_ascii_case(c.raw));
        add(
            "bare:leadingDated",
            leading && !padded && YEAR_TOKEN.is_match(&rest.replace(['.', '_'], " ")),
        );
        add("bare:leadingDash", leading && rest.starts_with("- "));
        add("bare:folderTitle", words > 0 && self.names_folder(&title));
        add("named:bare:leading", c.named && leading);
        add(
            "named:bare:numberDot",
            c.named && leading && after.starts_with('.'),
        );
        add("named:bare:last", c.named && last);
        add(&format!("bare:digits{}", digits.len()), true);
        add("bare:version", h.version);
        add("bare:half", h.half);
        add("bare:range", h.last.is_some() || h.conflict);
        add("bare:yearLike", (1900..=2099).contains(&n));
        add(
            "bare:resolutionLike",
            matches!(n, 480 | 576 | 720 | 1080 | 2160 | 4320),
        );
        add("bare:isZero", n == 0);
        add("bare:singleDigit", n < 10 && digits.len() == 1);
        add("bare:partWord", PART.is_match(&title));
        add(
            "bare:lastNumber",
            bare.len() > 1 && bare.last().is_some_and(|b| b.start == h.start),
        );
        add(
            "bare:firstNumber",
            bare.len() > 1 && bare[0].start == h.start,
        );
        add("bare:onlyNumber", bare.len() == 1);
        add("bare:yearInName", self.year);
        add(
            "bare:afterFilm",
            all.iter().any(|v| v.form == "Film" && v.start < h.start),
        );
        add(
            "bare:afterClip",
            all.iter().any(|v| v.form == "Clip" && v.end <= h.start),
        );
        add("bare:marked", marked);
        let varying = varies(h.start);
        add("bare:varies", varying);
        add("bare:variesLeading", varying && leading);
        add("bare:variesLast", varying && last);
        add("bare:variesMany", varying && c.siblings.ordered >= 5);
        add(
            "bare:constant",
            self.slot(h.start).is_some_and(|s| !s.varies),
        );
        add("bare:inRange", in_range);
        add("bare:outOfRange", !in_range && !self.ranges.is_empty());
        add(
            "bare:inFolderTitle",
            digits
                .parse::<i32>()
                .is_ok_and(|n| self.numbers.contains(&n)),
        );
        if h.form == "Compact" {
            add("compact:folderSeason", c.season == h.season);
            add(
                "compact:otherSeason",
                c.season.is_some() && c.season != h.season,
            );
            add("compact:zero", padded);
            add("compact:seasonZero", h.season == Some(0));
        }
        score
    }
}

fn explicit<'a>(s: &'a str, existing: &Reading) -> Option<Candidate<'a>> {
    let (form, span) = if existing.air_date.is_some() {
        (
            "Date",
            DATE.find(s)
                .or_else(|| LOCAL_DATE.find(s))
                .or_else(|| other_date(s).map(|t| t.0))?,
        )
    } else if existing.season.is_some() {
        if let Some(mark) = OVA.find(s) {
            ("Special", mark)
        } else if let Some(mark) = SEASON_EP.find(s) {
            (
                if mark
                    .as_str()
                    .trim()
                    .starts_with(|c: char| c.is_ascii_digit())
                {
                    "CrossForm"
                } else {
                    "SeasonEpisode"
                },
                mark,
            )
        } else if let Some(mark) = [&SUBSERIES, &SUFFIXED, &LOCALIZED, &COMPACT_X, &FRACTION]
            .iter()
            .find_map(|rx| rx.find(s))
        {
            ("SeasonWords", mark)
        } else if let Some(mark) = EP.find(s) {
            ("Label", mark)
        } else {
            let mark = PACKED_EP
                .find(s)
                .filter(|m| m.as_str().to_ascii_lowercase().contains("cap"))?;
            ("SeasonEpisode", mark)
        }
    } else if existing.episode.is_some() {
        (
            "Label",
            [&EP, &KOREAN, &TV_EPISODE, &SUBSERIES, &SUFFIXED]
                .iter()
                .find_map(|rx| rx.find(s))?,
        )
    } else {
        return None;
    };
    Some(Candidate {
        form,
        start: span.start(),
        end: span.end(),
        episode: existing.episode.unwrap_or_default(),
        season: existing.season,
        conflict: existing.conflict.is_some(),
        digits: if form == "Date" {
            other_date(s).map(|v| v.2).unwrap_or_else(|| {
                if span.as_str().trim().len() == 8 {
                    "compact"
                } else {
                    ""
                }
            })
        } else {
            ""
        },
        ..Default::default()
    })
}

impl<'a> Shape<'a> {
    fn enumerate(&self, existing: &Reading) -> Vec<Candidate<'a>> {
        let s = self.s;
        let c = &self.context;
        let mut list = vec![Candidate {
            form: "None",
            start: s.len(),
            end: s.len(),
            ..Default::default()
        }];
        if let Some(mark) = explicit(s, existing) {
            list.push(mark);
        }
        if let Some(film) = FILM.find(s) {
            let after = clean(&s[film.end()..]);
            if after.is_empty()
                || film.as_str().chars().any(|ch| ch.is_ascii_digit())
                || s[..film.start()].trim_end().ends_with('-')
            {
                list.push(Candidate {
                    form: "Film",
                    start: film.start(),
                    end: film.end(),
                    ..Default::default()
                });
            }
        }
        if let Some(clip) = CLIP.find(s) {
            let before = s[..clip.start()].trim_end();
            let prefix = clean(before);
            let tail = clean(&s[clip.end()..]);
            let distinct = before.ends_with('-')
                || self.names_folder(&prefix)
                || clip
                    .as_str()
                    .chars()
                    .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit());
            if (distinct || c.series && tail.is_empty() && !prefix.is_empty())
                && !list
                    .iter()
                    .any(|m| m.start < clip.end() && (m.end > clip.start() || m.form == "Label"))
                && !list.iter().any(|m| {
                    m.start > clip.start()
                        && matches!(m.form, "SeasonEpisode" | "SeasonWords" | "Label")
                })
                && !self.names_folder(s)
                && !self.names_folder(
                    clean(s)
                        .trim_end_matches(|ch: char| ch.is_ascii_digit())
                        .trim_end_matches([' ', '-']),
                )
            {
                list.push(Candidate {
                    form: "Clip",
                    start: clip.start(),
                    end: clip.end(),
                    ..Default::default()
                });
            }
        }
        let marked = list.len();
        let seasons = SEASON
            .captures_iter(s)
            .filter_map(|m| {
                let at = m.get(0)?;
                Some((at.start(), at.end(), number(&m, 1)?))
            })
            .collect::<Vec<_>>();
        let mut glued = Vec::new();
        for cap in BARE.captures_iter(s) {
            let marker = cap.get(0).unwrap();
            let start = marker.start();
            let mut end = marker.end();
            if list[..marked]
                .iter()
                .any(|m| m.start < end && m.end > start)
                || seasons.iter().any(|&(a, b, _)| a < end && b > start)
            {
                continue;
            }
            let digits = cap.get(1).unwrap().as_str();
            let n = number(&cap, 1).unwrap();
            let mut last = number(&cap, 4);
            if (1900..=2099).contains(&n) && last.is_none() {
                continue;
            }
            let before = &s[..start];
            let previous = before.chars().next_back();
            let next = s[end..].chars().next();
            if next.is_some_and(char::is_alphanumeric)
                || previous
                    .is_some_and(|ch| ch.is_ascii_digit() || matches!(ch, ',' | ':' | '\'' | '’'))
            {
                continue;
            }
            let glued_number = previous.is_some_and(char::is_alphabetic);
            if glued_number
                && (digits.len() < 2
                    || before
                        .chars()
                        .rev()
                        .take_while(|ch| ch.is_alphabetic())
                        .take(3)
                        .count()
                        < 3)
            {
                continue;
            }
            let dash = before.trim_end().ends_with('-')
                && !(before.ends_with('-')
                    && before
                        .chars()
                        .rev()
                        .nth(1)
                        .is_some_and(char::is_alphanumeric));
            if c.movies && !c.series && !dash {
                continue;
            }
            let bracket = before.trim_end().ends_with(['(', '[']);
            let before_title = clean(before);
            let named = self.names_folder(&before_title);
            let opens = before_title.is_empty();
            let slot = self.slot(start).unwrap_or_default();
            // An opening "Special" can itself be a film's title. A number
            // constant across a run before a later variable is title text.
            if !c.series
                && matches!(
                    before_title.to_ascii_lowercase().as_str(),
                    "special" | "specials"
                )
            {
                continue;
            }
            if n > 40
                && self.slot(start).is_some_and(|here| !here.varies)
                && self.slots.is_some_and(|slots| {
                    slots.iter().any(|(&offset, later)| {
                        offset >= end
                            && later.varies
                            && s[end..offset].trim_matches([' ', '.', '_']).is_empty()
                    })
                })
            {
                continue;
            }
            let season = seasons.iter().rev().find(|(_, b, _)| *b <= start);
            let rest = clean(&s[end..]);
            let padded = digits.starts_with('0');
            let half = cap.get(2).is_some_and(|s| s.as_str() != ".0");
            let version = cap.get(3).is_some();
            if !c.series
                && !glued_number
                && last.is_none()
                && !version
                && !self.group
                && !bracket
                && !dash
                && season.is_none()
                && !named
            {
                let strong_run = slot.varies
                    && !(opens && !rest.is_empty() && !padded && c.siblings.ordered < 3)
                    && !(!opens
                        && rest.is_empty()
                        && !padded
                        && c.siblings.ordered < 6
                        && !before_title.eq_ignore_ascii_case("part"));
                let title_number = if padded {
                    opens && !self.tail && AFTER_YEAR.is_match(&rest)
                } else if opens && self.spaced && s[end..].starts_with('.')
                    || rest.starts_with(|ch: char| ch.is_ascii_digit())
                        && !AFTER_YEAR.is_match(&rest)
                    || s[end..]
                        .trim_start_matches([' ', '.', '_'])
                        .starts_with('-')
                {
                    false
                } else {
                    !rest.is_empty()
                        || !opens
                        || !c.named
                        || name(c.folder).eq_ignore_ascii_case(c.raw)
                        || digits.len() >= 3
                };
                if !strong_run && title_number {
                    continue;
                }
            }
            if !padded && !slot.varies && !dash {
                if last.is_none() && DASH_AFTER.is_match(&s[end..]) {
                    continue;
                }
                if !opens
                    && Some(n) != c.season
                    && self.numbers.contains(&n)
                    && DIGITS.is_match(&rest)
                {
                    continue;
                }
            }
            let mut conflict = false;
            if let Some(limit) = last
                && (limit <= n || limit - n >= 100)
            {
                if limit > n && !matches!(limit, 480 | 576 | 720 | 1080 | 2160 | 4320) {
                    conflict = true;
                } else {
                    end = cap.get(1).unwrap().end();
                }
                last = None;
            }
            let bare = Candidate {
                form: "Bare",
                start,
                end,
                digits,
                episode: n,
                last,
                half,
                version,
                glued: glued_number,
                conflict,
                season: season.map(|v| v.2),
                season_start: season.map(|v| v.0),
            };
            if glued_number {
                glued.push(bare);
                continue;
            }
            list.push(bare);
            if let Some(to) = last.filter(|_| {
                n <= 40
                    && digits.len() <= 2
                    && marker.as_str().contains('-')
                    && cap.get(4).unwrap().len() >= 2
            }) {
                list.push(Candidate {
                    form: "Pair",
                    season: Some(n),
                    episode: to,
                    last: None,
                    ..bare
                });
            }
            if matches!(digits.len(), 3 | 4)
                && last.is_none()
                && n % 100 > 0
                && n / 100 <= 40
                && !slot.plain
                && !self.numbers.contains(&n)
                && c.season.is_none_or(|a| a == n / 100)
                && (digits.len() == 4
                    || !opens && !dash && (slot.packed || c.season == Some(n / 100)))
            {
                list.push(Candidate {
                    form: "Compact",
                    season: Some(n / 100),
                    episode: n % 100,
                    ..bare
                });
            }
        }
        let numbers = list
            .iter()
            .filter(|h| h.form == "Bare" && h.last.is_none() && !h.half)
            .copied()
            .collect::<Vec<_>>();
        for pair in numbers.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let between = &s[a.end..b.start];
            if (c.season != Some(a.episode) && self.numbers.contains(&a.episode))
                || self.slot(b.start).is_some_and(|s| s.plain)
                || between.is_empty()
                || between.len() > 3
                || between == " - "
                || !between.chars().all(|ch| "[]) ._(-".contains(ch))
                || a.episode > 40
                || !matches!(b.digits.len(), 2 | 3)
            {
                continue;
            }
            list.push(Candidate {
                form: "Pair",
                start: a.start,
                season: Some(a.episode),
                ..b
            });
        }
        if !list.iter().any(|h| {
            matches!(
                h.form,
                "Bare" | "SeasonEpisode" | "CrossForm" | "SeasonWords" | "Label"
            )
        }) {
            list.extend(glued);
        }
        list
    }
}

pub(super) fn resolve(s: &str, existing: Reading, c: Context<'_>) -> Reading {
    if s.is_empty() || !s.bytes().any(|b| b.is_ascii_digit()) && !CLIP.is_match(s) {
        return existing;
    }
    let shape = Shape::new(s, c);
    let list = shape.enumerate(&existing);
    if list.len() == 1 {
        return existing;
    }
    let mut best = list[0];
    let mut score = shape.score(best, &list);
    for &candidate in &list[1..] {
        let next = shape.score(candidate, &list);
        if next > score {
            best = candidate;
            score = next;
        }
    }
    match best.form {
        "None" | "Film" => Reading {
            title: s.to_owned(),
            ..Default::default()
        },
        "Clip" => Reading {
            title: clean(&s[..best.start]),
            clip: true,
            ..Default::default()
        },
        "Bare" | "Compact" | "Pair" => {
            if !best.half
                && existing.season == best.season
                && existing.episode == Some(best.episode)
                && (!best.conflict || existing.conflict.is_some())
                && (best.last == existing.end || best.last.is_none() && existing.end.is_some())
            {
                return existing;
            }
            Reading {
                title: clean(&s[..best.season_start.unwrap_or(best.start)]),
                season: best.season,
                episode: (!best.half).then_some(best.episode),
                end: best.last,
                subtitle: (!best.half).then(|| subtitle(&s[best.end..])).flatten(),
                conflict: best.conflict.then(|| INVALID_RANGE.into()),
                half: best.half.then(|| {
                    s[best.start..best.end]
                        .split(['v', 'V'])
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                }),
                clip: best.half,
                ..Default::default()
            }
        }
        _ => existing,
    }
}

pub(super) fn is_half(s: &str) -> bool {
    BARE.captures_iter(s)
        .any(|m| m.get(2).is_some_and(|v| v.as_str() != ".0"))
}

#[test]
fn uses_complete_trained_weight_table() {
    assert_eq!(
        WEIGHTS.values().flatten().filter(|&&v| v != 0.).count(),
        306
    );
    assert_eq!(WEIGHTS["form:SeasonEpisode"][0], 3.7596f32 as f64);
    assert_eq!(WEIGHTS["compact:folderSeason"][3], 5.0263f32 as f64);
}
