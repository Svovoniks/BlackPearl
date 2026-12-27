//! Reconcile titles added before their files arrived. A title alone is a
//! suggestion. Only a unique provider identity or title and year match links
//! the files without user input.
use super::*;
use serde_json::json;
use std::collections::BTreeSet;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Wanted {
    pub id: String,
    pub provider: String,
    pub provider_id: i32,
    #[serde(rename = "type")]
    pub media_type: String,
    pub kind: String,
    pub title: String,
    pub year: Option<i32>,
    pub original_title: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub provider_ids: HashMap<String, String>,
    #[serde(default, deserialize_with = "null_default")]
    pub seasons: BTreeSet<i32>,
    #[serde(default, deserialize_with = "null_default")]
    pub known_seasons: Vec<WantedSeason>,
    #[serde(default, deserialize_with = "null_default")]
    pub add_new_seasons: bool,
    #[serde(default, deserialize_with = "null_default")]
    pub fetched_at: i64,
    pub candidate: Option<WantedCandidate>,
    #[serde(default, deserialize_with = "null_default")]
    rejected: BTreeSet<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct WantedSeason {
    pub number: i32,
    #[serde(default)]
    pub episodes: usize,
    #[serde(default)]
    pub aired: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct WantedCandidate {
    pub key: String,
    pub path: String,
    pub reason: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FolderLink {
    Linked(usize),
    Confirm(String),
    Empty,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Match {
    Identity,
    TitleYear,
    Unconfirmed,
}

impl Wanted {
    pub fn read(id: &str, raw: &str) -> Result<Self> {
        let mut title: Self = serde_json::from_str(raw)?;
        ensure!(
            title.id == id && !id.is_empty() && matches!(title.media_type.as_str(), "tv" | "movie"),
            "The tracked title has a different identity."
        );
        title.provider_ids = title
            .provider_ids
            .into_iter()
            .map(|(name, value)| (name.to_ascii_lowercase(), value))
            .collect();
        title.provider_ids.insert(
            title.provider.to_ascii_lowercase(),
            title.provider_id.to_string(),
        );
        Ok(title)
    }

    pub(crate) fn load(db: &Connection, id: &str) -> Result<Self> {
        let raw = store::setting(db, &format!("wanted:{id}"))?
            .context("This title is no longer tracked.")?;
        Self::read(id, &raw)
    }

    // Edit only the changed fields. WPF and newer versions can store other
    // details on the title and on individual seasons.
    fn update(&self, db: &Connection, edit: impl FnOnce(&mut Value)) -> Result<()> {
        let key = format!("wanted:{}", self.id);
        let mut record: Value = store::get_json(db, &key)?;
        ensure!(record["id"] == self.id, "This title is no longer tracked.");
        edit(&mut record);
        store::put(db, &key, &record.to_string())
    }

    pub fn movie(&self) -> bool {
        self.media_type == "movie"
    }

    fn eligible(&self, item: &MediaItem) -> bool {
        item.available
            && !item.is_virtual
            && !item.is_extra
            && !item.is_bonus
            && item.extra_of.is_none()
            && !item.is_music()
            && item.series.is_none() == self.movie()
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

    fn identify(&self, old: &MediaItem, confirmed: bool) -> MediaItem {
        let mut item = old.clone();
        item.matched |= confirmed;
        // A confirmed mismatch must not copy the previous title's provider
        // IDs into the destination's shared show record.
        if confirmed && self.compare(&[old]).is_none() {
            item.provider_ids.clear();
            item.metadata_provider = None;
            item.metadata_kind = Some(self.kind.clone());
        }
        for (provider, id) in &self.provider_ids {
            if !item
                .provider_ids
                .keys()
                .any(|k| k.eq_ignore_ascii_case(provider))
            {
                item.provider_ids.insert(provider.clone(), id.clone());
            }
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
                if confirmed {
                    item.provider_title = None;
                }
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

pub(super) fn tracked(db: &Connection) -> Result<Vec<Wanted>> {
    let mut stmt = db.prepare(
        "SELECT substr(key,8),value FROM settings WHERE key GLOB 'wanted:*' ORDER BY key",
    )?;
    read_titles(stmt.query([])?)
}

fn read_titles(mut rows: rusqlite::Rows<'_>) -> Result<Vec<Wanted>> {
    let mut titles = Vec::new();
    while let Some(row) = rows.next()? {
        // One malformed setting should not prevent browsing the library.
        if let Ok(title) = Wanted::read(&row.get::<_, String>(0)?, &row.get::<_, String>(1)?) {
            titles.push(title);
        }
    }
    Ok(titles)
}

// WantedTitles.Remove in WPF clears these three placeholder settings. It
// leaves the rest of the profile, including every real file's history, alone.
fn remove_placeholder(db: &Connection, id: &str) -> Result<()> {
    let deleted = db
        .prepare_cached("DELETE FROM media WHERE id=?1 AND json_extract(json,'$.isVirtual')=1")?
        .execute([id])?;
    ensure!(
        deleted == 1,
        "The placeholder changed. Reload this title and try again."
    );
    for prefix in ["watched", "position", "played"] {
        db.prepare_cached("DELETE FROM settings WHERE key=?1")?
            .execute([format!("{prefix}:{id}")])?;
    }
    Ok(())
}

pub(super) fn stop_tracking(db: &Connection, id: &str) -> Result<()> {
    let title = Wanted::load(db, id)?;
    if title.movie() {
        if store::raw_item(db, id)?.is_some_and(|item| item.is_virtual && item.series.is_none()) {
            remove_placeholder(db, id)?;
        }
    } else {
        for item in store::read_show(db, id)?
            .iter()
            .filter(|item| item.is_virtual)
        {
            remove_placeholder(db, &item.id)?;
        }
    }
    db.execute(
        "DELETE FROM settings WHERE key=?1",
        [format!("wanted:{id}")],
    )?;
    Ok(())
}

fn replace_placeholders(db: &Connection, wanted: &Wanted, items: &[MediaItem]) -> Result<usize> {
    let members = items
        .iter()
        .filter(|item| item.show_id.as_deref() == Some(wanted.id.as_str()));
    let mut physical = HashMap::<(Option<i32>, i32), Vec<&str>>::new();
    let mut have_files = false;
    for file in members.clone().filter(|item| {
        !item.is_virtual
            && !item.is_extra
            && !item.is_bonus
            && item.extra_of.is_none()
            && item.numbering_conflict.is_none()
    }) {
        have_files = true;
        for n in grouping::numbers(file) {
            physical.entry((file.season, n)).or_default().push(&file.id);
        }
    }
    let mut removed = 0;
    for placeholder in members.filter(|item| item.is_virtual) {
        let matches = placeholder
            .episode
            .and_then(|number| physical.get(&(placeholder.season, number)));
        let untracked = placeholder
            .season
            .is_some_and(|n| !wanted.seasons.is_empty() && !wanted.seasons.contains(&n));
        if matches.is_none() && !untracked && !(have_files && placeholder.season.is_none()) {
            continue;
        }
        if watched(db, &placeholder.id)? {
            for id in matches.into_iter().flatten() {
                store::put(db, &format!("watched:{id}"), "true")?;
            }
        }
        remove_placeholder(db, &placeholder.id)?;
        removed += 1;
    }
    Ok(removed)
}

// A tracked title can outlive its last file or placeholder. Look up just
// those records using the media ID and show ID indexes. Match the refresh
// snapshot's membership rules so that extras can't hide an empty show.
pub(crate) fn restore_cards(db: &Connection, root: &Path, only: Option<&str>) -> Result<usize> {
    let mut query = db.prepare(
        "SELECT substr(key,8),value FROM settings
         WHERE key GLOB 'wanted:*' AND (?1 IS NULL OR key='wanted:'||?1)
           AND NOT EXISTS (SELECT 1 FROM media WHERE id=substr(key,8))
           AND NOT EXISTS (SELECT 1 FROM media
               WHERE json_extract(json,'$.showId')=substr(key,8)
                 AND coalesce(json_extract(json,'$.isExtra'),0)=0
                 AND coalesce(json_extract(json,'$.isBonus'),0)=0
                 AND json_extract(json,'$.extraOf') IS NULL
                 AND coalesce(json_extract(json,'$.kind'),'')<>'Music')",
    )?;
    let missing = read_titles(query.query([only])?)?;
    for title in &missing {
        title.keep_card(db, root, None)?;
    }
    Ok(missing.len())
}

pub(super) fn reconcile(db: &Connection, root: &Path) -> Result<usize> {
    let tracked = tracked(db)?;
    if tracked.is_empty() {
        return Ok(0);
    }
    let (media, suggestions) = attach(db, tracked, store::read_catalog(db)?)?;
    Ok(media + suggestions + restore_cards(db, root, None)?)
}

// Add already read the catalog for its duplicate check. Include its new
// placeholders, and leave other tracked titles and their suggestions alone.
pub(crate) fn reconcile_added(
    db: &Connection,
    root: &Path,
    id: &str,
    catalog: Vec<MediaItem>,
) -> Result<usize> {
    let (media, suggestions) = attach(db, vec![Wanted::load(db, id)?], catalog)?;
    let restored = restore_cards(db, root, Some(id))?;
    if media > 0 {
        store::clean_hierarchy(db)?;
    }
    Ok(media + suggestions + restored)
}

fn attach(
    db: &Connection,
    tracked: Vec<Wanted>,
    mut catalog: Vec<MediaItem>,
) -> Result<(usize, usize)> {
    // Two tracked shows can share a translated title and year without
    // sharing a provider. Only an explicit link may move files between them.
    let reserved = store::wanted_ids(db)?;
    let single = tracked.len() == 1;
    let mut media = 0;
    let mut suggestions = 0;
    for wanted in tracked {
        let mut groups = BTreeMap::<String, Vec<&MediaItem>>::new();
        for item in catalog.iter().filter(|item| wanted.eligible(item)) {
            let key = item.show_key();
            if !reserved.contains(&key) && !wanted.rejected.contains(&key) {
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
        let mut suggestion = None;
        if candidates.len() == 1 && candidates[0].2 != Match::Unconfirmed {
            media += wanted.link(db, &candidates[0].1, false)?;
            if !single {
                catalog = store::read_catalog(db)?;
            } else if !wanted.movie() {
                catalog = store::read_show(db, &wanted.id)?;
            }
            if wanted.movie() {
                continue;
            }
        } else if let Some((id, files, _)) = candidates.first() {
            let file = files[0];
            let path = files
                .iter()
                .find_map(|f| f.series_path.clone())
                .or_else(|| {
                    (files.len() > 1)
                        .then(|| Path::new(&file.path).parent())
                        .flatten()
                        .map(|p| p.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| file.path.clone());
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
            suggestion = Some(WantedCandidate {
                key: id.clone(),
                path,
                reason,
            });
        }
        if wanted.candidate != suggestion {
            wanted.update(db, |record| record["candidate"] = json!(suggestion))?;
            suggestions += 1;
        }
        if !wanted.movie() {
            media += replace_placeholders(db, &wanted, &catalog)?;
        }
    }
    Ok((media, suggestions))
}

impl Wanted {
    fn link(&self, db: &Connection, files: &[&MediaItem], confirmed: bool) -> Result<usize> {
        let mut writable = files
            .iter()
            .copied()
            .filter(|item| {
                !item.locked("ProviderIds")
                    && !item.locked("MetadataType")
                    && (self.movie() || !item.locked("ShowId"))
            })
            .peekable();
        if writable.peek().is_none() {
            ensure!(!confirmed, "These files are locked and cannot be linked.");
            return Ok(0);
        }
        if self.movie() {
            let file = writable.next().context("No film found.")?;
            let mut linked = self.identify(file, confirmed);
            // A confirmed candidate can come from a different release year.
            // Its former provider date must not contradict the selected movie.
            // Local/locked fields take precedence. Keep the provider's original
            // expiry deadline when moving a date off the placeholder.
            if linked.year != file.year
                && !linked.locked("AirDate")
                && let Some(year) = linked.year
                && linked
                    .air_date
                    .as_deref()
                    .is_some_and(|d| !d.starts_with(&format!("{year}-")))
            {
                let placeholder =
                    store::raw_item(db, &self.id)?.filter(|m| m.is_virtual && m.series.is_none());
                linked.air_date = placeholder
                    .as_ref()
                    .and_then(|m| m.air_date.clone())
                    .filter(|d| d.starts_with(&format!("{year}-")));
                if let Some(fields) = linked.tmdb_fields.as_object_mut() {
                    fields.remove("airDate");
                }
                if linked.air_date.is_some()
                    && let Some(field) = placeholder
                        .as_ref()
                        .and_then(|m| m.tmdb_fields.get("airDate"))
                {
                    if !linked.tmdb_fields.is_object() {
                        linked.tmdb_fields = json!({});
                    }
                    linked.tmdb_fields["airDate"] = field.clone();
                }
            }
            store::write(db, linked, Some(file))?;
            if watched(db, &self.id)? {
                store::put(db, &format!("watched:{}", file.id), "true")?;
            }
            stop_tracking(db, &self.id)?;
            return Ok(1);
        }
        let mut linked = 0;
        for file in writable {
            store::write(db, self.identify(file, confirmed), Some(file))?;
            linked += 1;
        }
        if confirmed {
            self.update(db, |record| record["candidate"] = Value::Null)?;
            replace_placeholders(db, self, &store::read_show(db, &self.id)?)?;
        }
        Ok(linked)
    }

    fn check_candidate(&self, key: &str) -> Result<()> {
        ensure!(
            key != self.id
                && self
                    .candidate
                    .as_ref()
                    .is_some_and(|candidate| candidate.key == key),
            "The suggested files changed. Reopen this title to see the latest suggestion."
        );
        Ok(())
    }

    fn reject(mut self, db: &Connection, key: &str) -> Result<()> {
        self.rejected.insert(key.to_owned());
        self.update(db, |record| {
            record["candidate"] = Value::Null;
            record["rejected"] = json!(self.rejected);
        })
    }

    // Keep a card until the provider can supply dated episodes. This also
    // gives an offline season switch a visible way back to the editor.
    fn keep_card(&self, db: &Connection, root: &Path, previous: Option<&MediaItem>) -> Result<()> {
        ensure!(
            store::raw_item(db, &self.id)?.is_none(),
            "A library file already has this ID."
        );
        let mut card = MediaItem {
            id: self.id.clone(),
            path: root
                .join(".missing")
                .join(&self.id)
                .to_string_lossy()
                .into_owned(),
            kind: self.kind.clone(),
            title: self.title.clone(),
            series: (!self.movie()).then(|| self.title.clone()),
            show_id: (!self.movie()).then(|| self.id.clone()),
            year: self.year,
            is_virtual: true,
            available: false,
            matched: true,
            metadata_provider: Some(self.provider.clone()),
            metadata_id: Some(self.provider_id),
            metadata_type: Some(self.media_type.clone()),
            metadata_kind: Some(self.kind.clone()),
            provider_ids: self.provider_ids.clone(),
            source_library_kind: Some(self.kind.clone()),
            ..Default::default()
        };
        if let Some(old) = previous {
            card.series_poster.clone_from(&old.series_poster);
            card.poster.clone_from(&old.poster);
            card.poster_source.clone_from(&old.poster_source);
            card.overview.clone_from(&old.overview);
            card.original_title.clone_from(&old.original_title);
            card.artwork_fetched_at = old.artwork_fetched_at;
            card.tmdb_fields.clone_from(&old.tmdb_fields);
            if let Some(fields) = card.tmdb_fields.as_object_mut() {
                fields.retain(|key, _| {
                    matches!(
                        key.as_str(),
                        "seriesPoster" | "poster" | "posterSource" | "overview" | "originalTitle"
                    )
                });
            }
        }
        store::write(db, card, None)
    }
}

impl Library {
    /// Repair profiles that lost the last file before recovery ran at removal.
    pub(crate) fn restore_wanted_cards(&self, db: &mut Connection) -> Result<usize> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let restored = restore_cards(&tx, &self.root, None)?;
        tx.commit()?;
        Ok(restored)
    }

    /// Update the tracking preference immediately. Newly selected seasons
    /// need a separate provider request after the transaction commits.
    pub fn update_wanted_seasons(&self, id: &str, seasons: &[i32], follow: bool) -> Result<bool> {
        self.edit_wanted(id, |title| {
            title.seasons = seasons.iter().copied().collect();
            title.add_new_seasons = follow;
        })
    }

    pub fn track_wanted_season(&self, id: &str, number: i32) -> Result<bool> {
        self.edit_wanted(id, |title| {
            title.seasons.insert(number);
        })
    }

    fn edit_wanted(&self, id: &str, edit: impl FnOnce(&mut Wanted)) -> Result<bool> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut title = Wanted::load(&tx, id)?;
        ensure!(!title.movie(), "Only shows have seasons.");
        let previous = title.seasons.clone();
        edit(&mut title);
        ensure!(
            !title.seasons.is_empty() && title.seasons.iter().all(|&n| n >= 0),
            "Choose at least one season to track."
        );
        let fetch = !title.seasons.is_subset(&previous);
        title.update(&tx, |record| {
            record["seasons"] = json!(title.seasons);
            record["addNewSeasons"] = json!(title.add_new_seasons);
        })?;
        let mut items = store::read_show(&tx, id)?;
        items.retain(|i| !i.is_music() && !i.is_extra && i.extra_of.is_none() && !i.is_bonus);
        let removed = replace_placeholders(&tx, &title, &items)?;
        if removed == items.len() {
            title.keep_card(&tx, &self.root, items.first())?;
        }
        if removed > 0 {
            store::clean_hierarchy(&tx)?;
        }
        tx.commit()?;
        Ok(fetch)
    }

    pub fn reject_candidate(&self, id: &str, key: &str) -> Result<()> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let title = Wanted::load(&tx, id)?;
        title.check_candidate(key)?;
        title.reject(&tx, key)?;
        Ok(tx.commit()?)
    }

    pub fn link_candidate(&self, id: &str, key: &str) -> Result<usize> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let title = Wanted::load(&tx, id)?;
        title.check_candidate(key)?;
        let catalog = store::read_catalog(&tx)?;
        let files = catalog
            .iter()
            .filter(|item| title.eligible(item) && item.show_key() == key)
            .collect::<Vec<_>>();
        if files.is_empty() {
            title.reject(&tx, key)?;
            tx.commit()?;
            return Ok(0);
        }
        ensure!(
            title.compare(&files).is_some(),
            "The suggested files changed. Rescan to check for matches."
        );
        let linked = title.link(&tx, &files, true)?;
        restore_cards(&tx, &self.root, None)?;
        store::clean_hierarchy(&tx)?;
        tx.commit()?;
        Ok(linked)
    }

    /// Called after scanning a chosen folder. Confirmation only inspects
    /// the current catalog. The second call rechecks the folder under lock.
    pub fn link_folder(&self, id: &str, root: &Path, force: bool) -> Result<FolderLink> {
        ensure!(
            root.is_absolute() || import::foreign(&root.to_string_lossy()),
            "Choose a folder."
        );
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let title = Wanted::load(&tx, id)?;
        let catalog = store::read_catalog(&tx)?;
        let mut files = catalog
            .iter()
            .filter(|item| title.eligible(item) && within(Path::new(&item.path), root))
            .collect::<Vec<_>>();
        if files.is_empty() {
            return Ok(FolderLink::Empty);
        }
        if title.movie() {
            files.sort_by_key(|file| std::cmp::Reverse(file.file_size.unwrap_or_default()));
            files.truncate(1);
        }
        if !force {
            let mut groups = BTreeMap::<String, Vec<&MediaItem>>::new();
            for file in &files {
                groups.entry(file.show_key()).or_default().push(file);
            }
            for group in groups.values() {
                if title.compare(group).is_none() {
                    return Ok(FolderLink::Confirm(group[0].shown_title().to_owned()));
                }
            }
        }
        let linked = title.link(&tx, &files, true)?;
        restore_cards(&tx, &self.root, None)?;
        store::clean_hierarchy(&tx)?;
        tx.commit()?;
        Ok(FolderLink::Linked(linked))
    }

    pub fn reconcile_wanted(&self) -> Result<usize> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changes = reconcile(&tx, &self.root)?;
        if changes > 0 {
            store::clean_hierarchy(&tx)?;
        }
        tx.commit()?;
        Ok(changes)
    }
}
