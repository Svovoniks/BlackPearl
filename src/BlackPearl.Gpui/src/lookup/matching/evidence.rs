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

fn queries(item: &MediaItem, entries: &[MediaItem]) -> Vec<String> {
    static ALTERNATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(([^()]*)\)").unwrap());
    static LABEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:s\d{1,3}.*|(?:18|19|20)\d\d|.*(?:dual.audio|multi.?sub|ddp|aac|web|1080|720|hevc).*)$").unwrap()
    });
    static SEASON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:\s*[-–:]\s*|\s+)(?:\d{1,2}(?:st|nd|rd|th)\s+(?:stage|season|cour|part)|(?:season|part|cour|tv|s)[ -]?\d{1,2})$").unwrap()
    });
    static MOVIE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\s+[-–:]\s+(?:the\s+)?movie(?:\s+\d{1,2})?$").unwrap());
    let mut names = vec![search_name(item.series.as_deref().unwrap_or(&item.title))];
    if item.series.is_some() {
        let mut seen = HashSet::new();
        names.extend(
            entries
                .iter()
                .filter(|i| !i.is_virtual && !i.is_extra && !i.is_bonus)
                .filter_map(|i| crate::library::filename_alias(&i.path))
                .filter(|s| seen.insert(s.to_lowercase()))
                .take(4),
        );
    } else {
        names.push(MOVIE.replace(&item.title, "").into_owned());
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
    if item.series.is_some() && item.episode.is_some() {
        for i in 0..names.len() {
            if SEASON.is_match(&names[i]) {
                names.push(SEASON.replace(&names[i], "").into_owned());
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

pub(super) fn identify(
    p: &Providers,
    provider: &str,
    item: &MediaItem,
    entries: &[MediaItem],
    rejected: &BTreeSet<String>,
) -> Result<Option<Title>> {
    let names = queries(item, entries);
    let direct = search(p, provider, item, entries, rejected, &names)?;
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
    search(p, provider, item, entries, rejected, &aliases)
}

fn search(
    p: &Providers,
    provider: &str,
    item: &MediaItem,
    entries: &[MediaItem],
    rejected: &BTreeSet<String>,
    names: &[String],
) -> Result<Option<Title>> {
    let tv = expected_type(item);
    let later = item.season.is_some_and(|n| n > 1);
    let mut checked = Vec::<Title>::new();
    let mut incomplete = false;
    let mut failure = None;
    let mut attempted = std::collections::HashMap::new();
    for (index, name) in names.iter().enumerate() {
        p.net.stop.check()?;
        let filter = if provider == "tmdb" && index == 0 && !later {
            item.year
        } else {
            None
        };
        for year in filter.into_iter().map(Some).chain([None]) {
            let mut found = p.search_year(provider, name, tv, year)?;
            let mut unique = HashSet::new();
            found.retain(|t| {
                unique.insert((t.tv, t.id))
                    && !rejected.contains(&format!("{}:{}:{}", t.provider, t.media_type(), t.id))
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
        let last = entries
            .iter()
            .filter(|i| {
                !i.is_virtual
                    && i.absolute_episode.is_none()
                    && i.source_part.is_none()
                    && matches!(
                        i.numbering_source.as_deref(),
                        Some("filename" | "season-folder")
                    )
            })
            .filter_map(|i| i.season)
            .max()
            .unwrap_or_default();
        if last < 2 || incomplete {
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
    let Some(minutes) = item.file_runtime_minutes.filter(|&n| n > 0) else {
        return Ok(None);
    };
    let candidates = checked
        .iter()
        .filter(|t| {
            !t.tv
                && (item.year.is_some() || t.year.is_none_or(|y| y <= chrono::Utc::now().year()))
                && names.iter().any(|name| score(name, None, t, false).0 >= 6)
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
