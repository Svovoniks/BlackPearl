use super::*;
use crate::library::{Library, store};
use anyhow::Result;

#[derive(Clone, Copy, Debug)]
pub(crate) enum MetadataEdit {
    Lock(bool),
    Numbering(&'static str),
}

impl MetadataEdit {
    // Read inside the write transaction. A scan or another edit may have
    // changed the record since the card was built.
    pub(crate) fn save(self, library: &Library, ids: &[String]) -> Result<()> {
        let mut db = library.connect()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for id in ids {
            let Some(previous) = store::raw_item(&tx, id)? else {
                continue;
            };
            let mut item = previous.clone();
            match self {
                Self::Lock(lock) => {
                    if item.metadata_locked == lock {
                        continue;
                    }
                    item.metadata_locked = lock;
                }
                Self::Numbering(order) => {
                    if item.series.is_none() {
                        continue;
                    }
                    item.numbering_order = order.to_owned();
                    item.metadata_fetched_at = 0;
                    if !item
                        .locked_fields
                        .iter()
                        .any(|field| field.eq_ignore_ascii_case("NumberingOrder"))
                    {
                        item.locked_fields.push("NumberingOrder".into());
                    }
                }
            }
            store::write(&tx, item, Some(&previous))?;
        }
        tx.commit()?;
        Ok(())
    }
}

impl Browse {
    // A season or series controls the whole show. An individual episode or
    // movie only locks its chosen file, even when there are other versions.
    pub(super) fn metadata_targets(
        &self,
        cards: impl Iterator<Item = usize>,
        numbering: bool,
    ) -> Vec<usize> {
        let mut targets = BTreeSet::new();
        let mut expanded = BTreeSet::new();
        for i in cards {
            let card = &self.cards[i];
            let main = card.main;
            if self.db.items[main].series.is_some()
                && (numbering || card.level != Level::File)
                && let Some(&title) = self.db.title_for.get(&main)
            {
                if expanded.insert(title) {
                    targets.extend(self.db.titles[title].members.iter().copied());
                }
            } else {
                targets.insert(main);
            }
        }
        targets.into_iter().collect()
    }

    pub(super) fn removable(&self, cards: impl Iterator<Item = usize>) -> Vec<String> {
        cards
            .flat_map(|i| self.cards[i].members.iter().copied())
            .filter_map(|i| {
                let item = &self.db.items[i];
                (!item.available || item.is_virtual).then(|| item.id.clone())
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edits_preserve_fresh_fields_and_lock_only_the_requested_preference() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = Library::open(tmp.path())?;
        let mut item = MediaItem {
            id: "a".into(),
            path: "Sample/episode.mkv".into(),
            series: Some("Sample".into()),
            season: Some(1),
            episode: Some(1),
            metadata_fetched_at: 123,
            locked_fields: vec!["Overview".into()],
            ..Default::default()
        };
        db.save(&item)?;
        let ids = [item.id.clone()];
        MetadataEdit::Lock(true).save(&db, &ids)?;
        item = db.all()?.remove(0);
        assert!(item.metadata_locked);
        item.title = "Fresh edit".into();
        db.save(&item)?;
        for order in ["absolute", "dvd"] {
            MetadataEdit::Numbering(order).save(&db, &ids)?;
        }
        MetadataEdit::Lock(false).save(&db, &ids)?;
        let changed = store::raw_item(&db.connect()?, "a")?.unwrap();
        assert_eq!(changed.title, "Fresh edit");
        assert!(!changed.metadata_locked);
        assert_eq!(changed.numbering_order, "dvd");
        assert_eq!(changed.metadata_fetched_at, 0);
        assert_eq!(changed.locked_fields, ["Overview", "NumberingOrder"]);
        Ok(())
    }
}
