//! Watch rooms. The entity lives as long as the shell so leaving this page
//! does not tear down an active stream or its voice devices.
mod cache;
mod catalog;
mod conversion;
mod guest;
mod media;
pub(crate) use media::SwitchLead;
mod notices;
mod peer;
mod protocol;
mod queues;
mod session;
mod ui;
pub(crate) mod voice;

use crate::{
    input::{InputEvent, TextInput},
    library::Library,
    theme::Theme,
};
use gpui::{prelude::*, *};
use protocol::*;
use session::{Command, Entry, Presence, Update};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub enum RoomEvent {
    BrowseLibrary,
    Share(String),
    OpenPlayer,
    Play {
        source: String,
        title: String,
        position_ms: i64,
        playing: bool,
        prepared: Option<SwitchLead>,
    },
    Sync {
        position_ms: i64,
        playing: bool,
        seek: bool,
    },
    Stop,
    AddToHostQueue(String),
    QueueRefused(String),
    Status(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Prompt {
    Join,
    Create,
    Rename,
}

#[derive(Default)]
struct Details {
    members: Vec<Member>,
    last: Option<LastSession>,
    controls: bool,
    share: bool,
}

pub struct Rooms {
    library: Library,
    theme: Theme,
    saved: Vec<Saved>,
    selected: usize,
    details: HashMap<String, Details>,
    presence: HashMap<String, Presence>,
    presence_task: Option<Task<()>>,
    prompt: Option<Prompt>,
    input: Entity<TextInput>,
    error: Option<String>,
    task: Option<Task<()>>,
    sender: Option<tokio::sync::mpsc::Sender<Command>>,
    joined: Option<Welcome>,
    active: Option<String>,
    roster: Snapshot,
    state: Snapshot,
    voice_control: voice::Control,
    voice_active: bool,
    muted: bool,
    voice_pending: bool,
    voice_joining: bool,
    last_saved: Instant,
    local_item: Option<String>,
    pending_share: PendingShare,
    resume: Option<String>,
    sharing: std::collections::HashSet<String>,
    browser: Option<catalog::Visitor>,
    viewing: Option<String>,
    page: Option<catalog::Page>,
    location: catalog::Browse,
    request: i64,
    catalog_task: Option<Task<()>>,
    catalog_input: Entity<TextInput>,
    catalog_search: Option<Task<()>>,
    guest: guest::Guest,
    host_queues: Option<serde_json::Value>,
    queue_edits: Vec<(String, String, serde_json::Value)>,
    assets: Vec<(String, String, String)>,
    quality: &'static str,
    class_height: u32,
    quality_notice: Option<String>,
    quality_failed: bool,
    rate: Option<(String, i64)>,
    guest_rate: Option<i64>,
    offer: conversion::Offer,
    player_ready: bool,
    playing_converted: bool,
    duration_ms: i64,
    notices: notices::Notices,
    buffer: Option<std::sync::Arc<cache::Progress>>,
    resume_task: Option<Task<()>>,
    seek_task: Option<Task<()>>,
}

impl EventEmitter<RoomEvent> for Rooms {}

#[derive(Default)]
enum PendingShare {
    #[default]
    None,
    Choosing(String),
    Joining(String),
}

impl PendingShare {
    fn cancel(&mut self) {
        *self = Self::None;
    }
    fn begin_join(&mut self) -> Self {
        match std::mem::take(self) {
            Self::Choosing(id) => Self::Joining(id),
            _ => Self::None,
        }
    }
    fn take_joined(&mut self) -> Option<String> {
        match std::mem::take(self) {
            Self::Joining(id) => Some(id),
            _ => None,
        }
    }
}

// A joining guest may have the membership list but no stream snapshot yet.
// An unknown stream is never implicit permission to replace it.
fn takeover_warning(streaming: bool, state: &Snapshot) -> bool {
    !streaming
        && (state.host().is_none()
            || (state.media.is_some()
                && !state
                    .playback
                    .as_ref()
                    .and_then(|p| p.stop.as_ref())
                    .is_some_and(|stop| stop["reason"] == "ended")))
}

fn quality_id(id: &str) -> &'static str {
    match id {
        "1080p" => "1080p",
        "720p" => "720p",
        "480p" => "480p",
        _ => "original",
    }
}

impl Rooms {
    pub fn new(
        library: Library,
        theme: Theme,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| TextInput::new("Room name or invitation", theme, cx));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Escape => {
                this.pending_share.cancel();
                this.prompt = None;
                this.error = None;
                cx.notify();
            }
            InputEvent::Submit => this.submit(cx),
            InputEvent::Changed(_) => {
                this.error = None;
                cx.notify();
            }
        })
        .detach();
        let catalog_input = cx.new(|cx| TextInput::new("Search shared library", theme, cx));
        cx.subscribe(&catalog_input, |this, _, event: &InputEvent, cx| {
            if this.viewing.is_none() {
                return;
            }
            match event {
                InputEvent::Escape => this.guest_back(cx),
                InputEvent::Submit => this.search_catalog(cx),
                InputEvent::Changed(_) => {
                    this.catalog_search = Some(cx.spawn(async move |view, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(200))
                            .await;
                        let _ = view.update(cx, |this, cx| this.search_catalog(cx));
                    }));
                }
            }
        })
        .detach();
        let raw = library
            .setting("rooms")
            .ok()
            .flatten()
            .unwrap_or_else(|| "[]".into());
        let (saved, error) = match serde_json::from_str::<Vec<Saved>>(&raw) {
            Ok(list) => (list, None),
            Err(_) => (vec![], Some("Could not read saved rooms.".into())),
        };
        let details = saved
            .iter()
            .map(|room| (room.id.clone(), Self::load(&library, room)))
            .collect();
        let quality = quality_id(
            library
                .setting("streamQuality")
                .ok()
                .flatten()
                .as_deref()
                .unwrap_or_default(),
        );
        Self {
            quality,
            class_height: u32::MAX,
            quality_notice: None,
            quality_failed: false,
            rate: None,
            guest_rate: None,
            offer: Default::default(),
            library,
            theme,
            saved,
            selected: 0,
            details,
            presence: HashMap::new(),
            presence_task: None,
            prompt: None,
            input,
            error,
            task: None,
            sender: None,
            joined: None,
            active: None,
            roster: Snapshot::default(),
            state: Snapshot::default(),
            voice_control: Default::default(),
            voice_active: false,
            muted: false,
            voice_pending: false,
            voice_joining: false,
            last_saved: Instant::now(),
            local_item: None,
            pending_share: PendingShare::None,
            resume: None,
            sharing: Default::default(),
            browser: None,
            viewing: None,
            page: None,
            location: Default::default(),
            request: 0,
            catalog_task: None,
            catalog_input,
            catalog_search: None,
            guest: guest::Guest::new(cx),
            host_queues: None,
            queue_edits: vec![],
            assets: vec![],
            player_ready: false,
            playing_converted: false,
            duration_ms: 0,
            notices: Default::default(),
            buffer: None,
            resume_task: None,
            seek_task: None,
        }
    }
    fn load(library: &Library, room: &Saved) -> Details {
        let get = |key: &str| library.setting(&room.key(key)).ok().flatten();
        Details {
            members: get("members")
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
            last: get("session").and_then(|s| serde_json::from_str(&s).ok()),
            share: get("libraryBrowsing").as_deref() == Some("true"),
            controls: get("sharedControls").as_deref() != Some("false"),
        }
    }
    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.input.update(cx, |i, cx| i.set_theme(theme, cx));
        self.catalog_input
            .update(cx, |i, cx| i.set_theme(theme, cx));
        cx.notify();
    }
    fn setting(&self, key: &str) -> String {
        self.library.setting(key).ok().flatten().unwrap_or_default()
    }
    fn write(&mut self, key: &str, value: &str) {
        if self.library.set_setting(key, value).is_err() {
            self.error = Some("Could not save room settings.".into());
        }
    }
    fn address(&self) -> String {
        let address = self.setting("server");
        match address.trim() {
            ""
            | "https://watchroom-rooms.svovoniks.chatgpt.site"
            | "https://31-76-63-229.sslip.io" => "https://backrooms.svovolabs.com".into(),
            s => s.into(),
        }
    }
    fn saved_room(&self) -> Option<&Saved> {
        self.saved.get(self.selected)
    }
    fn live_room(&self) -> Option<&Saved> {
        self.saved
            .iter()
            .find(|s| Some(&s.id) == self.active.as_ref())
    }
    fn live(&self, room: &Saved) -> bool {
        self.active.as_ref() == Some(&room.id)
    }
    fn save(&mut self) {
        if let Ok(data) = serde_json::to_string(&self.saved) {
            self.write("rooms", &data);
        }
    }
    fn report(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        self.error = Some(text.clone());
        cx.emit(RoomEvent::Status(text));
        cx.notify();
    }
    fn send(&mut self, cmd: Command, cx: &mut Context<Self>) {
        let queue_edit = matches!(cmd, Command::Queues(queues::Request::Edit(..)));
        if !self
            .sender
            .as_ref()
            .is_some_and(|s| s.try_send(cmd).is_ok())
        {
            let reason = "The room connection is busy or closed.";
            if queue_edit {
                cx.emit(RoomEvent::QueueRefused(reason.into()));
            } else {
                self.report(reason, cx);
            }
        }
    }
    pub(crate) fn guest_title(&self) -> Option<String> {
        let id = self.viewing.as_deref()?;
        Some(self.roster.people.iter().find(|p| p.id == id).map_or_else(
            || "Shared library".to_string(),
            |p| format!("{}’s library", p.name),
        ))
    }
    pub fn connected(&self) -> bool {
        self.joined.is_some()
    }
    pub fn session_id(&self) -> Option<&str> {
        self.joined.as_ref().map(|w| w.peer.as_str())
    }
    pub fn joining(&self) -> bool {
        self.sender.is_some() && !self.connected()
    }
    pub fn share_after_join(&mut self, id: String) {
        self.pending_share = if self.joining() {
            PendingShare::Joining(id)
        } else {
            PendingShare::Choosing(id)
        };
    }
    pub fn warn_before_leaving(&self) -> bool {
        self.connected() && self.roster.people.len() != 1
    }
    pub fn warn_before_replacing(&self) -> bool {
        takeover_warning(self.streaming(), &self.state)
    }
    pub fn streaming(&self) -> bool {
        self.joined.as_ref().is_some_and(|w| w.host)
    }
    pub fn members(&self) -> Vec<String> {
        self.roster.people.iter().map(|p| p.name.clone()).collect()
    }
    pub fn shared_controls_enabled(&self) -> bool {
        self.state.shared_controls
    }
    pub fn is_host(&self) -> bool {
        self.streaming()
    }
    pub fn can_control(&self) -> bool {
        !self.connected() || self.streaming() || self.state.shared_controls
    }
    pub fn quality(&self) -> &'static str {
        if self.streaming() && self.quality_failed {
            return "original";
        }
        if self.streaming() {
            if self.quality_choices().contains(&self.quality) {
                self.quality
            } else {
                self.quality_choices().get(1).copied().unwrap_or("original")
            }
        } else {
            self.state
                .stream
                .as_ref()
                .map_or("original", |s| quality_id(&s.quality))
        }
    }
    pub fn quality_choices(&self) -> Vec<&'static str> {
        let mut ids = vec!["original"];
        if self.state.media.as_ref().is_some_and(Media::audio_only) {
            return ids;
        }
        if self.streaming() {
            for (id, h) in [("1080p", 1080), ("720p", 720), ("480p", 480)] {
                if self.class_height.max(480) >= h - 8 {
                    ids.push(id);
                }
            }
        } else if let Some(stream) = &self.state.stream {
            ids.push(quality_id(&stream.quality));
        }
        ids
    }
    pub fn quality_offer(&self) -> Option<(&'static str, String)> {
        if !self.streaming() {
            return None;
        }
        self.offer.shown.clone()
    }
    pub fn answer_quality(&mut self, switch: bool, cx: &mut Context<Self>) {
        if let Some(target) = self.offer.answer() {
            if switch {
                self.set_quality(target, cx);
            }
            cx.notify();
        }
    }
    pub fn set_quality(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.streaming() || !self.quality_choices().contains(&id) {
            return;
        }
        self.offer.answer();
        self.quality = quality_id(id);
        self.quality_notice = None;
        self.quality_failed = false;
        self.write("streamQuality", id);
        self.send(Command::Quality(self.quality), cx);
        cx.notify();
    }
    pub fn converted(&self) -> bool {
        // A stream offer can precede the actual decoder switch by several
        // seconds, or be skipped entirely near the end of the file.
        !self.streaming() && self.playing_converted
    }
    pub fn can_change_tracks(&self) -> bool {
        self.can_control() && !self.converted() && (!self.connected() || self.state.media.is_some())
    }
    pub fn tracks(&self) -> (Option<i32>, Option<i32>) {
        if self.converted() {
            return (None, None);
        }
        let Some(t) = &self.state.tracks else {
            return (None, None);
        };
        (
            t.audio.as_ref().map(|t| t.index),
            t.subtitles
                .as_ref()
                .filter(|t| t.asset_id.is_none())
                .map(|t| t.index),
        )
    }
    pub fn subtitle_assets(&self) -> Vec<(String, String, String)> {
        if self.converted() {
            vec![]
        } else {
            self.assets.clone()
        }
    }
    pub fn subtitle_asset(&self) -> Option<String> {
        if self.converted() {
            return None;
        }
        self.state
            .tracks
            .as_ref()?
            .subtitles
            .as_ref()?
            .asset_id
            .clone()
    }
    pub fn select_tracks(
        &mut self,
        audio: Option<i32>,
        subtitles: Option<crate::player::SubtitleSelection>,
        cx: &mut Context<Self>,
    ) {
        use crate::player::SubtitleSelection;
        let embedded = |index| Track {
            index,
            asset_id: None,
        };
        let subtitles = subtitles.map(|choice| match choice {
            SubtitleSelection::Embedded(index) => embedded(index),
            SubtitleSelection::Asset(id) => Track {
                index: 0,
                asset_id: Some(id),
            },
        });
        self.change_tracks(audio.map(embedded), subtitles, cx);
    }
    fn change_tracks(
        &mut self,
        audio: Option<Track>,
        subtitles: Option<Track>,
        cx: &mut Context<Self>,
    ) {
        if !self.can_change_tracks() || (audio.is_none() && subtitles.is_none()) {
            return;
        }
        if let Some(media) = &self.state.media {
            let tracks = Tracks {
                media_id: media.id.clone(),
                audio,
                subtitles,
                revision: 0,
            };
            if tracks.valid(media) {
                self.send(Command::Send(Wire::new("tracks").with(&tracks)), cx);
            }
        }
    }
    pub fn add_subtitle(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        if self.streaming()
            && let Some(media) = &self.state.media
        {
            self.send(Command::Subtitle(media.id.clone(), path), cx);
        } else {
            self.report("Only the person streaming can add a subtitle file.", cx);
        }
    }
    pub fn in_voice(&self) -> bool {
        self.voice_active
    }
    pub fn muted(&self) -> bool {
        self.muted
    }
    pub fn start_video(
        &mut self,
        path: String,
        title: String,
        position_ms: i64,
        cx: &mut Context<Self>,
    ) {
        self.send(Command::Start(path, title, position_ms), cx);
    }
    pub fn playback(
        &mut self,
        playing: bool,
        position_ms: i64,
        seek: bool,
        cx: &mut Context<Self>,
    ) {
        self.send_playback(playing, position_ms, seek, false, cx);
    }
    pub fn playback_ended(&mut self, position_ms: i64, cx: &mut Context<Self>) {
        if self.streaming() {
            self.send_playback(false, position_ms, false, true, cx);
        }
    }
    fn send_playback(
        &mut self,
        playing: bool,
        position_ms: i64,
        seek: bool,
        ended: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(media) = self.state.media.as_ref() else {
            return;
        };
        let requested = Playback {
            media_id: media.id.clone(),
            playing,
            position_ms: position_ms.clamp(0, MAX_TIME),
            seek,
            stop: ended.then(|| serde_json::json!({"reason":"ended"})),
            command_id: Some(Uuid::new_v4().simple().to_string()),
            ..Default::default()
        };
        self.send(Command::Send(Wire::new("playback").with(&requested)), cx);
    }
    pub fn browse_shared(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self
            .roster
            .host()
            .filter(|host| self.sharing.contains(*host))
            .map(str::to_owned)
        else {
            self.report("The streamer isn't sharing their library.", cx);
            return;
        };
        if self.viewing.as_ref() != Some(&host) {
            self.close_catalog(cx);
            self.browse_catalog(
                host,
                catalog::Browse {
                    home: true,
                    ..Default::default()
                },
                cx,
            );
        }
    }
    pub fn buffered_until_ms(&self, position_ms: i64, duration_ms: i64) -> Option<i64> {
        self.buffer.as_ref()?.until_ms(position_ms, duration_ms)
    }
    pub fn set_duration(&mut self, duration_ms: i64) {
        if (1..=MAX_TIME).contains(&duration_ms) && self.state.media.is_some() {
            self.duration_ms = duration_ms;
            if let Some(buffer) = &self.buffer {
                buffer.set_player(self.player_ready, duration_ms);
            }
        }
    }
    pub fn ready(&mut self, ready: bool, cx: &mut Context<Self>) {
        self.player_ready = ready;
        if let Some(buffer) = &self.buffer {
            buffer.set_player(ready, self.duration_ms);
        }
        self.seek_task = None;
        if let Some(state) = &self.state.playback {
            self.send(Command::Send(state.ready(ready)), cx);
        }
    }
    pub fn participants(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.saved.iter().position(|s| self.live(s)) {
            self.selected = index;
        }
        cx.notify();
    }
    pub fn joining_voice(&self) -> bool {
        self.voice_pending || self.voice_joining
    }
    pub fn other_voice_count(&self) -> usize {
        self.state
            .voice
            .iter()
            .flatten()
            .filter(|m| m.joined && self.joined.as_ref().is_some_and(|me| me.peer != m.peer))
            .count()
    }
    pub fn voice(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.voice_joining {
            self.send(Command::Voice(None), cx);
        } else if self.voice_pending {
            self.cancel_voice_pending(cx);
        } else if self.connected() && !self.voice_active && self.state.voice.is_none() {
            self.voice_pending = true;
            cx.notify();
        } else if self.connected() {
            self.toggle_voice(cx);
        } else if let Some(room) = self.saved_room().cloned() {
            self.join(room, cx);
            self.voice_pending = true;
        } else {
            self.report("Join a room to use voice chat.", cx);
        }
    }
    fn toggle_voice(&mut self, cx: &mut Context<Self>) {
        let devices = (!self.voice_active).then(|| self.voice_devices(cx));
        if self
            .sender
            .as_ref()
            .is_some_and(|sender| sender.try_send(Command::Voice(devices)).is_ok())
        {
            self.voice_joining = !self.voice_active;
            cx.notify();
        } else {
            self.report("The room connection is busy or closed.", cx);
        }
    }
    pub fn toggle_mic(&mut self, cx: &mut Context<Self>) {
        if self.voice_active {
            self.send(Command::Mute(!self.muted), cx);
        } else {
            self.report("Join voice chat before changing the microphone.", cx);
        }
    }
    pub fn copy_invite(&self, cx: &mut Context<Self>) {
        if let Some(room) = self.live_room().or_else(|| self.saved_room()) {
            cx.write_to_clipboard(ClipboardItem::new_string(room.address()));
            cx.emit(RoomEvent::Status("Invitation copied.".into()));
        }
    }
    pub fn shared_controls(&mut self, value: bool, cx: &mut Context<Self>) {
        if let Some(room) = self.live_room().cloned() {
            self.set_controls(&room, value, cx);
        }
    }
    fn set_controls(&mut self, room: &Saved, value: bool, cx: &mut Context<Self>) {
        self.details.entry(room.id.clone()).or_default().controls = value;
        self.write(
            &room.key("sharedControls"),
            if value { "true" } else { "false" },
        );
        if self.live(room) {
            self.send(
                Command::Send(Wire::new("controls").number(i64::from(value))),
                cx,
            );
        }
        cx.notify();
    }
    pub fn leave(&mut self, cx: &mut Context<Self>) {
        self.pending_share.cancel();
        if self.state.media.is_some() {
            cx.emit(RoomEvent::Stop);
        }
        self.player_ready = false;
        self.playing_converted = false;
        self.seek_task = None;
        self.resume_task = None;
        self.duration_ms = 0;
        self.rate = None;
        self.guest_rate = None;
        self.offer = Default::default();
        self.buffer = None;
        self.notices = Default::default();
        self.sharing.clear();
        self.host_queues = None;
        self.queue_edits.clear();
        self.assets.clear();
        self.browser = None;
        self.viewing = None;
        self.page = None;
        self.catalog_task = None;
        self.catalog_search = None;
        self.guest.reset();
        self.task = None;
        self.sender = None;
        self.active = None;
        self.joined = None;
        self.roster = Snapshot::default();
        self.state = Snapshot::default();
        self.save_voice_level();
        self.voice_control = Default::default();
        self.voice_active = false;
        self.voice_pending = false;
        self.voice_joining = false;
        self.resume = None;
        self.muted = false;
        self.local_item = None;
        self.presence_task = None;
        self.error = None;
        cx.notify();
    }
    pub fn on_open_queues(&mut self, cx: &mut Context<Self>) {
        self.pending_share.cancel();
        self.presence_task = None;
        if self.host_queues().is_none() && self.viewing.is_some() {
            self.close_catalog(cx);
        }
    }
    pub fn host_name(&self) -> Option<String> {
        self.roster
            .people
            .iter()
            .find(|p| p.approved && p.is_host)
            .map(|p| p.name.clone())
    }
    pub fn on_leave(&mut self, cx: &mut Context<Self>) {
        self.pending_share.cancel();
        self.presence_task = None;
        if self.viewing.is_some() {
            self.close_catalog(cx);
        }
    }
    fn poll_presence(&mut self, cx: &mut Context<Self>) {
        #[cfg(debug_assertions)]
        if self.guest.offline_fixture() {
            return;
        }
        if self.presence_task.is_some() || self.saved.is_empty() {
            return;
        }
        let rooms: Vec<_> = self
            .saved
            .iter()
            .map(|s| (s.server.clone(), s.code.clone()))
            .collect();
        self.presence_task = Some(cx.spawn(async move |view, cx| {
            loop {
                let addresses = rooms.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let rt = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .ok()?;
                        Some(rt.block_on(session::presence(addresses)))
                    })
                    .await;
                if view
                    .update(cx, |this, cx| {
                        if let Some(presence) = result {
                            this.presence = presence;
                            let mut changed = false;
                            for room in &mut this.saved {
                                if room.host_key.is_none()
                                    && Some(&room.id) != this.active.as_ref()
                                    && let Some(name) = this
                                        .presence
                                        .get(&room.address())
                                        .and_then(|p| p.name.as_ref())
                                    && valid_name(name, 100)
                                    && room.name != *name
                                {
                                    room.name = name.clone();
                                    changed = true;
                                }
                            }
                            if changed {
                                this.save();
                            }
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_secs(20))
                    .await;
            }
        }));
    }
    pub(crate) fn prompt_join(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ask(Prompt::Join, window, cx);
    }
    fn ask(&mut self, dialog: Prompt, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt = Some(dialog);
        self.error = None;
        let value = match dialog {
            Prompt::Rename => self
                .saved_room()
                .map(|s| s.name.clone())
                .unwrap_or_default(),
            Prompt::Join => cx
                .read_from_clipboard()
                .and_then(|c| c.text())
                .filter(|s| invitation(s, &self.address()).is_ok())
                .unwrap_or_default(),
            Prompt::Create => String::new(),
        };
        self.input.update(cx, |i, cx| {
            i.set_value(value, cx);
            i.focus(window, cx);
        });
        cx.notify();
    }
    fn submit(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt else { return };
        let value = self.input.read(cx).value().trim().to_string();
        if prompt != Prompt::Join && !valid_name(&value, 100) {
            self.report(
                "Enter a room name between 1 and 100 characters without control characters.",
                cx,
            );
            return;
        }
        match prompt {
            Prompt::Create => self.connect(self.address(), None, Some(value), cx),
            Prompt::Join => match invitation(&value, &self.address()) {
                Ok((address, code)) => {
                    let known = self
                        .saved
                        .iter()
                        .find(|r| r.server == address && r.code == code)
                        .cloned();
                    if let Some(room) = known {
                        self.join(room, cx);
                    } else {
                        self.connect(address, Some(code), None, cx);
                    }
                }
                Err(e) => {
                    self.report(e.to_string(), cx);
                    return;
                }
            },
            Prompt::Rename => {
                if let Some(room) = self.saved_room().cloned().filter(|s| s.host_key.is_some()) {
                    if self.live(&room) {
                        self.send(Command::Send(Wire::new("rename").with_text(&value)), cx);
                    }
                    self.saved[self.selected].name = value;
                    self.save();
                }
            }
        }
        self.prompt = None;
        cx.notify();
    }
    fn join(&mut self, room: Saved, cx: &mut Context<Self>) {
        if self.live(&room) {
            cx.emit(RoomEvent::OpenPlayer);
            return;
        }
        self.connect(
            room.server,
            Some(room.code),
            room.host_key.map(|_| room.name),
            cx,
        );
    }
    fn connect(
        &mut self,
        address: String,
        code: Option<String>,
        name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let address = match server(&address) {
            Ok(addr) => addr,
            Err(e) => {
                self.report(e.to_string(), cx);
                return;
            }
        };
        let room = self
            .saved
            .iter()
            .find(|r| r.server == address && Some(&r.code) == code.as_ref());
        let prefs = room.and_then(|r| self.details.get(&r.id));
        let key = room
            .and_then(|r| r.host_key.clone())
            .or_else(|| {
                code.as_ref()
                    .map(|s| self.setting(&format!("room:{address}:{s}:guestKey")))
            })
            .filter(|s| hex(s, 64));
        let display = self
            .library
            .setting("name")
            .ok()
            .flatten()
            .or_else(|| std::env::var(if cfg!(windows) { "USERNAME" } else { "USER" }).ok())
            .unwrap_or_else(|| "Guest".into());
        let entry = Entry {
            cache_dir: self.library.root.clone(),
            address: address.clone(),
            name: display,
            room: code,
            key,
            room_name: name.clone(),
            quality: self.quality,
            controls: prefs.is_none_or(|d| d.controls),
            last: prefs.and_then(|d| d.last.clone()),
        };
        // Only the next connection chosen on the room page owns the request.
        // A second attempt while the first is connecting abandons it.
        let share = self.pending_share.begin_join();
        self.leave(cx);
        self.pending_share = share;
        let (tx, rx) = async_channel::bounded(128);
        self.sender = Some(session::start(entry, tx));
        self.task = Some(cx.spawn(async move |view, cx| {
            while let Ok(update) = rx.recv().await {
                if view
                    .update(cx, |this, cx| {
                        this.update_room(update, &address, name.as_deref(), cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        cx.notify();
    }
    fn update_room(
        &mut self,
        update: Update,
        address: &str,
        name: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        match update {
            Update::GuestRate(rate) => self.guest_rate = rate,
            Update::ReceiveRate(rate, current) => {
                self.rate = rate;
                let suggestion = current.and_then(|(name, rate)| {
                    if !self.streaming()
                        || self.quality_failed
                        || self.class_height == u32::MAX
                        || self.state.stream.as_ref().is_some_and(|s| s.preparing)
                    {
                        return None;
                    }
                    conversion::advice(&self.state, self.duration_ms, self.class_height, rate)
                        .map(|a| a.offer(&name, rate))
                });
                self.offer.observe(Instant::now(), suggestion);
            }
            Update::Buffer(progress) => self.buffer = Some(progress),
            Update::Assets(assets) => self.assets = assets,
            Update::Quality(height, note, failed) => {
                self.quality_failed = failed;
                if failed {
                    self.offer = Default::default();
                }
                self.class_height = height;
                self.quality_notice = note;
            }
            Update::QueueRefused(reason) => cx.emit(RoomEvent::QueueRefused(reason)),
            Update::Queues(state) => self.host_queues = Some(state),
            Update::QueueEdit(id, name, edit) => {
                if self.streaming() && self.roster.permitted(&id) {
                    self.queue_edits.push((id, name, edit));
                }
            }
            Update::Browser(visitor) => self.visitor(visitor, cx),
            Update::Pointer(id, pointer) => self.guest_pointer(id, pointer),
            Update::CatalogEnded(id) => {
                if self.viewing.as_ref() == Some(&id) {
                    self.viewing = None;
                    self.page = None;
                    self.catalog_search = None;
                    self.guest.reset();
                    self.report("Library browsing ended.", cx);
                }
            }
            Update::Sharing(id, available) => {
                if available {
                    self.sharing.insert(id);
                } else {
                    self.sharing.remove(&id);
                    if self.viewing.as_ref() == Some(&id) {
                        self.close_catalog(cx);
                        self.report("They have turned off library sharing.", cx);
                    }
                }
            }
            Update::Catalog(id, msg) if self.viewing.as_ref() == Some(&id) => {
                if msg.kind == "catalog-drawn" {
                    self.guest_drawn(msg, cx);
                } else if msg.number < 0
                    && matches!(msg.kind.as_str(), "catalog-artwork-chunk" | "catalog-error")
                {
                    self.guest_art(id, msg, cx);
                } else if msg.kind == "catalog-started" {
                    self.close_catalog(cx);
                } else if msg.number == self.request {
                    if msg.kind == "catalog-error" {
                        self.close_catalog(cx);
                        self.report(
                            msg.text.unwrap_or_else(|| "Library unavailable.".into()),
                            cx,
                        );
                    } else if let Ok(page) = msg
                        .read::<catalog::Page>()
                        .and_then(catalog::Page::validated)
                    {
                        self.receive_page(page, cx);
                    } else {
                        self.close_catalog(cx);
                        self.report("The shared library returned an invalid page.", cx);
                    }
                }
            }
            Update::Catalog(_, _) => {}
            Update::Joined(identity) => {
                let mut room = self
                    .saved
                    .iter()
                    .find(|r| r.server == address && r.code == identity.room)
                    .cloned()
                    .unwrap_or_else(|| Saved {
                        id: Uuid::new_v4().simple().to_string(),
                        server: address.into(),
                        code: identity.room.clone(),
                        name: name
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("Room {}", &identity.room[..6])),
                        host_key: None,
                    });
                if identity.owner {
                    room.host_key = identity.host_key.clone().or(room.host_key);
                } else if let Some(key) = identity.guest_key.as_deref().filter(|k| hex(k, 64)) {
                    self.write(&room.key("guestKey"), key);
                }
                self.details
                    .entry(room.id.clone())
                    .or_insert_with(|| Self::load(&self.library, &room));
                self.active = Some(room.id.clone());
                if let Some(index) = self.saved.iter().position(|r| r.id == room.id) {
                    self.selected = index;
                    self.saved[index] = room;
                } else {
                    self.selected = self.saved.len();
                    self.saved.push(room);
                }
                self.save();
                self.presence_task = None;
                self.joined = Some(identity);
                if self.live_room().is_some_and(|r| self.details[&r.id].share) {
                    self.share_library(true, cx);
                }
                cx.emit(RoomEvent::Status("Connected to the room.".into()));
            }
            Update::State(roster, state, now) => {
                self.update_notices(&roster, &state, cx);
                let changed = self.state.playback != state.playback;
                let new_media =
                    self.state.media.as_ref().map(|m| &m.id) != state.media.as_ref().map(|m| &m.id);
                let seek = changed
                    && self.state.playback.as_ref().map(|p| p.generation)
                        != state.playback.as_ref().map(|p| p.generation);
                if self.roster.host() != roster.host() || self.roster.epoch != roster.epoch {
                    self.host_queues = None;
                    self.queue_edits.clear();
                }
                if new_media || self.roster.host() != roster.host() {
                    self.offer = Default::default();
                    self.rate = None;
                    self.guest_rate = None;
                }
                self.roster = *roster;
                self.state = *state;
                self.sharing.retain(|id| self.roster.permitted(id));
                if self
                    .browser
                    .as_ref()
                    .is_some_and(|b| !self.roster.permitted(&b.id))
                {
                    self.browser = None;
                }
                if self.following() {
                    self.sync_mirror(cx);
                }
                if self
                    .viewing
                    .as_ref()
                    .is_some_and(|id| !self.roster.permitted(id))
                {
                    self.close_catalog(cx);
                }
                if let Some(me) = self.joined.as_mut() {
                    me.host = self.roster.host() == Some(&me.peer);
                }
                if let Some(room) = self.live_room().cloned() {
                    if let Some(name) = self
                        .roster
                        .name
                        .clone()
                        .filter(|s| valid_name(s, 100) && s != &room.name)
                    {
                        if let Some(saved) = self.saved.iter_mut().find(|s| s.id == room.id) {
                            saved.name = name;
                        }
                        self.save();
                    }
                    if let Some(members) = self.roster.admitted_guests.clone()
                        && self.details[&room.id].members != members
                    {
                        self.write(
                            &room.key("members"),
                            &serde_json::to_string(&members).unwrap(),
                        );
                        self.details.get_mut(&room.id).unwrap().members = members;
                    }
                    if changed
                        || self.last_saved.elapsed().as_secs() >= 10
                        || self.state.media.is_none()
                    {
                        self.remember(&room, now);
                    }
                    self.voice_snapshot(cx);
                    if self.state.host().is_some() && self.state.host() == self.roster.host() {
                        if let Some(id) = self.pending_share.take_joined() {
                            self.resume = None;
                            cx.emit(RoomEvent::Share(id));
                        } else if self.resume.take().is_some() && self.state.media.is_none() {
                            self.resume_video(&room, cx);
                        }
                    }
                }
                if changed {
                    self.resume_task = None;
                }
                if let Some(p) = &self.state.playback
                    && !new_media
                    && (changed || p.playing)
                {
                    // The coordinator arms resume 200ms ahead on the common clock.
                    let delay = p.at_unix_ms.saturating_sub(now).clamp(0, 200) as u64;
                    if p.playing && delay > 0 {
                        let position_ms = p.position_ms;
                        self.resume_task = Some(cx.spawn(async move |view, cx| {
                            cx.background_executor()
                                .timer(Duration::from_millis(delay))
                                .await;
                            let _ = view.update(cx, |_, cx| {
                                cx.emit(RoomEvent::Sync {
                                    playing: true,
                                    position_ms,
                                    seek: false,
                                })
                            });
                        }));
                    }
                    if !p.playing || delay == 0 || seek {
                        cx.emit(RoomEvent::Sync {
                            playing: p.playing && delay == 0,
                            position_ms: p.target(now),
                            seek: p.seek && seek,
                        });
                    }
                    // mpv can seek entirely inside its cache, so there may be no
                    // change to paused-for-cache. Re-acknowledge the new generation
                    // after the seek unless the player actually entered buffering.
                    if seek && p.seek && self.player_ready {
                        self.seek_task = Some(cx.spawn(async move |view, cx| {
                            cx.background_executor()
                                .timer(Duration::from_millis(200))
                                .await;
                            let _ = view.update(cx, |this, cx| {
                                if this.player_ready {
                                    this.ready(true, cx);
                                }
                            });
                        }));
                    }
                }
            }
            Update::Open {
                source,
                media,
                position_ms,
                playing,
                prepared,
                streaming,
                converted,
            } => {
                self.playing_converted = converted;
                // Open precedes State on a role change. The player needs the
                // current role now to build its own album/episode/queue controls.
                if let Some(me) = self.joined.as_mut() {
                    me.host = streaming;
                }
                self.player_ready = false;
                self.duration_ms = 0;
                self.seek_task = None;
                self.resume_task = None;
                self.local_item = None;
                if !source.starts_with("http://127.0.0.1:") {
                    self.rate = None;
                    self.guest_rate = None;
                    self.buffer = None;
                    let library = self.library.clone();
                    let path = source.clone();
                    let id = media.id.clone();
                    cx.spawn(async move |view, cx| {
                        let item = cx
                            .background_executor()
                            .spawn(async move {
                                library
                                    .all()
                                    .ok()?
                                    .into_iter()
                                    .find(|m| m.path == path)
                                    .map(|m| m.id)
                            })
                            .await;
                        let _ = view.update(cx, |this, cx| {
                            if this.state.media.as_ref().is_some_and(|m| m.id == id) {
                                this.local_item = item;
                                if let Some(room) = this.live_room().cloned()
                                    && let Some(last) =
                                        this.details.get_mut(&room.id).and_then(|d| d.last.as_mut())
                                {
                                    last.library_id = this.local_item.clone();
                                    let data = serde_json::to_string(last).unwrap();
                                    this.write(&room.key("session"), &data);
                                }
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
                // A guest receives Open before the first authoritative State.
                // Take the request before automatic navigation leaves Rooms.
                let share = self.pending_share.take_joined();
                cx.emit(RoomEvent::Play {
                    source,
                    title: media.title,
                    position_ms,
                    playing,
                    prepared,
                });
                if let Some(id) = share {
                    self.resume = None;
                    cx.emit(RoomEvent::Share(id));
                }
            }
            Update::Voice(joined, muted) => {
                self.voice_joining = false;
                self.voice_active = joined;
                self.muted = muted;
                self.voice_state(joined, cx);
                cx.emit(RoomEvent::Status(
                    if joined {
                        self.voice_hint()
                    } else {
                        "Left voice chat."
                    }
                    .into(),
                ));
            }
            Update::Status(text) => self.report(text, cx),
            Update::Stop => {
                self.offer = Default::default();
                self.rate = None;
                self.guest_rate = None;
                self.buffer = None;
                self.assets.clear();
                self.player_ready = false;
                self.playing_converted = false;
                self.duration_ms = 0;
                self.seek_task = None;
                self.resume_task = None;
                self.local_item = None;
                cx.emit(RoomEvent::Stop);
            }
            Update::Ended(text) => {
                self.leave(cx);
                self.report(text, cx);
            }
        }
        cx.notify();
    }
    pub fn refresh_shared_library(&mut self, cx: &mut Context<Self>) {
        if self
            .live_room()
            .is_some_and(|room| self.details[&room.id].share)
        {
            // Cancel an unfinished publication, end the previous guest lease
            // and rebuild without changing the user's sharing preference.
            self.share_library(false, cx);
            self.share_library(true, cx);
        }
    }

    fn share_library(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.catalog_task = None;
        if !enabled {
            self.stop_following(cx);
            self.browser = None;
            if self.sender.is_some() {
                self.send(Command::Share(None), cx);
            }
            return;
        }
        if self.sender.is_none() {
            return;
        }
        let library = self.library.clone();
        self.catalog_task = Some(cx.spawn(async move |view, cx| {
            let offered = cx
                .background_executor()
                .spawn(async move { catalog::Offers::load(&library).ok() })
                .await;
            let _ = view.update(cx, |this, cx| {
                if let Some(offers) = offered {
                    this.send(Command::Share(Some(offers)), cx);
                } else {
                    this.report("Your library could not be loaded for sharing.", cx);
                }
            });
        }));
    }
    fn remember(&mut self, room: &Saved, now: i64) {
        let before = self.details.get(&room.id).and_then(|d| d.last.as_ref());
        let mut session = if let Some(media) = &self.state.media {
            let playback = self.state.playback.as_ref();
            let same = before.filter(|s| s.title == media.title);
            let mut people: Vec<_> = self
                .roster
                .people
                .iter()
                .filter(|p| self.joined.as_ref().is_none_or(|me| me.peer != p.id))
                .map(|p| p.name.clone())
                .collect();
            for name in same.and_then(|s| s.people.as_ref()).into_iter().flatten() {
                if people.len() < 12 && !people.contains(name) {
                    people.push(name.clone());
                }
            }
            LastSession {
                title: media.title.clone(),
                position_ms: playback.map_or(0, |p| p.target(now)),
                duration_ms: if self.duration_ms > 0 {
                    self.duration_ms
                } else {
                    same.map_or(0, |s| s.duration_ms)
                },
                playing: playback.is_some_and(Playback::wants_playback),
                updated_at: now_ms(),
                people: Some(people),
                host: self
                    .roster
                    .people
                    .iter()
                    .find(|p| p.is_host)
                    .map(|p| p.name.clone()),
                library_id: self.local_item.clone(),
            }
        } else if let Some(session) = &self.state.last_session
            && !self.streaming()
            && before.is_none_or(|s| s.updated_at < session.updated_at)
            && valid_name(&session.title, 300)
            && (0..=MAX_TIME).contains(&session.position_ms)
            && (0..=MAX_TIME).contains(&session.duration_ms)
        {
            session.clone()
        } else {
            return;
        };
        if !self.streaming() {
            session.library_id = None;
        }
        self.write(
            &room.key("session"),
            &serde_json::to_string(&session).unwrap(),
        );
        self.details.entry(room.id.clone()).or_default().last = Some(session);
        self.last_saved = Instant::now();
    }
    fn resume_video(&mut self, room: &Saved, cx: &mut Context<Self>) {
        let Some(last) = self
            .details
            .get(&room.id)
            .and_then(|d| d.last.clone())
            .filter(|s| s.library_id.is_some())
        else {
            cx.emit(RoomEvent::BrowseLibrary);
            return;
        };
        let library = self.library.clone();
        let room_id = room.id.clone();
        cx.spawn(async move |view, cx| {
            let item = cx
                .background_executor()
                .spawn(async move {
                    library
                        .all()
                        .ok()?
                        .into_iter()
                        .find(|m| Some(&m.id) == last.library_id.as_ref())
                })
                .await;
            let _ = view.update(cx, |this, cx| {
                if this.active.as_ref() != Some(&room_id) || this.state.media.is_some() {
                    return;
                }
                if let Some(item) = item {
                    this.start_video(item.path, last.title, last.position_ms, cx);
                } else {
                    this.report("The last video is no longer in your library.", cx);
                }
            });
        })
        .detach();
    }
}
