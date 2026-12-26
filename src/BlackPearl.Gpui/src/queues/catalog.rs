use crate::library::{MediaItem, SavedQueue};
use std::{
    cmp::Reverse,
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
};

#[derive(Clone, Default)]
pub(super) struct Catalog {
    pub items: Vec<MediaItem>,
    by_id: HashMap<String, usize>,
}

pub(super) fn video_count(n: usize) -> String {
    if n == 1 {
        "1 video".into()
    } else {
        format!("{n} videos")
    }
}

fn duration(minutes: i64) -> String {
    if minutes < 60 {
        format!("{minutes} min")
    } else {
        format!("{} h {:02} m", minutes / 60, minutes % 60)
    }
}

pub(super) fn available(item: &MediaItem) -> bool {
    item.available && !item.is_virtual && Path::new(&item.path).is_file()
}

impl Catalog {
    pub fn new(items: Vec<MediaItem>) -> Self {
        let mut by_id = HashMap::with_capacity(items.len());
        for (i, m) in items.iter().enumerate() {
            by_id.entry(m.id.clone()).or_insert(i);
        }
        Self { items, by_id }
    }

    pub fn index(&self, id: &str) -> Option<usize> {
        self.by_id.get(id).copied()
    }

    pub fn get(&self, id: &str) -> Option<&MediaItem> {
        self.by_id.get(id).map(|&i| &self.items[i])
    }

    pub fn resolved(&self, q: &SavedQueue) -> Vec<String> {
        q.media_ids
            .iter()
            .filter(|id| self.by_id.contains_key(*id))
            .cloned()
            .collect()
    }

    pub fn queued(&self, q: &SavedQueue) -> HashSet<usize> {
        q.media_ids
            .iter()
            .filter_map(|id| self.by_id.get(id).copied())
            .collect()
    }

    pub fn entry(&self, q: &SavedQueue, position: usize) -> Option<usize> {
        q.media_ids
            .iter()
            .enumerate()
            .filter(|(_, id)| self.by_id.contains_key(*id))
            .nth(position)
            .map(|(index, _)| index)
    }

    pub fn position(&self, q: &SavedQueue, entry: usize) -> Option<usize> {
        self.get(q.media_ids.get(entry)?)?;
        Some(
            q.media_ids[..entry]
                .iter()
                .filter(|id| self.by_id.contains_key(*id))
                .count(),
        )
    }

    // Track an occurrence through a move/removal, even if another row has the same ID.
    // Removing the current video keeps Next pointing at the first following entry.
    pub fn edited_position(
        &self,
        q: &SavedQueue,
        order: &[usize],
        position: usize,
    ) -> Option<usize> {
        let cursor = self.entry(q, position)?;
        let mut before = 0usize;
        for (new, &old) in order
            .iter()
            .filter(|&&i| self.by_id.contains_key(&q.media_ids[i]))
            .enumerate()
        {
            if old == cursor {
                return Some(new);
            }
            if old < cursor {
                before += 1;
            }
        }
        before.checked_sub(1)
    }

    pub fn up_next(&self, q: &SavedQueue, cursor: Option<usize>) -> Option<usize> {
        let start = cursor.and_then(|i| self.entry(q, i)).unwrap_or_default();
        (start..q.media_ids.len()).chain(0..start).find(|&i| {
            self.get(&q.media_ids[i])
                .is_some_and(|m| m.available && !m.is_virtual && !m.watched)
        })
    }

    pub fn summary(&self, q: &SavedQueue, detailed: bool) -> (String, usize) {
        let mut parts = vec![video_count(q.media_ids.len())];
        let (mut watched, mut total, mut remaining) = (0, 0i64, 0i64);
        let (mut unknown, mut missing_unwatched, mut unwatched) = (false, false, false);
        for m in q.media_ids.iter().filter_map(|id| self.get(id)) {
            watched += usize::from(m.watched);
            unwatched |= !m.watched;
            if let Some(min) = m.runtime_minutes.filter(|&n| n > 0) {
                total += i64::from(min);
                if !m.watched {
                    let ms = i64::from(min) * 60_000;
                    remaining += ms - m.position_ms.clamp(0, ms);
                }
            } else {
                unknown = true;
                missing_unwatched |= !m.watched;
            }
        }
        if total > 0 {
            parts.push(duration(total) + if unknown { "+" } else { "" });
        }
        if detailed && watched > 0 {
            parts.push(format!("{watched} watched"));
            if unwatched && !missing_unwatched {
                parts.push(format!(
                    "about {} left",
                    duration((remaining / 60_000).max(1))
                ));
            }
        }
        (parts.join(" · "), watched)
    }

    pub fn covers<'a>(&'a self, q: &SavedQueue, limit: usize) -> Vec<&'a MediaItem> {
        let mut shows = HashSet::new();
        q.media_ids
            .iter()
            .filter_map(|id| self.get(id))
            .filter(|m| {
                shows.insert(m.show_key())
                    && (m.poster.is_some()
                        || m.series_poster.is_some()
                        || (m.series.is_some() && m.season_poster.is_some()))
            })
            .take(limit)
            .collect()
    }

    /// Choose files before searching. An alternate release must not appear as
    /// an additional episode, but equal track numbers on an album stay distinct.
    pub fn search(&self, query: &str, filter: usize) -> Vec<PickRow> {
        let words = query.to_lowercase();
        let words = words.split_whitespace().collect::<Vec<_>>();
        let mut seasons = HashMap::new();
        let mut movies = Vec::new();
        for (i, m) in self.items.iter().enumerate() {
            if !m.available || m.is_extra || m.is_virtual {
                continue;
            }
            if m.series.is_some() {
                seasons
                    .entry((m.show_key(), m.season))
                    .or_insert_with(Vec::new)
                    .push(i);
            } else if m.extra_of.is_none() && matches(m, &words, filter) {
                movies.push(i);
            }
        }
        let mut seasons: Vec<_> = seasons.into_values().collect();
        seasons.sort_by_cached_key(|group| {
            let m = &self.items[group[0]];
            (
                m.shown_title().to_lowercase(),
                m.season.filter(|n| *n != 0).unwrap_or(i32::MAX),
                group[0],
            )
        });
        let mut rows = Vec::new();
        for mut group in seasons {
            group.sort_by_cached_key(|&i| {
                let m = &self.items[i];
                let extent = m
                    .episode
                    .zip(m.episode_end)
                    .map(|(a, b)| b.saturating_sub(a))
                    .unwrap_or(0);
                (Reverse(extent), m.path.to_lowercase())
            });
            let mut covered = HashSet::new();
            group.retain(|&i| {
                let m = &self.items[i];
                if let Some(e) = m.episode
                    && m.season.is_some()
                    && !m.is_music()
                    && m.numbering_conflict.is_none()
                {
                    let end = m.episode_end.unwrap_or(e).clamp(e, e.saturating_add(1000));
                    let mut fresh = false;
                    for n in e..=end {
                        fresh |= covered.insert(n);
                    }
                    if !fresh {
                        return false;
                    }
                }
                matches(m, &words, filter)
            });
            if group.is_empty() {
                continue;
            }
            group.sort_by_cached_key(|&i| {
                let m = &self.items[i];
                (m.episode.unwrap_or(i32::MAX), m.path.to_lowercase())
            });
            let m = &self.items[group[0]];
            let name = match m.season {
                None => "Season unknown".to_owned(),
                Some(0) if group.iter().all(|&i| self.items[i].is_bonus) => "Extras".to_owned(),
                Some(0) => "Specials".to_owned(),
                Some(n) => format!("Season {n}"),
            };
            rows.push(PickRow::Season(
                format!("{} · {name}", m.shown_title()),
                group.clone(),
            ));
            rows.extend(group.into_iter().map(PickRow::Video));
        }
        if !movies.is_empty() {
            movies.sort_by_cached_key(|&i| {
                let m = &self.items[i];
                (m.shown_name().to_lowercase(), m.year)
            });
            rows.push(PickRow::Movies(movies.len()));
            rows.extend(movies.into_iter().map(PickRow::Video));
        }
        rows
    }

    pub fn additions(
        &self,
        rows: &[PickRow],
        selected: &BTreeSet<usize>,
        queued: &HashSet<usize>,
    ) -> Vec<String> {
        let mut seen = HashSet::new();
        selected
            .iter()
            .filter_map(|&i| rows.get(i))
            .flat_map(|row| {
                row.members()
                    .iter()
                    .filter(move |i| matches!(row, PickRow::Video(_)) || !queued.contains(i))
            })
            .map(|&i| &self.items[i].id)
            .filter(|id| seen.insert(*id))
            .cloned()
            .collect()
    }
}

pub(super) const FILTERS: [&str; 5] = ["Everything", "Movies", "Shows", "Anime", "Music"];

#[derive(Debug)]
pub(super) enum PickRow {
    Season(String, Vec<usize>),
    Movies(usize),
    Video(usize),
}

impl PickRow {
    pub fn members(&self) -> &[usize] {
        match self {
            Self::Season(_, group) => group,
            Self::Movies(_) => &[],
            Self::Video(i) => std::slice::from_ref(i),
        }
    }
}

fn matches(m: &MediaItem, words: &[&str], filter: usize) -> bool {
    if match filter {
        1 => m.kind != "Movie",
        2 => m.kind != "Show",
        3 => m.kind != "Anime",
        4 => !m.is_music(),
        _ => false,
    } {
        return false;
    }
    if words.is_empty() {
        return true;
    }
    let file = m.path.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = Path::new(file)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let mut text = format!(
        "{} {} {} {} {} {} {stem}",
        m.series.as_deref().unwrap_or_default(),
        m.title,
        m.provider_title.as_deref().unwrap_or_default(),
        m.episode_title.as_deref().unwrap_or_default(),
        m.artist.as_deref().unwrap_or_default(),
        m.year.map(|y| y.to_string()).unwrap_or_default()
    );
    if let Some(ep) = m.episode {
        let season = m.season.unwrap_or_default();
        text.push_str(&format!(" S{season}E{ep} S{season:02}E{ep:02}"));
    }
    let text = text.to_lowercase();
    words.iter().all(|word| text.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn item(id: &str) -> MediaItem {
        MediaItem {
            id: id.into(),
            title: id.into(),
            path: id.into(),
            runtime_minutes: Some(40),
            ..Default::default()
        }
    }

    fn queue(ids: &[&str]) -> SavedQueue {
        SavedQueue {
            id: "q".into(),
            name: "Test".into(),
            media_ids: ids.iter().map(|&s| s.to_owned()).collect(),
        }
    }

    #[test]
    fn missing_refs_and_duplicates_preserve_occurrences() {
        let q = queue(&["a", "missing", "a", "offline", "b"]);
        let c = Catalog::new(vec![
            item("a"),
            MediaItem {
                available: false,
                ..item("offline")
            },
            item("b"),
        ]);
        assert_eq!(c.resolved(&q), ["a", "a", "offline", "b"]);
        assert_eq!(c.position(&q, 1), None);
        assert_eq!(c.position(&q, 2), Some(1));
        assert_eq!(c.entry(&q, 1), Some(2));
        assert_eq!(c.edited_position(&q, &[2, 0, 1, 3, 4], 1), Some(0));
        assert_eq!(c.edited_position(&q, &[0, 1, 3, 4], 1), Some(0));
        assert_eq!(c.edited_position(&q, &[1, 2, 3, 4], 0), None);
        assert_eq!(c.up_next(&q, Some(2)), Some(4));
    }

    #[test]
    fn summaries_and_continue_wrap_around() {
        let q = queue(&["a", "missing", "b"]);
        let c = Catalog::new(vec![
            MediaItem {
                position_ms: 60_000,
                ..item("a")
            },
            MediaItem {
                watched: true,
                ..item("b")
            },
        ]);
        assert_eq!(
            c.summary(&q, true),
            (
                "3 videos · 1 h 20 m · 1 watched · about 39 min left".into(),
                1
            )
        );
        assert_eq!(c.up_next(&q, Some(1)), Some(0));
        let c = Catalog::new(vec![
            MediaItem {
                runtime_minutes: None,
                ..item("a")
            },
            MediaItem {
                watched: true,
                ..item("b")
            },
        ]);
        assert_eq!(c.summary(&q, true).0, "3 videos · 40 min+ · 1 watched");
    }

    #[test]
    fn picker_groups_and_searches_preferred_files() {
        let ep = |id: &str, n| MediaItem {
            kind: "Show".into(),
            series: Some("Year One".into()),
            season: Some(1),
            episode: Some(n),
            ..item(id)
        };
        let c = Catalog::new(vec![
            ep("later", 3),
            ep("early", 1),
            ep("middle", 2),
            MediaItem {
                episode_end: Some(2),
                episode_title: Some("First steps".into()),
                ..ep("double", 1)
            },
            MediaItem {
                is_extra: true,
                ..item("extra")
            },
            MediaItem {
                available: false,
                ..item("offline")
            },
            MediaItem {
                is_virtual: true,
                ..item("future")
            },
            item("movie"),
        ]);
        assert_eq!(c.search("year FIRST s01e01", 2).len(), 2);
        assert_eq!(c.search("year s1e2", 2).len(), 0);
        assert_eq!(c.search("", 1).len(), 2);
        let rows = c.search("", 0);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].members(), [3, 0]);
        let queued = HashSet::from([3]);
        assert_eq!(
            c.additions(&rows, &BTreeSet::from([0, 2, 4]), &queued),
            ["later", "movie"]
        );
        assert_eq!(
            c.additions(&rows, &BTreeSet::from([1]), &queued),
            ["double"]
        );
    }
}
