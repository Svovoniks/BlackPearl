//! The player edits the same queues as the library. Its rows use resolved
//! positions, whereas saved queues also contain files absent from the catalog.
use super::*;

#[derive(Debug, Clone)]
pub(crate) enum QueueSelection {
    Off,
    Last,
    Saved(String),
    Season { name: String, ids: Vec<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueueChange {
    Earlier(usize),
    Later(usize),
    Remove(usize),
    AddPlaying,
}

fn reordered(catalog: &Catalog, q: &SavedQueue, change: QueueChange) -> Option<Vec<usize>> {
    let mut order: Vec<_> = (0..q.media_ids.len()).collect();
    match change {
        QueueChange::Remove(row) => {
            order.remove(catalog.entry(q, row)?);
        }
        QueueChange::Earlier(row) | QueueChange::Later(row) => {
            let to = if matches!(change, QueueChange::Earlier(_)) {
                row.checked_sub(1)?
            } else {
                row.checked_add(1)?
            };
            order.swap(catalog.entry(q, row)?, catalog.entry(q, to)?);
        }
        QueueChange::AddPlaying => return None,
    }
    Some(order)
}

impl Queues {
    pub(crate) fn player_choices(&self) -> Vec<(String, String)> {
        self.saved
            .iter()
            .map(|q| (q.id.clone(), q.name.clone()))
            .collect()
    }

    pub(crate) fn active_id(&self) -> Option<String> {
        self.active.clone()
    }

    // No Play event here. The decoder keeps running, including when the
    // current video isn't in this queue and Next will start at row zero.
    pub(crate) fn switch_player_queue(
        &mut self,
        choice: QueueSelection,
        playing: &str,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<Option<(Vec<String>, Option<usize>)>> {
        anyhow::ensure!(
            self.host.is_none(),
            "Only the host can switch the playback queue."
        );
        let mut saved = self.saved.clone();
        let active = match choice {
            QueueSelection::Off => None,
            QueueSelection::Last => {
                let last = self.library.setting("lastQueue")?;
                let Some(queue) = saved.iter().find(|q| {
                    Some(&q.id) == last.as_ref()
                        && q.media_ids.iter().any(|id| self.catalog.get(id).is_some())
                }) else {
                    return Ok(None);
                };
                Some(queue.id.clone())
            }
            QueueSelection::Saved(id) => Some(id),
            QueueSelection::Season { name, ids } => {
                anyhow::ensure!(!ids.is_empty(), "This season has no available videos.");
                let queue = saved_queue(name, ids);
                let id = queue.id.clone();
                saved.push(queue);
                Some(id)
            }
        };
        let ids = if let Some(id) = &active {
            let queue = saved
                .iter()
                .find(|q| &q.id == id)
                .ok_or_else(|| anyhow::anyhow!("This queue has been removed."))?;
            self.catalog.resolved(queue)
        } else {
            vec![]
        };
        let index = ids.iter().position(|id| id == playing);
        persist(
            &self.library,
            &self.saved,
            (saved.len() != self.saved.len()).then_some(&saved),
            active.as_deref(),
            Some((&ids, index)),
        )?;
        self.active = active;
        self.position = index;
        self.saved = saved;
        self.revision += 1;
        self.drag_epoch += 1;
        cx.notify();
        Ok(Some((ids, index)))
    }

    pub(crate) fn edit_player_queue(
        &mut self,
        queue: &str,
        change: QueueChange,
        playing: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(q) = self
            .active_queue()
            .filter(|q| q.id == queue && self.host.is_none())
        else {
            return false;
        };
        if change == QueueChange::AddPlaying {
            if q.media_ids.iter().any(|id| id == playing) || self.catalog.get(playing).is_none() {
                return false;
            }
            let mut saved = self.saved.clone();
            let Some(q) = saved.iter_mut().find(|q| q.id == queue) else {
                return false;
            };
            q.media_ids.push(playing.into());
            let index = self.catalog.position(q, q.media_ids.len() - 1);
            return self.save(saved, index, cx);
        }
        reordered(&self.catalog, q, change).is_some_and(|order| self.apply_order(queue, &order, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{Catalog, Library, MediaItem, QueueChange, load, persist, reordered, saved_queue};

    #[test]
    fn menu_edits_use_the_selected_occurrence_and_keep_unresolved_entries() {
        let catalog = Catalog::new(
            ["a", "b"]
                .map(|id| MediaItem {
                    id: id.into(),
                    ..Default::default()
                })
                .into(),
        );
        let q = saved_queue(
            "Test".into(),
            ["a", "missing", "b", "a"].map(String::from).into(),
        );
        assert_eq!(
            reordered(&catalog, &q, QueueChange::Earlier(1)).unwrap(),
            [2, 1, 0, 3]
        );
        assert_eq!(
            reordered(&catalog, &q, QueueChange::Later(1)).unwrap(),
            [0, 1, 3, 2]
        );
        assert_eq!(
            reordered(&catalog, &q, QueueChange::Remove(2)).unwrap(),
            [0, 1, 2]
        );
        assert!(reordered(&catalog, &q, QueueChange::Earlier(0)).is_none());
        assert!(reordered(&catalog, &q, QueueChange::Later(2)).is_none());
    }

    #[test]
    fn selecting_a_new_season_then_off_remembers_the_choice() {
        let directory = tempfile::tempdir().unwrap();
        let db = Library::open(directory.path()).unwrap();
        let q = saved_queue("Test".into(), vec!["a".into(), "b".into()]);
        let saved = [q.clone()];
        persist(
            &db,
            &[],
            Some(&saved),
            Some(&q.id),
            Some((&q.media_ids, Some(1))),
        )
        .unwrap();
        assert_eq!(
            load(&db).unwrap(),
            (saved.to_vec(), Some(q.id.clone()), Some(1))
        );
        persist(&db, &saved, None, None, Some((&[], None))).unwrap();
        assert_eq!(load(&db).unwrap(), (saved.to_vec(), None, None));
        assert_eq!(db.setting("lastQueue").unwrap(), Some(q.id));
    }
}
