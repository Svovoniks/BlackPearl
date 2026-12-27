use super::*;
use chrono::Datelike;

// Romanized Russian words sometimes contain English digraphs. Only a
// characteristic suffix or consonant cluster warrants a Cyrillic lookup.
fn russian(name: &str) -> Option<String> {
    static SPELLING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)dzh|shch|\b\w*(?:skiy|skaya|skaia|skij|skaja|skoj|yj|aja|ovaya|vaya|niya|eniya|iya|ya|yu|evich|ovich|kh|tsiya|ev|ov|ksi)\b").unwrap()
    });
    if !SPELLING.is_match(name) || name.chars().any(|c| ('Ѐ'..='ӿ').contains(&c)) {
        return None;
    }
    let mut value = name
        .to_lowercase()
        .replace("skaia", "ская")
        .replace("liant", "лиант");
    for (latin, ru) in [
        ("shch", "щ"),
        ("sch", "щ"),
        ("zh", "ж"),
        ("kh", "х"),
        ("ts", "ц"),
        ("ch", "ч"),
        ("sh", "ш"),
        ("ya", "я"),
        ("yu", "ю"),
        ("ja", "я"),
        ("ju", "ю"),
        ("ia", "я"),
        ("iu", "ию"),
    ] {
        value = value.replace(latin, ru);
    }
    let mut chars = value.chars().peekable();
    let mut result = String::new();
    let mut vowel = false;
    while let Some(c) = chars.next() {
        let next = if c == 'y' && vowel {
            'й'
        } else if c == 'y' && chars.peek() == Some(&'o') {
            chars.next();
            'ё'
        } else {
            "abvgdezijklmnoprstufhcy"
                .chars()
                .zip("абвгдезийклмнопрстуфхцы".chars())
                .find_map(|(a, b)| (a == c).then_some(b))
                .unwrap_or(c)
        };
        vowel = "aeiou".contains(c);
        result.push(next);
    }
    Some(result)
}

fn category(name: &str) -> bool {
    static ROOT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:anime|shows?|tv(?: shows)?|movies?|films?|videos?|media|downloads?|сериалы|фильмы|season\s*\d+|s\d+|\d+\s*сезон)$").unwrap()
    });
    ROOT.is_match(name)
}

fn movie_aliases(item: &MediaItem, names: &mut Vec<String>) {
    static COLLECTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\d{1,2}\s+(.+?)\s+-\s+(?:comedy|action|drama|horror|thriller)\b.*$")
            .unwrap()
    });
    static MOVIE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\s+[-–:]\s+(?:the\s+)?movie(?:\s+\d{1,2})?$").unwrap());
    static DATED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:\b|_)(?:19|20)\d{2}(?:\b|_)").unwrap());
    static SEQUEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\S+\s+(\d+)$").unwrap());
    static FRANCHISE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{L}{3,30}$").unwrap());
    static CATEGORY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)фильмы|сериалы|советские|комедии|мультфильмы|классика|сезон").unwrap()
    });

    let clean = COLLECTION.replace(&item.title, "$1");
    if clean != item.title {
        names.push(clean.to_string());
        if let Some(first) = clean.strip_suffix(" 1") {
            names.push(first.to_owned());
        }
    }
    if MOVIE.is_match(&clean) {
        names.push(MOVIE.replace(&clean, "").into_owned());
    }
    // A library copied from Windows can contain both path separators.
    let mut parts = item.path.rsplit(['/', '\\']);
    let Some(folder) = parts.nth(1).filter(|s| !category(s)) else {
        return;
    };
    if let Some(year) = DATED.find(folder) {
        let title = folder[..year.start()].trim_end_matches([' ', '_', '.', '-', '(']);
        if !category(title) {
            names.push(title.to_owned());
        }
    }
    // A single word could just be a user or drive name. Borrow it as a
    // franchise only under a media directory, never from an arbitrary path.
    if parts.next().is_some_and(category)
        && let Some(sequel) = SEQUEL.captures(&item.title)
        && FRANCHISE.is_match(folder)
    {
        names.push(format!("{folder} {}", &sequel[1]));
    }
    if folder.chars().any(|c| ('Ѐ'..='ӿ').contains(&c))
        && folder.split_whitespace().count() >= 2
        && !CATEGORY.is_match(folder)
        && russian(&item.title).is_some()
    {
        names.push(folder.to_owned());
    }
}

fn episodes<'a>(
    item: &'a MediaItem,
    entries: &'a [MediaItem],
) -> impl Iterator<Item = &'a MediaItem> {
    let key = item.show_key();
    std::iter::once(item).chain(entries).filter(move |i| {
        !i.is_virtual && !i.is_extra && !i.is_bonus && i.series.is_some() && i.show_key() == key
    })
}

fn queries(item: &MediaItem, entries: &[MediaItem]) -> Vec<String> {
    static ALTERNATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(([^()]*)\)").unwrap());
    static LABEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:s\d{1,3}.*|(?:18|19|20)\d\d|.*(?:dual.audio|multi.?sub|ddp|aac|web|1080|720|hevc).*)$").unwrap()
    });
    static SEASON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:(?:\s*[-–:]\s*|\s+)(?:\d{1,2}(?:st|nd|rd|th)\s+(?:stage|season|cour|part)|(?:season|part|cour|tv|s)[ -]?\d{1,2})|-\d{1,2}|(\p{L})\s+\d{1,2})$").unwrap()
    });
    static FRACTION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b(\d+)\s+1\s+([23])\b").unwrap());
    let mut names = vec![search_name(item.series.as_deref().unwrap_or(&item.title))];
    if FRACTION.is_match(&names[0]) {
        names.push(FRACTION.replace_all(&names[0], "$1 1/$2").into_owned());
    }
    if item.series.is_some() {
        let mut seen = HashSet::new();
        names.extend(
            episodes(item, entries)
                .filter_map(|i| crate::library::filename_alias(&i.path))
                .filter(|s| seen.insert(s.to_lowercase()))
                .take(4),
        );
    } else {
        movie_aliases(item, &mut names);
    }
    let parent = item
        .series_path
        .as_deref()
        .and_then(|p| p.rsplit(['/', '\\']).next());
    for source in std::iter::once(names[0].clone()).chain(parent.map(str::to_owned)) {
        if let Some((prefix, _)) = source.split_once('(') {
            names.push(prefix.trim().to_owned());
        }
        names.extend(
            ALTERNATE
                .captures_iter(&source)
                .map(|c| c[1].to_owned())
                .filter(|s| !LABEL.is_match(s)),
        );
    }
    if let Some(path) = item.series_path.as_deref() {
        let mut parts = path.rsplit(['/', '\\']);
        // Require a series category above the franchise. A home directory
        // above a custom library root isn't a title.
        if let (Some(folder), Some(franchise), Some(root)) =
            (parts.next(), parts.next(), parts.next())
            && category(root)
            && !category(franchise)
            && !category(folder)
            && franchise.chars().count() >= 3
            && !normalize(&names[0], true).starts_with(&normalize(franchise, true))
        {
            names.push(format!("{franchise} {folder}"));
        }
    }
    if item.series.is_some() && item.episode.is_some() {
        for i in 0..names.len() {
            if SEASON.is_match(&names[i]) {
                names.push(
                    SEASON
                        .replace(&names[i], "$1")
                        .trim_matches([' ', '-', ':'])
                        .to_owned(),
                );
            }
        }
    }
    for i in 0..names.len() {
        if let Some(alias) = russian(&names[i]) {
            names.push(alias);
            let lower = names[i].to_lowercase();
            if lower.contains("ch")
                && !lower.contains("shch")
                && !lower.contains("sch")
                && let Some(second) = russian(&lower.replace("ch", "shch"))
            {
                names.push(second);
            }
        }
    }
    let mut seen = HashSet::new();
    names
        .into_iter()
        .enumerate()
        .filter_map(|(n, s)| {
            let query = search_name(&s);
            if query.is_empty()
                || (n > 0 && query.chars().count() < 3)
                || query.starts_with('/')
                || query.contains('\\')
                || query.as_bytes().get(1..3) == Some(b":/")
                || !seen.insert(query.to_lowercase())
            {
                return None;
            }
            Some(query)
        })
        .take(12)
        .collect()
}

pub(super) fn miniseries(
    p: &Providers,
    item: &MediaItem,
    count: usize,
    history: &History,
) -> Result<Option<Title>> {
    let show = MediaItem {
        series: Some(item.title.clone()),
        season: Some(1),
        episode: Some(1),
        metadata_type: Some("tv".into()),
        ..item.clone()
    };
    for name in queries(item, &[]) {
        p.net.stop.check()?;
        let mut found = p.search_year("tmdb", &name, Some(true), item.year)?;
        let mut seen = HashSet::new();
        found.retain(|t| {
            t.tv && seen.insert(t.id)
                && !history.rejected.contains(&format!("tmdb:tv:{}", t.id))
                && (!anime_source(item) || t.animated != Some(false))
        });
        if choose(&found, &show, &name, false).is_none() {
            if found.len() > 4 {
                continue;
            }
            for t in &mut found {
                t.aliases = p.aliases(t)?;
            }
        }
        let Some(candidate) = choose(&found, &show, &name, true) else {
            continue;
        };
        let mut details = p.details(candidate)?;
        if details.season_count != Some(1)
            || details.episode_count != Some(count as i32)
            || details
                .year
                .zip(item.year)
                .is_some_and(|(a, b)| a.abs_diff(b) > 1)
        {
            continue;
        }
        details.seasons.retain(|n, _| *n == 1);
        details.seasons.entry(1).or_default();
        p.episodes(&mut details)?;
        if details.seasons[&1]
            .episodes
            .keys()
            .copied()
            .eq(1..=count as i32)
        {
            return Ok(Some(details));
        }
    }
    Ok(None)
}

pub(super) fn identify(
    p: &Providers,
    provider: &str,
    item: &MediaItem,
    entries: &[MediaItem],
    history: &History,
) -> Result<Option<Title>> {
    let names = queries(item, entries);
    let direct = search(p, provider, item, entries, history, &names)?;
    if direct.is_some() || !anime_source(item) || names.is_empty() {
        return Ok(direct);
    }
    let mut seen = names
        .iter()
        .map(|q| q.to_lowercase())
        .collect::<HashSet<_>>();
    let mut aliases = Vec::new();
    let targets = if provider == "wikipedia" {
        &names[..]
    } else {
        &names[..1]
    };
    for title in targets {
        for alias in anime::aliases(&p.net.root, &p.net.stop, title, || p.net.anime_titles())? {
            let query = search_name(&alias);
            if !query.is_empty()
                && !query.starts_with('/')
                && !query.contains('\\')
                && seen.insert(query.to_lowercase())
            {
                aliases.push(query);
            }
        }
    }
    if aliases.is_empty() {
        return Ok(None);
    }
    search(p, provider, item, entries, history, &aliases)
}

// A one-letter error in a romanized name can hide a film with a subtitle.
// This is only enough to check its runtime, never a match by itself.
fn movie_evidence(name: &str, title: &Title) -> bool {
    if score(name, None, title, false).0 >= 6 {
        return true;
    }
    let words = name.split_whitespace().count();
    if words < 2 || (!name.chars().any(|c| ('Ѐ'..='ӿ').contains(&c)) && russian(name).is_none()) {
        return false;
    }
    let left = romanized(name);
    if left.chars().count() < 10 {
        return false;
    }
    std::iter::once(&title.name)
        .chain(&title.original)
        .chain(&title.aliases)
        .any(|alias| {
            let prefix = alias
                .split(|c: char| !c.is_alphanumeric())
                .filter(|s| !s.is_empty())
                .take(words)
                .collect::<Vec<_>>();
            prefix.len() == words && one_edit(&left, &romanized(&prefix.join(" ")))
        })
}

fn one_edit(left: &str, right: &str) -> bool {
    if !same_numbers(left, right) {
        return false;
    }
    let mut a = left.chars();
    let mut b = right.chars();
    loop {
        match (a.next(), b.next()) {
            (None, None) => return true,
            (Some(l), Some(r)) if l == r => continue,
            (l, r) => {
                // Try a substitution, an insertion and a deletion at the
                // first differing character. The rest must match exactly.
                return a.as_str() == b.as_str()
                    || l.into_iter().chain(a.clone()).eq(b.clone())
                    || r.into_iter().chain(b).eq(a);
            }
        }
    }
}

fn search(
    p: &Providers,
    provider: &str,
    item: &MediaItem,
    entries: &[MediaItem],
    history: &History,
    names: &[String],
) -> Result<Option<Title>> {
    let tv = expected_type(item);
    let later = item.series.is_some() && item.season.is_some_and(|n| n > 1);
    let mut checked = Vec::<Title>::new();
    let mut movies = HashSet::new();
    let runtime = item.file_runtime_minutes.filter(|&n| {
        n > 0 && provider == "tmdb" && tv != Some(true) && !item.metadata_locked && !item.matched
    });
    let mut incomplete = false;
    let mut failure = None;
    let mut attempted = std::collections::HashMap::new();
    let mut requests = names
        .iter()
        .map(|s| (s.as_str(), s.as_str()))
        .collect::<Vec<_>>();
    // A distinctive word can recover results that a misspelled full name
    // cannot. Always score them against the complete title.
    if provider == "tmdb"
        && let Some(native) = russian(item.series.as_deref().unwrap_or(&item.title))
        && let Some(full) = names.iter().find(|s| **s == native)
    {
        let mut words = full
            .split_whitespace()
            .filter(|s| s.chars().count() >= 5 && !names.iter().any(|name| name == s))
            .collect::<Vec<_>>();
        words.sort_by_key(|word| std::cmp::Reverse(word.chars().count()));
        let mut seen = HashSet::new();
        words.retain(|word| seen.insert(*word));
        requests.extend(words.into_iter().take(2).map(|word| (word, full.as_str())));
    }
    for (index, (query, name)) in requests.into_iter().enumerate() {
        p.net.stop.check()?;
        let filter = if provider == "tmdb" && index == 0 && !later {
            item.year
        } else {
            None
        };
        for year in filter.into_iter().map(Some).chain([None]) {
            let mut found = p.search_year(provider, query, tv, year)?;
            let mut unique = HashSet::new();
            found.retain(|t| {
                unique.insert((t.tv, t.id))
                    && !history.rejected.contains(&format!(
                        "{}:{}:{}",
                        t.provider,
                        t.media_type(),
                        t.id
                    ))
                    && (!anime_source(item) || t.animated != Some(false))
            });
            if provider == "tmdb" && later {
                for t in found.iter_mut().filter(|t| {
                    t.tv && item
                        .year
                        .zip(t.year)
                        .is_some_and(|(file, start)| file.saturating_sub(start) > 1)
                        && score(name, None, t, true).0 >= 6
                }) {
                    t.ended = p.details(t)?.ended;
                }
            }
            if let Some(winner) = choose(&found, item, name, false) {
                return Ok(Some(winner.clone()));
            }
            if provider == "wikipedia" {
                continue;
            }
            found.retain(|t| {
                item.year
                    .zip(t.year)
                    .is_none_or(|(a, b)| a.abs_diff(b) <= 1 || later && b < a)
            });
            if found.len() > 4 {
                incomplete = true;
            } else {
                // A partial list can leave an unchecked competitor. Keep
                // searching independent names, but never choose from it.
                std::thread::scope(|scope| {
                    let jobs = found
                        .iter()
                        .filter(|t| !attempted.contains_key(&(t.id, t.tv)))
                        .map(|t| ((t.id, t.tv), scope.spawn(move || p.aliases(t))))
                        .collect::<Vec<_>>();
                    for (key, job) in jobs {
                        let answer = job.join().unwrap_or_else(|_| {
                            Err(anyhow::anyhow!("Provider alias request failed."))
                        });
                        attempted.insert(key, answer.map_err(|e| failure = Some(e)).ok());
                    }
                });
                let mut success = true;
                for t in &mut found {
                    match &attempted[&(t.id, t.tv)] {
                        Some(names) => t.aliases.clone_from(names),
                        None => success = false,
                    }
                }
                if success && let Some(winner) = choose(&found, item, name, false) {
                    return Ok(Some(winner.clone()));
                }
            }
            for candidate in found {
                // Keep each result paired with its actual query. Combining
                // unrelated result sets can manufacture plausible rivals.
                if runtime.is_some() && !candidate.tv && movie_evidence(name, &candidate) {
                    movies.insert(candidate.id);
                }
                if !checked
                    .iter()
                    .any(|t| t.id == candidate.id && t.tv == candidate.tv)
                {
                    checked.push(candidate);
                }
            }
        }
    }
    if let Some(e) = failure {
        return Err(e);
    }
    if !incomplete
        && !names.iter().any(|name| {
            checked
                .iter()
                .any(|t| score(name, item.year, t, later).0 >= 6)
        })
    {
        let mut typos = names
            .iter()
            .filter_map(|name| choose(&checked, item, name, true));
        if let Some(winner) = typos.next()
            && typos.all(|t| t.tv == winner.tv && t.id == winner.id)
        {
            return Ok(Some(winner.clone()));
        }
    }
    if provider != "tmdb" || item.metadata_locked || item.matched {
        return Ok(None);
    }
    if item.series.is_some() {
        if ["MetadataType", "ProviderIds"]
            .iter()
            .any(|field| crate::lookup::catalog::locked(item, field))
        {
            return Ok(None);
        }
        let last = episodes(item, entries)
            .filter(|i| {
                i.absolute_episode.is_none()
                    && i.source_part.is_none()
                    && matches!(
                        i.numbering_source.as_deref(),
                        Some("filename" | "season-folder")
                    )
            })
            .filter_map(|i| i.season)
            .max()
            .unwrap_or_default();
        if incomplete || (last < 2 && history.known.is_empty()) {
            return Ok(None);
        }
        for name in names {
            let ranked = checked
                .iter()
                .filter(|t| t.tv)
                .map(|t| (score(name, item.year, t, later), t))
                .collect::<Vec<_>>();
            let Some(best) = ranked
                .iter()
                .map(|(score, _)| *score)
                .max()
                .filter(|s| s.0 >= 6)
            else {
                continue;
            };
            let tied = ranked
                .into_iter()
                .filter(|(s, _)| *s == best)
                .map(|(_, t)| t)
                .collect::<Vec<_>>();
            if !(2..=4).contains(&tied.len()) {
                continue;
            }
            let mut copies = tied
                .iter()
                .copied()
                .filter(|t| history.known.contains(&t.id));
            if let Some(known) = copies.next()
                && copies.next().is_none()
            {
                return Ok(Some(known.clone()));
            }
            if last < 2 {
                return Ok(None);
            }
            let mut fitting = Vec::new();
            for t in tied {
                let details = p.details(t)?;
                if details.season_count.is_none_or(|n| n >= last) {
                    fitting.push(details);
                }
            }
            return Ok((fitting.len() == 1).then(|| fitting.remove(0)));
        }
        return Ok(None);
    }
    // Runtime is evidence only when it was measured from the file. Every
    // plausible rival must be checked, including earlier, narrower queries.
    let Some(minutes) = runtime else {
        return Ok(None);
    };
    let candidates = checked
        .iter()
        .filter(|t| {
            !t.tv
                && (item.year.is_some() || t.year.is_none_or(|y| y <= chrono::Utc::now().year()))
                && movies.contains(&t.id)
        })
        .collect::<Vec<_>>();
    if candidates.is_empty() || candidates.len() > 8 {
        return Ok(None);
    }
    let mut details = Vec::new();
    for t in candidates {
        details.push(p.details(t)?);
    }
    let tolerance = 3f64.max(f64::from(minutes) * 0.05);
    let delta = |runtime: i32| f64::from(minutes.abs_diff(runtime));
    let mut close = details
        .iter()
        .filter(|t| t.runtime.is_some_and(|n| delta(n) <= tolerance));
    let Some(winner) = close.next().filter(|_| close.next().is_none()) else {
        return Ok(None);
    };
    if item
        .year
        .is_some_and(|y| winner.year.is_none_or(|w| y.abs_diff(w) > 1))
        || details
            .iter()
            .any(|t| t.id != winner.id && t.runtime.is_some_and(|n| delta(n) < tolerance + 2.))
    {
        return Ok(None);
    }
    if details.iter().any(|t| t.runtime.is_none()) {
        static NETFLIX: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)(?:^|[._ -])(?:nf|netflix)[._ -]").unwrap());
        static WEB: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)web[._ -]?(?:rip|dl)").unwrap());
        let base = item.path.rsplit(['/', '\\']).next().unwrap_or_default();
        if !NETFLIX.is_match(base) || !WEB.is_match(base) {
            return Ok(None);
        }
        for title in &details {
            if p.netflix(title.id)? != (title.id == winner.id) {
                return Ok(None);
            }
        }
    }
    Ok(Some(winner.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lookup::http::Network;
    use serde_json::json;

    #[test]
    fn explicit_season_names_precede_show_aliases() {
        for (name, alias) in [
            ("Nevskij-3", "Nevskij"),
            ("Yami Shibai 11", "Yami Shibai"),
            ("Panty And Stocking TV 2", "Panty And Stocking"),
            (
                "Jaku Chara Tomozaki-kun 2nd Stage",
                "Jaku Chara Tomozaki-kun",
            ),
        ] {
            let episode = MediaItem {
                series: Some(name.into()),
                episode: Some(1),
                ..Default::default()
            };
            let titles = queries(&episode, &[]);
            assert_eq!(titles[0], name);
            assert!(titles.iter().any(|t| t == alias), "{titles:?}");
        }
        let item = MediaItem {
            series: Some("Mob Psycho 100".into()),
            episode: Some(1),
            ..Default::default()
        };
        assert_eq!(queries(&item, &[]), ["Mob Psycho 100"]);
        assert_eq!(
            queries(
                &MediaItem {
                    title: "Rocky 2".into(),
                    ..Default::default()
                },
                &[]
            ),
            ["Rocky 2"]
        );
    }

    #[test]
    fn episode_aliases_are_confined_to_the_same_series() {
        let first = MediaItem {
            series: Some("Localized Folder".into()),
            path: "Shows/Localized Folder/Original.Title.S01E02.1080p.mkv".into(),
            show_id: Some("local".into()),
            episode: Some(2),
            ..Default::default()
        };
        let other = MediaItem {
            path: "Shows/Other/Foreign.Title.S01E03.mkv".into(),
            show_id: Some("other".into()),
            ..first.clone()
        };
        assert_eq!(
            queries(&first, &[other]),
            ["Localized Folder", "Original Title"]
        );
    }

    #[test]
    fn only_unlocked_episodes_from_this_show_can_break_a_tie() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut net = Network::new(
            &crate::library::Library::open(dir.path())?,
            Default::default(),
            String::new(),
            true,
            String::new(),
        )?;
        let short = json!({"id":1, "name":"Harbor", "number_of_seasons":1});
        let long = json!({"id":2, "name":"Harbor", "number_of_seasons":3});
        net.offline(
            true,
            [
                ("/3/search/tv", json!({"results":[short,long]})),
                ("/3/tv/1/alternative_titles", json!({"results":[]})),
                ("/3/tv/2/alternative_titles", json!({"results":[]})),
                ("/3/tv/1", short),
                ("/3/tv/2", long),
            ],
        );
        let p = Providers {
            net,
            options: Default::default(),
        };
        let mut first = MediaItem {
            series: Some("Harbor".into()),
            show_id: Some("one".into()),
            episode: Some(1),
            season: Some(1),
            numbering_source: Some("filename".into()),
            ..Default::default()
        };
        let mut later = MediaItem {
            season: Some(2),
            show_id: Some("other".into()),
            ..first.clone()
        };
        let find = |first: &MediaItem, later: &MediaItem| -> Result<Option<i32>> {
            Ok(identify(
                &p,
                "tmdb",
                first,
                std::slice::from_ref(later),
                &History::default(),
            )?
            .map(|t| t.id))
        };
        assert_eq!(find(&first, &later)?, None);
        later.show_id.clone_from(&first.show_id);
        later.is_extra = true;
        assert_eq!(find(&first, &later)?, None);
        later.is_extra = false;
        assert_eq!(find(&first, &later)?, Some(2));
        first.locked_fields.push("ProviderIds".into());
        assert_eq!(find(&first, &later)?, None);
        Ok(())
    }

    #[test]
    fn title_bearing_folders_recover_movies_and_spinoffs() {
        for (name, path, alias) in [
            ("Taksi 3", r"C:\Movies\Taxi\Taksi.3.2003.mkv", "Taxi 3"),
            (
                "Disc One",
                "/films/Harbor_Lights_1997/Disc One.mkv",
                "Harbor Lights",
            ),
            (
                "Dvenadcat Stulev",
                "/films/12 стульев/Part 1.mkv",
                "12 стульев",
            ),
        ] {
            let movie = MediaItem {
                title: name.into(),
                path: path.into(),
                ..Default::default()
            };
            let titles = queries(&movie, &[]);
            assert_eq!(titles[0], name);
            assert!(titles.iter().any(|t| t == alias), "{titles:?}");
        }
        let series = MediaItem {
            series: Some("Новые приключения".into()),
            series_path: Some("Anime/Смешарики/Новые приключения".into()),
            ..Default::default()
        };
        assert!(queries(&series, &[]).contains(&"Смешарики Новые приключения".into()));
        let category = MediaItem {
            title: "Taksi 3".into(),
            path: "Movies/Taksi.3.2003.mkv".into(),
            ..Default::default()
        };
        assert!(!queries(&category, &[]).contains(&"Movies 3".into()));
        let personal = MediaItem {
            path: "/home/Somebody/Taksi.3.2003.mkv".into(),
            ..category
        };
        assert!(!queries(&personal, &[]).contains(&"Somebody 3".into()));
        let category = MediaItem {
            title: "Dvenadcat Stulev".into(),
            path: "/films/Советские фильмы/Part 1.mkv".into(),
            ..Default::default()
        };
        assert!(!queries(&category, &[]).contains(&"Советские фильмы".into()));
    }

    #[test]
    fn runtime_evidence_cannot_change_numbers_or_swap_letters() {
        assert!(one_edit("plennica", "plenica"));
        assert!(one_edit("plenica", "plennica"));
        assert!(one_edit("plennica", "plennika"));
        assert!(!one_edit("plennica", "plenncia"));
        assert!(!one_edit("plennica2", "plennica3"));
        assert!(!one_edit("plennica", "plennica2"));
        assert!(!one_edit("plennica", "plenika"));
    }

    #[test]
    fn collection_labels_and_missing_fraction_slashes_get_fallback_queries() {
        for (name, alias) in [
            ("01 Scary Movie 1 - Comedy", "Scary Movie"),
            ("Harbor 33 1 3", "Harbor 33 1/3"),
            ("8 1 2", "8 1/2"),
        ] {
            let item = MediaItem {
                title: name.into(),
                ..Default::default()
            };
            let titles = queries(&item, &[]);
            assert_eq!(titles[0], name);
            assert!(titles.iter().any(|t| t == alias), "{titles:?}");
        }
    }

    #[test]
    fn shortened_russian_search_requires_the_full_title_and_measured_duration() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut net = Network::new(
            &crate::library::Library::open(dir.path())?,
            Default::default(),
            String::new(),
            true,
            String::new(),
        )?;
        let original = json!({"id":1,"title":"Kidnapping, Caucasian Style","original_title":"Кавказская пленница, или Новые приключения Шурика","release_date":"1967-01-01","runtime":80});
        let remake = json!({"id":2,"title":"Kidnapping, Caucasian Style","original_title":"Кавказская пленница!","release_date":"2014-01-01","runtime":98});
        let word = json!({"id":3,"title":"Кавказская","release_date":"2000-01-01","runtime":80});
        net.offline(
            true,
            [
                ("/3/search/movie", json!({"results":[]})),
                (
                    "/3/search/movie?query=кавказская",
                    json!({"results":[original,remake,word]}),
                ),
                ("/3/movie/1/alternative_titles", json!({"titles":[]})),
                ("/3/movie/2/alternative_titles", json!({"titles":[]})),
                ("/3/movie/3/alternative_titles", json!({"titles":[]})),
                ("/3/movie/1", original),
                ("/3/movie/2", remake),
            ],
        );
        let p = Providers {
            net,
            options: Default::default(),
        };
        let mut item = MediaItem {
            title: "Kavkazskaia Plenica".into(),
            source_library_kind: Some("Movie".into()),
            runtime_minutes: Some(80),
            ..Default::default()
        };
        let find = |item: &MediaItem| -> Result<Option<i32>> {
            Ok(identify(&p, "tmdb", item, &[], &History::default())?.map(|t| t.id))
        };
        assert_eq!(find(&item)?, None);
        item.file_runtime_minutes = Some(80);
        assert_eq!(find(&item)?, Some(1));
        item.file_runtime_minutes = Some(98);
        assert_eq!(find(&item)?, Some(2));
        item.file_runtime_minutes = Some(80);
        item.year = Some(2020);
        assert_eq!(find(&item)?, None);
        Ok(())
    }

    #[test]
    fn aliases_are_titles_only_and_require_language_evidence() {
        let item = MediaItem {
            series: Some("Local title".into()),
            series_path: Some(r"C:\Videos\Local title (Alternate) (S01-S07+Movies)".into()),
            path: r"C:\Videos\Local title\Original.S01E02.1080p.mkv".into(),
            ..Default::default()
        };
        assert_eq!(
            queries(&item, std::slice::from_ref(&item)),
            ["Local title", "Original", "Alternate"]
        );
        assert_eq!(russian("Nevskiy").as_deref(), Some("невский"));
        assert_eq!(russian("Church Street"), None);
    }
}
