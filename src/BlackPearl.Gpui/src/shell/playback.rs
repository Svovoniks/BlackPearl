use super::*;
use crate::{
    library::store::PlaybackProgress,
    player::{QueueData, QueueRequest, QueueRow},
    queues::{self, QueueSelection},
};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Destination {
    Local,
    Room,
}

// A library action is local unless the user explicitly requested sharing.
// A saved queue follows the active session, like Next in the player.
enum Selection {
    Local(String, bool),
    Opened(Box<MediaItem>),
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

#[derive(Default)]
pub(super) struct Playback {
    pub ids: Vec<String>,
    pub index: Option<usize>,
    pub queue: bool,
    pub current: Option<MediaItem>,
    pub title: Option<String>,
    pub room: bool,
    shuffle: bool,
    loop_all: bool,
    pub(super) order: ShuffleOrder,
    progress: PlaybackProgress,
}

fn playable(item: &MediaItem) -> bool {
    item.available && !item.is_virtual && !item.path.is_empty()
}

fn siblings(item: &MediaItem, items: &[MediaItem]) -> Vec<String> {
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
            playable(m)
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
    // Use the same version preference and multi-episode coverage as the
    // series page. An explicitly opened alternate version wins its own slot.
    crate::browse::catalog::preferred_for_playback(items, &members, Some(&item.id))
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
    let ids = siblings(item, items)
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
    fn destination(&self) -> Destination {
        if self.room {
            Destination::Room
        } else {
            Destination::Local
        }
    }

    fn neighbor(&mut self, direction: i32, by_id: &HashMap<&str, &MediaItem>) -> Option<usize> {
        let available = |id: &str| by_id.get(id).is_some_and(|m| playable(m));
        let regular = |id: &str| available(id) && (self.queue || by_id[id].season != Some(0));
        if self.shuffle
            && let Some(item) = &self.current
        {
            let scope = if self.queue { "queue" } else { "show" };
            // Specials remain selectable in the episode list. A random round
            // uses regular episodes from all seasons whenever any are available.
            let have_regular = !self.queue && self.ids.iter().any(|id| regular(id));
            let eligible = |id: &str| {
                if have_regular {
                    regular(id)
                } else {
                    available(id)
                }
            };
            let id = if direction == 1 {
                self.order
                    .next(scope, &item.id, &self.ids, self.loop_all, eligible)
            } else {
                self.order.previous(scope, &item.id, &self.ids, eligible)
            }?;
            return self.ids.iter().position(|s| s == &id);
        }
        queues::step(&self.ids, self.index, direction, available).or_else(|| {
            if !self.loop_all {
                return None;
            }
            let start = if direction > 0 {
                None
            } else {
                Some(self.ids.len())
            };
            // Loop all with a single video replays immediately. It must not
            // offer itself on an up-next card or enable a redundant Next.
            queues::step(&self.ids, start, direction, regular)
                .or_else(|| queues::step(&self.ids, start, direction, available))
                .filter(|&i| Some(i) != self.index)
        })
    }
}

impl Shell {
    pub(super) fn item(&self, id: &str) -> Option<&MediaItem> {
        self.items.iter().find(|m| m.id == id)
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
        let load = cx
            .background_executor()
            .spawn(async move { db.resolve_opened(&path) });
        cx.spawn_in(window, async move |this, cx| {
            let item = load.await;
            let _ = this.update_in(cx, |s, window, cx| {
                match item {
                    Ok(m) => s.request_play(Selection::Opened(Box::new(m)), window, cx),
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
            Destination::Local if room.warn_before_leaving() => window.prompt(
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
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(0) = prompt.await {
                let _ = this.update_in(cx, |s, window, cx| {
                    // Never apply an answer to another room or a later connection.
                    if session.is_some() && s.rooms.read(cx).session_id() == session.as_deref() {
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
            Selection::Opened(item) => {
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
        if destination == Destination::Local
            && (self.rooms.read(cx).connected() || self.rooms.read(cx).joining())
        {
            self.rooms.update(cx, |r, cx| r.leave(cx));
        }
        if let Some((ids, index, queue)) = list {
            self.playback.ids = ids;
            self.playback.index = Some(index);
            self.playback.queue = queue;
        } else {
            self.playback.ids = siblings(&m, &self.items);
            self.playback.index = self.playback.ids.iter().position(|i| i == &id);
            self.playback.queue = false;
        }
        self.playback.order.reset();
        self.start_item(m, restart, destination, window, cx);
    }

    pub(super) fn start_phone_item(
        &mut self,
        item: MediaItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_item(item, false, Destination::Local, window, cx);
    }

    fn start_item(
        &mut self,
        item: MediaItem,
        restart: bool,
        destination: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !playable(&item) {
            self.status = "This file is unavailable. Reconnect its drive and rescan.".into();
            cx.notify();
            return;
        }
        let start = if restart { 0 } else { item.position_ms };
        if destination == Destination::Room {
            self.rooms.update(cx, |r, cx| {
                r.start_video(item.path.clone(), item.queue_title(), start, cx)
            });
        } else {
            self.start_player(
                item.path.clone(),
                item.queue_title(),
                start,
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
        start: i64,
        item: Option<MediaItem>,
        room: bool,
        playing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_playback(false, cx);
        self.playback.current = item;
        self.playback.room = room;
        self.playback.title = Some(title.clone());
        self.playback.progress = PlaybackProgress::default();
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

    pub(super) fn update_controls(&mut self, cx: &mut Context<Self>) {
        let room = self.playback.room;
        let control = !room || self.rooms.read(cx).can_control();
        let host = room && self.rooms.read(cx).is_host();
        let can_step = !room || self.rooms.read(cx).streaming();
        let by_id: HashMap<_, _> = self.items.iter().map(|m| (m.id.as_str(), m)).collect();
        let previous = can_step && self.playback.neighbor(-1, &by_id).is_some();
        let next = if can_step {
            self.playback.neighbor(1, &by_id)
        } else {
            None
        };
        let upcoming = next
            .and_then(|i| self.item(&self.playback.ids[i]))
            .map(|m| {
                (
                    m.shown_title().to_owned(),
                    if let Some(season) = m.season {
                        format!("Season {season} · {}", m.episode_display_title())
                    } else {
                        m.episode_display_title()
                    },
                    m.artwork().map(PathBuf::from),
                )
            });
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
        let current = state
            .index
            .filter(|&i| state.ids.get(i) == state.current.as_ref().map(|m| &m.id));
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
            p.set_playback_context(previous, next.is_some(), room, cx);
            p.set_room_permissions(control, host, cx);
            p.set_up_next(upcoming, cx);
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

    fn advance(&mut self, direction: i32, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.playback.room && !self.rooms.read(cx).streaming() {
            return false;
        }
        let by_id: HashMap<_, _> = self.items.iter().map(|m| (m.id.as_str(), m)).collect();
        let Some(index) = self.playback.neighbor(direction, &by_id) else {
            return false;
        };
        let Some(item) = self.item(&self.playback.ids[index]).cloned() else {
            return false;
        };
        if self.playback.shuffle && direction < 0 {
            self.playback.order.going_back(&item.id);
        }
        self.playback.index = Some(index);
        self.start_item(item, true, self.playback.destination(), window, cx);
        true
    }

    pub(super) fn save_playback(&mut self, ended: bool, cx: &mut Context<Self>) {
        // Progress events are throttled. Read through to the decoder when the
        // user seeks while paused and immediately closes the window.
        let Some(current) = self.playback.current.as_ref().filter(|m| !m.is_music()) else {
            return;
        };
        let player = self.player.read(cx);
        match self.playback.progress.save(
            &self.library,
            current,
            player.position_ms(),
            player.duration_ms(),
            player.paused(),
            ended,
        ) {
            Ok(Some(point)) => {
                if let Some(m) = self.items.iter_mut().find(|m| m.id == current.id) {
                    m.position_ms = point.position_ms;
                    m.watched = point.watched;
                    m.last_played = point.last_played;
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
                let (ids, index) = if off {
                    let ids = siblings(playing, &self.items);
                    let index = ids.iter().position(|id| id == &playing.id);
                    (ids, index)
                } else {
                    (ids, index)
                };
                let state = &mut self.playback;
                state.queue = !off;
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
            Ended => {
                self.advance(1, window, cx);
            }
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
                    self.start_item(m, false, self.playback.destination(), window, cx);
                }
            }
            Previous | Next => {
                self.advance(if matches!(event, Next) { 1 } else { -1 }, window, cx);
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
                if self.playback.progress.report(*position_ms, *paused) {
                    self.save_playback(false, cx);
                }
                return;
            }
            Error(e) => self.status = e.clone(),
            Shuffle(value) => {
                self.playback.shuffle = *value;
                self.playback.order.reset();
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
                .update(cx, |r, cx| r.select_tracks(*audio, *subtitles, cx)),
            SubtitleAsset(id) => self
                .rooms
                .update(cx, |r, cx| r.select_subtitle_asset(id.clone(), cx)),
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
                }
                self.start_player(
                    source.clone(),
                    title.clone(),
                    *position_ms,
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
        Destination, MediaItem, Playback, QueueSelection, Selection, season_queue, siblings,
    };

    #[test]
    fn only_explicit_sharing_or_active_room_queues_can_start_streams() {
        let id = String::from("film");
        for action in [
            Selection::Local(id.clone(), false),
            Selection::Local(id.clone(), true),
            Selection::Opened(Box::new(episode(&id, 1))),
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
    fn shared_album_advances_in_track_order_and_stays_in_room() {
        let tracks = [2, 1, 3].map(|n| MediaItem {
            kind: "Music".into(),
            series: Some("Test album".into()),
            artist: Some("Test artist".into()),
            ..episode(&n.to_string(), n)
        });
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

    #[test]
    fn autoplay_skips_covered_episodes_and_respects_a_manual_version() {
        let mut double = episode("double", 2);
        double.episode_end = Some(3);
        let mut bonus = episode("extra", 5);
        bonus.is_bonus = true;
        let mut missing = episode("missing", 6);
        missing.available = false;
        let files = [
            episode("first", 1),
            episode("second", 2),
            episode("third", 3),
            double,
            episode("fourth", 4),
            bonus,
            missing,
        ];
        assert_eq!(siblings(&files[0], &files), ["first", "double", "fourth"]);
        assert_eq!(siblings(&files[3], &files), ["first", "double", "fourth"]);
        assert_eq!(siblings(&files[5], &files), ["extra"]);
        let variants = [episode("alt", 1), episode("default", 1), episode("next", 2)];
        assert_eq!(siblings(&variants[1], &variants), ["default", "next"]);
    }

    #[test]
    fn season_queue_is_distinct_from_the_whole_show_and_skips_ambiguous_numbers() {
        let mut second = episode("season2", 1);
        second.season = Some(2);
        let mut unknown = episode("conflict", 3);
        unknown.numbering_conflict = Some("uncertain".into());
        let items = [episode("first", 1), episode("second", 2), second, unknown];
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
        let items = [special, episode("first", 1), later];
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
