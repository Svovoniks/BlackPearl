//! Watch state for a show, a season or a single episode. The catalog supplies
//! the show membership, including alternate releases hidden by the file list.
use crate::library::MediaItem;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

#[derive(Debug, PartialEq, Eq, Hash)]
enum Key {
    Number(i32, i32),
    File(String),
}

// LibraryIdentity.EpisodeNumbers limits even malformed ranges to 100 slots.
pub(super) fn numbers(item: &MediaItem) -> Option<(i32, i32, i32)> {
    if item.numbering_conflict.is_some() {
        return None;
    }
    let start = item.episode?;
    let end = item
        .episode_end
        .unwrap_or(start)
        .clamp(start, start.saturating_add(99));
    Some((item.season?, start, end))
}

fn keys(item: &MediaItem) -> impl Iterator<Item = Key> + '_ {
    let range = numbers(item);
    range
        .into_iter()
        .flat_map(|(season, first, last)| (first..=last).map(move |n| Key::Number(season, n)))
        .chain(range.is_none().then(|| Key::File(item.id.clone())))
}

// Clearing a numbered episode also clears copies and combined files that
// cover it. Ambiguous or unnumbered files can only be cleared by their ID.
pub fn episode_overlap(first: &MediaItem, second: &MediaItem) -> bool {
    let (Some((s, a, b)), Some((t, c, d))) = (numbers(first), numbers(second)) else {
        return false;
    };
    s == t
        && a <= d
        && c <= b
        && first.series.is_some()
        && second.series.is_some()
        && first.show_key() == second.show_key()
}

fn included(item: &MediaItem) -> bool {
    // An offline file still belongs to the show.
    item.series.is_some() && !item.is_extra && !item.is_virtual
}

#[derive(Default)]
struct Slot {
    minutes: f64,
    fraction: f64,
    episode: bool,
}

#[derive(Debug)]
pub(super) struct ShowProgress {
    pub watched: bool,
    pub progress: f32,
    pub watched_count: usize,
    pub episodes: usize,
    completed: Arc<HashSet<Key>>,
}

impl ShowProgress {
    pub fn new(items: &[MediaItem], members: &[usize], show: &[usize]) -> Self {
        let completed = show
            .iter()
            .map(|&i| &items[i])
            .filter(|item| item.watched && included(item))
            .flat_map(keys)
            .collect();
        Self::measure(items, members, Arc::new(completed))
    }

    // Season and episode cards share their title's completed keys. Rebuild
    // only the local time estimates, which depend on the card's own files.
    pub fn with_coverage(items: &[MediaItem], members: &[usize], title: &Self) -> Self {
        Self::measure(items, members, Arc::clone(&title.completed))
    }

    fn measure(items: &[MediaItem], members: &[usize], completed: Arc<HashSet<Key>>) -> Self {
        let files = members
            .iter()
            .map(|&i| &items[i])
            .filter(|item| included(item));

        // Use the upper median of the known per-episode lengths. Openings
        // and other bonus clips have their own usually much shorter median.
        let mut lengths = [Vec::new(), Vec::new()];
        let share = |m: &MediaItem| {
            let count = numbers(m).map_or(1, |(_, start, end)| end - start + 1);
            let minutes = f64::from(m.runtime_minutes.unwrap_or(0).max(0));
            (minutes / f64::from(count), count)
        };
        for m in files.clone() {
            let (length, _) = share(m);
            if length > 0.0 {
                lengths[m.is_bonus as usize].push(length);
            }
        }
        let typical = lengths.map(|mut values| {
            let index = values.len() / 2;
            if values.is_empty() {
                0.0
            } else {
                *values.select_nth_unstable_by(index, f64::total_cmp).1
            }
        });

        let mut slots = HashMap::<Key, Slot>::with_capacity(members.len());
        for m in files {
            let (mut length, count) = share(m);
            if length == 0.0 {
                length = typical[m.is_bonus as usize];
                if length == 0.0 {
                    length = typical[(!m.is_bonus) as usize];
                }
            }
            // An unknown length counts as one unit if there is no estimate,
            // but that unit is not evidence for a partial viewing.
            let fraction = if length > 0.0 && m.position_ms >= 10_000 {
                (m.position_ms as f64 / 60_000.0 / (length * f64::from(count))).min(1.0)
            } else {
                0.0
            };
            for key in keys(m) {
                let slot = slots.entry(key).or_default();
                slot.episode |= !m.is_bonus;
                slot.minutes = slot.minutes.max(length);
                slot.fraction = slot.fraction.max(fraction);
            }
        }
        let (mut seen, mut total) = (0.0, 0.0);
        let mut result = Self {
            watched: !slots.is_empty(),
            progress: 0.0,
            watched_count: 0,
            episodes: 0,
            completed,
        };
        for (key, slot) in slots {
            let done = result.completed.contains(&key);
            result.watched &= done;
            if slot.episode {
                result.episodes += 1;
                result.watched_count += usize::from(done);
            }
            let minutes = if slot.minutes > 0.0 {
                slot.minutes
            } else {
                1.0
            };
            total += minutes;
            seen += if done {
                minutes
            } else {
                minutes * slot.fraction
            };
        }
        if result.episodes != 0 {
            // A short-read runtime cannot turn a resume point into a watched badge.
            result.progress = if result.watched {
                1.0
            } else {
                (seen / total).min(0.99) as f32
            };
        }
        result
    }

    pub fn completed(&self, item: &MediaItem) -> bool {
        included(item) && keys(item).all(|key| self.completed.contains(&key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn episode(id: &str, number: i32, minutes: i32) -> MediaItem {
        MediaItem {
            id: id.into(),
            kind: "Show".into(),
            series: Some("Example".into()),
            show_id: Some("original".into()),
            season: Some(1),
            episode: Some(number),
            runtime_minutes: (minutes > 0).then_some(minutes),
            ..Default::default()
        }
    }

    fn title(items: &[MediaItem]) -> ShowProgress {
        let all: Vec<_> = (0..items.len()).collect();
        ShowProgress::new(items, &all, &all)
    }

    #[test]
    fn one_watched_copy_completes_its_episode_and_season_but_not_other_seasons() {
        let mut files = [
            episode("first", 1, 20),
            episode("second", 2, 20),
            episode("alternate", 2, 20),
            MediaItem {
                season: Some(2),
                ..episode("next", 1, 20)
            },
        ];
        let season =
            |files: &[MediaItem]| ShowProgress::with_coverage(files, &[0, 1, 2], &title(files));
        files[0].watched = true;
        assert!(!season(&files).watched && !title(&files).watched);
        files[2].watched = true;
        let show = title(&files);
        assert!(!show.watched && season(&files).watched);
        assert!(show.completed(&files[1]));
        assert!(ShowProgress::with_coverage(&files, &[1], &show).watched);
        assert!(!ShowProgress::with_coverage(&files, &[], &show).watched);
        files[3].watched = true;
        assert!(title(&files).watched);
        files[0].watched = false;
        assert!(!season(&files).watched && !title(&files).watched);
    }

    #[test]
    fn progress_counts_each_episode_once_and_estimates_unknown_lengths_within_the_card() {
        let mut files = [
            episode("first", 1, 20),
            episode("second", 2, 20),
            episode("copy", 2, 20),
            episode("third", 3, 40),
            MediaItem {
                is_virtual: true,
                ..episode("missing", 4, 500)
            },
            MediaItem {
                season: Some(2),
                ..episode("next", 1, 0)
            },
            MediaItem {
                is_extra: true,
                ..episode("extra", 5, 90)
            },
        ];
        let season = |files: &[MediaItem]| {
            ShowProgress::with_coverage(files, &[0, 1, 2, 3, 4, 6], &title(files))
        };
        let unwatched = season(&files);
        assert_eq!(
            (
                unwatched.progress,
                unwatched.watched_count,
                unwatched.episodes
            ),
            (0., 0, 3)
        );
        assert_eq!(title(&files).episodes, 4);
        files[0].watched = true;
        files[3].position_ms = 20 * 60_000;
        let halfway = season(&files);
        assert_eq!((halfway.progress, halfway.watched_count), (0.5, 1));
        assert_eq!(title(&files).progress, 0.4);
        files[2].watched = true;
        let later = season(&files);
        assert_eq!((later.progress, later.watched_count), (0.75, 2));
        files[0].position_ms = 5000;
        files[5].position_ms = 9000;
        assert_eq!(title(&files).progress, 0.6);
    }

    #[test]
    fn empty_seasons_and_movies_have_no_show_progress_and_offline_files_still_count() {
        let files = [
            MediaItem {
                series: None,
                watched: true,
                ..episode("movie", 1, 20)
            },
            MediaItem {
                available: false,
                ..episode("offline", 1, 20)
            },
        ];
        for card in [title(&[]), title(&files[..1])] {
            assert!(!card.watched);
            assert_eq!(
                (card.progress, card.watched_count, card.episodes),
                (0., 0, 0)
            );
        }
        let show = title(&files);
        assert!(!show.watched);
        assert_eq!((show.watched_count, show.episodes), (0, 1));
    }

    #[test]
    fn bonuses_count_toward_runtime_and_completion_but_not_episode_count() {
        let mut files = [
            episode("first", 1, 24),
            episode("second", 2, 24),
            MediaItem {
                episode: None,
                is_bonus: true,
                ..episode("opening", 1, 2)
            },
        ];
        files[0].watched = true;
        files[1].watched = true;
        let unfinished = title(&files);
        assert!(!unfinished.watched);
        assert_eq!((unfinished.watched_count, unfinished.episodes), (2, 2));
        assert_eq!(unfinished.progress, 0.96);
        files[2].watched = true;
        let done = title(&files);
        assert!(done.watched);
        assert_eq!(done.progress, 1.);
        let bonus_only = ShowProgress::with_coverage(&files, &[2], &done);
        assert!(bonus_only.watched);
        assert_eq!((bonus_only.episodes, bonus_only.progress), (0, 0.));
    }

    #[test]
    fn combined_files_share_runtime_and_coverage_in_both_directions() {
        let mut files = [
            MediaItem {
                episode_end: Some(2),
                watched: true,
                ..episode("both", 1, 40)
            },
            episode("first", 1, 20),
            episode("third", 3, 20),
        ];
        let show = title(&files);
        assert_eq!((show.watched_count, show.episodes), (2, 3));
        assert_eq!(show.progress, 2. / 3.);
        assert!(show.completed(&files[1]));
        assert!(episode_overlap(&files[0], &files[1]));
        assert!(!episode_overlap(&files[0], &files[2]));
        files[0].watched = false;
        files[1].watched = true;
        assert!(!title(&files).completed(&files[0]));
        files[2].episode = Some(2);
        files[2].watched = true;
        let singles = title(&files);
        assert!(singles.watched && singles.completed(&files[0]));
    }

    #[test]
    fn invalid_numbers_keep_their_own_identity_and_ranges_are_bounded() {
        let mut range = episode("range", 1, 0);
        range.episode_end = Some(200);
        range.watched = true;
        let mut conflict = episode("conflict", 2, 0);
        conflict.numbering_conflict = Some("uncertain".into());
        let mut unnumbered = episode("unknown", 2, 0);
        unnumbered.season = None;
        let mut remake = episode("remake", 2, 0);
        remake.show_id = Some("remake".into());
        assert!(!episode_overlap(&range, &conflict));
        assert!(!episode_overlap(&range, &unnumbered));
        assert!(!episode_overlap(&range, &remake));
        assert!(episode_overlap(&range, &episode("last", 100, 0)));
        assert!(!episode_overlap(&range, &episode("outside", 101, 0)));
        let files = [range, conflict, unnumbered];
        let show = title(&files);
        assert_eq!((show.episodes, show.watched_count), (102, 100));
        assert!(!show.completed(&files[1]) && !show.completed(&files[2]));
    }

    #[test]
    fn partial_copies_use_the_best_fraction_without_granting_a_badge() {
        let mut files = [episode("short", 1, 20), episode("long", 1, 40)];
        files[0].position_ms = 10 * 60_000;
        files[1].position_ms = 12 * 60_000;
        assert_eq!(title(&files).progress, 0.5);
        files[0].position_ms = 25 * 60_000;
        let overrun = title(&files);
        assert_eq!(overrun.progress, 0.99);
        assert!(!overrun.watched);
        files[0].runtime_minutes = None;
        files[1].runtime_minutes = None;
        assert_eq!(title(&files).progress, 0.);
    }
}
