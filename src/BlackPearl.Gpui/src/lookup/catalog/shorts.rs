//! A series folder can contain separately released films. Only the original
//! file titles and measured lengths or filename dates are independent evidence.
use super::*;
use crate::library::order;
use chrono::Datelike;
use std::collections::{BTreeMap, HashSet};

const MINIMUM: usize = 5;
const MOVIE: &str = "https://www.themoviedb.org/movie/";

fn year(path: &str) -> Option<i32> {
    let name = path.rsplit(['/', '\\']).next()?;
    let max = Utc::now().year() + 1;
    name.rsplit_once('.')?
        .0
        .split(|c: char| !c.is_ascii_digit())
        .filter(|word| word.len() == 4)
        .filter_map(|word| word.parse().ok())
        .rfind(|y| (1900..=max).contains(y))
}

fn film(
    p: &Providers,
    title: &str,
    year: Option<i32>,
    minutes: Option<i32>,
    rejected: &BTreeSet<String>,
) -> Result<Option<Title>> {
    if (year.is_none() && minutes.is_none())
        || title.starts_with('/')
        || title.contains('\\')
        || title.as_bytes().get(1..3) == Some(b":/")
    {
        return Ok(None);
    }
    let wanted = matching::normalize(title, true);
    let mut seen = HashSet::new();
    let mut candidates = p.search_year("tmdb", title, Some(false), year)?;
    candidates.retain(|t| {
        !t.tv
            && seen.insert(t.id)
            && !rejected.contains(&format!("tmdb:movie:{}", t.id))
            && std::iter::once(&t.name)
                .chain(&t.original)
                .any(|name| matching::normalize(name, true) == wanted)
    });
    if wanted.is_empty() || candidates.len() > 4 {
        return Ok(None);
    }
    let mut winner = None;
    for candidate in candidates {
        let details = p.details(&candidate)?;
        if year.zip(details.year).is_some_and(|(a, b)| a != b) {
            continue;
        }
        let agrees = match (minutes, details.runtime) {
            (Some(file), Some(runtime)) => {
                file.abs_diff(runtime) <= 2u32.max((runtime as u32).saturating_mul(15) / 100)
            }
            _ => year.is_some() && year == details.year && details.date.is_some(),
        };
        if agrees {
            if winner.is_some() {
                return Ok(None);
            }
            winner = Some(details);
        }
    }
    Ok(winner)
}

pub(super) struct Plan {
    pub key: String,
    pub fingerprint: String,
    pub rows: Vec<MediaItem>,
    pub matched: bool,
    pub art_errors: usize,
}

// Finish every lookup before writing anything. A mid-folder provider failure
// must not leave partially identified episodes or a successful fingerprint.
pub(super) fn prepare(
    p: &Providers,
    db: &Connection,
    group: &Snapshot,
    mode: Mode,
) -> Result<Option<Plan>> {
    if mode == Mode::Retry
        || !p.net.has_tmdb()
        || !p.options.order().contains(&"tmdb")
        || group.entries.len() < MINIMUM
        || group.entries.iter().any(|i| {
            i.series.is_none()
                || i.matched
                || i.metadata_type.is_some()
                || i.metadata_provider.is_some()
                || i.metadata_id.is_some()
                || !i.provider_ids.is_empty()
                || matching::legacy(i).is_some()
                || locked(i, "ProviderIds")
                || locked(i, "MetadataType")
        })
    {
        return Ok(None);
    }
    let mut files = Vec::new();
    let mut signatures = BTreeMap::new();
    for (index, item) in group.entries.iter().enumerate() {
        if !item.available || item.is_virtual || item.is_extra || item.is_bonus {
            continue;
        }
        let Some(name) = order::own_title(item).filter(|t| !order::words(t).is_empty()) else {
            continue;
        };
        let date = year(&item.path);
        let minutes = item.file_runtime_minutes.filter(|&m| m > 0).or_else(|| {
            item.duration_seconds
                .filter(|&s| s > 0)
                .map(|s| s.saturating_add(30) / 60)
        });
        signatures.insert(
            &item.id,
            json!([name, date, minutes, item.duration_seconds]),
        );
        files.push((index, name, date, minutes));
    }
    if files.len() < MINIMUM {
        return Ok(None);
    }
    let rejected = group.rejected()?;
    let key = format!("short-films-checked:{}", group.key);
    let fingerprint = hash(&serde_json::to_string(&(
        "shorts-1",
        &signatures,
        &rejected,
        p.net.retry_scope(),
    ))?);
    let mut plan = Plan {
        key,
        fingerprint,
        rows: Vec::new(),
        matched: false,
        art_errors: 0,
    };
    if mode == Mode::Fill && store::setting(db, &plan.key)?.as_ref() == Some(&plan.fingerprint) {
        plan.matched = group.entries.iter().any(|i| {
            i.episode_source
                .as_deref()
                .is_some_and(|s| s.starts_with(MOVIE))
        });
        return Ok(Some(plan));
    }
    let mut found = Vec::new();
    for (index, name, date, minutes) in &files {
        p.net.stop.check()?;
        if let Some(movie) = film(p, name, *date, *minutes, &rejected)? {
            found.push((*index, movie));
        }
    }
    if found.len() < MINIMUM || found.len() * 10 < files.len() * 6 {
        return Ok(Some(plan));
    }
    plan.matched = true;
    plan.rows.clone_from(&group.entries);
    let mut poster = None;
    for (index, movie) in found {
        p.net.stop.check()?;
        let item = &mut plan.rows[index];
        if let Some(src) = movie.poster
            && (!locked(item, "EpisodePoster") || poster.is_none())
        {
            match p.net.artwork(&src, mode == Mode::Replace) {
                Ok(path) => {
                    let path = path.to_string_lossy().into_owned();
                    poster.get_or_insert_with(|| path.clone());
                    if !locked(item, "EpisodePoster") {
                        item.episode_poster = Some(path);
                        item.episode_poster_quality_path = None;
                    }
                }
                Err(_) => plan.art_errors += 1,
            }
        }
        let replace = mode != Mode::Fill || item.episode_source.is_none();
        if !locked(item, "EpisodeOverview")
            && (replace || item.episode_overview.is_none())
            && movie.text.is_some()
        {
            item.episode_overview = movie.text;
        }
        if !locked(item, "AirDate") && (replace || item.air_date.is_none()) && movie.date.is_some()
        {
            item.air_date = movie.date;
        }
        if !locked(item, "RuntimeMinutes") {
            item.runtime_minutes = movie.runtime.or(item.runtime_minutes);
        }
        if !locked(item, "EpisodeSource") {
            item.episode_source = Some(movie.source);
        }
        item.metadata_fetched_at = now();
    }
    for (item, original) in plan.rows.iter_mut().zip(&group.entries) {
        if poster.is_some()
            && !locked(item, "Poster")
            && !usable(&item.poster)
            && !usable(&item.series_poster)
        {
            item.poster.clone_from(&poster);
            item.series_poster.clone_from(&poster);
            // A source URL would make the next refresh treat the folder as a film.
            item.poster_source = None;
        }
        if item != original {
            provenance(original, item, "tmdb");
        }
    }
    Ok(Some(plan))
}
