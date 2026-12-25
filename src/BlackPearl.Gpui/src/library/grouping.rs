//! Reconcile a catalog in the same transaction that scanned or identified it.
//! File IDs always stay attached to the files. Only the hierarchy changes.
use super::*;
use std::collections::{BTreeSet, HashSet};

const PROVIDERS: [&str; 4] = ["tmdb", "tvdb", "imdb", "tvmaze"];

fn groupable(i: &MediaItem) -> bool {
    i.series.is_some() && !i.is_music() && !i.is_extra
}
fn numbered(i: &MediaItem) -> bool {
    !i.is_virtual && !i.is_bonus && i.season.is_some_and(|n| n > 0)
}
fn ids(item: &MediaItem) -> impl Iterator<Item = (&'static str, String)> {
    PROVIDERS.into_iter().filter_map(|key| {
        item.provider_id(key)
            .filter(|s| !s.is_empty())
            .map(|id| (key, id))
    })
}

pub(crate) fn numbers(item: &MediaItem) -> impl Iterator<Item = i32> {
    item.episode.into_iter().flat_map(|start| {
        let last = item
            .episode_end
            .unwrap_or(start)
            .clamp(start, start.saturating_add(99));
        start..=last
    })
}

fn compatible(members: &[&MediaItem]) -> bool {
    let mut providers = HashMap::new();
    for item in members {
        for (name, id) in ids(item) {
            if providers
                .insert(name, id.clone())
                .is_some_and(|other| other != id)
            {
                return false;
            }
        }
    }
    true
}

pub(crate) fn holds_copies<'a>(items: impl IntoIterator<Item = &'a MediaItem>) -> bool {
    let mut seasons = HashMap::new();
    let mut episodes = HashMap::new();
    for i in items.into_iter().filter(|i| numbered(i)) {
        if let Some(path) = &i.series_path
            && seasons.insert(i.season, path).is_some_and(|p| p != path)
        {
            return true;
        }
        if let Some(n) = i.episode {
            let path = i
                .series_path
                .as_deref()
                .map(Path::new)
                .or_else(|| Path::new(&i.path).parent());
            if episodes
                .insert((i.season, n), path)
                .is_some_and(|p| p != path)
            {
                return true;
            }
        }
    }
    false
}

fn can_join(
    db: &Connection,
    keys: &BTreeSet<String>,
    groups: &BTreeMap<String, Vec<&MediaItem>>,
) -> Result<bool> {
    let members = keys
        .iter()
        .flat_map(|key| groups[key].iter().copied())
        .collect::<Vec<_>>();
    if members.iter().any(|i| i.locked("ShowId")) || !compatible(&members) {
        return Ok(false);
    }
    let mut seasons = HashMap::new();
    let mut shared = false;
    for item in members.iter().filter(|i| numbered(i)) {
        if seasons
            .insert(item.season, &item.show_id)
            .is_some_and(|id| id != &item.show_id)
        {
            shared = true;
        }
    }
    if !shared {
        return Ok(true);
    }
    let mut orders = members
        .iter()
        .filter(|i| numbered(i))
        .map(|i| &i.numbering_order);
    if let Some(order) = orders.next()
        && orders.any(|o| o != order)
    {
        return Ok(false);
    }
    for key in keys {
        let group = &groups[key];
        if holds_copies(group.iter().copied())
            || store::setting(db, &format!("show-holds-copies:{key}"))?.is_some()
        {
            continue;
        }
        let files = group
            .iter()
            .copied()
            .filter(|i| numbered(i))
            .collect::<Vec<_>>();
        let evidence = super::order::Evidence::new(files.iter().copied());
        if evidence.enough()
            && super::order::can_choose(
                files
                    .iter()
                    .copied()
                    .filter(|i| i.available && !i.metadata_locked),
            )
            && store::setting(db, &format!("episode-order-weighed:{key}"))?
                != Some(evidence.signature(&files[0].numbering_order))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

// A second folder may list an episode as missing even though the first owns
// the video. Preserve the watch mark before collapsing duplicate placeholders.
fn deduplicate(db: &Connection, group: &[&MediaItem], target: &str) -> Result<usize> {
    let mut by_number = HashMap::<_, Vec<&str>>::new();
    for file in group
        .iter()
        .filter(|i| !i.is_virtual && !i.is_bonus && i.numbering_conflict.is_none())
    {
        for n in numbers(file) {
            by_number
                .entry((file.season, n))
                .or_default()
                .push(&file.id);
        }
    }
    let mut virtuals = group
        .iter()
        .filter(|i| i.is_virtual && i.episode.is_some())
        .collect::<Vec<_>>();
    virtuals.sort_by_key(|i| i.show_id.as_deref() != Some(target));
    let mut removed = 0;
    for item in virtuals {
        let key = (item.season, item.episode.unwrap());
        if let Some(replacements) = by_number.get(&key) {
            if item.metadata_locked {
                continue;
            }
            if store::setting(db, &format!("watched:{}", item.id))?.as_deref() == Some("true") {
                for id in replacements {
                    store::put(db, &format!("watched:{id}"), "true")?;
                }
            }
            store::remove(db, &item.id, true)?;
            removed += 1;
        } else {
            by_number.insert(key, vec![&item.id]);
        }
    }
    Ok(removed)
}

// Ordered provider passes allow a show known by several providers to bridge
// folders. Compare every member before joining to prevent transitive conflicts.
pub(crate) fn settle(db: &Connection, combine: bool, scanning: bool) -> Result<usize> {
    let catalog = store::read_catalog(db)?;
    let mut groups = BTreeMap::<String, Vec<&MediaItem>>::new();
    let mut wanted = HashSet::new();
    for key in db
        .prepare("SELECT substr(key,8) FROM settings WHERE key GLOB 'wanted:*'")?
        .query_map([], |row| row.get::<_, String>(0))?
    {
        wanted.insert(key?);
    }
    for item in catalog.iter().filter(|i| groupable(i)) {
        groups.entry(item.show_key()).or_default().push(item);
    }
    if combine {
        for provider in PROVIDERS {
            let mut by_id = BTreeMap::<String, BTreeSet<String>>::new();
            for (key, group) in &groups {
                for id in group
                    .iter()
                    .filter_map(|i| i.provider_id(provider))
                    .filter(|s| !s.is_empty())
                {
                    by_id.entry(id).or_default().insert(key.clone());
                }
            }
            for keys in by_id.values().filter(|keys| keys.len() > 1) {
                if keys.iter().any(|k| !groups.contains_key(k))
                    || keys.iter().filter(|k| wanted.contains(*k)).count() > 1
                {
                    continue;
                }
                let kinds = keys
                    .iter()
                    .flat_map(|k| &groups[k])
                    .map(|i| i.metadata_kind.as_ref().unwrap_or(&i.kind))
                    .collect::<HashSet<_>>();
                if kinds.len() > 1 || !can_join(db, keys, &groups)? {
                    continue;
                }
                let target = keys
                    .iter()
                    .find(|k| wanted.contains(*k))
                    .unwrap_or_else(|| keys.first().unwrap());
                join(&mut groups, keys, target);
            }
        }
    }
    if scanning {
        // A loose download can attach by title and year or an existing ID,
        // but names alone cannot choose between multiple copies or remakes.
        let mut titles = HashMap::<_, BTreeSet<String>>::new();
        let mut providers = HashMap::<_, BTreeSet<String>>::new();
        for (key, group) in &groups {
            for i in group
                .iter()
                .filter(|i| !i.is_virtual && i.series_path.is_some())
            {
                titles
                    .entry(normalized(i.shown_title()))
                    .or_default()
                    .insert(key.clone());
                for id in ids(i) {
                    providers.entry(id).or_default().insert(key.clone());
                }
            }
        }
        for key in groups.keys().cloned().collect::<Vec<_>>() {
            let Some(group) = groups.get(&key) else {
                continue;
            };
            if wanted.contains(&key) || !group.iter().any(|i| !i.is_virtual) {
                continue;
            }
            let structured = group.iter().any(|i| i.series_path.is_some());
            if structured && (!combine || group.iter().any(|i| ids(i).next().is_some())) {
                continue;
            }
            let mut targets = BTreeSet::new();
            for item in group.iter().filter(|i| !i.is_virtual) {
                if !structured {
                    for id in ids(item) {
                        targets.extend(providers.get(&id).into_iter().flatten().cloned());
                    }
                }
                for target in titles
                    .get(&normalized(item.shown_title()))
                    .into_iter()
                    .flatten()
                {
                    if let Some(others) = groups.get(target)
                        && others.iter().any(|i| {
                            if structured {
                                ids(i).next().is_some()
                                    && i.year.zip(item.year).is_none_or(|(a, b)| a == b)
                            } else {
                                i.year == item.year
                            }
                        })
                    {
                        targets.insert(target.clone());
                    }
                }
            }
            targets.remove(&key);
            targets.retain(|target| {
                groups
                    .get(target)
                    .is_some_and(|g| compatible(&[group.as_slice(), g.as_slice()].concat()))
            });
            if targets.len() != 1 {
                continue;
            }
            let target = targets.pop_first().unwrap();
            let keys = BTreeSet::from([key, target.clone()]);
            if can_join(db, &keys, &groups)? {
                join(&mut groups, &keys, &target);
            }
        }
    }
    let mut changes = 0;
    for (target, members) in groups {
        let mut merged = false;
        let kind = &members[0].kind;
        for &item in &members {
            if item.show_key() != target {
                let mut updated = item.clone();
                updated.show_id = Some(target.clone());
                if !item.locked("Kind") {
                    updated.kind.clone_from(kind);
                }
                store::write(db, updated, Some(item))?;
                changes += 1;
                merged = true;
            }
        }
        if merged {
            changes += deduplicate(db, &members, &target)?;
        }
        if holds_copies(members.iter().copied()) {
            db.prepare_cached("INSERT OR IGNORE INTO settings(key,value) VALUES(?1,'1')")?
                .execute([format!("show-holds-copies:{target}")])?;
        }
    }
    Ok(changes)
}

fn join(groups: &mut BTreeMap<String, Vec<&MediaItem>>, keys: &BTreeSet<String>, target: &str) {
    for key in keys.iter().filter(|k| k.as_str() != target) {
        let other = groups.remove(key).unwrap();
        groups.get_mut(target).unwrap().extend(other);
    }
}

// Only consider confirmed missing files on online drives. A multi-episode
// release survives until all its episodes have replacements.
pub(super) fn replaced(db: &Connection, missing: &HashSet<String>) -> Result<Vec<String>> {
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    let catalog = store::read_catalog(db)?;
    let mut have = HashMap::<_, Vec<&str>>::new();
    let episodes = catalog.iter().filter(|i| {
        groupable(i)
            && !i.is_virtual
            && !i.is_bonus
            && i.numbering_conflict.is_none()
            && i.season.is_some()
            && i.episode.is_some()
    });
    for i in episodes.clone().filter(|i| i.available) {
        for n in numbers(i) {
            have.entry((i.show_key(), i.season, n))
                .or_default()
                .push(&i.id);
        }
    }
    let mut removed = Vec::new();
    for i in episodes.filter(|i| !i.available && missing.contains(&i.id)) {
        let Some(files) = numbers(i)
            .map(|n| have.get(&(i.show_key(), i.season, n)))
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        let replacements = files.into_iter().flatten().copied().collect::<Vec<_>>();
        let Some(first) = replacements.first() else {
            continue;
        };
        for key in [
            "watched",
            "position",
            "rewatch",
            "continue-hidden",
            "played",
        ] {
            let Some(old) = store::setting(db, &format!("{key}:{}", i.id))? else {
                continue;
            };
            if key == "watched" && old != "true" {
                continue;
            }
            let mut taken = false;
            for id in &replacements {
                if let Some(value) = store::setting(db, &format!("{key}:{id}"))?
                    && (key != "watched" || value == "true")
                {
                    taken = true;
                    break;
                }
            }
            if !taken {
                store::put(db, &format!("{key}:{first}"), &old)?;
            }
        }
        store::remove(db, &i.id, false)?;
        removed.push(i.id.clone());
    }
    Ok(removed)
}
