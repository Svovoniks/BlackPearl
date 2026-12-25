//! Reconcile titles added before their files arrived. A title alone is a
//! suggestion. Only a unique provider identity or title and year match links
//! the files without user input.
use super::*;
use serde_json::json;
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wanted {
    id: String,
    provider: String,
    provider_id: i32,
    #[serde(rename = "type")]
    media_type: String,
    kind: String,
    title: String,
    year: Option<i32>,
    original_title: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    provider_ids: HashMap<String, String>,
    #[serde(default, deserialize_with = "null_default")]
    rejected: HashSet<String>,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Match {
    Identity,
    TitleYear,
    Unconfirmed,
}

impl Wanted {
    fn movie(&self) -> bool {
        self.media_type == "movie"
    }

    fn compare(&self, files: &[&MediaItem]) -> Option<Match> {
        let first = files.first()?;
        if self.movie() != first.series.is_none()
            || matches!(
                (self.movie(), first.metadata_type.as_deref()),
                (true, Some("tv")) | (false, Some("movie"))
            )
        {
            return None;
        }
        let mut identified = false;
        for provider in ["tmdb", "imdb", "tvdb", "tvmaze"] {
            let Some(wanted) = self.provider_ids.get(provider) else {
                continue;
            };
            for actual in files.iter().filter_map(|f| f.provider_id(provider)) {
                if &actual != wanted {
                    return None;
                }
                identified = true;
            }
        }
        if identified {
            return Some(Match::Identity);
        }
        let found = normalized(first.series.as_deref().unwrap_or(&first.title));
        if found.is_empty()
            || (found != normalized(&self.title)
                && !self
                    .original_title
                    .as_ref()
                    .is_some_and(|s| normalized(s) == found))
        {
            return None;
        }
        match (files.iter().find_map(|f| f.year), self.year) {
            (Some(a), Some(b)) if a == b => Some(Match::TitleYear),
            (Some(a), Some(b)) if a.abs_diff(b) > 1 => None,
            _ => Some(Match::Unconfirmed),
        }
    }

    fn identify(&self, old: &MediaItem) -> MediaItem {
        let mut item = old.clone();
        for (provider, id) in &self.provider_ids {
            item.provider_ids
                .entry(provider.clone())
                .or_insert_with(|| id.clone());
        }
        if !item.locked("Year") {
            item.year = self.year.or(item.year);
        }
        if !item.locked("Kind") {
            item.kind.clone_from(&self.kind);
        }
        if !item.locked("Title") {
            if self.movie() {
                item.title.clone_from(&self.title);
            } else {
                item.series = Some(self.title.clone());
            }
        }
        if !self.movie() {
            item.show_id = Some(self.id.clone());
        }
        if item.metadata_provider.is_none() || item.metadata_id.unwrap_or_default() <= 0 {
            item.metadata_provider = Some(self.provider.clone());
            item.metadata_id = Some(self.provider_id);
            item.metadata_type = Some(self.media_type.clone());
        }
        item.metadata_fetched_at = 0;
        item.ensure_identity();
        item
    }
}

fn watched(db: &Connection, id: &str) -> Result<bool> {
    Ok(store::setting(db, &format!("watched:{id}"))?.as_deref() == Some("true"))
}

fn replace_placeholders(db: &Connection, wanted: &Wanted, items: &[MediaItem]) -> Result<usize> {
    let members = items
        .iter()
        .filter(|item| item.show_id.as_deref() == Some(wanted.id.as_str()));
    let mut physical = HashMap::<(Option<i32>, i32), Vec<&str>>::new();
    let mut have_files = false;
    for file in members
        .clone()
        .filter(|item| !item.is_virtual && !item.is_extra && item.numbering_conflict.is_none())
    {
        have_files = true;
        if let Some(first) = file.episode {
            let last = file
                .episode_end
                .unwrap_or(first)
                .clamp(first, first.saturating_add(99));
            for n in first..=last {
                physical.entry((file.season, n)).or_default().push(&file.id);
            }
        }
    }
    let mut removed = 0;
    for placeholder in members.filter(|item| item.is_virtual) {
        let matches = placeholder
            .episode
            .and_then(|number| physical.get(&(placeholder.season, number)));
        if matches.is_none() && !(have_files && placeholder.season.is_none()) {
            continue;
        }
        if watched(db, &placeholder.id)? {
            for id in matches.into_iter().flatten() {
                store::put(db, &format!("watched:{id}"), "true")?;
            }
        }
        store::remove(db, &placeholder.id, true)?;
        removed += 1;
    }
    Ok(removed)
}

pub(super) fn reconcile(db: &Connection) -> Result<usize> {
    let tracked = db
        .prepare("SELECT key,value FROM settings WHERE key GLOB 'wanted:*' ORDER BY key")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if tracked.is_empty() {
        return Ok(0);
    }
    let mut catalog = store::read_catalog(db)?;
    let mut changes = 0;
    for (key, saved) in tracked {
        let Ok(mut wanted) = serde_json::from_str::<Wanted>(&saved) else {
            continue;
        };
        if key != format!("wanted:{}", wanted.id)
            || !matches!(wanted.media_type.as_str(), "tv" | "movie")
        {
            continue;
        }
        wanted
            .provider_ids
            .entry(wanted.provider.clone())
            .or_insert_with(|| wanted.provider_id.to_string());
        let mut groups = BTreeMap::<String, Vec<&MediaItem>>::new();
        for item in &catalog {
            if !item.available
                || item.is_virtual
                || item.is_extra
                || item.is_bonus
                || item.extra_of.is_some()
                || item.is_music()
                || item.series.is_none() != wanted.movie()
            {
                continue;
            }
            let key = item.show_key();
            if key != wanted.id && !wanted.rejected.contains(&key) {
                groups.entry(key).or_default().push(item);
            }
        }
        let mut candidates = groups
            .into_iter()
            .filter_map(|(id, files)| {
                let kind = wanted.compare(&files)?;
                Some((id, files, kind))
            })
            .collect::<Vec<_>>();
        if candidates
            .iter()
            .any(|(_, _, kind)| *kind == Match::Identity)
        {
            candidates.retain(|(_, _, kind)| *kind == Match::Identity);
        }
        let mut suggestion = Value::Null;
        if candidates.len() == 1 && candidates[0].2 != Match::Unconfirmed {
            let files = &candidates[0].1;
            if wanted.movie() {
                let file = files[0];
                store::write(db, wanted.identify(file), Some(file))?;
                if watched(db, &wanted.id)? {
                    store::put(db, &format!("watched:{}", file.id), "true")?;
                }
                if store::raw_item(db, &wanted.id)?.is_some_and(|p| p.is_virtual) {
                    store::remove(db, &wanted.id, true)?;
                }
                db.execute("DELETE FROM settings WHERE key=?1", [key])?;
                changes += 1;
                catalog = store::read_catalog(db)?;
                continue;
            }
            for file in files.iter().filter(|file| !file.locked("ShowId")) {
                store::write(db, wanted.identify(file), Some(file))?;
                changes += 1;
            }
            catalog = store::read_catalog(db)?;
        } else if let Some((id, files, _)) = candidates.first() {
            let file = files[0];
            let location = file.series_path.as_deref().unwrap_or(&file.path);
            let reason = if candidates.len() > 1 {
                format!(
                    "{} {} look like {}",
                    candidates.len(),
                    if wanted.movie() { "files" } else { "folders" },
                    wanted.title
                )
            } else if let (Some(a), Some(b)) = (files.iter().find_map(|f| f.year), wanted.year) {
                format!("The files say {a}, not {b}")
            } else {
                "The files have no year to confirm it".to_owned()
            };
            suggestion = json!({"key":id,"path":location,"reason":reason});
        }
        let mut record: Value = serde_json::from_str(&saved)?;
        if record["candidate"] != suggestion {
            record["candidate"] = suggestion;
            store::put(db, &key, &record.to_string())?;
            changes += 1;
        }
        if !wanted.movie() {
            changes += replace_placeholders(db, &wanted, &catalog)?;
        }
    }
    Ok(changes)
}

impl Library {
    pub fn reconcile_wanted(&self) -> Result<usize> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changes = reconcile(&tx)?;
        if changes > 0 {
            store::clean_hierarchy(&tx)?;
        }
        tx.commit()?;
        Ok(changes)
    }
}
