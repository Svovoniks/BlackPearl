use super::providers::{Providers, Title};
use super::snapshot::Snapshot;
use crate::library::{Library, MediaItem};
use anyhow::{Result, ensure};
use regex::Regex;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::LazyLock,
};
use unicode_normalization::UnicodeNormalization;

pub(crate) fn normalize(value: &str, article: bool) -> String {
    static NEIGHBOURS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bneighbours\b").unwrap());
    let lower = value.trim().to_lowercase();
    let s = if article {
        lower.strip_prefix("the ").unwrap_or(&lower)
    } else {
        &lower
    };
    NEIGHBOURS
        .replace_all(s, "neighbors")
        .replace('×', "x")
        .replace('&', " and ")
        .replace('½', "1 2")
        .replace('⅓', "1 3")
        .nfd()
        .filter(|c| c.is_alphanumeric() && !matches!(c, 'ь' | 'ъ'))
        .collect()
}

fn romanized(s: &str) -> String {
    const LATIN: [&str; 33] = [
        "a", "b", "v", "g", "d", "e", "e", "zh", "z", "i", "y", "k", "l", "m", "n", "o", "p", "r",
        "s", "t", "u", "f", "kh", "ts", "ch", "sh", "shch", "y", "e", "yu", "ya", "", "",
    ];
    let mut result = String::new();
    for c in s.to_lowercase().chars() {
        if let Some(i) = "абвгдеёжзийклмнопрстуфхцчшщыэюяьъ"
            .chars()
            .position(|v| v == c)
        {
            result.push_str(LATIN[i]);
        } else {
            result.push(c);
        }
    }
    normalize(
        &result
            .replace("iyu", "iu")
            .replace("ia", "ya")
            .replace("lie", "le")
            .replace("ts", "c")
            .replace("kh", "h")
            .replace('y', "i"),
        true,
    )
}

fn anime_source(item: &MediaItem) -> bool {
    item.kind == "Anime"
        || item.source_library_kind.as_deref() == Some("Anime")
        || item
            .path
            .split(['/', '\\'])
            .any(|s| s.eq_ignore_ascii_case("anime"))
}

fn score(title: &str, year: Option<i32>, t: &Title, later: bool) -> (i32, bool) {
    let left = normalize(title, true);
    let exact = normalize(title, false);
    let mut score = 0;
    let mut spelled = false;
    for alias in std::iter::once(&t.name)
        .chain(&t.original)
        .chain(&t.aliases)
    {
        if left.is_empty() {
            break;
        }
        spelled |= alias == title;
        let right = normalize(alias, true);
        if left == right {
            score = score.max(if exact == normalize(alias, false) {
                8
            } else {
                7
            });
        } else if title
            .chars()
            .chain(alias.chars())
            .any(|c| ('\u{0400}'..='\u{04ff}').contains(&c))
            && romanized(title) == romanized(alias)
        {
            score = score.max(8);
        } else if right.starts_with(&left)
            && alias
                .match_indices(|c: char| !c.is_alphanumeric())
                .any(|(i, _)| normalize(&alias[..i], true) == left)
        {
            score = score.max(
                if title.split_whitespace().count() >= 4 && left.chars().count() >= 20 {
                    6
                } else {
                    4
                },
            );
        }
    }
    if let (Some(a), Some(b)) = (year, t.year) {
        score += match a.abs_diff(b) {
            0 => 2,
            1 => 1,
            _ if later && b < a && t.ended.is_none_or(|y| y >= a.saturating_sub(1)) => 0,
            _ => -4,
        };
    }
    (score, spelled)
}

fn same_numbers(a: &str, b: &str) -> bool {
    static NUMBERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+").unwrap());
    NUMBERS
        .find_iter(a)
        .map(|m| m.as_str())
        .eq(NUMBERS.find_iter(b).map(|m| m.as_str()))
}

fn typo_distance(a: &str, b: &str) -> usize {
    if !same_numbers(a, b) {
        return 3;
    }
    let a = normalize(a, true).chars().collect::<Vec<_>>();
    let b = normalize(b, true).chars().collect::<Vec<_>>();
    if a.len().min(b.len()) < 5 || a.len().max(b.len()) > 160 || a.len().abs_diff(b.len()) > 2 {
        return 3;
    }
    let mut previous = vec![0; b.len() + 1];
    let mut current = (0..=b.len()).collect::<Vec<_>>();
    for i in 1..=a.len() {
        let mut next = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            next[j] = (next[j - 1] + 1)
                .min(current[j] + 1)
                .min(current[j - 1] + usize::from(a[i - 1] != b[j - 1]));
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                next[j] = next[j].min(previous[j - 2] + 1);
            }
        }
        previous = current;
        current = next;
    }
    current[b.len()]
}

fn choose<'a>(
    candidates: &'a [Title],
    item: &MediaItem,
    name: &str,
    allow_typo: bool,
) -> Option<&'a Title> {
    let anime = anime_source(item);
    let later = item.series.is_some() && item.season.is_some_and(|s| s > 1);
    let mut ranked = candidates
        .iter()
        .filter(|t| !anime || t.animated != Some(false))
        .map(|t| {
            let (points, spelled) = score(name, item.year, t, later);
            let rank = points
                + if anime && (t.animated == Some(true) || t.anime) {
                    2
                } else {
                    0
                };
            ((rank, spelled), points, t)
        })
        .collect::<Vec<_>>();
    ranked.sort_by_key(|v| std::cmp::Reverse(v.0));
    let &(rank, points, first) = ranked.first()?;
    if points >= 6 {
        if ranked.get(1).is_some_and(|v| v.0 == rank)
            || (!first.tv && item.year.is_some() && first.year.is_none())
        {
            return None;
        }
        return Some(first);
    }
    if !allow_typo || ranked.iter().any(|(_, points, _)| *points >= 6) || item.year.is_none() {
        return None;
    }
    let expected = expected_type(item)?;
    let mut near = ranked
        .iter()
        .map(|(_, _, t)| {
            let distance = std::iter::once(&t.name)
                .chain(&t.original)
                .chain(&t.aliases)
                .map(|s| typo_distance(name, s))
                .min()
                .unwrap_or(3);
            (distance, *t)
        })
        .collect::<Vec<_>>();
    near.sort_by_key(|v| v.0);
    let (distance, best) = near[0];
    (distance == 1
        && item.year == best.year
        && near.get(1).is_none_or(|v| v.0 > 2)
        && expected == best.tv
        && (!anime || best.animated == Some(true) || best.anime))
        .then_some(best)
}

fn expected_type(item: &MediaItem) -> Option<bool> {
    if item.series.is_some()
        || item.episode.is_some()
        || item.absolute_episode.is_some()
        || item.source_part_episode.is_some()
        || item.metadata_type.as_deref() == Some("tv")
    {
        Some(true)
    } else if item.metadata_type.as_deref() == Some("movie")
        || item.source_library_kind.as_deref() == Some("Movie")
        || item.path.split(['\\', '/']).any(|n| {
            matches!(
                n.to_lowercase().as_str(),
                "movie" | "movies" | "film" | "films" | "фильмы"
            )
        })
    {
        Some(false)
    } else {
        None
    }
}
pub(crate) fn existing<'a>(items: &'a [MediaItem], t: &Title) -> Option<&'a MediaItem> {
    let id = t.id.to_string();
    let key = t.wanted_id();
    let mut eligible = items.iter().filter(|i| {
        !i.is_music() && !i.is_extra && i.extra_of.is_none() && i.series.is_some() == t.tv
    });
    eligible
        .clone()
        .find(|i| {
            i.provider_id(t.provider).as_ref() == Some(&id)
                || i.show_id.as_ref() == Some(&key)
                || i.id == key
        })
        .or_else(|| {
            let year = t.year?;
            let name = normalize(&t.name, true);
            eligible.find(|i| {
                i.year == Some(year)
                    && !name.is_empty()
                    && compatible_ids(i, t)
                    && normalize(i.series.as_ref().unwrap_or(&i.title), true) == name
            })
        })
}
pub(crate) struct Choice {
    pub title: Title,
    pub existing: Option<MediaItem>,
    pub evidence: bool,
    pub preview: Option<std::path::PathBuf>,
    pub attempted: bool,
    pub loading: bool,
}
pub(crate) struct Results {
    pub(super) snapshot: Option<Snapshot>,
    pub choices: Vec<Choice>,
    pub warnings: String,
}
pub(crate) fn search(
    providers: &Providers,
    library: &Library,
    query: &str,
    item: Option<&MediaItem>,
) -> Result<Results> {
    static YEAR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(.+?)\s+\(?((?:18|19|20)[0-9]{2})\)?$").unwrap());
    let snapshot = if item.is_some() {
        Snapshot::all(library, &providers.options, item, false)?.pop()
    } else {
        None
    };
    let parsed = YEAR.captures(query);
    let name = parsed
        .as_ref()
        .map_or(query, |c| c.get(1).unwrap().as_str());
    let year = parsed
        .as_ref()
        .and_then(|c| c[2].parse().ok())
        .or_else(|| item.and_then(|i| i.year));
    let mut found = Vec::new();
    let mut warnings = Vec::new();
    let order = providers.options.order();
    ensure!(
        !order.is_empty(),
        "No providers enabled. Choose one in Settings › Metadata."
    );
    for provider in order {
        providers.net.stop.check()?;
        match providers.search(provider, name, None) {
            Ok(titles) => found.extend(titles),
            Err(e) => warnings.push(format!("{provider} · {e}")),
        }
    }
    let items = library.all()?;
    let mut seen = HashSet::new();
    let mut choices = Vec::new();
    let query_norm = normalize(name, true);
    let identified = items
        .iter()
        .filter(|i| {
            i.metadata_id.is_some()
                && item.is_some_and(|x| x.id != i.id)
                && normalize(i.series.as_ref().unwrap_or(&i.title), true) == query_norm
        })
        .collect::<Vec<_>>();
    for title in found {
        if !seen.insert((title.provider, title.id, title.tv)) {
            continue;
        }
        let evidence = identified
            .iter()
            .any(|i| i.provider_id(title.provider) == Some(title.id.to_string()));
        let existing = if item.is_none() {
            existing(&items, &title).cloned()
        } else {
            None
        };
        choices.push(Choice {
            title,
            existing,
            evidence,
            preview: None,
            attempted: false,
            loading: false,
        });
    }
    choices.sort_by_cached_key(|c| {
        std::cmp::Reverse((
            c.evidence,
            score(
                name,
                year,
                &c.title,
                item.is_some_and(|i| i.season.unwrap_or(1) > 1),
            ),
        ))
    });
    choices.truncate(30);
    Ok(Results {
        snapshot,
        choices,
        warnings: warnings.join(" · "),
    })
}

// Older desktop records may keep the only identifier in the source URL.
pub(super) fn legacy(item: &MediaItem) -> Option<(&'static str, bool, i32)> {
    static SOURCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^https://www\.(themoviedb\.org/(tv|movie)|tvmaze\.com/shows)/([0-9]+)(?:$|[/?-])",
        )
        .unwrap()
    });
    if item.metadata_provider.is_some() || item.metadata_id.is_some() {
        return None;
    }
    let id = SOURCE.captures(item.poster_source.as_deref()?)?;
    let number = id[3].parse::<i32>().ok().filter(|n| *n > 0)?;
    Some(match id.get(2) {
        Some(ty) => ("tmdb", ty.as_str() == "tv", number),
        None => ("tvmaze", true, number),
    })
}

mod anime;
mod evidence;

// Index the pre-refresh snapshot once, so processing order cannot turn
// today's guesses into evidence for the next folder.
#[derive(Default)]
pub(super) struct KnownShows(HashMap<String, HashSet<(String, i32)>>);

impl KnownShows {
    pub fn new(groups: &[Snapshot]) -> Self {
        let mut index = Self::default();
        for group in groups {
            for item in &group.entries {
                let (Some(series), Some(id)) = (&item.series, item.metadata_id) else {
                    continue;
                };
                if item.is_virtual
                    || id <= 0
                    || item.metadata_type.as_deref() != Some("tv")
                    || item.metadata_provider.as_deref() != Some("tmdb")
                {
                    continue;
                }
                // The provider may have replaced the scanned series name.
                let original = item.tmdb_fields["series"]["original"]
                    .as_str()
                    .and_then(|s| serde_json::from_str::<String>(s).ok());
                for title in std::iter::once(series).chain(&original) {
                    let name = normalize(title, true);
                    if !name.is_empty() {
                        index
                            .0
                            .entry(name)
                            .or_default()
                            .insert((group.key.clone(), id));
                    }
                }
            }
        }
        index
    }

    pub fn history(&self, group: &Snapshot, first: &MediaItem) -> Result<History> {
        let mut history = History {
            rejected: group.rejected()?,
            numbered: group.numbered(),
            ..Default::default()
        };
        if let Some(series) = first.series.as_deref()
            && !self.0.is_empty()
            && let Some(copies) = self.0.get(&normalize(series, true))
        {
            history.known.extend(
                copies
                    .iter()
                    .filter_map(|(key, id)| (key != &group.key).then_some(*id)),
            );
        }
        Ok(history)
    }
}

#[derive(Default)]
pub(super) struct History {
    rejected: BTreeSet<String>,
    known: HashSet<i32>,
    numbered: bool,
}

fn search_name(name: &str) -> String {
    static PACKAGING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\[[^\]]*\]|\([^)]*(?:dual.audio|multi.?sub|ddp|aac|web|1080|720|hevc)[^)]*\)|\b(?:collection|dvdrip|hddvdrip|hdtvrip|webrip|web.dl|bluray|bdrip)\b.*$").unwrap()
    });
    PACKAGING
        .replace_all(name, " ")
        .replace(['.', '_'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(['-', ' '])
        .to_owned()
}

fn resolve(
    providers: &Providers,
    provider: &str,
    item: &MediaItem,
    retry_only: bool,
    entries: &[MediaItem],
    history: &History,
) -> Result<Option<Title>> {
    let tv = expected_type(item);
    if (provider == "tvmaze" && tv == Some(false)) || (provider == "wikipedia" && tv == Some(true))
    {
        return Ok(None);
    }
    let provider = match provider {
        "tmdb" => "tmdb",
        "tvmaze" => "tvmaze",
        "wikipedia"
            if item.provider_id("wikipedia:ru").is_some()
                && (item.provider_id("wikipedia").is_none()
                    || providers.options.language.starts_with("ru")) =>
        {
            "wikipedia:ru"
        }
        "wikipedia" => "wikipedia",
        _ => return Ok(None),
    };
    if let Some((source, kind, id)) = legacy(item) {
        return Ok(
            (source == provider && tv.is_none_or(|v| v == kind)).then(|| Title {
                provider: source,
                id,
                tv: kind,
                ..Default::default()
            }),
        );
    }
    if let Some(id) = item
        .provider_id(provider)
        .and_then(|s| s.parse::<i32>().ok())
    {
        return Ok(Some(Title {
            provider,
            id,
            tv: tv.unwrap_or(provider == "tvmaze"),
            ..Default::default()
        }));
    }
    for key in ["imdb", "tvdb"] {
        if let Some(id) = item.provider_id(key)
            && let Some(found) =
                providers.by_external(provider, key, &id, tv.unwrap_or(provider == "tvmaze"))?
        {
            return Ok(Some(found));
        }
    }
    // Do not replace a chosen or previously known identity by title alone.
    if retry_only
        || item.metadata_id.is_some()
        || item.metadata_provider.is_some()
        || item.matched
        || !item.provider_ids.is_empty()
        || item.is_virtual
    {
        return Ok(None);
    }
    if history.numbered {
        // Prefer a film to a series, even in a mixed library.
        let film = MediaItem {
            metadata_type: Some("movie".into()),
            ..item.clone()
        };
        let found = evidence::identify(providers, provider, &film, entries, history)?;
        if provider != "tmdb" || found.is_some() {
            return Ok(found);
        }
        return evidence::miniseries(providers, item, entries.len(), history);
    }
    evidence::identify(providers, provider, item, entries, history)
}
fn compatible_ids(item: &MediaItem, t: &Title) -> bool {
    t.ids
        .iter()
        .all(|(key, id)| item.provider_id(key).is_none_or(|known| known == *id))
        && item
            .metadata_provider
            .as_deref()
            .zip(item.metadata_id)
            .is_none_or(|(provider, id)| !provider.eq_ignore_ascii_case(t.provider) || id == t.id)
}

pub(super) fn compatible_group(entries: &[MediaItem], t: &Title) -> bool {
    entries.iter().all(|i| {
        compatible_ids(i, t)
            && i.metadata_type
                .as_deref()
                .is_none_or(|ty| ty == t.media_type())
            && (i.matched || !anime_source(i) || t.animated != Some(false))
            && (t.tv || i.series.is_none() && i.episode.is_none())
            && i.metadata_provider
                .as_deref()
                .is_none_or(|provider| provider == t.provider)
            && legacy(i)
                .is_none_or(|(provider, tv, id)| provider == t.provider && tv == t.tv && id == t.id)
    })
}

// Use the strongest stored identity in the group. A newly scanned sibling
// without IDs must not trigger a name search over an already identified show.
pub(super) fn primary(entries: &[MediaItem]) -> Option<&MediaItem> {
    entries
        .iter()
        .filter(|i| i.available || i.is_virtual)
        .max_by_key(|i| {
            (
                i.metadata_provider.as_deref() == Some("tmdb")
                    || i.provider_id("tmdb").is_some()
                    || legacy(i).is_some_and(|(p, _, _)| p == "tmdb"),
                i.metadata_id.is_some(),
                !i.provider_ids.is_empty(),
                i.matched,
                !i.metadata_locked,
                std::cmp::Reverse(i.season),
                std::cmp::Reverse(i.episode),
            )
        })
}

pub(super) fn automatic(
    providers: &Providers,
    entries: &[MediaItem],
    retry_only: bool,
    history: &History,
) -> Result<Option<Title>> {
    let Some(item) = primary(entries) else {
        return Ok(None);
    };
    let mut failure = None;
    let mut order = providers.options.order();
    // Never use a keyless fallback for a TMDB identity, or replace a stored
    // provider if it was disabled, failed, or lost its credential.
    if let Some(primary) = item.metadata_provider.as_deref() {
        order.retain(|p| *p == primary.split(':').next().unwrap_or(primary));
    } else if item.provider_id("tmdb").is_some() {
        order.retain(|p| *p == "tmdb");
    }
    if let Some((primary, _, _)) = legacy(item) {
        order.retain(|p| *p == primary);
    }
    if !providers.net.has_tmdb() {
        order.retain(|p| *p != "tmdb");
    }
    for provider in order {
        providers.net.stop.check()?;
        match resolve(providers, provider, item, retry_only, entries, history).and_then(|t| {
            t.map(|title| {
                if history.numbered && title.tv {
                    // miniseries already fetched and verified the full season.
                    Ok(title)
                } else {
                    providers.details(&title)
                }
            })
            .transpose()
        }) {
            Ok(Some(details)) => {
                if !compatible_group(entries, &details)
                    || history.rejected.contains(&format!(
                        "{}:{}:{}",
                        details.provider,
                        details.media_type(),
                        details.id
                    ))
                {
                    return Ok(None);
                }
                if provider == "tvmaze"
                    && expected_type(item).is_none()
                    && item.metadata_id.is_none()
                    && providers.options.order().contains(&"wikipedia")
                    && resolve(providers, "wikipedia", item, retry_only, entries, history)?
                        .is_some()
                {
                    return Ok(None);
                }
                return Ok(Some(details));
            }
            Ok(None) => {}
            Err(e) => failure = Some(e),
        }
    }
    if let Some(error) = failure {
        Err(error)
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn film(name: &str, year: i32) -> Title {
        Title {
            id: year,
            name: name.into(),
            year: Some(year),
            ..Default::default()
        }
    }
    #[test]
    fn names_and_years_cannot_collapse_remakes() {
        let mut item = MediaItem {
            source_library_kind: Some("Movie".into()),
            ..Default::default()
        };
        let films = [film("Test", 2001), film("Test", 2019)];
        assert!(choose(&films, &item, "Test", true).is_none());
        item.year = Some(2019);
        assert_eq!(choose(&films, &item, "Test", true).unwrap().id, 2019);
        assert!(choose(&[film("Wallstreet", 2019)], &item, "Wall", true).is_none());
        assert_eq!(
            choose(
                &[film("The One Piece", 2019), film("One Piece", 2019)],
                &item,
                "One Piece",
                false
            )
            .unwrap()
            .name,
            "One Piece"
        );
        assert_eq!(normalize("Thé Ä & B×", false), "theaandbx");
        assert!(choose(&[film("Something 2", 2019)], &item, "Something 3", true).is_none());
        assert!(choose(&[film("Something", 2019)], &item, "Somethign", true).is_some());
        let show = Title {
            tv: true,
            ..film("Something", 2019)
        };
        assert!(choose(&[show], &item, "Somethign", true).is_none());
        assert!(
            choose(
                &[film("Something", 2019), film("Something!", 2019)],
                &item,
                "Somethign",
                true
            )
            .is_none()
        );
    }
}
