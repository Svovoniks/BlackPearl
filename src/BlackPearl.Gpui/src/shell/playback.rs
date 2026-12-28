use super::*;
use crate::{
    browse::catalog::{playback_candidates, playback_order},
    library::{Opened, store::PlaybackProgress},
    player::{Autoplay, EndActions, QueueData, QueueRequest, QueueRow},
    queues::{self, QueueSelection},
};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Destination {
    Local,
    // A phone can request a different decoder start without editing the
    // catalog checkpoint that the first progress write must compare against.
    LocalAt(i64),
    Room,
}

impl Destination {
    // Fresh streams start together at zero. Saved room sessions and explicit
    // shared-library Continue requests supply their own room positions.
    fn start_ms(self, item: &MediaItem) -> i64 {
        match self {
            Self::Local if !item.is_music() => item.position_ms.max(0),
            Self::LocalAt(ms) if !item.is_music() => ms.max(0),
            Self::Local | Self::LocalAt(_) | Self::Room => 0,
        }
    }
}

// A library action is local unless the user explicitly requested sharing.
// A saved queue follows the active session, like Next in the player.
enum Selection {
    Local(String, bool),
    Opened(Opened),
    Together(String),
    PlayAll(Vec<String>),
    Queue(String, Vec<String>, usize),
}

impl Selection {
    fn destination(&self, connected: bool) -> Destination {
        match self {
            Self::Together(_) => Destination::Room,
            Self::Queue(..) if connected => Destination::Room,
            _ => Destination::Local,
        }
    }
}

enum PlaybackAction {
    Step(i32),
    Follow(String),
}

#[derive(Clone)]
struct EpisodeOffer {
    playing: String,
    show: String,
    target: String,
    wrap: bool,
}

#[derive(Default)]
pub(super) struct Playback {
    // Replacing or stopping playback drops the pending UI callback, so a
    // slow drive can never redirect a newer selection when it wakes up.
    pending: Option<Task<()>>,
    offer: Option<EpisodeOffer>,
    pub ids: Vec<String>,
    pub index: Option<usize>,
    pub queue: bool,
    play_all: bool,
    pub current: Option<MediaItem>,
    pub title: Option<String>,
    pub room: bool,
    shuffle: bool,
    loop_all: bool,
    pub(super) order: ShuffleOrder,
    show_order: ShuffleOrder,
    pub(super) progress: PlaybackProgress,
}

fn playable(item: &MediaItem) -> bool {
    item.available && !item.is_virtual && !item.path.is_empty()
}

// Check the path again at dispatch. A queue selection or a phone request
// may have captured a row before the folder transaction finished.
fn playable_now(db: &Library, item: &MediaItem) -> bool {
    playable(item) && !db.camera_folders.borrow().contains(item)
}

fn on_disk(item: &MediaItem) -> bool {
    Path::new(&item.path).is_file()
}

fn siblings(item: &MediaItem, items: &[MediaItem]) -> Vec<String> {
    siblings_with(item, items, on_disk)
}

fn siblings_with(
    item: &MediaItem,
    items: &[MediaItem],
    mut exists: impl FnMut(&MediaItem) -> bool,
) -> Vec<String> {
    if item.series.is_none()
        || item.is_extra
        || item.is_bonus
        || (!item.is_music()
            && (item.season.is_none()
                || item.episode.is_none()
                || item.numbering_conflict.is_some()))
    {
        return vec![item.id.clone()];
    }
    let key = item.show_key();
    let members: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            !m.is_virtual
                && !m.path.is_empty()
                && !m.is_extra
                && !m.is_bonus
                && (m.is_music()
                    || (m.season.is_some()
                        && m.episode.is_some()
                        && m.numbering_conflict.is_none()))
                && m.is_music() == item.is_music()
                && m.show_key() == key
        })
        .map(|(i, _)| i)
        .collect();
    // Removing a library row doesn't close an already open decoder. Keep
    // its release and episode range as an ordering reference, without
    // putting a deleted file back in the catalog or an explicit queue.
    let mut anchored;
    let (items, members) = if members.iter().any(|&i| items[i].id == item.id) {
        (items, members)
    } else {
        anchored = Vec::with_capacity(members.len() + 1);
        anchored.extend(members.into_iter().map(|i| items[i].clone()));
        anchored.push(item.clone());
        (anchored.as_slice(), (0..anchored.len()).collect())
    };
    // Continue in the release the viewer actually opened, including when
    // it differs from the pinned version shown on the series page. Compare
    // offline copies too for version labels, then exclude them from playback.
    let mut candidates = playback_candidates(items, &members, item);
    // A missing E2–3 must not cover a playable E2. Probe in release order,
    // stopping at the first file we could play next. Later files are checked
    // when their turn comes, even if the library has not been rescanned.
    if let Some(at) = candidates.iter().position(|&i| items[i].id == item.id) {
        let start = at + 1;
        let missing = candidates[start..]
            .iter()
            .take_while(|&&i| !exists(&items[i]))
            .count();
        candidates.drain(start..start + missing);
    }
    playback_order(items, candidates)
        .into_iter()
        .map(|i| items[i].id.clone())
        .collect()
}

fn season_queue(item: &MediaItem, items: &[MediaItem]) -> Option<QueueSelection> {
    let name = if item.is_music() {
        item.series.clone()?
    } else {
        format!("{} · Season {}", item.series.as_ref()?, item.season?)
    };
    let by_id: HashMap<_, _> = items.iter().map(|m| (m.id.as_str(), m)).collect();
    // Creating the list uses the catalog. Actual steps check disk off-thread.
    let ids = siblings_with(item, items, |_| true)
        .into_iter()
        .filter(|id| {
            item.is_music()
                || by_id
                    .get(id.as_str())
                    .is_some_and(|m| m.season == item.season)
        })
        .collect();
    Some(QueueSelection::Season { name, ids })
}

impl Playback {
    // The worker needs the current show's releases and the paths of explicit
    // queue rows. Leave unrelated titles, decoder progress and UI tasks here.
    fn snapshot(&self, items: &[MediaItem]) -> (Self, Vec<MediaItem>) {
        let state = Self {
            ids: self.ids.clone(),
            index: self.index,
            current: self.current.clone(),
            offer: self.offer.clone(),
            queue: self.queue,
            play_all: self.play_all,
            room: self.room,
            shuffle: self.shuffle,
            loop_all: self.loop_all,
            order: self.order.clone(),
            show_order: self.show_order.clone(),
            ..Default::default()
        };
        let queued: HashSet<_> = if self.queue_loaded() {
            self.ids.iter().collect()
        } else {
            HashSet::new()
        };
        let key = self
            .current
            .as_ref()
            .filter(|m| m.series.is_some())
            .map(MediaItem::show_key);
        let rows = items
            .iter()
            .filter_map(|m| {
                if self
                    .current
                    .as_ref()
                    .is_some_and(|current| current.id == m.id)
                    || key
                        .as_ref()
                        .is_some_and(|key| m.series.is_some() && *key == m.show_key())
                {
                    return Some(m.clone());
                }
                queued.contains(&m.id).then(|| MediaItem {
                    id: m.id.clone(),
                    path: m.path.clone(),
                    kind: m.kind.clone(),
                    season: m.season,
                    available: m.available,
                    is_virtual: m.is_virtual,
                    ..Default::default()
                })
            })
            .collect();
        (state, rows)
    }

    fn apply_order(&mut self, checked: Self) {
        self.offer = checked.offer;
        self.ids = checked.ids;
        self.index = checked.index;
        self.order = checked.order;
        self.show_order = checked.show_order;
    }

    // A catalog load or a different window may have left this row behind
    // SQLite. Align both copies before accepting a deferred save. Only an
    // ordinary local resume takes its start from the confirmed checkpoint.
    fn begin_session(
        &mut self,
        library: &Library,
        items: &mut [MediaItem],
        mut item: Option<MediaItem>,
        requested: Option<i64>,
    ) -> i64 {
        self.progress = PlaybackProgress::begin(library, item.as_ref());
        if let Some(next) = &mut item
            && let Some(checkpoint) = self.progress.confirmed()
        {
            checkpoint.apply(next);
            if let Some(row) = items.iter_mut().find(|row| row.id == next.id) {
                checkpoint.apply(row);
            }
        }
        self.current = item;
        requested.unwrap_or_else(|| {
            self.current
                .as_ref()
                .map_or(0, |m| Destination::Local.start_ms(m))
        })
    }

    fn refresh_current(&mut self, items: &[MediaItem]) {
        let Some(playing) = &mut self.current else {
            return;
        };
        if let Some(row) = items.iter().find(|m| m.id == playing.id) {
            // A file opened externally can be matched to a different library
            // path. Preserve the decoder's source and original resume point.
            *playing = MediaItem {
                path: playing.path.clone(),
                available: playing.available,
                is_virtual: playing.is_virtual,
                watched: playing.watched,
                position_ms: playing.position_ms,
                last_played: playing.last_played,
                phone_revision: playing.phone_revision,
                ..row.clone()
            };
        }
    }

    fn destination(&self) -> Destination {
        if self.room {
            Destination::Room
        } else {
            Destination::Local
        }
    }

    fn queue_loaded(&self) -> bool {
        self.queue || self.play_all
    }

    fn current_row(&self) -> Option<usize> {
        let playing = self.current.as_ref()?;
        self.index.filter(|&i| self.ids.get(i) == Some(&playing.id))
    }

    fn neighbor(&mut self, direction: i32, by_id: &HashMap<&str, &MediaItem>) -> Option<usize> {
        self.step(direction, by_id, None, self.loop_all)
    }

    // A saved queue and a show's own episodes have independent cursors and
    // shuffle histories. Looking up Finish must not consume a queue pick.
    fn step(
        &mut self,
        direction: i32,
        by_id: &HashMap<&str, &MediaItem>,
        episodes: Option<&[String]>,
        wrap: bool,
    ) -> Option<usize> {
        let queue = self.queue_loaded() && episodes.is_none();
        let ids = episodes.unwrap_or(&self.ids);
        let index = if let Some(episodes) = episodes {
            let playing = self.current.as_ref()?;
            Some(episodes.iter().position(|id| id == &playing.id)?)
        } else {
            self.index
        };
        // The straight-ahead episode was already checked before collapsing
        // alternate files. Queue and shuffle steps choose their own targets.
        let check_disk = queue || self.shuffle || direction < 0;
        let available = |id: &str| {
            by_id
                .get(id)
                .is_some_and(|m| playable(m) && (!check_disk || on_disk(m)))
        };
        let regular = |id: &str| {
            (queue || by_id.get(id).is_some_and(|m| m.season != Some(0))) && available(id)
        };
        if self.shuffle
            && let Some(item) = &self.current
        {
            let (scope, order) = if queue {
                ("queue".to_owned(), &mut self.order)
            } else {
                (item.show_key(), &mut self.show_order)
            };
            let current = index.and_then(|i| ids.get(i)).map_or("", String::as_str);
            // Specials remain selectable in the episode list. A random round
            // uses regular episodes from all seasons whenever any are available.
            let have_regular = !queue && ids.iter().any(|id| id != current && regular(id));
            let eligible = |id: &str| {
                if have_regular {
                    regular(id)
                } else {
                    available(id)
                }
            };
            let id = if direction == 1 {
                order.next(&scope, current, ids, wrap, eligible)
            } else {
                order.previous(&scope, current, ids, eligible)
            }?;
            return ids.iter().position(|s| s == &id);
        }
        queues::step(ids, index, direction, available).or_else(|| {
            if !wrap {
                return None;
            }
            let start = if direction > 0 { None } else { Some(ids.len()) };
            // Loop all with a single video replays immediately. It must not
            // offer itself on an up-next card or enable a redundant Next.
            let wraps = |id: &str| by_id.get(id).is_some_and(|m| playable(m) && on_disk(m));
            queues::step(ids, start, direction, |id| {
                wraps(id) && (queue || by_id[id].season != Some(0))
            })
            .or_else(|| queues::step(ids, start, direction, wraps))
            .filter(|&i| Some(i) != index)
        })
    }

    fn episode_rows(&mut self, items: &[MediaItem]) {
        if !self.queue_loaded()
            && let Some(playing) = &self.current
        {
            self.ids = siblings(playing, items);
            self.index = self.ids.iter().position(|id| id == &playing.id);
        }
    }

    fn resolve(&mut self, action: PlaybackAction, items: &[MediaItem]) -> Option<String> {
        let direction = match action {
            PlaybackAction::Follow(id) => {
                return self.follow_target(&id, items).map(|m| m.id.clone());
            }
            PlaybackAction::Step(direction) => direction,
        };
        // Clicking Next rechecks the files even if the list has not changed.
        if direction > 0 && !self.shuffle {
            self.episode_rows(items);
        }
        let by_id = items.iter().map(|m| (m.id.as_str(), m)).collect();
        let index = self.neighbor(direction, &by_id)?;
        let id = self.ids[index].clone();
        if self.shuffle && direction < 0 {
            if self.queue_loaded() {
                self.order.going_back(&id);
            } else {
                self.show_order.going_back(&id);
            }
        }
        self.index = Some(index);
        Some(id)
    }

    fn controls(
        &mut self,
        items: &[MediaItem],
        by_id: &HashMap<&str, &MediaItem>,
        host: bool,
    ) -> (bool, bool, EndActions) {
        self.offer = None;
        if self.room && !host {
            return Default::default();
        }
        // This runs on a new item, library refresh or controls change, never
        // on the player's progress tick. Rebuild from the actual playing copy.
        self.episode_rows(items);
        let previous = self.neighbor(-1, by_id).is_some();
        let next = self.neighbor(1, by_id);
        let actions = self.end_actions(items, by_id, next);
        // A rescan can remove the offered row entirely. Keep enough identity
        // to retry the same show's next episode, never a later playback's.
        self.offer = self.current.as_ref().and_then(|playing| {
            let (target, wrap) = match (&actions.next_episode, &actions.autoplay) {
                (Some(id), _) => (id, self.shuffle && self.loop_all),
                (None, Autoplay::Episode { id, .. }) => (id, true),
                _ => return None,
            };
            Some(EpisodeOffer {
                playing: playing.id.clone(),
                show: playing.show_key(),
                target: target.clone(),
                wrap,
            })
        });
        (previous, next.is_some(), actions)
    }

    // Finish and the countdown can outlive the file they offered.
    // Honor a still-playable choice. Otherwise retry the show's candidates
    // without disturbing a saved queue's cursor or taking a queue shuffle pick.
    fn follow_target<'a>(&mut self, id: &str, items: &'a [MediaItem]) -> Option<&'a MediaItem> {
        let playing = self.current.as_ref()?;
        let offer = self.offer.as_ref()?;
        if offer.target != id || offer.playing != playing.id || offer.show != playing.show_key() {
            return None;
        }
        if let Some(target) = items.iter().find(|m| m.id == id)
            && target.show_key() == offer.show
            && playable(target)
            && on_disk(target)
        {
            return Some(target);
        }
        let episodes = siblings_with(playing, items, |m| m.id != id && on_disk(m));
        let by_id: HashMap<_, _> = items.iter().map(|m| (m.id.as_str(), m)).collect();
        let index = self.step(1, &by_id, Some(&episodes), offer.wrap)?;
        by_id.get(episodes[index].as_str()).copied()
    }

    fn end_actions(
        &mut self,
        items: &[MediaItem],
        by_id: &HashMap<&str, &MediaItem>,
        next: Option<usize>,
    ) -> EndActions {
        let Some(playing) = &self.current else {
            return EndActions::default();
        };
        let from_queue = self.queue_loaded() && self.current_row().is_some();
        let episodes = self.queue_loaded().then(|| siblings(playing, items));
        if !self.queue_loaded() && self.current_row().is_none() {
            return EndActions::default();
        }
        // An explicit Finish never wraps to the first episode. Shuffle with
        // Loop all starts a fresh round, just as it does for a manual Next.
        let following = self.step(1, by_id, episodes.as_deref(), self.shuffle && self.loop_all);
        let next_episode = following.map(|i| episodes.as_deref().unwrap_or(&self.ids)[i].clone());
        let autoplay = if from_queue && next.is_some() {
            Autoplay::Queue
        } else if from_queue && self.loop_all && !self.shuffle {
            // The only playable row in a looping queue replays immediately.
            Autoplay::Stop
        } else {
            let upcoming = if following.is_none() && self.loop_all && !self.shuffle {
                self.step(1, by_id, episodes.as_deref(), true)
            } else {
                following
            };
            let ids = episodes.as_deref().unwrap_or(&self.ids);
            match upcoming.and_then(|i| by_id.get(ids[i].as_str())) {
                Some(m) => Autoplay::Episode {
                    id: m.id.clone(),
                    title: m.shown_title().to_owned(),
                    episode: if let Some(season) = m.season {
                        format!("Season {season} · {}", m.episode_display_title())
                    } else {
                        m.episode_display_title()
                    },
                    art: m.artwork().map(PathBuf::from),
                },
                None => Autoplay::Stop,
            }
        };
        // Use the choice already made above, including the queue's shuffle
        // pick. Looking up another neighbor here can advance the order.
        let target = match &autoplay {
            Autoplay::Queue => next.and_then(|i| self.ids.get(i)),
            Autoplay::Episode { id, .. } => Some(id),
            Autoplay::Stop => next_episode.as_ref(),
        };
        let prefetch = target
            .and_then(|id| by_id.get(id.as_str()))
            .filter(|m| {
                !m.is_music()
                    && self
                        .current
                        .as_ref()
                        .is_some_and(|p| !p.is_music() && p.path != m.path)
            })
            .map(|m| PathBuf::from(&m.path));
        EndActions {
            next_episode,
            autoplay,
            prefetch,
        }
    }
}

impl Shell {
    pub(super) fn item(&self, id: &str) -> Option<&MediaItem> {
        self.items
            .iter()
            .find(|m| m.id == id)
            .filter(|m| !self.library.camera_folders.borrow().contains(m))
    }

    pub(super) fn prompt_file(&mut self, window: &Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = paths.await;
            let _ = this.update_in(cx, |s, window, cx| match answer {
                Ok(Ok(Some(files))) => {
                    if let Some(path) = files.into_iter().next() {
                        s.open_path(path, window, cx)
                    }
                }
                Ok(Err(e)) => {
                    s.status = e.to_string();
                    cx.notify();
                }
                _ => {}
            });
        })
        .detach();
    }

    pub(super) fn open_path(&mut self, path: PathBuf, window: &Window, cx: &mut Context<Self>) {
        if path.extension().is_some_and(|e| {
            matches!(
                e.to_string_lossy().to_lowercase().as_str(),
                "srt" | "ass" | "ssa" | "vtt" | "sub"
            )
        }) {
            if self.playback.title.is_some() {
                self.player.update(cx, |p, cx| p.load_subtitles(path, cx));
            } else {
                self.status = "Open a video before adding subtitles.".into();
                cx.notify();
            }
            return;
        }
        let db = self.library.clone();
        let folders = db.camera_folders.subscribe();
        let original = path.clone();
        let load = cx
            .background_executor()
            .spawn(async move { db.resolve_opened(&path) });
        cx.spawn_in(window, async move |this, cx| {
            let item = load.await;
            let _ = this.update_in(cx, |s, window, cx| {
                match item {
                    _ if folders.has_changed().unwrap_or(true) => s.open_path(original, window, cx),
                    Ok(m) => s.request_play(Selection::Opened(m), window, cx),
                    Err(e) => s.status = format!("Could not open the file. {e}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn play_item(
        &mut self,
        id: &str,
        restart: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_play(Selection::Local(id.into(), restart), window, cx);
    }

    pub(super) fn play_together(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.request_play(Selection::Together(id.into()), window, cx);
    }

    pub(super) fn play_all(
        &mut self,
        ids: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_play(Selection::PlayAll(ids), window, cx);
    }

    pub(super) fn play_queue(
        &mut self,
        queue: String,
        ids: Vec<String>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_play(Selection::Queue(queue, ids, index), window, cx);
    }

    fn request_play(&mut self, selection: Selection, window: &mut Window, cx: &mut Context<Self>) {
        let room = self.rooms.read(cx);
        let destination = selection.destination(room.connected());
        if let Selection::Together(id) = &selection
            && !room.connected()
        {
            let music = self.item(id).is_some_and(MediaItem::is_music);
            self.navigate(Page::Rooms, window, cx);
            self.rooms.update(cx, |r, _| r.share_after_join(id.clone()));
            self.status = if music {
                "Create or join a room to listen together."
            } else {
                "Create or join a room to watch together."
            }
            .into();
            return;
        }
        let prompt = match destination {
            Destination::Local | Destination::LocalAt(_) if room.warn_before_leaving() => window.prompt(
                PromptLevel::Warning,
                "Leave the room to play this?",
                Some("Playing on this computer leaves the room and its voice chat. Choose Watch together or Listen together to play for everyone."),
                &["Leave and play", "Stay in room"], cx),
            Destination::Room if room.warn_before_replacing() => window.prompt(
                PromptLevel::Warning, "Play yours for the room?",
                Some("Starting your file replaces the other member’s stream for everyone."),
                &["Play mine", "Keep watching"], cx),
            _ => return self.start_selection(selection, destination, window, cx),
        };
        let session = self.rooms.read(cx).session_id().map(str::to_owned);
        let folders = self.library.camera_folders.subscribe();
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(0) = prompt.await {
                let _ = this.update_in(cx, |s, window, cx| {
                    // Never apply an answer to another room or a later connection.
                    if session.is_some()
                        && s.rooms.read(cx).session_id() == session.as_deref()
                        && !folders.has_changed().unwrap_or(true)
                    {
                        s.start_selection(selection, destination, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn start_selection(
        &mut self,
        selection: Selection,
        destination: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (id, restart, list) = match selection {
            Selection::Local(id, restart) => (id, restart, None),
            Selection::Together(id) => (id, false, None),
            Selection::Opened(Opened::Camera(entry)) => {
                if self.rooms.read(cx).connected() || self.rooms.read(cx).joining() {
                    self.rooms.update(cx, |r, cx| r.leave(cx));
                }
                self.open_camera_file(entry, window, cx);
                return;
            }
            Selection::Opened(Opened::Media(item)) => {
                // Only replace a saved path after consent to leave the room.
                let id = item.id.clone();
                if let Some(row) = self.items.iter_mut().find(|row| row.id == id) {
                    *row = *item;
                } else {
                    self.items.push(*item);
                }
                (id, false, None)
            }
            Selection::PlayAll(ids) => {
                let Some(index) = ids
                    .iter()
                    .position(|id| self.item(id).is_some_and(playable))
                else {
                    self.status = "None of these files are available.".into();
                    cx.notify();
                    return;
                };
                (ids[index].clone(), false, Some((ids, index, false)))
            }
            Selection::Queue(queue, ids, index) => {
                let Some(id) = ids.get(index).cloned() else {
                    return;
                };
                if !self.item(&id).is_some_and(playable) {
                    self.status = "This queue item is unavailable.".into();
                    cx.notify();
                    return;
                }
                if let Err(e) = self
                    .queues
                    .update(cx, |q, cx| q.activate_selection(&queue, &ids, index, cx))
                {
                    self.status = e.to_string();
                    cx.notify();
                    return;
                }
                (id, false, Some((ids, index, true)))
            }
        };
        let Some(mut m) = self.item(&id).filter(|m| playable(m)).cloned() else {
            self.status = "This file is unavailable. Reconnect its drive and rescan.".into();
            cx.notify();
            return;
        };
        if restart && !m.is_music() {
            // Save the previous decoder before clearing its place if it is
            // still open on this same title (including picture-in-picture).
            self.save_playback(false, cx);
            if let Err(e) = self.library.restart_video(&id) {
                self.status = format!("Could not restart playback. {e}");
                cx.notify();
                return;
            }
            m.position_ms = 0;
            if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
                item.position_ms = 0;
            }
        }
        if destination != Destination::Room
            && (self.rooms.read(cx).connected() || self.rooms.read(cx).joining())
        {
            self.rooms.update(cx, |r, cx| r.leave(cx));
        }
        self.playback.play_all = matches!(list, Some((_, _, false)));
        if let Some((ids, index, queue)) = list {
            self.playback.ids = ids;
            self.playback.index = Some(index);
            self.playback.queue = queue;
        } else if self.playback.queue {
            // A library selection leaves a loaded queue available to Next,
            // but only playing a row lets it take over at the end of a file.
            self.playback.index = None;
        }
        self.playback.order.reset();
        self.playback.show_order.reset();
        let destination = if restart {
            Destination::LocalAt(0)
        } else {
            destination
        };
        self.start_item(m, destination, window, cx);
    }

    pub(super) fn start_phone_item(
        &mut self,
        item: MediaItem,
        position_ms: Option<i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.playback.play_all = false;
        self.playback.order.reset();
        self.playback.show_order.reset();
        let destination = position_ms.map_or(Destination::Local, Destination::LocalAt);
        self.start_item(item, destination, window, cx);
    }

    fn start_item(
        &mut self,
        item: MediaItem,
        destination: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !playable_now(&self.library, &item) {
            self.status = "This file is unavailable. Reconnect its drive and rescan.".into();
            cx.notify();
            return;
        }
        self.playback.pending = None;
        let start = destination.start_ms(&item);
        if destination == Destination::Room {
            self.rooms.update(cx, |r, cx| {
                r.start_video(item.path.clone(), item.queue_title(), start, cx)
            });
        } else {
            self.start_player(
                item.path.clone(),
                item.queue_title(),
                (destination != Destination::Local).then_some(start),
                Some(item),
                false,
                true,
                window,
                cx,
            );
        }
    }

    pub(super) fn languages(&self, cx: &mut Context<Self>) {
        let audio = setting(&self.library, "audioLanguages");
        let subtitles = setting(&self.library, "subtitleLanguages");
        let rules = setting(&self.library, "subtitleLanguageRules");
        self.player
            .update(cx, |p, cx| p.set_languages(audio, subtitles, rules, cx));
    }

    #[allow(clippy::too_many_arguments)]
    fn start_player(
        &mut self,
        source: String,
        title: String,
        requested: Option<i64>,
        item: Option<MediaItem>,
        room: bool,
        playing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_playback(false, cx);
        let start = self
            .playback
            .begin_session(&self.library, &mut self.items, item, requested);
        self.playback.offer = None;
        self.playback.room = room;
        self.playback.title = Some(title.clone());
        self.languages(cx);
        self.player.update(cx, |p, cx| {
            p.open(source.into(), title, start, cx);
            p.set_show_key(
                self.playback
                    .current
                    .as_ref()
                    .filter(|item| item.series.is_some() && !item.is_music())
                    .map(MediaItem::show_key),
                cx,
            );
            if !playing {
                p.set_paused(true, cx);
            }
            if let Some(item) = &self.playback.current {
                p.set_caption(item.caption(), cx);
                if item.is_music() {
                    p.set_music(
                        item.artwork().map(PathBuf::from),
                        item.artist.clone().unwrap_or_default(),
                        item.series.clone().unwrap_or_default(),
                        cx,
                    );
                }
            }
        });
        if !self.player.read(cx).in_pip() {
            self.navigate(Page::Player, window, cx);
        }
        self.update_controls(cx);
    }

    pub(super) fn refresh_playing_item(&mut self, cx: &mut Context<Self>) {
        if self.playback.current.is_some() {
            self.playback.refresh_current(&self.items);
            self.update_controls(cx);
        }
    }

    pub(super) fn update_controls(&mut self, cx: &mut Context<Self>) {
        let room = self.playback.room;
        let control = !room || self.rooms.read(cx).can_control();
        let host = room && self.rooms.read(cx).is_host();
        self.playback.pending = None;
        if (room && !host) || self.playback.current.is_none() {
            self.present_controls(Default::default(), cx);
            return;
        }
        // Permissions must apply before the first player event, even when
        // the next episode lives on a sleeping drive.
        self.player.update(cx, |p, cx| {
            p.set_playback_context(false, false, room, cx);
            p.set_room_permissions(control, host, cx);
        });
        let (mut state, items) = self.playback.snapshot(&self.items);
        let check = cx.background_executor().spawn(async move {
            let by_id = items.iter().map(|m| (m.id.as_str(), m)).collect();
            let controls = state.controls(&items, &by_id, host);
            (state, controls)
        });
        self.playback.pending = Some(cx.spawn(async move |this, cx| {
            let (checked, controls) = check.await;
            let _ = this.update(cx, |s, cx| {
                if !s.playback.room || s.rooms.read(cx).is_host() {
                    s.playback.apply_order(checked);
                    s.present_controls(controls, cx);
                }
            });
        }));
    }

    fn present_controls(
        &mut self,
        (previous, next, end_actions): (bool, bool, EndActions),
        cx: &mut Context<Self>,
    ) {
        let room = self.playback.room;
        let control = !room || self.rooms.read(cx).can_control();
        let host = room && self.rooms.read(cx).is_host();
        let by_id: HashMap<_, _> = self.items.iter().map(|m| (m.id.as_str(), m)).collect();
        let state = &self.playback;
        let series = state
            .current
            .as_ref()
            .filter(|m| {
                !m.is_extra
                    && !m.is_bonus
                    && (m.is_music() || (m.episode.is_some() && m.season.is_some()))
            })
            .and_then(|m| m.series.clone());
        let current = state.current_row();
        let rows: Vec<QueueRow> = state
            .ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let Some(m) = by_id.get(id.as_str()) else {
                    return QueueRow {
                        title: "Unavailable".into(),
                        ..Default::default()
                    };
                };
                let title = if state.queue || series.is_none() {
                    m.queue_title()
                } else if m.is_music() {
                    m.episode_display_title()
                } else {
                    format!(
                        "S{} · {}",
                        m.season.unwrap_or_default(),
                        m.episode_display_title()
                    )
                };
                QueueRow {
                    title,
                    available: playable(m),
                    done: if state.queue {
                        state.index.is_some_and(|cursor| cursor > i)
                    } else {
                        m.watched
                    },
                    number: if state.queue {
                        Some(i as i32 + 1)
                    } else {
                        m.episode
                    },
                    minutes: m.runtime_minutes,
                }
            })
            .collect();
        if host {
            let titles = rows.iter().map(|row| row.title.clone()).collect();
            self.rooms.update(cx, |r, cx| r.publish_queue(titles, cx));
        }
        let queues = self.queues.read(cx);
        let data = QueueData {
            rows,
            current,
            choices: queues.player_choices(),
            active: if state.queue {
                queues.active_id()
            } else {
                None
            },
            series,
            season: state.current.as_ref().and_then(|m| m.season),
            music: state.current.as_ref().is_some_and(MediaItem::is_music),
            playing_in_queue: state
                .current
                .as_ref()
                .is_some_and(|m| state.ids.contains(&m.id)),
        };
        self.player.update(cx, |p, cx| {
            p.set_queue(data, cx);
            p.set_episode_action(
                state
                    .current
                    .as_ref()
                    .is_some_and(|m| !m.is_extra && !m.is_virtual && !m.is_music()),
                cx,
            );
            p.set_playback_context(previous, next, room, cx);
            p.set_room_permissions(control, host, cx);
            p.set_end_actions(end_actions, cx);
        });
        self.room_status(cx);
        self.queues.update(cx, |q, cx| {
            q.set_playing(
                self.playback.current.as_ref().map(|m| m.id.clone()),
                if self.playback.queue {
                    self.playback.index
                } else {
                    None
                },
                cx,
            )
        });
    }

    pub(super) fn room_status(&self, cx: &mut Context<Self>) {
        let factor = self.rooms.read(cx).voice_duck();
        self.player.update(cx, |p, cx| p.set_voice_duck(factor, cx));
        if !self.playback.room {
            return;
        }
        let room = self.rooms.read(cx);
        let members = room.members();
        let shared = room.shared_controls_enabled();
        let voice = crate::player::VoiceStatus {
            joined: room.in_voice(),
            joining: room.joining_voice(),
            muted: room.muted(),
            others: room.other_voice_count(),
        };
        let (control, host) = (room.can_control(), room.is_host());
        let (audio, subtitles) = room.tracks();
        let (assets, active) = (room.subtitle_assets(), room.subtitle_asset());
        let tracks_enabled = room.can_change_tracks();
        let (quality, choices) = (room.quality(), room.quality_choices());
        let offer = room.quality_offer();
        let notices = room.notices();
        let player = self.player.read(cx);
        let buffered = room.buffered_until_ms(player.position_ms(), player.duration_ms());
        let queue = (!host).then(|| {
            room.queue_titles()
                .iter()
                .map(|title| QueueRow {
                    title: title.clone(),
                    ..Default::default()
                })
                .collect()
        });
        self.player.update(cx, |p, cx| {
            p.set_room_permissions(control, host, cx);
            p.set_room_status(members, voice, shared, cx);
            p.set_room_progress(notices, buffered, cx);
            p.set_room_tracks(audio, subtitles, tracks_enabled, assets, active, cx);
            p.set_room_quality(quality, choices, offer, cx);
            if let Some(rows) = queue {
                p.set_queue(
                    QueueData {
                        rows,
                        active: Some(String::new()),
                        ..Default::default()
                    },
                    cx,
                );
            }
        });
    }

    fn advance(&mut self, action: PlaybackAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.playback.room && !self.rooms.read(cx).streaming() {
            return;
        }
        let (mut state, items) = self.playback.snapshot(&self.items);
        let check = cx.background_executor().spawn(async move {
            let target = state.resolve(action, &items);
            (state, target)
        });
        self.playback.pending = Some(cx.spawn_in(window, async move |this, cx| {
            let (checked, target) = check.await;
            let _ = this.update_in(cx, |s, window, cx| {
                if s.playback.room && !s.rooms.read(cx).streaming() {
                    return;
                }
                if let Some(item) = target.as_deref().and_then(|id| s.item(id)).cloned() {
                    s.playback.apply_order(checked);
                    s.start_item(item, s.playback.destination(), window, cx);
                } else {
                    s.update_controls(cx);
                }
            });
        }));
    }

    pub(super) fn save_playback(&mut self, ended: bool, cx: &mut Context<Self>) {
        // Progress events are throttled. Read through to the decoder when the
        // user seeks while paused and immediately closes the window.
        let Some(current) = self.playback.current.as_ref().filter(|m| !m.is_music()) else {
            return;
        };
        let player = self.player.read(cx);
        let result = self.playback.progress.save(
            &self.library,
            current,
            player.position_ms(),
            player.duration_ms(),
            player.paused(),
            ended,
        );
        self.saved_progress(result);
    }

    fn saved_progress(
        &mut self,
        result: anyhow::Result<Option<crate::library::store::ProgressUpdate>>,
    ) {
        match result {
            Ok(Some(update)) => {
                let Some(current) = &self.playback.current else {
                    return;
                };
                if let Some(m) = self.items.iter_mut().find(|m| m.id == current.id) {
                    update.apply(m);
                }
            }
            Ok(None) => {}
            Err(e) => self.status = format!("Could not save playback progress. {e}"),
        }
    }

    pub(super) fn finished(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_playback(false, cx);
        self.player.update(cx, |p, cx| p.stop(cx));
        self.playback = Playback::default();
        self.queues
            .update(cx, |q, cx| q.set_playing(None, None, cx));
        self.return_from_player(window, cx);
        self.reload(false, None, window, cx);
    }

    fn queue_request(
        &mut self,
        request: &QueueRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.playback.room && !self.rooms.read(cx).streaming() {
            return;
        }
        let Some(playing) = self.playback.current.as_ref() else {
            return;
        };
        let selection = match request {
            QueueRequest::Refresh => {
                let choices = self.queues.read(cx).player_choices();
                self.player
                    .update(cx, |p, cx| p.refresh_queue_choices(choices, cx));
                return;
            }
            QueueRequest::Mode(true) => QueueSelection::Last,
            QueueRequest::Mode(false) => QueueSelection::Off,
            QueueRequest::Choose(id) => QueueSelection::Saved(id.clone()),
            QueueRequest::CreateSeason => {
                let Some(choice) = season_queue(playing, &self.items) else {
                    return;
                };
                choice
            }
            QueueRequest::Edit(id, change) => {
                if self.playback.queue
                    && !self.queues.update(cx, |q, cx| {
                        q.edit_player_queue(id, *change, &playing.id, cx)
                    })
                {
                    self.player.update(cx, |p, cx| {
                        p.queue_error(
                            "Could not update the queue. Reopen Queues and try again.".into(),
                            cx,
                        )
                    });
                }
                return;
            }
            QueueRequest::Add(index) => {
                if let Some(id) = self.playback.ids.get(*index) {
                    self.queues
                        .update(cx, |q, cx| q.offer_add(vec![id.clone()], window, cx));
                }
                return;
            }
        };
        let off = matches!(selection, QueueSelection::Off);
        let switched = self.queues.update(cx, |q, cx| {
            q.switch_player_queue(selection, &playing.id, cx)
        });
        match switched {
            Ok(Some((ids, index))) => {
                let state = &mut self.playback;
                state.queue = !off;
                state.play_all = false;
                state.ids = ids;
                state.index = index;
                state.order.reset();
                self.update_controls(cx);
            }
            Ok(None) => {}
            Err(e) => self.player.update(cx, |p, cx| {
                p.queue_error(format!("Could not switch queues. {e}"), cx)
            }),
        }
    }

    pub(super) fn player_event(
        &mut self,
        _: &Entity<Player>,
        event: &PlayerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use PlayerEvent::*;
        match event {
            Back => {
                self.return_from_player(window, cx);
                self.reload(false, None, window, cx);
            }
            TakeSoundBack => self.phone.take_sound_back(),
            Stopped => self.finished(window, cx),
            CloseWindow => {
                self.shutdown(cx);
                window.remove_window();
            }
            Completed => self.save_playback(true, cx),
            RoomEnded(duration) => {
                if self.playback.room {
                    self.rooms
                        .update(cx, |r, cx| r.playback_ended(*duration, cx));
                }
            }
            Ended => {
                if self.playback.queue_loaded() && self.playback.current_row().is_some() {
                    self.advance(PlaybackAction::Step(1), window, cx);
                }
            }
            FollowEpisode(id) => self.advance(PlaybackAction::Follow(id.clone()), window, cx),
            QueueRequest(request) => self.queue_request(request, window, cx),
            RoomLibrary => {
                self.navigate(Page::Rooms, window, cx);
                self.rooms.update(cx, |r, cx| r.browse_shared(cx));
            }
            PlayIndex(i) => {
                if (!self.playback.room || self.rooms.read(cx).streaming())
                    && let Some(m) = self
                        .playback
                        .ids
                        .get(*i)
                        .and_then(|id| self.item(id))
                        .filter(|m| playable(m))
                        .cloned()
                {
                    self.playback.index = Some(*i);
                    self.start_item(m, self.playback.destination(), window, cx);
                }
            }
            Previous | Next => {
                let direction = if matches!(event, Next) { 1 } else { -1 };
                self.advance(PlaybackAction::Step(direction), window, cx);
            }
            Queue => self.navigate(Page::Queues, window, cx),
            Participants => {
                self.navigate(Page::Rooms, window, cx);
                self.rooms.update(cx, |r, cx| r.participants(window, cx));
            }
            Voice => self.rooms.update(cx, |r, cx| r.voice(window, cx)),
            VoiceKey(down) => {
                self.rooms.update(cx, |r, cx| r.voice_key(*down, false, cx));
            }
            ToggleMic => self.rooms.update(cx, |r, cx| r.toggle_mic(cx)),
            Progress {
                position_ms,
                duration_ms,
                paused,
            } => {
                if self.playback.room {
                    self.rooms.update(cx, |r, _| r.set_duration(*duration_ms));
                }
                if *paused {
                    if self.playback.progress.report(*position_ms, true) {
                        self.save_playback(false, cx);
                    }
                } else if let Some(current) =
                    self.playback.current.as_ref().filter(|m| !m.is_music())
                {
                    let result = self.playback.progress.playing(
                        &self.library,
                        current,
                        *position_ms,
                        *duration_ms,
                        |save| {
                            cx.background_executor()
                                .spawn(async move { save() })
                                .detach()
                        },
                    );
                    self.saved_progress(result);
                }
                return;
            }
            Error(e) => self.status = e.clone(),
            Shuffle(value) => {
                self.playback.shuffle = *value;
                self.playback.order.reset();
                self.playback.show_order.reset();
                self.update_controls(cx);
            }
            Loop(mode) => {
                self.playback.loop_all = matches!(mode, Repeat::All);
                self.update_controls(cx);
            }
            ReturnToPlayer => self.navigate(Page::Player, window, cx),
            OpenFile => self.prompt_file(window, cx),
            SearchSubtitles => {
                if let Some(item) = &self.playback.current {
                    self.dialog = true;
                    self.lookup.update(cx, |l, cx| {
                        l.subtitles(PathBuf::from(&item.path), window, cx)
                    });
                } else {
                    self.status = "Subtitle search needs a local video.".into();
                }
            }
            UserPlayback {
                playing,
                position_ms,
                seek,
            } => {
                if *seek {
                    self.playback.progress.seek();
                }
                if self.playback.room {
                    self.rooms
                        .update(cx, |r, cx| r.playback(*playing, *position_ms, *seek, cx));
                }
            }
            Ready(value) => {
                if self.playback.room {
                    self.rooms.update(cx, |r, cx| r.ready(*value, cx));
                }
            }
            Tracks { audio, subtitles } => self
                .rooms
                .update(cx, |r, cx| r.select_tracks(*audio, subtitles.clone(), cx)),
            AddRoomSubtitle(path) => self
                .rooms
                .update(cx, |r, cx| r.add_subtitle(path.clone(), cx)),
            Quality(id) => self.rooms.update(cx, |r, cx| r.set_quality(id, cx)),
            AnswerQuality(switch) => self.rooms.update(cx, |r, cx| r.answer_quality(*switch, cx)),
            LeaveRoom => self.rooms.update(cx, |r, cx| r.leave(cx)),
            CopyInvite => self.rooms.update(cx, |r, cx| r.copy_invite(cx)),
            SharedControls(shared) => self
                .rooms
                .update(cx, |r, cx| r.shared_controls(*shared, cx)),
        }
        cx.notify();
    }

    pub(super) fn room_event(
        &mut self,
        _: &Entity<Rooms>,
        event: &RoomEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            RoomEvent::BrowseLibrary => {
                self.navigate(Page::Browse(BrowsePage::Library), window, cx)
            }
            RoomEvent::OpenPlayer => {
                if self.playback.title.is_some() {
                    self.navigate(Page::Player, window, cx)
                }
            }
            RoomEvent::Status(s) => self.status = s.clone(),
            RoomEvent::Share(id) => {
                if self.rooms.read(cx).connected() {
                    self.play_together(id, window, cx);
                }
            }
            RoomEvent::AddToHostQueue(id) => {
                if self.rooms.read(cx).host_queues().is_some() {
                    self.queues
                        .update(cx, |q, cx| q.offer_host_add(id.clone(), window, cx));
                }
            }
            RoomEvent::QueueRefused(reason) => {
                self.status = reason.clone();
                self.queues
                    .update(cx, |q, cx| q.refused(reason.clone(), cx));
            }
            RoomEvent::Play {
                source,
                title,
                position_ms,
                playing,
                prepared,
            } => {
                if let Some(lead) = prepared
                    && self.playback.room
                {
                    // Keep the page (including PiP), queue and playback identity.
                    self.player.update(cx, |p, cx| {
                        p.switch_stream(source.into(), *position_ms, *playing, lead.clone(), cx);
                    });
                    self.update_controls(cx);
                    return;
                }
                let local = self.items.iter().find(|m| m.path == *source).cloned();
                if local.is_none() {
                    self.playback.ids.clear();
                    self.playback.index = None;
                    self.playback.queue = false;
                    self.playback.play_all = false;
                }
                self.start_player(
                    source.clone(),
                    title.clone(),
                    Some(*position_ms),
                    local,
                    true,
                    *playing,
                    window,
                    cx,
                );
            }
            RoomEvent::Sync {
                position_ms,
                playing,
                seek,
            } => {
                if self.playback.room {
                    self.player.update(cx, |p, cx| {
                        p.sync_room(*position_ms, *playing, *seek, cx);
                    });
                }
            }
            RoomEvent::Stop => {
                if self.playback.room {
                    self.finished(window, cx);
                }
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Autoplay, Destination, MediaItem, Playback, PlaybackAction, QueueSelection, Selection,
        season_queue, siblings,
    };

    #[test]
    fn camera_change_withdraws_cached_files_before_the_scan_finishes() -> anyhow::Result<()> {
        use crate::library::{Library, LibraryFolder, ScanMode};
        let root = tempfile::tempdir()?;
        let db = Library::open(root.path())?;
        let media = tempfile::tempdir()?;
        let movies = media.path().join("Films");
        std::fs::create_dir(&movies)?;
        std::fs::write(media.path().join("Clip.mp4"), [1])?;
        std::fs::write(movies.join("Film.mp4"), [2])?;
        let mut folders = [
            LibraryFolder {
                path: media.path().to_str().unwrap().into(),
                kind: "Mixed".into(),
            },
            LibraryFolder {
                path: movies.to_str().unwrap().into(),
                kind: "Movie".into(),
            },
        ];
        db.set_folders(&folders)?;
        db.scan()?;
        let mut items = db.all()?;
        assert_eq!(items.len(), 2);
        let stale = items
            .iter()
            .find(|m| m.path.ends_with("Clip.mp4"))
            .unwrap()
            .clone();
        assert!(super::playable_now(&db, &stale));
        let pending = db.camera_folders.subscribe();
        folders[0].kind = "Camera".into();
        db.set_folders(&folders)?;
        assert!(pending.has_changed()?);
        db.camera_folders.borrow().withdraw(&mut items);
        let mut checked = false;
        let result = db.scan_with_progress(ScanMode::Manual, |_, _| {
            // The walk is still in progress, so no scan completion callback
            // could have replaced these rows with a fresh database snapshot.
            assert_eq!(items.len(), 1);
            assert!(items[0].path.ends_with("Film.mp4"));
            assert!(super::playable_now(&db, &items[0]));
            assert!(!super::playable_now(&db, &stale));
            checked = true;
            false
        });
        assert!(checked && result.is_err());
        assert!(!super::playable_now(&db, &stale));
        Ok(())
    }

    #[test]
    fn only_explicit_sharing_or_active_room_queues_can_start_streams() {
        let id = String::from("film");
        for action in [
            Selection::Local(id.clone(), false),
            Selection::Local(id.clone(), true),
            Selection::Opened(super::Opened::Media(Box::new(episode(&id, 1)))),
            Selection::PlayAll(vec![id.clone()]),
        ] {
            assert_eq!(action.destination(true), Destination::Local);
            assert_eq!(action.destination(false), Destination::Local);
        }
        let queue = Selection::Queue("q".into(), vec![id.clone()], 0);
        assert_eq!(queue.destination(true), Destination::Room);
        assert_eq!(queue.destination(false), Destination::Local);
        let together = Selection::Together(id);
        assert_eq!(together.destination(true), Destination::Room);
        assert_eq!(together.destination(false), Destination::Room);
    }

    #[test]
    fn queue_steps_resume_local_videos_and_rewatches_but_fresh_streams_start_at_zero() {
        let mut items = [
            MediaItem {
                watched: true,
                position_ms: 44_000,
                ..episode("e1", 1)
            },
            MediaItem {
                position_ms: 33_000,
                ..episode("e2", 2)
            },
        ];
        let _root = local_files(&mut items);
        let by_id = items.iter().map(|m| (m.id.as_str(), m)).collect();
        let ids: Vec<_> = items.iter().map(|m| m.id.clone()).collect();
        for room in [false, true] {
            let mut playback = Playback {
                room,
                queue: true,
                ids: ids.clone(),
                ..Default::default()
            };
            for (from, direction, resume) in [(0, 1, 33_000), (1, -1, 44_000)] {
                playback.index = Some(from);
                playback.current = Some(items[from].clone());
                let index = playback.neighbor(direction, &by_id).unwrap();
                let item = &items[index];
                let expected = if room { 0 } else { resume };
                assert_eq!(playback.destination().start_ms(item), expected);
                let row = Selection::Queue("queue".into(), ids.clone(), index);
                assert_eq!(row.destination(room).start_ms(item), expected);
                let together = Selection::Together(item.id.clone());
                assert_eq!(together.destination(room).start_ms(item), 0);
            }
        }
        let track = MediaItem {
            kind: "Music".into(),
            ..items[1].clone()
        };
        assert_eq!(Destination::Local.start_ms(&track), 0);
        assert_eq!(Destination::LocalAt(45_000).start_ms(&track), 0);
    }

    #[test]
    fn queued_handoff_survives_next_and_previous_after_a_stale_snapshot() -> anyhow::Result<()> {
        let mut files = [movie("a"), movie("b")];
        let root = local_files(&mut files);
        let db = crate::library::Library::open(root.path())?;
        for item in &files {
            db.save(item)?;
        }
        db.save_progress("a", 31_000, 120_000, false)?;
        let mut pending = crate::phone::PendingProgress::default();
        pending.start();
        let (mut catalog, _) = db.all_with_tracking()?;
        db.save_progress("a", 35_250, 120_000, false)?;
        pending.finish(&mut catalog);
        let a = catalog.iter().position(|item| item.id == "a").unwrap();
        assert_eq!(catalog[a].position_ms, 31_000);
        let mut playback = Playback {
            ids: vec!["a".into(), "b".into()],
            index: Some(0),
            queue: true,
            ..Default::default()
        };
        let selected = catalog[a].clone();
        let requested = Destination::LocalAt(85_000).start_ms(&selected);
        let start = playback.begin_session(&db, &mut catalog, Some(selected), Some(requested));
        let current = playback.current.as_ref().unwrap();
        assert_eq!(
            (catalog[a].position_ms, current.position_ms, start),
            (35_250, 35_250, 85_000)
        );
        playback
            .progress
            .playing(&db, current, start, 120_000, |save| save())?;
        assert_eq!(db.setting("position:a")?.as_deref(), Some("85000"));
        // Next flushes exactly the first playing sample before a second tick.
        if let Some(update) = playback
            .progress
            .save(&db, current, start, 120_000, false, false)?
        {
            update.apply(&mut catalog[a]);
        }
        assert_eq!(catalog[a].position_ms, 85_000);
        let mut resume = 0;
        for (direction, target) in [(1, "b"), (-1, "a")] {
            let by_id = catalog.iter().map(|m| (m.id.as_str(), m)).collect();
            let index = playback.neighbor(direction, &by_id).unwrap();
            assert_eq!(playback.ids[index], target);
            playback.index = Some(index);
            let selected = by_id[target].clone();
            resume = playback.begin_session(&db, &mut catalog, Some(selected), None);
            // A second late snapshot while B is open cannot roll A back either.
            if target == "b" {
                catalog[a].position_ms = 31_000;
            }
        }
        let current = playback.current.as_ref().unwrap();
        playback
            .progress
            .playing(&db, current, resume, 120_000, |save| save())?;
        assert_eq!(db.setting("position:a")?.as_deref(), Some("85000"));
        assert_eq!(resume, 85_000);
        Ok(())
    }

    #[test]
    fn a_phone_start_overrides_the_decoder_position_only() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let db = crate::library::Library::open(root.path())?;
        db.save(&movie("film"))?;
        for competing_save in [false, true] {
            db.save_progress("film", 31_000, 120_000, false)?;
            let item = db.all()?.remove(0);
            let start = Destination::LocalAt(67_000).start_ms(&item);
            assert_eq!((start, item.position_ms), (67_000, 31_000));
            let mut desktop = super::PlaybackProgress::default();
            let mut job = None;
            desktop.playing(&db, &item, start, 120_000, |save| job = Some(save))?;
            if competing_save {
                db.save_progress("film", 85_000, 120_000, false)?;
            }
            job.unwrap()();
            // Pause before the next playing sample, then close while paused.
            assert!(desktop.report(start + 225, true));
            for _ in 0..2 {
                desktop.save(&db, &item, start + 225, 120_000, true, false)?;
                let expected = if competing_save { 85_000 } else { 67_225 };
                assert_eq!(db.all()?.remove(0).position_ms, expected);
            }
        }
        Ok(())
    }

    #[test]
    fn shared_album_advances_in_track_order_and_stays_in_room() {
        let mut tracks = [2, 1, 3].map(|n| MediaItem {
            kind: "Music".into(),
            series: Some("Test album".into()),
            artist: Some("Test artist".into()),
            ..episode(&n.to_string(), n)
        });
        let _root = local_files(&mut tracks);
        let by_id = tracks.iter().map(|item| (item.id.as_str(), item)).collect();
        let mut player = Playback {
            ids: siblings(&tracks[1], &tracks),
            room: true,
            index: Some(0),
            current: Some(tracks[1].clone()),
            ..Default::default()
        };
        assert_eq!(player.ids, ["1", "2", "3"]);
        assert_eq!(player.neighbor(1, &by_id), Some(1));
        assert_eq!(player.destination(), Destination::Room);
        // Track numbers can repeat. Opening a later track must not move it
        // ahead of an earlier one with the same number.
        tracks[0].episode = Some(1);
        assert_eq!(siblings(&tracks[0], &tracks), ["1", "2", "3"]);
    }
    fn episode(id: &str, number: i32) -> MediaItem {
        MediaItem {
            id: id.into(),
            path: format!("{id}.mkv"),
            kind: "Show".into(),
            series: Some("Test".into()),
            season: Some(1),
            episode: Some(number),
            available: true,
            ..Default::default()
        }
    }

    fn movie(id: &str) -> MediaItem {
        MediaItem {
            id: id.into(),
            path: format!("{id}.mkv"),
            available: true,
            ..Default::default()
        }
    }

    #[test]
    fn prefetch_follows_playable_queue_then_episode_and_skips_guests_music_and_replays() {
        let mut items = [
            episode("e1", 1),
            episode("e2", 2),
            movie("video"),
            movie("song"),
            movie("same"),
        ];
        let _root = local_files(&mut items);
        items[3].kind = "Music".into();
        items[4].path = items[0].path.clone();
        let offer = |tail: Option<&str>, room: bool, host: bool| {
            let mut ids = vec![items[0].id.clone()];
            ids.extend(tail.map(str::to_owned));
            let playback = Playback {
                current: Some(items[0].clone()),
                queue: tail.is_some(),
                ids,
                index: Some(0),
                room,
                ..Default::default()
            };
            // Controls run on a reduced snapshot, including for queue
            // entries that don't belong to the playing episode's show.
            let (mut worker, rows) = playback.snapshot(&items);
            let by_id = rows.iter().map(|m| (m.id.as_str(), m)).collect();
            worker.controls(&rows, &by_id, host).2.prefetch
        };
        assert_eq!(
            offer(None, false, false),
            Some(items[1].path.clone().into())
        );
        assert_eq!(
            offer(Some("video"), true, true),
            Some(items[2].path.clone().into())
        );
        assert_eq!(
            offer(Some("missing"), true, true),
            Some(items[1].path.clone().into())
        );
        assert_eq!(offer(Some("video"), true, false), None);
        assert_eq!(offer(Some("song"), false, false), None);
        assert_eq!(offer(Some("same"), false, false), None);
    }

    #[test]
    fn finish_and_queue_stepping_have_independent_targets_locally_and_in_rooms() {
        let mut items = [episode("e1", 1), episode("e2", 2), movie("a"), movie("b")];
        let _root = local_files(&mut items);
        let by_id = items.iter().map(|m| (m.id.as_str(), m)).collect();
        for room in [false, true] {
            let mut playback = Playback {
                queue: true,
                ids: vec!["a".into(), "b".into()],
                current: Some(items[2].clone()),
                index: Some(0),
                room,
                ..Default::default()
            };
            // Finish marks the movie watched while manual Next and EOF
            // still continue to the second movie.
            let (_, next, actions) = playback.controls(&items, &by_id, room);
            assert!(next);
            assert_eq!(actions.next_episode, None);
            assert!(matches!(actions.autoplay, Autoplay::Queue));

            // Switching queues doesn't start one. Next can start row zero.
            playback.current = Some(items[0].clone());
            for cursor in [None, Some(0)] {
                playback.index = cursor;
                let (_, next, actions) = playback.controls(&items, &by_id, room);
                assert!(next);
                assert_eq!(actions.next_episode.as_deref(), Some("e2"));
                assert!(matches!(actions.autoplay, Autoplay::Episode { id, .. } if id == "e2"));
            }

            playback.ids[0] = "e1".into();
            let (_, next, actions) = playback.controls(&items, &by_id, room);
            assert!(next);
            assert_eq!(actions.next_episode.as_deref(), Some("e2"));
            assert!(matches!(actions.autoplay, Autoplay::Queue));

            // An unavailable tail is the end of the queue. The countdown
            // and Play now must identify an episode outside it.
            playback.ids[1] = "missing".into();
            let (_, next, actions) = playback.controls(&items, &by_id, room);
            assert!(!next);
            assert_eq!(actions.next_episode.as_deref(), Some("e2"));
            assert!(matches!(actions.autoplay, Autoplay::Episode { id, .. } if id == "e2"));
            if room {
                assert_eq!(playback.destination(), Destination::Room);
                let (previous, next, actions) = playback.controls(&items, &by_id, false);
                assert!(!previous && !next);
                assert_eq!(actions.next_episode, None);
                assert!(matches!(actions.autoplay, Autoplay::Stop));
            }
        }
    }

    #[test]
    fn a_detached_movie_never_starts_the_queue_even_when_shuffled() {
        let mut items = [movie("a"), movie("b")];
        let _root = local_files(&mut items);
        let by_id = items.iter().map(|m| (m.id.as_str(), m)).collect();
        let mut playback = Playback {
            queue: true,
            ids: vec!["b".into()],
            current: Some(items[0].clone()),
            ..Default::default()
        };
        for shuffle in [false, true] {
            playback.shuffle = shuffle;
            let (_, next, actions) = playback.controls(&items, &by_id, false);
            assert!(next);
            assert_eq!(playback.neighbor(1, &by_id), Some(0));
            assert_eq!(actions.next_episode, None);
            assert!(matches!(actions.autoplay, Autoplay::Stop));
        }
    }

    #[test]
    fn queue_and_episode_shuffle_keep_their_own_history_and_loop_scope() {
        let mut items = [episode("e1", 1), episode("e2", 2), movie("film")];
        let _root = local_files(&mut items);
        let by_id = items.iter().map(|m| (m.id.as_str(), m)).collect();
        let mut playback = Playback {
            queue: true,
            ids: vec!["film".into(), "e1".into()],
            current: Some(items[2].clone()),
            index: Some(0),
            shuffle: true,
            ..Default::default()
        };
        let (_, next, actions) = playback.controls(&items, &by_id, false);
        assert!(next && actions.next_episode.is_none());
        playback.current = Some(items[0].clone());
        playback.index = Some(1);
        for _ in 0..2 {
            let (previous, next, actions) = playback.controls(&items, &by_id, false);
            assert!(previous && !next);
            assert!(matches!(actions.autoplay, Autoplay::Episode { id, .. } if id == "e2"));
        }
        playback.loop_all = true;
        let (_, next, actions) = playback.controls(&items, &by_id, false);
        assert!(next && matches!(actions.autoplay, Autoplay::Queue));
        assert_eq!(actions.next_episode.as_deref(), Some("e2"));
        playback.queue = false;
        playback.shuffle = false;
        playback.current = Some(items[1].clone());
        playback.refresh_current(&items);
        let (_, _, actions) = playback.controls(&items, &by_id, false);
        assert_eq!(actions.next_episode, None);
        assert!(matches!(actions.autoplay, Autoplay::Episode { id, .. } if id == "e1"));
    }

    #[test]
    fn metadata_refresh_matches_the_show_without_changing_the_source_or_progress_checkpoint() {
        let mut items = [episode("e1", 1), episode("e2", 2)];
        let _root = local_files(&mut items);
        for item in &mut items {
            item.show_id = Some("matched".into());
            item.watched = true;
        }
        let mut playback = Playback {
            current: Some(MediaItem {
                position_ms: 15000,
                last_played: 10,
                path: "other-copy.mp4".into(),
                ..movie("e1")
            }),
            ..Default::default()
        };
        playback.refresh_current(&items);
        let current = playback.current.as_ref().unwrap();
        assert_eq!(current.show_id.as_deref(), Some("matched"));
        assert_eq!(current.path, "other-copy.mp4");
        assert_eq!(
            (current.watched, current.position_ms, current.last_played),
            (false, 15000, 10)
        );
        let by_id = items.iter().map(|m| (m.id.as_str(), m)).collect();
        let (_, _, actions) = playback.controls(&items, &by_id, false);
        assert_eq!(actions.next_episode.as_deref(), Some("e2"));
    }

    #[test]
    fn autoplay_keeps_the_playing_release_and_falls_back_if_unavailable() {
        let mut files = Vec::new();
        for n in 1..=2 {
            for version in ["BW", "Color"] {
                let mut item = episode(&format!("{version}-{n}"), n);
                item.preferred_version = Some("BW".into());
                item.path = format!("Show/{version}/S01E{n:02}.mkv");
                files.push(item);
            }
        }
        let _root = local_files(&mut files);
        assert_eq!(siblings(&files[1], &files), ["Color-1", "Color-2"]);
        let mut combined = episode("combined", 1);
        combined.episode_end = Some(2);
        files.push(combined);
        files[0].available = false;
        assert_eq!(siblings(&files[1], &files), ["Color-1", "Color-2"]);
        let mut playback = Playback {
            current: Some(files[1].clone()),
            ..Default::default()
        };
        let by_id = files.iter().map(|m| (m.id.as_str(), m)).collect();
        playback.controls(&files, &by_id, false);
        std::fs::remove_file(&files[3].path).unwrap();
        assert_eq!(siblings(&files[1], &files), ["Color-1", "BW-2"]);
        assert_eq!(
            playback
                .resolve(PlaybackAction::Follow("Color-2".into()), &files)
                .as_deref(),
            Some("BW-2")
        );
        files[3].available = false;
        assert_eq!(siblings(&files[1], &files), ["Color-1", "BW-2"]);
    }

    fn local_files(items: &mut [MediaItem]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for item in items {
            let path = root.path().join(&item.path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, []).unwrap();
            item.path = path.to_string_lossy().into_owned();
        }
        root
    }

    #[test]
    fn desktop_next_skips_a_vanished_combined_episode_before_collapsing_ranges() {
        let mut files = [
            episode("one", 1),
            episode("two", 2),
            episode("three", 3),
            episode("double", 2),
        ];
        files[3].episode_end = Some(3);
        let _root = local_files(&mut files);
        let by_id = files.iter().map(|m| (m.id.as_str(), m)).collect();
        let mut playback = Playback {
            current: Some(files[0].clone()),
            ..Default::default()
        };
        playback.refresh_current(&files);
        let (_, _, actions) = playback.controls(&files, &by_id, false);
        assert_eq!(actions.next_episode.as_deref(), Some("double"));
        std::fs::remove_file(&files[3].path).unwrap();
        // No refresh between the offer and a click / countdown expiry.
        let offered = actions.next_episode.as_deref().unwrap();
        for action in [
            PlaybackAction::Step(1),
            PlaybackAction::Follow(offered.into()),
        ] {
            let (mut state, items) = playback.snapshot(&files);
            assert_eq!(state.resolve(action, &items).as_deref(), Some("two"));
        }
        let mut checked = Vec::new();
        let order = super::siblings_with(&files[0], &files, |m| {
            checked.push(m.id.clone());
            super::on_disk(m)
        });
        assert_eq!(checked, ["double", "two"]);
        assert_eq!(order, ["one", "two", "three"]);

        for room in [false, true] {
            playback.room = room;
            let (_, enabled, actions) = playback.controls(&files, &by_id, room);
            assert!(enabled);
            assert_eq!(actions.next_episode.as_deref(), Some("two"));
            assert!(matches!(actions.autoplay, Autoplay::Episode { id, .. } if id == "two"));
            let next = playback.neighbor(1, &by_id).unwrap();
            assert_eq!(playback.ids[next], "two");
            assert_eq!(playback.ids, ["one", "two", "three"]);
        }
        std::fs::remove_file(&files[1].path).unwrap();
        assert_eq!(siblings(&files[0], &files), ["one", "three"]);
        std::fs::remove_file(&files[2].path).unwrap();
        assert_eq!(siblings(&files[0], &files), ["one"]);
    }

    #[test]
    fn a_removed_playing_row_remains_the_reference_for_episode_steps_only() {
        let mut files = vec![episode("one", 1), episode("two", 2), episode("three", 3)];
        let _root = local_files(&mut files);
        let playing = files.remove(1);
        std::fs::remove_file(&playing.path).unwrap();
        let mut state = Playback {
            current: Some(playing),
            ..Default::default()
        };
        state.refresh_current(&files);
        let by_id = files.iter().map(|m| (m.id.as_str(), m)).collect();
        let (previous, next, actions) = state.controls(&files, &by_id, false);
        assert_eq!(actions.next_episode.as_deref(), Some("three"));
        assert!(previous && next);
        assert!(matches!(actions.autoplay, Autoplay::Episode { id, .. } if id == "three"));
        for (action, expected) in [
            (PlaybackAction::Step(1), "three"),
            (PlaybackAction::Step(-1), "one"),
            (PlaybackAction::Follow("three".into()), "three"),
        ] {
            let (mut worker, rows) = state.snapshot(&files);
            assert_eq!(worker.resolve(action, &rows).as_deref(), Some(expected));
        }
        state.queue = true;
        state.ids = vec!["one".into(), "three".into()];
        state.index = None;
        let (_, _, actions) = state.controls(&files, &by_id, false);
        assert_eq!(actions.next_episode.as_deref(), Some("three"));
        assert_eq!(
            state.resolve(PlaybackAction::Step(1), &files).as_deref(),
            Some("one")
        );
    }

    #[test]
    fn countdown_target_removed_from_the_catalog_only_falls_back_for_the_same_playback() {
        let mut files = [
            episode("one", 1),
            episode("two", 2),
            episode("alternate", 2),
            episode("other-one", 1),
            episode("other-two", 2),
        ];
        for item in &mut files[3..] {
            item.series = Some("Other show".into());
        }
        let _root = local_files(&mut files);
        let mut state = Playback {
            current: Some(files[0].clone()),
            ..Default::default()
        };
        let by_id = files.iter().map(|m| (m.id.as_str(), m)).collect();
        let (_, _, actions) = state.controls(&files, &by_id, false);
        let Autoplay::Episode { id, .. } = actions.autoplay else {
            panic!("missing countdown")
        };
        assert_eq!(id, "alternate");
        // A rescan removes the entire row between the offer and the action.
        let mut rescanned = files.to_vec();
        rescanned.remove(2);
        let (mut checked, items) = state.snapshot(&rescanned);
        assert_eq!(
            checked
                .resolve(PlaybackAction::Follow(id.clone()), &items)
                .as_deref(),
            Some("two")
        );

        state.current = Some(files[3].clone());
        let (mut switched, items) = state.snapshot(&rescanned);
        assert_eq!(
            switched.resolve(PlaybackAction::Follow(id.clone()), &items),
            None
        );
        assert_eq!(switched.resolve(PlaybackAction::Follow(id), &files), None);
    }

    #[test]
    fn explicit_queue_skips_a_vanished_row_without_changing_the_episode_target() {
        let mut files = [
            episode("one", 1),
            episode("two", 2),
            movie("gone"),
            movie("after"),
            movie("other"),
        ];
        let _root = local_files(&mut files);
        let mut playback = Playback {
            current: Some(files[0].clone()),
            queue: true,
            index: Some(0),
            ids: vec!["one".into(), "gone".into(), "after".into()],
            ..Default::default()
        };
        let by_id = files.iter().map(|m| (m.id.as_str(), m)).collect();
        playback.controls(&files, &by_id, false);
        assert_eq!(playback.neighbor(1, &by_id), Some(1));
        std::fs::remove_file(&files[2].path).unwrap();
        let (mut state, items) = playback.snapshot(&files);
        assert_eq!(items.len(), 4);
        assert_eq!(
            state.resolve(PlaybackAction::Step(1), &items).as_deref(),
            Some("after")
        );
        assert_eq!(state.index, Some(2));
        let (_, next, actions) = playback.controls(&files, &by_id, false);
        assert!(next && matches!(actions.autoplay, Autoplay::Queue));
        assert_eq!(actions.next_episode.as_deref(), Some("two"));
        std::fs::remove_file(&files[3].path).unwrap();
        let (_, next, actions) = playback.controls(&files, &by_id, false);
        assert!(!next);
        assert!(matches!(actions.autoplay, Autoplay::Episode { id, .. } if id == "two"));
    }

    #[test]
    fn next_after_a_single_episode_ignores_overlapping_releases_unless_queued() {
        let mut double = episode("double", 1);
        double.episode_end = Some(2);
        let mut files = [
            episode("one", 1),
            episode("two", 2),
            episode("three", 3),
            double,
        ];
        let _root = local_files(&mut files);
        let by_id = files.iter().map(|m| (m.id.as_str(), m)).collect();
        for room in [false, true] {
            let mut state = Playback {
                current: Some(files[0].clone()),
                room,
                ..Default::default()
            };
            state.refresh_current(&files);
            let (previous, next, actions) = state.controls(&files, &by_id, room);
            assert!(!previous && next);
            assert_eq!(actions.next_episode.as_deref(), Some("two"));
            assert!(matches!(actions.autoplay, Autoplay::Episode { id, .. } if id == "two"));
            let next = state.neighbor(1, &by_id).unwrap();
            assert_eq!(state.ids[next], "two");
            if room {
                let (previous, next, actions) = state.controls(&files, &by_id, false);
                assert!(!previous && !next && actions.next_episode.is_none());
                assert!(matches!(actions.autoplay, Autoplay::Stop));
            }

            state.queue = true;
            state.ids = vec!["one".into(), "double".into()];
            let (_, next, actions) = state.controls(&files, &by_id, room);
            assert!(next && matches!(actions.autoplay, Autoplay::Queue));
            assert_eq!(actions.next_episode.as_deref(), Some("two"));
            let next = state.neighbor(1, &by_id).unwrap();
            assert_eq!(state.ids[next], "double");
        }
        assert_eq!(siblings(&files[1], &files), ["one", "two", "three"]);
        assert_eq!(siblings(&files[3], &files), ["double", "three"]);
        files[1].available = false;
        assert_eq!(siblings(&files[0], &files), ["one", "three"]);
    }

    #[test]
    fn autoplay_skips_covered_episodes_and_respects_a_manual_version() {
        let mut double = episode("double", 2);
        double.episode_end = Some(3);
        let mut overlapping = episode("later-double", 3);
        overlapping.episode_end = Some(4);
        let mut bonus = episode("extra", 5);
        bonus.is_bonus = true;
        let mut missing = episode("missing", 6);
        missing.available = false;
        let mut files = [
            episode("first", 1),
            episode("second", 2),
            episode("third", 3),
            double,
            episode("fourth", 4),
            bonus,
            missing,
            overlapping,
        ];
        let _root = local_files(&mut files);
        assert_eq!(siblings(&files[0], &files), ["first", "double", "fourth"]);
        assert_eq!(siblings(&files[3], &files), ["first", "double", "fourth"]);
        assert_eq!(siblings(&files[5], &files), ["extra"]);
        let mut variants = [episode("alt", 1), episode("default", 1), episode("next", 2)];
        let _copies = local_files(&mut variants);
        assert_eq!(siblings(&variants[1], &variants), ["default", "next"]);
    }

    #[test]
    fn season_queue_is_distinct_from_the_whole_show_and_skips_ambiguous_numbers() {
        let mut second = episode("season2", 1);
        second.season = Some(2);
        let mut unknown = episode("conflict", 3);
        unknown.numbering_conflict = Some("uncertain".into());
        let mut items = [episode("first", 1), episode("second", 2), second, unknown];
        let _root = local_files(&mut items);
        assert_eq!(siblings(&items[0], &items), ["first", "second", "season2"]);
        let Some(QueueSelection::Season { name, ids }) = season_queue(&items[0], &items) else {
            panic!("missing season")
        };
        assert_eq!(name, "Test · Season 1");
        assert_eq!(ids, ["first", "second"]);
        assert_eq!(siblings(&items[3], &items), ["conflict"]);
    }
    #[test]
    fn random_rounds_and_loop_all_start_with_regular_episodes_except_in_saved_queues() {
        let mut special = episode("special", 1);
        special.season = Some(0);
        let mut later = episode("later", 1);
        later.season = Some(2);
        let mut items = [special, episode("first", 1), later];
        let _root = local_files(&mut items);
        let by_id = items.iter().map(|m| (m.id.as_str(), m)).collect();
        let mut state = Playback {
            ids: items.iter().map(|m| m.id.clone()).collect(),
            current: Some(items[1].clone()),
            index: Some(1),
            shuffle: true,
            ..Default::default()
        };
        assert_eq!(state.neighbor(1, &by_id), Some(2));
        state.current = Some(items[2].clone());
        state.index = Some(2);
        assert_eq!(state.neighbor(-1, &by_id), Some(1));
        assert_eq!(state.neighbor(1, &by_id), None);
        state.loop_all = true;
        assert_eq!(state.neighbor(1, &by_id), Some(1));
        state.shuffle = false;
        assert_eq!(state.neighbor(1, &by_id), Some(1));
        state.queue = true;
        assert_eq!(state.neighbor(1, &by_id), Some(0));
        state.ids = vec!["later".into()];
        state.index = Some(0);
        assert_eq!(state.neighbor(1, &by_id), None);
        assert_eq!(state.neighbor(-1, &by_id), None);
    }
}
