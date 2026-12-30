//! Filename and folder readings. Explicit season and episode markers take
//! precedence over folder hints, which take precedence over bare numbers.
use super::local::Files;
use super::*;
use std::io::Read;

pub(crate) fn audio(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "mp3"
            | "flac"
            | "m4a"
            | "m4b"
            | "aac"
            | "ogg"
            | "oga"
            | "opus"
            | "wav"
            | "wma"
            | "aif"
            | "aiff"
            | "ape"
            | "wv"
            | "mka"
            | "mpc"
    )
}

pub(super) fn video(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "mkv"
            | "mp4"
            | "m4v"
            | "avi"
            | "mov"
            | "webm"
            | "mpeg"
            | "mpg"
            | "ts"
            | "m2ts"
            | "wmv"
            | "flv"
            | "ogv"
    )
}

pub(super) fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub(super) fn stem(path: &Path) -> &str {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
}

pub(super) fn name(path: &Path) -> &str {
    path.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
}

pub(super) fn transport_stream(path: &Path) -> Option<bool> {
    let mut bytes = Vec::with_capacity(960);
    std::fs::File::open(path)
        .ok()?
        .take(960)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.iter().all(|&b| b == 0) {
        return None;
    }
    Some([188, 192].into_iter().any(|size| {
        (0..size).any(|start| (0..4).all(|n| bytes.get(start + n * size) == Some(&0x47)))
    }))
}

macro_rules! pattern {
    ($name:ident,$regex:literal) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($regex).unwrap());
    };
}

pub(super) mod model;
pattern!(SPACES, r"[\s._]+");
pattern!(GROUPS, r"\[([^\]]*)\]|\{[^}]*\}");
pattern!(
    RELEASE,
    r"(?i)(?:^|[ ._()\[\]-])(?:\d{3,4}x\d{3,4}p?|(?:360|480|540|576|720|960|1080|1440|2160|4320)[ip]|4k|uhd|hdr10?\+?|dolby[ ._-]?vision|webrip|web[ ._-]?dl(?:rip)?|blu[ ._-]?ray|b[dr]rip|bd(?:remux)?|hdtv|dvd(?:rip|scr)?|remux|[hx][ ._-]?26[45]|hevc|av1|avc|dts|ac3|aac|flac|dual[ ._-]?audio|10[ ._-]?bit|divx\d?|xvid)(?:[^a-z0-9]|$).*$"
);
pattern!(YEAR, r"(?:(?:18[89]|19\d|20\d)\d)");
pattern!(
    SEASON_DIR,
    r"(?i)(?:^|[\s._-])(?:(?:season|сезон|saison|temporada|staffel|stagione|s|t)[ ._-]*(\d{1,4})|(\d{1,3})[ ._-]*(?:сезон|sezon)|(?:specials|спецвыпуски))\b"
);
pattern!(
    SEASON_EP,
    r"(?i)(?:^|[\s._(\[-])(?:(?:s(?:eason)?|с|saison|temporada|staffel|stagione|сезон)[ ._-]*(\d{1,4})[ ._-]*(?:e(?:p(?:isode|isodio)?)?|серия|э|épisode|cap[ií]tulo|folge|xe?)[ ._-]*|(\d{1,2})[xх]|(\d{1,2})[ ._-]*сезон[ ._-]*)(\d{1,4})(?:v\d+)?(?:[ ._-]*серия)?(?:\b|_|WEB-DL|([ex]\d))"
);
pattern!(
    EP,
    r"(?i)(?:^|[\s._(\[-])(?:e(?:p(?:isode)?)?|серия|эпизод|odcinek|第|№|#)[ ._#-]*(\d{1,4})(?:v\d+)?(?:of\d+|話)?(?:\b|_|([ex]\d))"
);
pattern!(
    CONTINUATION,
    r"(?i)^[ ._]*(-)?([ ._]*)((?:s(\d{1,2})[ ._-]*e|(\d{1,2})x|e(?:p(?:isode)?)?|x))?[ ._]*(\d{1,4})(?:v\d+)?(?:\b|_|[ex]\d)"
);
pattern!(
    BARE_TITLED,
    r"(?i)(?:[ ._]+|\s*-\s*)\(?(\d{2,3})\)?(?:[ ._-]+серия)?[ ._-]+(\pL)"
);
pattern!(PART_DIR, r"(?i)^part\s*([0-9]{1,4})$");
pattern!(BRACKET_RANGE, r"^\d{1,3}-\d{1,3}$");
pattern!(
    DATE,
    r"(?:^|[\s._-])((?:19|20)\d\d)[ ._-]?(0[1-9]|1[012])[ ._-]?([012]\d|3[01])(?:\b|_)"
);
pattern!(
    LOCAL_DATE,
    r"(?:^|[\s._-])([012]\d|3[01])[ ._-](0[1-9]|1[012])[ ._-]((?:19|20)\d\d)(?:\b|_)"
);
pattern!(
    DASH,
    r"(?i)(?:^|[ ._]+)[–-][ ._]*(\d{1,4})(?:[ ._]*[-–][ ._]*(\d{1,4}))?(?:v\d+)?(?:\b|_)"
);
pattern!(
    LEADING,
    r"(?i)^[\s._(\[-]*(\d{1,4})(?:[-–](\d{1,4}))?(?:v\d+)?(?:\b|_)"
);
pattern!(
    TRAILING,
    r"(?i)[ ._](\d{1,3})(?:[-–](\d{1,3}))?(?:v\d+)?\s*$"
);
pattern!(
    EXTRAS,
    r"(?i)^(?:extras?|bonus(?:[ _.-]?(?:content|features))?|featurettes?|behind[ _.-]the[ _.-]scenes|trailers?|samples?|deleted[ _.-]scenes|ncop|nced|openings?|endings?|опенинги|эндинги)$"
);
pattern!(SAMPLE, r"(?i)(?:^|[ ._-])sample(?:[ ._-]|$)");
pattern!(
    OPENING,
    r"(?i)(?:^|[ ._-])(?:ncop|op|opening|опенинг)\d*(?:[ ._-]|$)"
);
pattern!(
    ENDING,
    r"(?i)(?:^|[ ._-])(?:nced|ed|ending|closing|эндинг)\d*(?:[ ._-]|$)"
);
pattern!(
    TRAILER,
    r"(?i)(?:^|[ ._-])(?:trailer|teaser|трейлер)\d*(?:[ ._-]|$)"
);
pattern!(
    SPECIAL,
    r"(?i)(?:^|[ ._-])(?:specials?|ova|oad|sp)\d*(?:[ ._-]|$)"
);
pattern!(
    GENERIC,
    r"(?i)^(?:shows?|anime|tv(?: shows?)?|movies?|films?|mixed|videos?|сериалы|фильмы|аниме|downloads?)$"
);
pattern!(OVA_DIR, r"(?i)^(?:ova|oad)s?$");
pattern!(
    LEADING_DISC,
    r"(?i)^(?:blu[ ._-]?ray|bd(?:rip)?|webrip|hdtv)[ ._-]+\d{3,4}[ip][ ._-]+"
);
pattern!(WEBSITE, r"(?i)^www\.[^ ]+\s*-\s*");
pattern!(
    GROUP_NUMBER,
    r"(?i)^(?:(?:s\d{1,4})?(?:e(?:p)?\d{1,4})|s\d{1,4}|\d{1,2}x\d{1,3})$"
);
pattern!(PAIRED_TAGS, r"\[(\d{1,2})\]\[(\d{2,3})\]");
pattern!(RANGE_FOLDER, r"\s*\(\d{1,4}[-–]\d{1,4}\)\s*$");
pattern!(
    SERIES_STAMP,
    r"(?i)(?:^|[ ._-])(?:s|season|tv)[ ._-]*(\d{1,3})(?:[ ._-]*\(\d{4}\))?[ ._-]*$"
);
pattern!(
    OVA,
    r"(?i)(?:^|[\s._(-])(?:ova|oad)\)?[\s._-]*(?:episode[\s._-]*)?(\d{1,3})(?:\b|_)"
);
pattern!(
    NUMBERED_MOVIE,
    r"(?i)[ ._-]+movie[ ._-]+\d{1,3}[ ._]*[-–][ ._]*"
);
pattern!(
    EDITION,
    r"(?i)[ ._-]+(?:tv-\d{1,2}|extended(?:[ ._-]+cut)?|director'?s[ ._-]+cut|unrated|remastered)$"
);
pattern!(ALT_TITLE, r"(?i)\s*\([^\)]*\)\s*$");
pattern!(LEADING_YEAR, r"^((?:19|20)\d\d)\s*[-–]\s*(.+)$");
pattern!(QUOTED_TITLE, r"^\w+\d+[-–]\d+\s+«(.+)»$");
pattern!(
    GENRE,
    r"(?i)\s*-\s*(?:comedy|drama|thriller|horror|adventure|комедия|драма)$"
);
pattern!(RELEASE_INDEX, r"^\d{1,3}[\s._-]+(.+)$");
pattern!(RANDOM_NAME, r"^[A-Za-z0-9]{16,}$");
pattern!(DAY, r"(?i)\s*\([a-z]{3,9}\s+\d{1,2},?\s+\d{4}\)\s*$");
pattern!(
    ALIAS,
    r"(?i)\s*\((?:grp|group|series[ ._]*\d+|серия[ ._]*\d+)\)\s*$"
);
pattern!(REPEATED_NUMBER, r"(?i)^\s*\(\d+\)\s*-\s*");
pattern!(
    PRODUCTION,
    r"(?i)^[\s.)_-]*(?:v\d+|(?:19|20)\d\d(?:\)?(?:dvb)?)?)[\s.)_-]*$"
);
pattern!(
    DUAL_INDEX,
    r"(?i)(?:\s+-\s*\d{1,4}(?:[. ]\d)?(?:v\d+)?|\s+0\d{1,3}|\s+\d{1,4}v\d+)$"
);
pattern!(STRIP_OVA, r"(?i)[ ._-]+(?:ova|oad)$");
pattern!(NUMBERED_NAME, r"^\d{1,3}\.\s+\pL");
pattern!(TV_EPISODE, r"(?i)(?:^|[ ._])tv[ ._](\d{2,3})$");
pattern!(DECIMAL_START, r"^\d+\.\d");
pattern!(
    PACKED_EP,
    r"(?i)(?:[ ._-]+cap[ ._-]*|[-_])(\d{1,2})(\d\d)(?:[ ._-](?:720|1080|2160|web|hd).*)?$"
);
pattern!(GROUP_RANGE, r"(?i)^(.+\pL)(\d{2,3})[-–](\d{2,3})$");
pattern!(
    LOCALIZED,
    r"(?i)(?:^|[\s._-])(?:season|series|сезон|sezonul|musim|s|t|tv)[ ._№-]*(\d{1,4})(?:[ ._-]*\(\d{4}\))?(?:[ ._-]+(?:episode|episodul|episod|серия|e|ep)[ ._№-]*|e|x|[ ._]*-[ ._]*|\.)(\d{1,4})(?:\b|_)"
);
pattern!(
    SUFFIXED,
    r"(?i)(?:^|[ ._-])(\d{1,2})(?:-й)?[ ._-]*(?:сезон|évad)[ ._-]+(\d{1,4})(?:-я)?[ ._-]*(?:серия|rész)\b"
);
pattern!(
    SUBSERIES,
    r"(?i)(?:^|[ ._-])(?:s?(\d{1,2})[ ._-]+\()?(\d{1,4})[ ._-]*(?:seriya|серия)[ ._-]+(?:iz|из)[ ._-]+\d+\)?.*$"
);
pattern!(KOREAN, r"(?:^|[ ._-])(\d{1,4})화\b");
pattern!(FRACTION, r"(?:^|[ ._-])(\d{1,2})[.](\d\d)(?:\b|_)");
pattern!(COMPACT_X, r"(?i)(\d{1,2})x(\d{1,3})(?:\b|_)");
pattern!(
    SEASON_HINT,
    r"(?i)(?:^|[\s._(-])(?:s|season)[ ._-]*(\d{1,3})\)?$"
);

fn clean(s: &str) -> String {
    let words = SPACES.replace_all(s, " ");
    let mut name = words.trim_matches([' ', '-', '–', '[', ']']);
    // Preserve balanced parentheses around subtitles, such as a part number.
    name = name.trim_start_matches(')').trim_end_matches('(').trim();
    if name.ends_with(')') && !name.contains('(') {
        name = name.trim_end_matches(')');
    }
    name.trim_matches([' ', '-', '–']).to_owned()
}

fn year_at(s: &str) -> Option<(usize, i32)> {
    YEAR.find_iter(s)
        .filter(|m| {
            !s[..m.start()].ends_with(char::is_alphanumeric)
                && !s[m.end()..].starts_with(char::is_alphanumeric)
        })
        .last()
        .and_then(|m| m.as_str().parse().ok().map(|year| (m.start(), year)))
}

// Fold case and punctuation, but keep token boundaries. The library's
// general title normalization would turn episode 1.5 into episode 15.
pub(super) fn subtitle_key(raw: &str) -> String {
    static SEPARATORS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\pL\pN\pM]+").unwrap());
    SEPARATORS
        .replace_all(&raw.nfc().collect::<String>(), ".")
        .trim_matches('.')
        .to_lowercase()
}

// Sharing a pack between siblings needs stronger evidence than identifying
// a title. Require the entire suffix to describe an encode. Dropping every
// token after the resolution would also drop episodes, trailers and parts.
pub(super) fn movie_release(raw: &str) -> Option<String> {
    pattern!(
        PART,
        r"(?:^|\.)(?:(?:cd|dis[ck]|part|pt|vol(?:ume)?)(?:\.|\d)|(?:season|s|ep?|episode)\.?\d)"
    );
    let (year, _) = year_at(raw)?;
    let end = year + 4;
    let title = subtitle_key(&raw[..end]);
    let key = subtitle_key(raw);
    if !title.contains('.')
        || PART.is_match(&key)
        || SEASON_EP.is_match(&key)
        || EP.is_match(&key)
        || SAMPLE.is_match(&key)
        || bonus_kind(&key).is_some()
    {
        return None;
    }
    let suffix = &raw[end..];
    if key == title {
        return Some(title);
    }

    // A group credit can follow a codec (-GROUP) or be an uppercase
    // alphanumeric tag between technical labels. Preserve unknown words.
    pattern!(
        CREDIT,
        r"((?i:[hx]26[45]|hevc|av1|avc))-[A-Z]{3,}$|[ ._][A-Z]+[0-9]+[A-Z]+[ ._]"
    );
    if key.split('.').any(|word| EXTRAS.is_match(word)) {
        return None;
    }
    let tags = subtitle_key(&CREDIT.replace(suffix, "$1."));
    pattern!(
        ENCODE,
        r"(?x)^(?:
            (?:\d{3,4}x\d{3,4}p?|(?:360|480|540|576|720|960|1080|1440|2160|4320)[ip]
            |4k|uhd|hdr(?:10)?|dolby\.?vision|dv|sdr|(?:8|10|12)\.?bit
            |webrip|web\.?dl(?:rip)?|blu\.?ray|b[dr]rip|bd(?:remux)?|hdtv|dvd(?:rip|scr)?
            |remux|[hx]\.?26[45]|hevc|av1|avc|divx\d?|xvid|remastered|dual(?:\.audio)?
            |(?:aac|ac3|eac3|ddp?|dts|truehd|flac|opus)(?:\.?[12567]\.[01](?:\.[24])?)?)
            (?:\.|$)
        )+$"
    );
    ENCODE.is_match(&tags).then_some(title)
}

pub(super) fn without_dual_tag(key: &str) -> Option<String> {
    let (title, release) = key.split_once(".dual.")?;
    year_at(title)?;
    Some(format!("{title}.{release}"))
}

fn title_and_year(s: &str) -> (String, Option<i32>) {
    if let Some(c) = LEADING_YEAR.captures(s) {
        return (clean(&c[2]), number(&c, 1));
    }
    let mut title = s;
    let mut year = None;
    if let Some((pos, n)) = year_at(s) {
        let before = &s[..pos];
        let before = if before.rfind('(') > before.rfind(')') {
            &before[..before.rfind('(').unwrap()]
        } else {
            before
        };
        let prefix = before.trim_end_matches([' ', '.', '_', '-']);
        if !prefix.is_empty() {
            title = prefix;
            year = Some(n);
        }
    }
    let mut title = clean(title);
    if year.is_some() {
        title = ALT_TITLE.replace(&title, "").into_owned();
        title = EDITION.replace(&title, "").into_owned();
        if let Some(c) = QUOTED_TITLE.captures(&title) {
            title = c[1].to_owned();
        }
        title = GENRE.replace(&title, "").into_owned();
    }
    (NUMBERED_MOVIE.replace(&title, " - ").into_owned(), year)
}

// Keep bracketed episode and date tokens while discarding checksums, uploader
// names, languages and codec tags. Some releases put every word in brackets.
pub(super) fn prepare(raw: &str) -> String {
    let raw = raw.replace(['–', '—', '−'], "-");
    let raw = WEBSITE.replace(&raw, "");
    let raw = LEADING_DISC.replace(&raw, "");
    let raw = PAIRED_TAGS.replace(&raw, |c: &regex::Captures| {
        format!(" S{}E{} ", &c[1], &c[2])
    });
    let all_brackets = raw.starts_with('[') && GROUPS.replace_all(&raw, "").trim().is_empty();
    let mut words = Vec::new();
    let prepared = GROUPS.replace_all(&raw, |c: &regex::Captures| {
        let token = c.get(1).map(|m| m.as_str().trim()).unwrap_or_default();
        if GROUP_NUMBER.is_match(token) || (token.len() == 4 && year_at(token).is_some()) {
            return format!(" {token} ");
        }
        if BRACKET_RANGE.is_match(token)
            || token.len() <= 3 && !token.is_empty() && token.bytes().all(|c| c.is_ascii_digit())
        {
            return format!(" - {token} ");
        }
        if all_brackets
            && !token.is_empty()
            && !RELEASE.is_match(token)
            && token.chars().any(|c| c.is_alphabetic())
            && !token.bytes().any(|b| b.is_ascii_digit())
        {
            words.push(token.to_owned());
        }
        " ".to_owned()
    });
    let text = if all_brackets {
        let title = words
            .iter()
            .max_by_key(|s| s.len())
            .map(String::as_str)
            .unwrap_or_default();
        format!("{title} {prepared}")
    } else {
        prepared.into_owned()
    };
    let text = RELEASE.replace(&text, "");
    let text = ALIAS.replace(&text, "");
    let text = DAY.replace(&text, "");
    text.trim_matches([' ', '.', '_']).to_owned()
}

// A plain numeric suffix only means "episode" alongside a sequence of
// sibling releases with the same name. Preserve numbered film parts.
pub(super) fn run_name(cleaned: &str) -> Option<(String, i32)> {
    static FILM_PART: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[ ._-])(?:cd|dis[ck]|vol(?:ume)?|chapter|часть|part)$").unwrap()
    });
    let c = TRAILING.captures(cleaned)?;
    let base = clean(&cleaned[..c.get(0)?.start()]);
    if base.is_empty() || (FILM_PART.is_match(&base) && !base.eq_ignore_ascii_case("part")) {
        return None;
    }
    Some((normalized(&base), number(&c, 1)?))
}

fn bonus_kind(name: &str) -> Option<String> {
    for (pattern, kind) in [
        (&OPENING, "opening"),
        (&ENDING, "ending"),
        (&TRAILER, "trailer"),
        (&SPECIAL, "special"),
    ] {
        if pattern.is_match(name) {
            return Some(kind.to_owned());
        }
    }
    None
}

#[derive(Default)]
struct Reading {
    clip: bool,
    half: Option<String>,
    title: String,
    season: Option<i32>,
    episode: Option<i32>,
    end: Option<i32>,
    subtitle: Option<String>,
    air_date: Option<String>,
    conflict: Option<String>,
}

fn number(cap: &regex::Captures, idx: usize) -> Option<i32> {
    cap.get(idx)?.as_str().parse().ok()
}

fn subtitle(raw: &str) -> Option<String> {
    if !raw.trim_start().starts_with('-') && PRODUCTION.is_match(raw) {
        return None;
    }
    let words = REPEATED_NUMBER.replace(raw, "");
    let text = clean(&words);
    if text.is_empty() || text.eq_ignore_ascii_case("end") || text.starts_with("WEB-DL") {
        return None;
    }
    Some(text)
}

fn reading(
    s: &str,
    marker: regex::Match,
    season: Option<i32>,
    episode: Option<i32>,
    end: Option<i32>,
) -> Reading {
    let mut title = clean(&s[..marker.start()]);
    if let Some(season) = season {
        if season == 0 {
            title = STRIP_OVA.replace(&title, "").into_owned();
        }
        title = DUAL_INDEX.replace(&title, "").into_owned();
    }
    let suffix = &s[marker.end()..];
    let end = end.filter(|&n| episode.is_some_and(|start| n > start && n - start <= 99));
    Reading {
        title,
        season,
        episode,
        end,
        subtitle: subtitle(suffix),
        air_date: None,
        conflict: None,
        clip: false,
        half: None,
    }
}

const CROSS_SEASON: &str =
    "This file contains episodes from multiple seasons. Split it or correct its numbering.";
const INVALID_RANGE: &str = "This file has non-contiguous or invalid episode numbering. Correct its numbering before matching.";

// A space after a bare dash starts a title ("E07 - 42"). An explicit
// marker can span a space, and a list without a dash must be consecutive.
fn continued(s: &str, c: &regex::Captures, season: Option<i32>, group: usize) -> Reading {
    let marker = c.get(0).unwrap();
    let first = number(c, group).unwrap_or(0);
    let mut result = reading(s, marker, season, Some(first), None);
    let mut pos = c.get(group + 1).map_or(marker.end(), |m| m.start());
    while let Some(next) = CONTINUATION.captures(&s[pos..]) {
        let dashed = next.get(1).is_some();
        if next.get(3).is_none() && (!dashed || !next[2].is_empty()) {
            break;
        }
        let Some(n) = number(&next, 6) else {
            break;
        };
        if (1880..=2099).contains(&n) || matches!(n, 480 | 576 | 720 | 1080 | 2160 | 4320) {
            break;
        }
        let previous = result.end.unwrap_or(first);
        if number(&next, 4)
            .or_else(|| number(&next, 5))
            .is_some_and(|s| s != season.unwrap_or(1))
        {
            result.conflict = Some(CROSS_SEASON.into());
        } else if n <= previous || n - first >= 100 || (!dashed && n != previous + 1) {
            result.conflict = Some(INVALID_RANGE.into());
        } else {
            result.end = Some(n);
        }
        pos += next.get(6).unwrap().end();
    }
    if result.conflict.is_some() {
        result.end = None;
    }
    result.subtitle = subtitle(&s[pos..]);
    result
}

fn other_date(s: &str) -> Option<(regex::Match<'_>, String, &'static str)> {
    pattern!(
        WORDS,
        r"(?i)(?:^|[\s._-])(?:([0-9]{1,2})(?:st|nd|rd|th)?[ ._-]([a-z]{3,9})\.?|([a-z]{3,9})\.?[ ._-]([0-9]{1,2})(?:st|nd|rd|th)?),?[ ._-]((?:19|20)[0-9]{2})\b"
    );
    pattern!(
        AMERICAN,
        r"(?:^|[\s_])([01]?[0-9])[./-]([0-3]?[0-9])[./-]([0-9]{2})\b"
    );
    for c in WORDS.captures_iter(s) {
        let day = number(&c, 1).or_else(|| number(&c, 4))?;
        let month = c.get(2).or_else(|| c.get(3))?.as_str().to_ascii_lowercase();
        if let Some(index) = [
            "january",
            "february",
            "march",
            "april",
            "may",
            "june",
            "july",
            "august",
            "september",
            "october",
            "november",
            "december",
        ]
        .iter()
        .position(|m| m == &month || m[..3] == month || month == "sept" && *m == "september")
            && let Some(date) =
                chrono::NaiveDate::from_ymd_opt(number(&c, 5)?, index as u32 + 1, day as u32)
        {
            return Some((c.get(0)?, date.to_string(), "words"));
        }
    }
    for c in AMERICAN.captures_iter(s) {
        let year = number(&c, 3)?;
        let year = if year > 40 { 1900 + year } else { 2000 + year };
        if let Some(date) =
            chrono::NaiveDate::from_ymd_opt(year, number(&c, 1)? as u32, number(&c, 2)? as u32)
        {
            return Some((c.get(0)?, date.to_string(), "short"));
        }
    }
    None
}

fn read(s: &str, numbered: bool, fansub: bool) -> Reading {
    if let Some(c) = SEASON_EP.captures(s) {
        let season = (1..4).find_map(|i| number(&c, i));
        return continued(s, &c, season, 4);
    }
    if let Some(c) = DATE.captures(s).or_else(|| LOCAL_DATE.captures(s)) {
        let marker = c.get(0).unwrap();
        let date = if c[1].len() == 4 {
            format!("{}-{}-{}", &c[1], &c[2], &c[3])
        } else {
            format!("{}-{}-{}", &c[3], &c[2], &c[1])
        };
        if chrono::NaiveDate::parse_from_str(&date, "%Y-%m-%d").is_ok() {
            return Reading {
                title: clean(&s[..marker.start()]),
                air_date: Some(date),
                subtitle: subtitle(&s[marker.end()..]),
                ..Reading::default()
            };
        }
    }
    if let Some((marker, date, _)) = other_date(s) {
        return Reading {
            title: clean(&s[..marker.start()]),
            air_date: Some(date),
            subtitle: subtitle(&s[marker.end()..]),
            ..Default::default()
        };
    }
    if let Some(c) = OVA.captures(s) {
        let mut result = reading(s, c.get(0).unwrap(), Some(0), number(&c, 1), None);
        result.title = SERIES_STAMP.replace(&result.title, "").into_owned();
        return result;
    }
    for p in [
        &SUBSERIES, &SUFFIXED, &LOCALIZED, &COMPACT_X, &FRACTION, &PACKED_EP,
    ] {
        let Some(c) = p.captures(s) else {
            continue;
        };
        let marker = c.get(0).unwrap();
        if std::ptr::eq(p, &PACKED_EP) && year_at(marker.as_str()).is_some() {
            continue;
        }
        if std::ptr::eq(p, &FRACTION)
            && (!s[marker.end()..].is_empty() && !s[marker.end()..].trim_start().starts_with('-'))
        {
            continue;
        }
        return reading(s, marker, number(&c, 1), number(&c, 2), None);
    }
    let leading = (numbered && !DECIMAL_START.is_match(s))
        .then(|| LEADING.captures(s))
        .flatten();
    if let Some(c) = leading
        && number(&c, 1).is_some_and(|n| !(1880..=2099).contains(&n))
    {
        return reading(s, c.get(0).unwrap(), None, number(&c, 1), number(&c, 2));
    }
    for pattern in [&EP, &KOREAN, &TV_EPISODE, &DASH, &TRAILING] {
        if std::ptr::eq(pattern, &TRAILING) && !numbered && !fansub {
            continue;
        }
        let Some(c) = pattern.captures(s) else {
            continue;
        };
        let marker = c.get(0).unwrap();
        let Some(n) = number(&c, 1) else { continue };
        if std::ptr::eq(pattern, &EP)
            && marker
                .as_str()
                .trim_start()
                .to_lowercase()
                .starts_with("e -")
        {
            continue;
        }
        if marker.as_str().contains('№') && year_at(s).is_some() {
            continue;
        }
        if (1880..=2099).contains(&n)
            && (!std::ptr::eq(pattern, &EP) || !marker.as_str().to_ascii_lowercase().contains("ep"))
        {
            continue;
        }
        let mut r = if std::ptr::eq(pattern, &EP) {
            continued(s, &c, None, 1)
        } else {
            reading(s, marker, None, Some(n), number(&c, 2))
        };
        if std::ptr::eq(pattern, &DASH)
            && number(&c, 2).is_some_and(|last| last >= n + 100 && last < 1880)
        {
            r.conflict = Some(INVALID_RANGE.into());
        }
        if let Some(c) = SERIES_STAMP.captures(&r.title) {
            r.season = number(&c, 1);
            r.title = clean(&r.title[..c.get(0).unwrap().start()]);
        }
        if let Some(c) = SEASON_HINT.captures(&s[marker.end()..]) {
            r.season = number(&c, 1);
            r.subtitle = None;
        }
        return r;
    }
    if numbered && let Some(c) = BARE_TITLED.captures(s) {
        let marker = c.get(0).unwrap();
        return Reading {
            title: clean(&s[..marker.start()]),
            episode: number(&c, 1),
            subtitle: subtitle(&s[c.get(2).unwrap().start()..]),
            ..Default::default()
        };
    }
    if fansub && let Some(c) = GROUP_RANGE.captures(s) {
        return Reading {
            title: clean(&c[1]),
            episode: number(&c, 2),
            end: number(&c, 3),
            ..Reading::default()
        };
    }
    Reading {
        title: s.to_owned(),
        ..Reading::default()
    }
}

pub(super) fn release_folder(folder: &Path) -> bool {
    let name = name(folder);
    SEASON_EP.is_match(name)
        || PART_DIR.is_match(name)
        || SEASON_DIR.is_match(name) && !SEASON_DIR.find(name).is_some_and(|m| m.start() == 0)
}

// A run of "Film (1999) 01" files in Movies may be a split film.
// Keep the files as movies until a provider verifies a complete series.
pub(crate) fn numbered_movie_part(stem: &str) -> Option<i32> {
    static PART: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\((?:19|20)[0-9]{2}\)\s+([0-9]{1,2})$").unwrap());
    number(&PART.captures(stem)?, 1).filter(|n| (1..=12).contains(n))
}

/// Only parse the file's name. Folder aliases and NFO titles would erase
/// evidence of a second spelling, particularly for localized shows.
pub(crate) fn filename_alias(path: &str) -> Option<String> {
    let stem = stem(Path::new(path.rsplit(['/', '\\']).next()?));
    let clean = prepare(stem);
    let r = model::resolve(
        &clean,
        read(&clean, true, stem.starts_with('[')),
        model::Context {
            raw: stem,
            folder: Path::new(""),
            named: false,
            series: true,
            movies: false,
            season: None,
            siblings: &model::Alignment::default(),
        },
    );
    if r.episode.is_none() && r.air_date.is_none() {
        return None;
    }
    let (title, _) = title_and_year(&r.title);
    (title.chars().count() >= 3 && title.chars().any(|c| c.is_alphabetic())).then_some(title)
}

pub(super) fn parse(path: &Path, root: Option<&Path>, kind: &str, files: &mut Files) -> MediaItem {
    let path_text = path.to_string_lossy().into_owned();
    let folder = path.parent().unwrap_or(Path::new(""));
    let mut series_dir = folder;
    let mut extra = EXTRAS.is_match(name(folder)) && Some(folder) != root;
    if extra {
        series_dir = folder.parent().unwrap_or(folder);
        if Some(series_dir) == root {
            extra = false;
            series_dir = folder;
        }
    } else if matches!(
        name(folder).to_ascii_lowercase().as_str(),
        "cm" | "pv" | "nc" | "op" | "ed"
    ) && let Some(parent) = folder
        .parent()
        .filter(|p| Some(*p) != root && EXTRAS.is_match(name(p)))
        && let Some(show) = parent.parent().filter(|p| Some(*p) != root)
    {
        extra = true;
        series_dir = show;
    }
    let part = PART_DIR
        .captures(name(series_dir))
        .and_then(|c| number(&c, 1))
        .filter(|_| Some(series_dir) != root);
    if part.is_some() {
        series_dir = series_dir.parent().unwrap_or(series_dir);
    }
    let season_dir = series_dir;
    let stem = stem(path);
    let mut prepared = prepare(stem);
    if RANDOM_NAME.is_match(stem) && SEASON_EP.is_match(name(folder)) {
        prepared = prepare(name(folder));
    }
    let stripped = prepared.as_str();
    if Some(series_dir) != root && SEASON_EP.is_match(name(series_dir)) {
        series_dir = series_dir.parent().unwrap_or(series_dir);
    }
    let season_match = SEASON_DIR
        .captures(name(series_dir))
        .filter(|_| Some(series_dir) != root);
    let season_prefix = season_match
        .as_ref()
        .map(|c| clean(&name(series_dir)[..c.get(0).unwrap().start()]));
    let numeric_season = name(series_dir)
        .parse::<i32>()
        .ok()
        .filter(|n| (1..=99).contains(n))
        .filter(|_| Some(series_dir) != root && year_at(stripped).is_none());
    let folder_season = season_match
        .as_ref()
        .and_then(|c| {
            number(c, 1)
                .or_else(|| number(c, 2))
                .or_else(|| (c.get(0).unwrap().start() == 0).then_some(0))
        })
        .or(numeric_season);
    if folder_season.is_some() {
        series_dir = series_dir.parent().unwrap_or(series_dir);
    }
    // Numbering in a show's OVA collection starts over; a standalone OVA
    // release, or one explicitly naming another show, keeps its own season.
    let ova = OVA_DIR.is_match(name(series_dir));
    if ova {
        series_dir = series_dir.parent().unwrap_or(series_dir);
    }
    let anime = kind == "Anime"
        || folder
            .ancestors()
            .any(|d| matches!(name(d).to_lowercase().as_str(), "anime" | "аниме"))
        || (stem.starts_with('[') && (DASH.is_match(stripped) || EP.is_match(stripped)));
    let show_dir = files.find(series_dir, "tvshow.nfo").is_some();
    let series_context = kind == "Show"
        || extra && files.alignment(series_dir).has_run()
        || anime
        || folder_season.is_some()
        || part.is_some()
        || ova
        || show_dir
        || folder.ancestors().any(|d| {
            matches!(
                name(d).to_lowercase().as_str(),
                "shows" | "tv shows" | "сериалы"
            )
        });
    let named_folder = Some(series_dir) != root && !GENERIC.is_match(name(series_dir));
    let sequence = run_name(stripped).is_some_and(|(key, _)| files.has_sequence(folder, &key));
    let numbered = series_context
        || (named_folder
            && (NUMBERED_NAME.is_match(stripped)
                || (TRAILING.is_match(stripped)
                    && normalized(stripped).starts_with(&normalized(name(series_dir))))
                || files.numbered(series_dir)));
    let mut reading = read(stripped, numbered, sequence || stem.starts_with('['));
    let movie = kind == "Movie"
        || folder.ancestors().any(|d| {
            matches!(
                name(d).to_lowercase().as_str(),
                "movies" | "movie" | "films" | "фильмы"
            )
        });
    reading = model::resolve(
        stripped,
        reading,
        model::Context {
            raw: stem,
            folder,
            named: named_folder,
            series: series_context,
            movies: movie,
            season: folder_season,
            siblings: files.alignment(folder),
        },
    );
    if reading.episode.is_none()
        && model::kind_tag(stem)
        && let Some((title, _)) = reading.title.split_once(" - ")
    {
        reading.title = title.trim().to_owned();
    }
    if stem.len() == 5
        && stem.bytes().all(|b| b.is_ascii_digit())
        && extension(path) == "m2ts"
        && let Some(title) = folder
            .ancestors()
            .take_while(|f| Some(*f) != root)
            .map(name)
            .filter(|part| {
                !matches!(
                    part.to_ascii_lowercase().as_str(),
                    "bdmv" | "stream" | "video_ts" | "ova" | "oad" | "tv"
                )
            })
            .map(prepare)
            .find(|part| !part.is_empty() && !GENERIC.is_match(part))
    {
        reading = Reading {
            title,
            ..Default::default()
        };
    }
    let half = reading.half.is_some();
    let film_sidecar = half && files.says_film(path);
    if film_sidecar || movie && half {
        reading = Reading {
            title: stripped.to_owned(),
            ..Default::default()
        };
    }
    if movie
        && (reading.air_date.is_some()
            || (!series_context && numbered_movie_part(stem).is_some())
            || (reading.season.is_none()
                && reading.episode.is_some_and(|n| n < 10)
                && reading.subtitle.is_some()
                && DASH.is_match(stripped)))
    {
        reading = Reading {
            title: stripped.to_owned(),
            ..Default::default()
        };
    }
    if sequence && reading.title.eq_ignore_ascii_case("part") {
        reading.title.clear();
    }
    if reading.episode.is_some()
        && reading.season.is_none()
        && stripped.contains('№')
        && (!named_folder || normalized(name(series_dir)) != normalized(&reading.title))
    {
        reading = Reading {
            title: stripped.to_owned(),
            ..Reading::default()
        };
    }
    let (mut title, mut year) = title_and_year(&reading.title);
    if year.is_some()
        && !stem.starts_with("www.")
        && let Some(c) = RELEASE_INDEX.captures(&title)
    {
        let feature = clean(&c[1]);
        if (named_folder && normalized(&feature).starts_with(&normalized(name(series_dir))))
            || (name(folder).parse::<u32>().is_ok() && title.contains(" - "))
        {
            title = feature;
        }
    }
    let mut folder_name = prepare(name(series_dir));
    if !named_folder && let Some(prefix) = season_prefix.filter(|prefix| !prefix.is_empty()) {
        folder_name = prefix;
    }
    let folder_name = RANGE_FOLDER.replace(&folder_name, "");
    let (folder_title, folder_year) = title_and_year(&folder_name);
    let same_title = title.is_empty() || normalized(&title) == normalized(&folder_title);
    let own_ova = ova && !same_title && reading.season.unwrap_or(1) == 1;
    let apart = ova
        && same_title
        && folder_season.is_none()
        && reading.season.is_none()
        && files.other_episodes(series_dir);
    let beside = reading.clip
        && files.entries(folder).iter().any(|other| {
            if other == path || !video(other) {
                return false;
            }
            let key = prepare(super::names::stem(other));
            if model::is_half(&key) {
                return false;
            }
            let peer = read(&key, true, true);
            peer.episode.is_some()
                && (peer.title.is_empty() || normalized(&peer.title) == normalized(&reading.title))
        });
    let lone_half = reading.half.is_some()
        && !beside
        && !show_dir
        && !extra
        && folder_season.is_none()
        && !reading.title.is_empty();
    if lone_half {
        reading.subtitle = reading.half.take();
    }
    let episode = reading.episode;
    let mut season = reading
        .season
        .or(folder_season)
        .or(episode.map(|_| if apart { 0 } else { 1 }));
    let bonus = bonus_kind(stem);
    let is_sample = SAMPLE.is_match(stem) || name(folder).eq_ignore_ascii_case("samples");
    let dated_special = episode.is_none()
        && !same_title
        && year.is_some()
        && folder_season.is_some()
        && !folder_title.is_empty()
        && normalized(&title).starts_with(&normalized(&folder_title))
        && files
            .entries(folder)
            .iter()
            .any(|p| video(p) && SEASON_EP.is_match(super::names::stem(p)));
    let clip = dated_special
        || reading.clip && !lone_half && (series_context || beside)
        || (extra && reading.season != Some(0))
        || (bonus.is_some() && episode.is_none() && series_context);
    let show = lone_half
        || episode.is_some()
        || reading.air_date.is_some()
        || show_dir
        || (clip && (series_context || reading.clip));
    let structured = show_dir
        || (named_folder
            && !folder_title.is_empty()
            && !own_ova
            && (folder_season.is_some() && numeric_season.is_none()
                || show
                    && (same_title
                        || ova
                        || clip && !beside
                        || part.is_some()
                        || kind == "Show" && root.is_some())));
    if structured && show {
        title = folder_title.clone();
        year = if dated_special {
            folder_year
        } else {
            folder_year.or(year)
        };
    } else if title.is_empty() && show && !folder_title.is_empty() {
        title = folder_title;
    }
    if title.is_empty() {
        title = stem.to_owned();
    }
    let mut item = MediaItem {
        id: hash(&path_key(&path_text)),
        path: path_text,
        kind: if anime {
            "Anime"
        } else if kind == "Mixed" {
            if show { "Show" } else { "Movie" }
        } else {
            kind
        }
        .to_owned(),
        year,
        series: show.then(|| title.clone()),
        title,
        episode,
        episode_end: reading.end,
        episode_title: reading.subtitle,
        air_date: reading.air_date,
        numbering_conflict: reading.conflict,
        source_library_kind: Some(kind.to_owned()),
        is_extra: is_sample,
        ..MediaItem::default()
    };
    if show && structured {
        let dir = series_dir.to_string_lossy();
        item.show_id = Some(format!("show-{}", hash(&path_key(&dir))));
        item.series_path = Some(dir.into_owned());
    }
    if let (Some(explicit), Some(folder)) = (reading.season, folder_season)
        && explicit > 0
        && explicit != folder
    {
        item.numbering_conflict = Some(format!(
            "Filename season {explicit} differs from folder season {folder}; using filename."
        ));
    }
    let absolute = folder_season.is_none() || name(season_dir).to_ascii_lowercase().contains("ep ");
    if !apart
        && reading.season.is_none()
        && episode.is_some()
        && absolute
        && (anime || item.episode_end.is_some())
    {
        item.absolute_episode = episode;
        item.absolute_episode_end = item.episode_end;
        item.numbering_order = "absolute".to_owned();
    }
    item.numbering_source = if item.air_date.is_some() {
        Some("date")
    } else if reading.season.is_some() {
        Some("filename")
    } else if item.absolute_episode.is_some() {
        Some("absolute")
    } else if folder_season.is_some() && episode.is_some() {
        Some("season-folder")
    } else {
        None
    }
    .map(str::to_owned);
    if part.is_some() && reading.season.is_none() && item.episode.is_some() && !clip {
        item.source_part = part;
        item.source_part_episode = item.episode;
        item.source_part_episode_end = item.episode_end;
        item.numbering_order = "absolute".into();
        item.numbering_source = Some("part".into());
        if part > Some(1) {
            season = None;
            item.episode = None;
            item.episode_end = None;
            item.absolute_episode = None;
            item.absolute_episode_end = None;
        }
    }
    if clip && !is_sample {
        if extra && !series_context {
            let mut films = files
                .entries(series_dir)
                .iter()
                .filter(|p| video(p) && !SAMPLE.is_match(super::names::stem(p)));
            if let Some(film) = films.next().filter(|_| films.next().is_none()) {
                item.extra_of = Some(hash(&path_key(&film.to_string_lossy())));
                item.title = stem.to_owned();
                item.series = None;
                item.series_path = None;
                item.kind = "Movie".to_owned();
                item.year = None;
                season = None;
            } else {
                item.is_extra = true;
            }
        } else {
            season = Some(0);
            if extra {
                item.airs_after_season = folder_season.filter(|&n| n > 0);
            }
        }
        if !item.is_extra {
            item.is_bonus = true;
            item.bonus_kind = bonus;
            item.episode = None;
            item.episode_end = None;
            item.absolute_episode = None;
            item.absolute_episode_end = None;
            item.episode_title = Some(stem.to_owned());
            item.numbering_source = None;
            item.numbering_order = "aired".into();
        }
    }
    item.season = season;
    let art = ["poster", "folder", "cover"];
    if item.series.is_some() {
        item.series_poster = files.art(series_dir, &art);
        let n = season.unwrap_or(1);
        item.season_poster = files.art(folder, &art).or_else(|| {
            files.art(
                series_dir,
                &[
                    &format!("season{n:02}-poster"),
                    &format!("season{n}-poster"),
                ],
            )
        });
        item.episode_poster = files.art(
            folder,
            &[&format!("{stem}-thumb"), &format!("{stem}-still")],
        );
    }
    item.poster = files
        .art(
            folder,
            &[stem, &format!("{stem}-poster"), "poster", "folder", "cover"],
        )
        .or_else(|| item.series_poster.clone());
    if item.poster.is_some() {
        item.poster_source = Some("Local artwork".into());
    }
    files.nfo(&mut item, folder);
    item.ensure_identity();
    item
}
