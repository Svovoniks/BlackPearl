//! Read a stable catalog before going online. Only hold the writer lock for
//! comparison and persistence. Playback settings remain independently writable.
use super::{http::Stop, providers::Options};
use crate::library::{Library, MediaItem, store};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use std::collections::{BTreeMap, BTreeSet};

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
            rejected: store::setting(db, &format!("metadata-rejected:{key}"))?,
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
    pub fn all(
        library: &Library,
        options: &Options,
        only: Option<&MediaItem>,
    ) -> Result<Vec<Self>> {
        let mut db = library.connect()?;
        library.expire_metadata(&mut db)?;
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
        let mut result = Vec::new();
        for (key, mut entries) in groups {
            if only.is_none()
                && entries
                    .iter()
                    .all(|i| (!i.available && !i.is_virtual) || i.metadata_locked)
            {
                continue;
            }
            entries.sort_by_key(|i| (i.is_virtual, !i.available, i.season, i.episode));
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
