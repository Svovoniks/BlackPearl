//! Read a stable catalog before going online. Only hold the writer lock for
//! comparison and persistence. Playback settings remain independently writable.
use super::{
    catalog::locked,
    http::{Stop, hash},
    matching,
    providers::Options,
};
use crate::library::{Library, MediaItem, restore_cards, store};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use std::collections::{BTreeMap, BTreeSet};

fn numbered(item: &MediaItem) -> Option<(String, i32)> {
    if item.series.is_some()
        || item.episode.is_some()
        || item.is_virtual
        || item.is_extra
        || item.is_bonus
    {
        return None;
    }
    let (dir, file) = item.path.rsplit_once(['/', '\\'])?;
    let part = crate::library::numbered_movie_part(file.rsplit_once('.')?.0)?;
    let title = matching::normalize(&item.title, true);
    if title.is_empty() {
        return None;
    }
    let key = hash(&format!("{dir}\0{title}\0{}", item.year?));
    Some((format!("numbered:{key}"), part))
}

// Inspect *all* siblings before filtering missing and locked records. A
// gap or a lock must not turn a subset of the files into a complete series.
fn group_parts(groups: &mut BTreeMap<String, Vec<MediaItem>>) {
    let mut runs = BTreeMap::<String, Vec<(i32, String)>>::new();
    for (id, files) in groups.iter() {
        if let [file] = files.as_slice()
            && let Some((key, n)) = numbered(file)
        {
            runs.entry(key).or_default().push((n, id.clone()));
        }
    }
    for (key, mut parts) in runs {
        parts.sort();
        if !(2..=12).contains(&parts.len())
            || !parts.iter().enumerate().all(|(index, (part, id))| {
                let file = &groups[id][0];
                *part == index as i32 + 1
                    && file.available
                    && !file.matched
                    && file.metadata_type.is_none()
                    && file.metadata_provider.is_none()
                    && file.metadata_id.is_none()
                    && file.provider_ids.is_empty()
                    && matching::legacy(file).is_none()
                    && file.numbering_order == "aired"
                    && ![
                        "Kind",
                        "Season",
                        "Episode",
                        "ShowId",
                        "NumberingOrder",
                        "MetadataType",
                        "ProviderIds",
                    ]
                    .iter()
                    .any(|field| locked(file, field))
            })
        {
            continue;
        }
        let files = parts
            .into_iter()
            .flat_map(|(_, id)| groups.remove(&id).unwrap())
            .collect();
        groups.insert(key, files);
    }
}

#[derive(PartialEq)]
struct Revision {
    // Includes unknown desktop fields, local/NFO edits, file version and locks.
    media: BTreeMap<String, String>,
    show: Option<String>,
    seasons: BTreeMap<String, Option<String>>,
    wanted: Option<String>,
    rejected: Option<String>,
}

impl Revision {
    fn read(db: &Connection, key: &str, entries: &[MediaItem]) -> Result<Self> {
        let mut media = BTreeMap::new();
        let mut rejected = store::setting(db, &format!("metadata-rejected:{key}"))?;
        if entries.len() > 1 && entries[0].series.is_none() && key.starts_with("numbered:") {
            // Re-check membership after going online. This also catches a
            // new file, for which we have no saved ID to compare.
            let path = &entries[0].path;
            let end = path
                .rfind(['/', '\\'])
                .ok_or_else(|| anyhow::anyhow!("Missing movie folder."))?;
            let prefix = &path[..=end];
            let mut query =
                db.prepare_cached("SELECT id,json FROM media WHERE path>=?1 AND path<?2")?;
            for row in query.query_map([prefix, &format!("{prefix}\u{10ffff}")], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })? {
                let (id, raw) = row?;
                if numbered(&serde_json::from_str(&raw)?).is_some_and(|(k, _)| k == key) {
                    media.insert(id, raw);
                }
            }
            let mut all = BTreeSet::new();
            for item in entries {
                if let Some(raw) = store::setting(db, &format!("metadata-rejected:{}", item.id))? {
                    all.extend(serde_json::from_str::<Vec<String>>(&raw)?);
                }
            }
            rejected = Some(serde_json::to_string(&all)?);
        }
        // An indexed membership check also catches a newly scanned episode.
        if entries.iter().any(|entry| entry.series.is_some()) {
            let mut query = db.prepare_cached(
                "SELECT id,json FROM media WHERE json_extract(json,'$.showId')=?1",
            )?;
            for row in query.query_map([key], |r| Ok((r.get(0)?, r.get(1)?)))? {
                let (id, raw) = row?;
                media.insert(id, raw);
            }
        }
        let mut seasons = BTreeMap::new();
        for entry in entries {
            if !media.contains_key(&entry.id)
                && let Some(raw) = db
                    .prepare_cached("SELECT json FROM media WHERE id=?1")?
                    .query_row([&entry.id], |r| r.get(0))
                    .optional()?
            {
                media.insert(entry.id.clone(), raw);
            }
            if let Some(id) = &entry.season_id
                && !seasons.contains_key(id)
            {
                seasons.insert(
                    id.clone(),
                    db.prepare_cached("SELECT json FROM seasons WHERE id=?1")?
                        .query_row([id], |r| r.get(0))
                        .optional()?,
                );
            }
        }
        let show = db
            .prepare_cached("SELECT json FROM shows WHERE id=?1")?
            .query_row([key], |r| r.get(0))
            .optional()?;
        Ok(Self {
            media,
            show,
            seasons,
            wanted: store::setting(db, &format!("wanted:{key}"))?,
            rejected,
        })
    }
}

pub(super) struct Snapshot {
    pub key: String,
    pub entries: Vec<MediaItem>,
    revision: Revision,
    options: Options,
}

impl Snapshot {
    pub fn editable(item: &MediaItem) -> bool {
        !item.metadata_locked && (item.available || item.is_virtual)
    }

    /// A season edit targets one tracked show, including one with only a
    /// title card or locked files. Do not expire or scan unrelated titles.
    pub fn tracked(
        db: &mut Connection,
        root: &std::path::Path,
        key: &str,
        options: &Options,
    ) -> Result<Self> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        restore_cards(&tx, root, Some(key))?;
        let mut entries = store::read_show(&tx, key)?;
        entries.retain(|i| !i.is_music() && !i.is_extra && i.extra_of.is_none() && !i.is_bonus);
        ensure!(
            !entries.is_empty(),
            "This show is no longer in the library."
        );
        entries.sort_by_key(|i| (i.is_virtual, !i.available, i.season, i.episode));
        let revision = Revision::read(&tx, key, &entries)?;
        ensure!(revision.wanted.is_some(), "This show is no longer tracked.");
        tx.commit()?;
        Ok(Self {
            key: key.to_owned(),
            entries,
            revision,
            options: options.clone(),
        })
    }

    pub fn all(
        library: &Library,
        options: &Options,
        only: Option<&MediaItem>,
        combine_parts: bool,
    ) -> Result<Vec<Self>> {
        let mut db = library.connect()?;
        library.expire_metadata(&mut db)?;
        if only.is_none() {
            // Recover empty tracked titles before collecting groups, without
            // holding the writer lock for the full catalog read.
            library.restore_wanted_cards(&mut db)?;
        }
        let tx = db.transaction()?;
        ensure!(
            Options::read(&tx)? == *options,
            "Metadata settings changed. Please try again."
        );
        let mut groups = BTreeMap::<String, Vec<MediaItem>>::new();
        let key = only.map(MediaItem::show_key);
        for item in store::read_catalog(&tx)? {
            if item.is_music() || item.is_extra || item.extra_of.is_some() || item.is_bonus {
                continue;
            }
            let group = item.show_key();
            if key.as_ref().is_none_or(|k| k == &group) {
                groups.entry(group).or_default().push(item);
            }
        }
        if let Some(item) = only {
            let current = groups.values().flatten().find(|i| i.id == item.id);
            ensure!(
                current.is_some() && serde_json::to_value(current)? == serde_json::to_value(item)?,
                "The title changed. Reopen it before choosing a match."
            );
        }
        if only.is_none() && combine_parts {
            group_parts(&mut groups);
        }
        let mut result = Vec::new();
        for (key, mut entries) in groups {
            // A tracked show still needs its episode list after every file
            // has arrived, even with no editable online metadata.
            if only.is_none()
                && !entries.iter().any(Self::editable)
                && (entries[0].series.is_none()
                    || store::setting(&tx, &format!("wanted:{key}"))?.is_none())
            {
                continue;
            }
            if !key.starts_with("numbered:") {
                entries.sort_by_key(|i| (i.is_virtual, !i.available, i.season, i.episode));
            }
            let revision = Revision::read(&tx, &key, &entries)?;
            ensure!(
                entries.iter().all(|i| revision.media.contains_key(&i.id)),
                "Inconsistent library record."
            );
            result.push(Self {
                key,
                entries,
                revision,
                options: options.clone(),
            });
        }
        tx.commit()?;
        Ok(result)
    }

    pub fn wanted(&self) -> Option<&str> {
        self.revision.wanted.as_deref()
    }
    pub fn numbered(&self) -> bool {
        self.entries.len() > 1
            && self.entries[0].series.is_none()
            && self.key.starts_with("numbered:")
    }
    pub fn rejected(&self) -> Result<BTreeSet<String>> {
        Ok(self
            .revision
            .rejected
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default())
    }
    pub fn write<T>(
        &self,
        db: &mut Connection,
        stop: &Stop,
        automatic: bool,
        save: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<Option<T>> {
        stop.check()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            Options::read(&tx)? == self.options
                && (!automatic || store::setting(&tx, "artwork")?.as_deref() != Some("false")),
            "Metadata settings changed. Refresh stopped."
        );
        if self.revision != Revision::read(&tx, &self.key, &self.entries)? {
            return Ok(None);
        }
        let result = save(&tx)?;
        stop.check()?;
        tx.commit()?;
        Ok(Some(result))
    }
}
