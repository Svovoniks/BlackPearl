use super::*;
use crate::queues;

#[derive(Default)]
pub(super) struct Playback {
    pub ids: Vec<String>,
    pub index: Option<usize>,
    pub queue: bool,
    pub current: Option<MediaItem>,
    pub pending: Option<String>,
    pub title: Option<String>,
    pub room: bool,
    shuffle: bool,
    loop_all: bool,
    pub(super) order: ShuffleOrder,
    last_save: Option<Instant>,
    position: Option<(i64, i64)>,
}

fn playable(item: &MediaItem) -> bool {
    item.available && !item.is_virtual && !item.path.is_empty()
}

fn siblings(item: &MediaItem, items: &[MediaItem]) -> Vec<String> {
    if item.series.is_none() || item.is_extra || item.is_bonus {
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
                    Ok(m) => {
                        let id = m.id.clone();
                        // A file opened from a different drive can match a saved
                        // item by name. Play the supplied path, preserving its id.
                        if let Some(item) = s.items.iter_mut().find(|item| item.id == id) {
                            *item = m;
                        } else {
                            s.items.push(m);
                        }
                        s.play_item(&id, false, window, cx);
                    }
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
        let Some(m) = self.item(id).cloned() else {
            return;
        };
        let ids = siblings(&m, &self.items);
        self.playback.index = ids.iter().position(|i| i == id);
        self.playback.ids = ids;
        self.playback.queue = false;
        self.playback.order.reset();
        self.start_local(m, restart, window, cx);
    }

    pub(super) fn play_list(
        &mut self,
        ids: Vec<String>,
        index: usize,
        queue: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((index, item)) = ids.iter().enumerate().skip(index).find_map(|(i, id)| {
            self.item(id)
                .filter(|m| playable(m))
                .cloned()
                .map(|m| (i, m))
        }) else {
            self.status = "None of these videos are available.".into();
            cx.notify();
            return;
        };
        self.playback.ids = ids;
        self.playback.index = Some(index);
        self.playback.queue = queue;
        self.playback.order.reset();
        self.start_local(item, false, window, cx);
    }

    pub(super) fn start_local(
        &mut self,
        item: MediaItem,
        restart: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !playable(&item) {
            self.status = "This file is unavailable. Reconnect its drive and rescan.".into();
            cx.notify();
            return;
        }
        let start = if restart { 0 } else { item.position_ms };
        if self.rooms.read(cx).connected() && !item.is_music() {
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
        self.playback.position = None;
        self.playback.last_save = None;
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

    fn neighbor(&mut self, direction: i32) -> Option<usize> {
        let state = &mut self.playback;
        let available = |id: &str| self.items.iter().any(|m| m.id == id && playable(m));
        if state.shuffle
            && let Some(item) = &state.current
        {
            let scope = if state.queue { "queue" } else { "show" };
            let id = if direction == 1 {
                state
                    .order
                    .next(scope, &item.id, &state.ids, state.loop_all, available)
            } else {
                state.order.previous(scope, &item.id, &state.ids, available)
            }?;
            return state.ids.iter().position(|s| s == &id);
        }
        queues::step(&state.ids, state.index, direction, available).or_else(|| {
            if !state.loop_all {
                return None;
            }
            if direction == 1 {
                queues::step(&state.ids, None, 1, available)
            } else {
                queues::step(&state.ids, Some(state.ids.len()), -1, available)
            }
        })
    }

    pub(super) fn update_controls(&mut self, cx: &mut Context<Self>) {
        let room = self.playback.room;
        let control = !room || self.rooms.read(cx).can_control();
        let host = room && self.rooms.read(cx).is_host();
        let can_step = !room || self.rooms.read(cx).streaming();
        let previous = can_step && self.neighbor(-1).is_some();
        let next = if can_step { self.neighbor(1) } else { None };
        let upcoming = next
            .and_then(|i| self.item(&self.playback.ids[i]))
            .map(|m| {
                (
                    m.shown_title().to_owned(),
                    m.episode_display_title(),
                    m.artwork().map(PathBuf::from),
                )
            });
        let state = &self.playback;
        let rows: Vec<(String, bool)> = state
            .ids
            .iter()
            .map(|id| {
                self.item(id)
                    .map(|m| (m.queue_title(), playable(m)))
                    .unwrap_or_else(|| ("Unavailable".into(), false))
            })
            .collect();
        let section = if state.queue {
            "Queue".to_string()
        } else {
            state
                .current
                .as_ref()
                .and_then(|m| m.season)
                .map(|n| format!("Season {n}"))
                .unwrap_or_default()
        };
        let detail = if let Some(index) = state.index {
            format!("{section}  {} / {}", index + 1, state.ids.len())
        } else {
            section
        };
        if host {
            let titles = rows.iter().map(|(title, _)| title.clone()).collect();
            self.rooms.update(cx, |r, cx| r.publish_queue(titles, cx));
        }
        self.player.update(cx, |p, cx| {
            p.set_queue(rows, detail, state.index, state.queue, cx);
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
        let (members, voice, muted, shared) = (
            room.members(),
            room.in_voice(),
            room.muted(),
            room.shared_controls_enabled(),
        );
        let (control, host) = (room.can_control(), room.is_host());
        let (audio, subtitles) = room.tracks();
        let (assets, active) = (room.subtitle_assets(), room.subtitle_asset());
        let tracks_enabled = room.can_change_tracks();
        let (quality, choices) = (room.quality(), room.quality_choices());
        let queue = (!host).then(|| {
            room.queue_titles()
                .iter()
                .map(|title| (title.clone(), false))
                .collect()
        });
        self.player.update(cx, |p, cx| {
            p.set_room_permissions(control, host, cx);
            p.set_room_status(members, voice, muted, shared, cx);
            p.set_room_tracks(audio, subtitles, tracks_enabled, assets, active, cx);
            p.set_room_quality(quality, choices, cx);
            if let Some(rows) = queue {
                p.set_queue(rows, "Queue".to_owned(), None, true, cx);
            }
        });
    }

    fn advance(&mut self, direction: i32, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.playback.room && !self.rooms.read(cx).streaming() {
            return false;
        }
        let Some(index) = self.neighbor(direction) else {
            return false;
        };
        let Some(item) = self.item(&self.playback.ids[index]).cloned() else {
            return false;
        };
        if self.playback.shuffle && direction < 0 {
            self.playback.order.going_back(&item.id);
        }
        self.playback.index = Some(index);
        self.start_local(item, true, window, cx);
        true
    }

    pub(super) fn save_playback(&mut self, ended: bool, cx: &mut Context<Self>) {
        // Progress events are throttled. Read through to the decoder when the
        // user seeks while paused and immediately closes the window.
        if self.playback.position.is_none() && !ended {
            return;
        }
        let player = self.player.read(cx);
        let (position, duration) = (player.position_ms(), player.duration_ms());
        let Some(current) = self.playback.current.as_ref().filter(|m| !m.is_music()) else {
            return;
        };
        match self
            .library
            .save_progress(&current.id, position, duration, ended)
        {
            Ok(()) => {
                self.playback.last_save = Some(Instant::now());
                if let Some(m) = self.items.iter_mut().find(|m| m.id == current.id) {
                    m.position_ms = if ended { 0 } else { position };
                    m.watched |= ended;
                }
                if ended {
                    self.playback.position = None;
                }
            }
            Err(e) => self.status = format!("Could not save playback progress. {e}"),
        }
    }

    pub(super) fn finished(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_playback(false, cx);
        self.player.update(cx, |p, cx| p.stop(cx));
        let pending = self.playback.pending.take();
        self.playback = Playback {
            pending,
            ..Default::default()
        };
        self.queues
            .update(cx, |q, cx| q.set_playing(None, None, cx));
        self.return_from_player(window, cx);
        self.reload(false, None, window, cx);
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
            Ended => {
                self.save_playback(true, cx);
                if !self.advance(1, window, cx) {
                    self.finished(window, cx);
                }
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
                    self.start_local(m, false, window, cx);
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
                let changed = self.playback.position != Some((*position_ms, *duration_ms));
                self.playback.position = Some((*position_ms, *duration_ms));
                if changed
                    && (*paused
                        || self
                            .playback
                            .last_save
                            .is_none_or(|t| t.elapsed() >= Duration::from_secs(5)))
                {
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
            } => {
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
                    self.player.update(cx, |p, cx| p.stop(cx));
                    self.finished(window, cx);
                }
            }
        }
        if self.rooms.read(cx).connected()
            && let Some(id) = self.playback.pending.take()
        {
            self.play_item(&id, false, window, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{MediaItem, siblings};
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
}
