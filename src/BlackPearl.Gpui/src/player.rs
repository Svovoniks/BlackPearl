//! BlackPearl's player owns playback independently of the current page. The full
//! player and picture-in-picture use the same entity, decoder, and playback clock.
mod controls;
pub(crate) use controls::{ControlHover, time as playback_time};
mod detail_tracks;
pub(crate) use detail_tracks::DetailTracks;
mod detection;
mod keyboard;
mod languages;
mod media;
pub(crate) mod native;
#[cfg(test)]
pub(crate) use native::{Options as TestOptions, Session as TestSession};
mod pip;
mod queue;
use crate::queues::QueueChange;
pub(crate) use queue::{QueueData, QueueRequest, QueueRow};
mod room;
pub(crate) use room::SubtitleSelection;
mod sync;
mod volume;
use volume::Volume;
pub(crate) use volume::saved_level;

use crate::theme::Theme;
use gpui::{
    AnyWindowHandle, App, Bounds, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    PathPromptOptions, RenderImage, Task, Window, WindowBounds, WindowDecorations, WindowKind,
    WindowOptions, prelude::*, px, size,
};
use languages::Preferences;
use native::{Command, Playback, Session};
pub(crate) use native::{check_player, finish_shutdown};
use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

// GPUI exposes hide_cursor_until_mouse_moves on the running platform, not App.
pub(crate) struct CursorPlatform(pub Rc<dyn gpui::Platform>);
impl gpui::Global for CursorPlatform {}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Debug, Clone)]
pub enum PlayerEvent {
    Back,
    CloseWindow,
    Stopped,
    Ended,
    FollowEpisode(String),
    RoomEnded(i64),
    Completed,
    QueueRequest(QueueRequest),
    RoomLibrary,
    Previous,
    Next,
    PlayIndex(usize),
    Queue,
    Participants,
    Voice,
    ToggleMic,
    TakeSoundBack,
    VoiceKey(bool),
    Progress {
        position_ms: i64,
        duration_ms: i64,
        paused: bool,
    },
    Error(String),
    Shuffle(bool),
    Loop(Repeat),
    ReturnToPlayer,
    OpenFile,
    SearchSubtitles,
    UserPlayback {
        playing: bool,
        position_ms: i64,
        seek: bool,
    },
    Tracks {
        audio: Option<i32>,
        subtitles: Option<SubtitleSelection>,
    },
    AddRoomSubtitle(PathBuf),
    Quality(String),
    AnswerQuality(bool),
    Ready(bool),
    LeaveRoom,
    CopyInvite,
    SharedControls(bool),
}

// The Finish button and automatic playback can lead to different files.
// A countdown carries the precise episode shown on its card, even when the
// queue menu contains a different list.
#[derive(Default)]
pub(crate) struct EndActions {
    pub next_episode: Option<String>,
    pub autoplay: Autoplay,
    pub prefetch: Option<PathBuf>,
}

#[derive(Default)]
pub(crate) enum Autoplay {
    #[default]
    Stop,
    Queue,
    Episode {
        id: String,
        title: String,
        episode: String,
        art: Option<PathBuf>,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Menu {
    Audio,
    Subtitles,
    Queue,
    Participants,
    Quality,
    More,
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Drag {
    Time,
    Volume,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum VolumePart {
    Button,
    Slider,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Action {
    Back,
    Close,
    Play,
    Previous,
    Next,
    Stop,
    Shuffle,
    Repeat,
    Sound,
    Fullscreen,
    Pip,
    Minimize,
    Maximize,
    Exit,
    Menu(Menu),
    Audio(i64),
    Subtitle(i64),
    Load,
    Search,
    PlayIndex(usize),
    PlayQueue(usize),
    QueueMode(bool),
    PickQueue,
    SwitchQueue(usize),
    CreateSeason,
    SelectRow(usize),
    EditQueue(QueueChange),
    AddToQueue(usize),
    RoomLibrary,
    Asset(usize),
    Quality(usize),
    AnswerQuality(bool),
    Queue,
    Participants,
    Voice,
    Mic,
    Copy,
    Leave,
    Share,
    Open,
    CancelNext,
    Finish,
    PlayNow,
}

#[derive(Default)]
pub(crate) struct VoiceStatus {
    pub joined: bool,
    pub joining: bool,
    pub muted: bool,
    pub others: usize,
}

#[derive(Default)]
struct Music {
    cover: Option<PathBuf>,
    artist: String,
    album: String,
}

const COUNTDOWN: Duration = Duration::from_secs(15);
pub(crate) const HIDE_CURSOR: Duration = Duration::from_secs(1);
pub(crate) const HIDE_CONTROLS: Duration = Duration::from_millis(2600);
const HIDE_VOLUME: Duration = Duration::from_millis(1500);

// Two pictures can arrive between compositor refreshes. Preserve the first
// for one paint if it is still timely. Never let a slow window build a backlog.
#[derive(Default)]
struct PendingFrames {
    earlier: Option<(Instant, Arc<RenderImage>)>,
    latest: Option<Arc<RenderImage>>,
    latest_at: Option<Instant>,
}

impl PendingFrames {
    fn receive(&mut self, session: &Session, frame: native::Frame) -> bool {
        let published = session.pacing_time(&frame);
        let Some(rgba) = image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra) else {
            return false;
        };
        // GPUI's sprite atlas expects BGRA bytes in an image::Frame.
        self.push(
            Arc::new(RenderImage::new([image::Frame::new(rgba)])),
            published,
        );
        true
    }

    fn push(&mut self, image: Arc<RenderImage>, published: Option<Instant>) {
        self.earlier = self.latest_at.zip(self.latest.replace(image));
        self.latest_at = published;
    }

    fn take(&mut self, now: Instant, refresh: Duration) -> Option<Arc<RenderImage>> {
        let latest = self.latest.as_ref()?;
        // Allow half a refresh of scheduling jitter, bounded even on a slow display.
        let limit = (refresh + refresh / 2).min(Duration::from_millis(25));
        if let Some((at, frame)) = self.earlier.take()
            && now.saturating_duration_since(at) < limit
            && frame.size(0) == latest.size(0)
        {
            return Some(frame);
        }
        self.latest_at = None;
        self.latest.take()
    }
}

pub struct Player {
    focus: FocusHandle,
    library: Option<crate::library::Library>,
    detector: detection::Detector,
    audio_detector: detection::Detector,
    prefetch: detection::Prefetch,
    voice_pressed: bool,
    voice_duck: f32,
    media: media::Controls,
    system_button: Option<Instant>,
    countdown_paused: bool,
    theme: Theme,
    session: Option<Session>,
    poller: Option<Task<()>>,
    frame: Option<Arc<RenderImage>>,
    backdrop: Option<controls::Backdrop>,
    pending_frames: PendingFrames,
    held_frame: Option<(Instant, crate::rooms::SwitchLead)>,
    state: Playback,
    generation: u64,
    title: String,
    caption: String,
    music: Option<Music>,
    error: Option<String>,
    volume: Volume,
    volume_save: Option<Task<()>>,
    phone_sound: Option<String>,
    local_path: Option<PathBuf>,
    preferences: Preferences,
    tracks: languages::SessionTracks,
    show_key: Option<String>,
    room_clock: sync::RoomClock,
    room: room::Room,
    tracks_set: bool,
    manual_subtitles: bool,
    manual_audio: bool,
    default_subtitle: i64,
    repeat: Repeat,
    shuffle: bool,
    queue: queue::QueueMenu,
    members: Vec<String>,
    voice: VoiceStatus,
    fullscreen: bool,
    episode_action: bool,
    has_previous: bool,
    has_next: bool,
    in_room: bool,
    can_control: bool,
    is_host: bool,
    shared_controls: bool,
    end_actions: EndActions,
    countdown: Option<Instant>,
    handled_end: bool,
    menu: Option<Menu>,
    menu_motion: controls::MenuMotion,
    menu_scroll: gpui::ScrollHandle,
    menu_cursor: Option<usize>,
    seek_focus: FocusHandle,
    mute_focus: FocusHandle,
    volume_focus: FocusHandle,
    drag: Option<Drag>,
    scrub: Option<i64>,
    volume_shown: Option<Instant>,
    volume_hovered: Option<VolumePart>,
    pending_click: Option<Instant>,
    last_move: Instant,
    cursor_idle: bool,
    controls_visible: bool,
    over_controls: ControlHover,
    last_progress: Instant,
    reported: Option<(i64, i64, bool)>,
    viewport_height: f32,
    size: (u32, u32),
    pip: Option<AnyWindowHandle>,
    pip_bounds: Option<Bounds<gpui::Pixels>>,
    pip_aspect: f32,
    main: AnyWindowHandle,
}

impl EventEmitter<PlayerEvent> for Player {}
impl Focusable for Player {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Player {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.on_release(|this, cx| {
            this.flush_volume();
            if let Some(frame) = this.frame.take() {
                cx.drop_image(frame, None);
            }
        })
        .detach();
        let seek_focus = cx.focus_handle().tab_stop(true);
        cx.on_blur(&seek_focus, window, |this, _, cx| {
            this.commit_keyboard_seek(cx)
        })
        .detach();
        let mute_focus = cx.focus_handle().tab_stop(true);
        cx.on_focus(&mute_focus, window, |this, window, cx| {
            if window.last_input_was_keyboard() {
                this.volume_shown = Some(Instant::now());
                cx.notify();
            }
        })
        .detach();
        Self {
            mute_focus,
            seek_focus,
            volume_focus: cx.focus_handle().tab_stop(true),
            focus: cx.focus_handle(),
            library: None,
            detector: Default::default(),
            audio_detector: Default::default(),
            prefetch: Default::default(),
            voice_pressed: false,
            voice_duck: 1.,
            media: media::Controls::new(window),
            system_button: None,
            countdown_paused: false,
            theme: Theme::new("sage", false),
            session: None,
            poller: None,
            frame: None,
            backdrop: None,
            pending_frames: PendingFrames::default(),
            held_frame: None,
            state: Playback {
                paused: true,
                ..Default::default()
            },
            generation: 0,
            title: String::new(),
            caption: String::new(),
            music: None,
            error: None,
            volume: Volume::new(Volume::DEFAULT),
            volume_save: None,
            phone_sound: None,
            local_path: None,
            tracks: Default::default(),
            show_key: None,
            room_clock: Default::default(),
            room: Default::default(),
            preferences: Preferences::default(),
            tracks_set: false,
            manual_subtitles: false,
            manual_audio: false,
            default_subtitle: -1,
            queue: Default::default(),
            members: vec![],
            voice: VoiceStatus::default(),
            fullscreen: false,
            repeat: Repeat::Off,
            shuffle: false,
            episode_action: false,
            has_previous: false,
            has_next: false,
            in_room: false,
            can_control: true,
            is_host: true,
            shared_controls: false,
            end_actions: EndActions::default(),
            countdown: None,
            handled_end: false,
            menu: None,
            menu_motion: Default::default(),
            menu_scroll: gpui::ScrollHandle::new(),
            menu_cursor: None,
            drag: None,
            scrub: None,
            volume_shown: None,
            volume_hovered: None,
            pending_click: None,
            last_move: Instant::now(),
            cursor_idle: false,
            controls_visible: true,
            over_controls: Default::default(),
            last_progress: Instant::now(),
            reported: None,
            viewport_height: window.viewport_size().height.into(),
            size: output_size(window),
            pip: None,
            pip_bounds: None,
            pip_aspect: 0.,
            main: window.window_handle(),
        }
    }

    pub fn set_library(&mut self, library: crate::library::Library) {
        self.volume = Volume::new(saved_level(&library, Volume::DEFAULT));
        self.library = Some(library);
    }
    pub fn open(&mut self, path: PathBuf, title: String, start_ms: i64, cx: &mut Context<Self>) {
        self.prefetch.opening(&path);
        self.clear_session(cx);
        self.title = title;
        cx.emit(PlayerEvent::Ready(false));
        self.start_decoder(path, start_ms, cx);
    }

    pub(crate) fn switch_stream(
        &mut self,
        path: PathBuf,
        start_ms: i64,
        playing: bool,
        lead: crate::rooms::SwitchLead,
        cx: &mut Context<Self>,
    ) {
        // Keep the last rendered texture until the new decoder supplies a
        // picture. The prepared bridge already holds the necessary segments,
        // so opening it does not mark this viewer as buffering to the room.
        let duration = self.state.duration;
        self.reset_decoder();
        self.state.duration = duration;
        self.held_frame = Some((Instant::now(), lead));
        self.start_decoder(path, start_ms, cx);
        if !playing {
            self.set_paused(true, cx);
        }
    }

    fn start_decoder(&mut self, path: PathBuf, start_ms: i64, cx: &mut Context<Self>) {
        self.local_path = (!path.to_string_lossy().contains("://")).then(|| path.clone());
        self.detector = detection::Detector::new(path.clone(), false);
        self.audio_detector = detection::Detector::new(path.clone(), true);
        self.state.position = start_ms.max(0);
        self.state.paused = false;
        self.last_progress = Instant::now();
        let options = native::Options {
            paused: false,
            path,
            start_ms,
            volume: self.effective_volume(),
            muted: self.volume.muted || self.phone_sound.is_some(),
            width: self.size.0,
            height: self.size.1,
            audio_languages: self.preferences.audio.join(","),
            subtitle_languages: self.preferences.subtitle_codes(),
            subtitles: true,
            #[cfg(test)]
            silent: false,
        };
        let session = match Session::start(options) {
            Ok(session) => session,
            Err(err) => {
                self.state.paused = true;
                self.fail(err, cx);
                return;
            }
        };
        let frames = session.frame_ready.clone();
        self.session = Some(session);
        self.sync_subtitle_margin();
        self.poller = Some(cx.spawn(async move |this, cx| {
            loop {
                // Present frames on the renderer's clock. Keep controls, audio-only
                // playback and shutdown responsive when there are no pictures.
                tokio::select! {
                    _ = frames.recv() => {}
                    _ = cx.background_executor().timer(Duration::from_millis(30)) => {}
                }
                if !matches!(this.update(cx, |this, cx| this.tick(cx)), Ok(true)) {
                    break;
                }
            }
        }));
        cx.notify();
    }

    // A quality switch replaces the decoder only. The current picture,
    // title, controls, push-to-talk and room membership belong to the video.
    fn reset_decoder(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.poller = None;
        self.session = None;
        self.held_frame = None;
        self.pending_frames = PendingFrames::default();
        self.state = Playback {
            paused: true,
            ..Default::default()
        };
        self.reported = None;
        self.local_path = None;
        self.detector = Default::default();
        self.audio_detector = Default::default();
        self.error = None;
        self.tracks_set = false;
        self.room_clock = Default::default();
        self.manual_subtitles = false;
        self.manual_audio = false;
        self.default_subtitle = -1;
        self.countdown = None;
        self.countdown_paused = false;
        self.handled_end = false;
    }

    fn clear_session(&mut self, cx: &mut Context<Self>) {
        self.voice_key(false, cx);
        self.reset_decoder();
        if let Some(frame) = self.frame.take() {
            cx.drop_image(frame, None);
        }
        self.title.clear();
        self.caption.clear();
        self.music = None;
        self.queue = Default::default();
        self.episode_action = false;
        self.end_actions = EndActions::default();
        self.show_key = None;
        self.room = Default::default();
        self.menu = None;
        self.menu_motion = Default::default();
        self.drag = None;
        self.scrub = None;
        self.volume_shown = None;
        self.pending_click = None;
        self.volume_hovered = None;
        self.last_move = Instant::now();
        self.cursor_idle = false;
        self.controls_visible = true;
        self.over_controls.clear();
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.prefetch.cancel();
        self.clear_session(cx);
        self.media.clear();
        self.close_pip(cx);
        self.repeat = Repeat::Off;
        self.shuffle = false;
        cx.notify();
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        cx.notify();
    }
    pub fn set_playback_context(
        &mut self,
        has_previous: bool,
        has_next: bool,
        in_room: bool,
        cx: &mut Context<Self>,
    ) {
        self.has_previous = has_previous;
        self.has_next = has_next;
        self.in_room = in_room;
        if !in_room {
            self.can_control = true;
            self.is_host = true;
            self.voice_key(false, cx);
        }
        cx.notify();
    }
    pub fn set_room_permissions(
        &mut self,
        can_control: bool,
        is_host: bool,
        cx: &mut Context<Self>,
    ) {
        self.is_host = !self.in_room || is_host;
        if !self.is_host {
            self.prefetch.cancel();
            self.countdown = None;
            self.countdown_paused = false;
            if self.shuffle {
                self.shuffle = false;
                cx.emit(PlayerEvent::Shuffle(false));
            }
            if self.repeat != Repeat::Off {
                self.repeat = Repeat::Off;
                cx.emit(PlayerEvent::Loop(Repeat::Off));
            }
        }
        self.can_control = can_control || self.is_host;
        if !is_host {
            self.shared_controls = can_control;
        }
        cx.notify();
    }
    pub(crate) fn set_end_actions(&mut self, actions: EndActions, cx: &mut Context<Self>) {
        // The timer belongs to the playing file. A rescan may replace its
        // upcoming episode without changing the deadline or the user's pause.
        // Opening another file, seeking, leaving host mode and cancelling
        // already clear the timer. A refresh must never start a new one.
        if !matches!(actions.autoplay, Autoplay::Episode { .. }) {
            self.countdown = None;
            self.countdown_paused = false;
        }
        self.end_actions = actions;
        cx.notify();
    }

    fn play_up_next(&mut self, cx: &mut Context<Self>) {
        if self.countdown.take().is_some()
            && self.is_host
            && let Autoplay::Episode { id, .. } = &self.end_actions.autoplay
        {
            self.countdown_paused = false;
            cx.emit(PlayerEvent::FollowEpisode(id.clone()));
        }
    }

    pub fn set_show_key(&mut self, key: Option<String>, _: &mut Context<Self>) {
        self.show_key = key;
    }
    pub fn set_caption(&mut self, caption: String, cx: &mut Context<Self>) {
        self.caption = caption;
        cx.notify();
    }
    pub fn set_music(
        &mut self,
        cover: Option<PathBuf>,
        artist: String,
        album: String,
        cx: &mut Context<Self>,
    ) {
        self.music = Some(Music {
            cover,
            artist,
            album,
        });
        cx.notify();
    }
    pub fn set_languages(
        &mut self,
        audio: String,
        subtitles: String,
        rules_json: String,
        _: &mut Context<Self>,
    ) {
        self.preferences = Preferences::new(&audio, &subtitles, &rules_json);
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.window_handle() == self.main {
            self.close_pip(cx);
        }
        window.focus(&self.focus, cx);
        self.show_controls(cx);
    }
    pub fn in_pip(&self) -> bool {
        self.pip.is_some()
    }
    pub fn position_ms(&self) -> i64 {
        self.state.position
    }
    pub fn duration_ms(&self) -> i64 {
        self.state.duration
    }
    pub fn paused(&self) -> bool {
        self.state.paused
    }
    pub fn volume(&self) -> u8 {
        self.volume.level
    }
    pub fn set_rate(&mut self, rate: f64, _: &mut Context<Self>) {
        self.send(Command::Speed(rate));
    }
    fn effective_volume(&self) -> u8 {
        self.volume.effective(self.voice_duck)
    }
    pub fn set_voice_duck(&mut self, factor: f32, _: &mut Context<Self>) {
        let factor = if factor.is_finite() {
            factor.clamp(0., 1.)
        } else {
            1.
        };
        if factor != self.voice_duck {
            self.voice_duck = factor;
            self.send(Command::Volume(self.effective_volume()));
        }
    }
    fn voice_key(&mut self, down: bool, cx: &mut Context<Self>) {
        if self.voice_pressed != down {
            self.voice_pressed = down;
            cx.emit(PlayerEvent::VoiceKey(down));
        }
    }
    pub fn set_volume(&mut self, volume: u8, cx: &mut Context<Self>) {
        let muted = self.volume.muted;
        if !self.volume.change(volume) {
            return;
        }
        self.send(Command::Volume(self.effective_volume()));
        // Raising the volume while listening on a phone unmutes the PC
        // only once the phone gives the sound back.
        if muted && !self.volume.muted && self.phone_sound.is_none() {
            self.send(Command::Muted(false));
        }
        self.volume_save = Some(cx.spawn(async move |this, cx| {
            // A scan or progress write can own SQLite after the last keypress.
            // Wait off the UI thread. A new adjustment replaces this task.
            let mut delay = Duration::from_millis(200);
            loop {
                cx.background_executor().timer(delay).await;
                let Ok(Err(error)) = this.update(cx, |player, _| player.save_volume(false)) else {
                    break;
                };
                if !crate::library::store::busy(&error) {
                    eprintln!("Could not save the playback volume: {error}");
                    break;
                }
                delay = (delay * 2).min(Duration::from_secs(2));
            }
        }));
        cx.notify();
    }
    fn save_volume(&mut self, closing: bool) -> anyhow::Result<()> {
        if let Some(library) = &self.library {
            self.volume.save(library, closing)?;
        }
        Ok(())
    }
    pub(crate) fn flush_volume(&mut self) {
        self.volume_save = None;
        if let Err(error) = self.save_volume(true) {
            eprintln!("Could not save the playback volume: {error}");
        }
    }
    fn adjust_volume(&mut self, delta: i32, cx: &mut Context<Self>) {
        self.set_volume(
            (i32::from(self.volume.level) + delta).clamp(0, 100) as u8,
            cx,
        );
        self.volume_shown = Some(Instant::now());
        self.show_controls(cx);
    }
    pub fn seek(&mut self, position_ms: i64, cx: &mut Context<Self>) {
        let duration = self.duration_ms();
        let ms = position_ms.clamp(0, if duration > 0 { duration } else { i64::MAX });
        self.countdown = None;
        self.countdown_paused = false;
        self.state.ended = false;
        self.state.position = ms;
        self.pending_frames = PendingFrames::default();
        self.send(Command::Seek(ms));
        cx.notify();
    }
    pub fn set_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        if !paused && self.state.ended {
            self.seek(0, cx);
        }
        self.state.paused = paused;
        self.send(Command::Pause(paused));
        cx.notify();
    }
    pub fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        if !self.can_control || self.session.is_none() {
            return;
        }
        if self.countdown.is_some() {
            // Pausing leaves the card visible. Play restarts the full
            // fifteen seconds, even when only a second remained.
            self.countdown_paused = !self.countdown_paused;
            if !self.countdown_paused {
                self.countdown = Some(Instant::now());
            }
            self.update_media_controls();
            cx.notify();
            return;
        }
        let restart = self.state.ended;
        self.set_paused(!self.paused(), cx);
        self.user_playback(restart, cx);
    }
    fn user_seek(&mut self, ms: i64, cx: &mut Context<Self>) {
        if self.can_control && self.session.is_some() {
            self.seek(ms, cx);
            self.user_playback(true, cx);
        }
    }
    // Deliberately separate user requests from setters used by the room clock.
    fn user_playback(&self, seek: bool, cx: &mut Context<Self>) {
        cx.emit(PlayerEvent::UserPlayback {
            playing: !self.paused(),
            position_ms: self.position_ms(),
            seek,
        });
    }
    fn send(&self, cmd: Command) {
        if let Some(session) = &self.session {
            session.send(cmd);
        }
    }
    fn release_held_frame(&mut self, cx: &mut Context<Self>) {
        if self.held_frame.take().is_some() {
            if let Some(frame) = self.frame.take() {
                cx.drop_image(frame, None);
            }
            if !self.state.ready {
                cx.emit(PlayerEvent::Ready(false));
            }
        }
    }

    fn fail(&mut self, error: String, cx: &mut Context<Self>) {
        self.prefetch.cancel();
        self.release_held_frame(cx);
        self.error = Some(error.clone());
        cx.emit(PlayerEvent::Error(error));
        cx.notify();
    }

    pub fn load_subtitles(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.in_room {
            if self.is_host {
                cx.emit(PlayerEvent::AddRoomSubtitle(path));
            }
            return;
        }
        self.manual_subtitles = true;
        self.send(Command::AddSubtitle(path));
    }
    fn select_subtitle(&mut self, cx: &mut Context<Self>) {
        let generation = self.generation;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Load subtitles".into()),
        });
        cx.spawn(async move |this, _cx| {
            let result = paths.await;
            let _ = this.update(_cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            this.load_subtitles(path, cx);
                        }
                    }
                    Ok(Err(err)) => this.fail(err.to_string(), cx),
                    _ => {}
                }
            });
        })
        .detach();
    }

    fn present_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let refresh = if self.paused() || !self.state.ready || self.state.ended {
            Duration::ZERO
        } else {
            window
                .refresh_interval(cx)
                .unwrap_or(Duration::from_micros(16_667))
        };
        if let Some(frame) = self.pending_frames.take(Instant::now(), refresh) {
            if let Some(previous) = self.frame.replace(frame) {
                cx.drop_image(previous, Some(window));
            }
            if self.pending_frames.latest.is_some() {
                window.request_animation_frame();
            }
        }
    }

    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        self.process_media_requests(cx);
        let Some(session) = &self.session else {
            return false;
        };
        let finished = session.finished();
        let updates = session.take();
        let mut redraw = false;
        if let Some(frame) = updates.frame
            && self.pending_frames.receive(session, frame)
        {
            if let Some((started, lead)) = self.held_frame.take() {
                lead.shown(started.elapsed());
            }
            redraw = true;
        }
        if self
            .held_frame
            .as_ref()
            .is_some_and(|(started, _)| started.elapsed() >= Duration::from_secs(3))
        {
            self.release_held_frame(cx);
            redraw = true;
        }
        // Commands such as pause can produce an empty state before mpv
        // finishes loading. Preserve the timeline and pause state meanwhile.
        let sample = updates
            .state
            .filter(|s| self.held_frame.is_none() || s.ready);
        let sampled = sample.is_some();
        if let Some(mut state) = sample {
            let audio_detected = state.ready
                && self.music.is_none()
                && self
                    .audio_detector
                    .enrich(&mut state.audio, self.library.as_ref());
            let detected = state.ready
                && self
                    .detector
                    .enrich(&mut state.subtitles, self.library.as_ref());
            if self.is_host
                && let Some(library) = &self.library
            {
                self.prefetch.update(
                    self.end_actions.prefetch.as_deref(),
                    library,
                    state.ready && !self.detector.running() && !self.audio_detector.running(),
                );
            }
            if state.ready != self.state.ready {
                cx.emit(PlayerEvent::Ready(state.ready));
            }
            let changed = state != self.state;
            redraw |= changed;
            self.state = state;
            if self.pip.is_some() && (self.state.aspect.is_some() || self.state.audio_only) {
                self.refresh_pip_aspect(cx);
            }
            self.room_clock.sample();
            self.apply_tracks(cx);
            if detected || audio_detected {
                self.complete_detection(audio_detected, cx);
                redraw = true;
            }
            // The UI can have applied the seek optimistically. Compare with
            // what the shell actually received, independently of repainting.
            let progress = (self.position_ms(), self.duration_ms(), self.paused());
            if should_report(
                self.reported,
                progress,
                self.state.ready,
                self.last_progress.elapsed(),
            ) {
                self.reported = Some(progress);
                self.last_progress = Instant::now();
                cx.emit(PlayerEvent::Progress {
                    position_ms: progress.0,
                    duration_ms: progress.1,
                    paused: progress.2,
                });
            }
            if self.state.ended && !self.handled_end {
                self.handled_end = true;
                if self.is_host {
                    cx.emit(PlayerEvent::Completed);
                    let autoplay = &self.end_actions.autoplay;
                    if self.repeat == Repeat::One
                        || (self.repeat == Repeat::All && matches!(autoplay, Autoplay::Stop))
                    {
                        self.set_paused(false, cx);
                        self.user_playback(true, cx);
                    } else {
                        if self.in_room {
                            cx.emit(PlayerEvent::RoomEnded(self.duration_ms()));
                        }
                        match autoplay {
                            Autoplay::Queue => cx.emit(PlayerEvent::Ended),
                            Autoplay::Episode { id, .. }
                                if self.music.is_some() || self.state.audio_only =>
                            {
                                cx.emit(PlayerEvent::FollowEpisode(id.clone()));
                            }
                            Autoplay::Episode { .. } => {
                                self.countdown = Some(Instant::now());
                                self.countdown_paused = false;
                            }
                            Autoplay::Stop => {}
                        }
                    }
                }
            } else if !self.state.ended {
                self.handled_end = false;
            }
        }
        if sampled {
            self.update_media_controls();
        }
        if let Some(error) = updates.error {
            if !finished {
                cx.emit(PlayerEvent::Error(error));
            } else {
                self.fail(error, cx);
            }
        }
        if finished {
            self.session = None;
            self.media.clear();
            self.state.paused = true;
            if self.state.ready {
                self.state.ready = false;
                cx.emit(PlayerEvent::Ready(false));
            }
            if self.error.is_none() {
                self.fail("The media player stopped unexpectedly.".into(), cx);
            }
            return false;
        }
        if self
            .pending_click
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(250))
        {
            self.pending_click = None;
            self.toggle_pause(cx);
        }
        if let Some(started) = self.countdown
            && !self.countdown_paused
        {
            if started.elapsed() >= COUNTDOWN {
                self.play_up_next(cx);
            }
            redraw = true;
        }
        if self.volume_hovered.is_none()
            && self.drag != Some(Drag::Volume)
            && self
                .volume_shown
                .is_some_and(|t| t.elapsed() >= HIDE_VOLUME)
        {
            self.volume_shown = None;
            redraw = true;
        }
        let idle = self.last_move.elapsed();
        if !self.cursor_idle && idle >= HIDE_CURSOR {
            // Also sample the pointer over the current layout on a paused frame.
            self.cursor_idle = true;
            redraw = true;
        }
        let pinned =
            (self.paused() && !self.fullscreen) || self.music.is_some() || self.state.audio_only;
        // Hover can keep the bars up, but a notice moving under a stationary
        // pointer must not bring them back and move itself out of the way.
        let active = self.controls_visible && (self.over_controls.active() || idle < HIDE_CONTROLS);
        let visible = active || (self.pip.is_none() && (pinned || self.interacting()));
        if visible != self.controls_visible {
            if !visible {
                let focus = self.focus.clone();
                let handle = self.pip.unwrap_or(self.main);
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, cx| {
                        if focus.contains_focused(window, cx) {
                            window.focus(&focus, cx);
                        }
                    });
                });
            }
            self.controls_visible = visible;
            self.sync_subtitle_margin();
            redraw = true;
        }
        if redraw {
            cx.notify();
        }
        true
    }
    fn interacting(&self) -> bool {
        self.menu.is_some() || self.volume_hovered.is_some() || self.drag.is_some()
    }
    fn show_controls(&mut self, cx: &mut Context<Self>) {
        self.last_move = Instant::now();
        self.cursor_idle = false;
        if !self.controls_visible {
            self.controls_visible = true;
            self.sync_subtitle_margin();
            cx.notify();
        }
    }
    fn sync_subtitle_margin(&self) {
        // libmpv specifies vertical subtitle margins in a 720-line reference
        // frame. The dock has a fixed height in device-independent units.
        let margin = if self.controls_visible && self.pip.is_none() {
            (720. * 102. / self.viewport_height.max(1.))
                .ceil()
                .clamp(22., 320.) as u32
        } else {
            22
        };
        self.send(Command::SubtitleMargin(margin));
    }

    fn can(&self, action: Action) -> bool {
        let live = self.session.is_some();
        match action {
            Action::Previous => {
                live && self.can_control
                    && (self.position_ms() > 3000
                        || self.state.ended
                        || (self.is_host && self.has_previous))
            }
            Action::Next => live && self.is_host && self.has_next,
            Action::Finish => self.countdown.is_none() && self.can(Action::PlayNow),
            Action::PlayNow => live && self.is_host && self.state.ready,

            Action::Repeat | Action::Shuffle => live && self.is_host,
            Action::Play | Action::Stop => live && self.can_control,
            Action::Audio(_) | Action::Subtitle(_) | Action::Asset(_) => {
                live && self.may_change_tracks()
            }
            Action::Quality(_) => live && self.in_room && self.is_host,
            Action::AnswerQuality(_) => {
                live && self.in_room && self.is_host && self.room.offer.is_some()
            }
            Action::Menu(Menu::Audio) => {
                live && self.may_change_tracks() && !self.state.audio.is_empty()
            }
            Action::Menu(Menu::Subtitles) => {
                live && (self.is_host || (self.may_change_tracks() && self.has_subtitles()))
            }
            Action::Search | Action::Load => live && self.state.ready && self.is_host,
            Action::Pip => live,
            Action::PlayIndex(i) | Action::PlayQueue(i) | Action::AddToQueue(i) => {
                self.is_host && self.queue.data.rows.get(i).is_some_and(|r| r.available)
            }
            Action::EditQueue(QueueChange::Earlier(i)) => self.is_host && i > 0,
            Action::EditQueue(QueueChange::Later(i)) => {
                self.is_host && i + 1 < self.queue.data.rows.len()
            }
            Action::QueueMode(_)
            | Action::PickQueue
            | Action::SwitchQueue(_)
            | Action::CreateSeason
            | Action::SelectRow(_)
            | Action::EditQueue(_) => self.is_host,
            Action::Share => self.in_room && self.is_host,
            _ => true,
        }
    }
    fn close_menu(&mut self) {
        self.queue.requested = false;
        self.menu_motion.close();
        self.menu = None;
        self.menu_cursor = None;
    }
    fn activate(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can(action) {
            return;
        }
        self.show_controls(cx);
        if let Action::Menu(menu) = action {
            if self.menu == Some(menu)
                || (menu == Menu::More && self.menu.is_some_and(|m| self.menu_motion.folded(m)))
            {
                self.close_menu();
                cx.notify();
                return;
            }
            self.queue.requested = false;
            self.menu = Some(menu);
            self.menu_motion.open(cx.reduce_motion());
            self.menu_scroll = gpui::ScrollHandle::new();
            self.menu_cursor = self
                .menu_tracks(menu)
                .iter()
                .position(|(_, selected)| *selected);
            if let Some(i) = self.menu_cursor {
                self.menu_scroll.scroll_to_item(i);
            }
            if self.menu == Some(Menu::Queue) {
                self.queue.open();
                cx.emit(PlayerEvent::QueueRequest(QueueRequest::Refresh));
            }
            self.volume_shown = None;
            self.volume_hovered = None;
            cx.notify();
            return;
        }
        if self.queue.activate(action, cx) {
            cx.notify();
            return;
        }
        if self.menu.is_some() {
            self.close_menu();
        }
        match action {
            Action::Back => {
                self.countdown = None;
                self.countdown_paused = false;
                cx.emit(PlayerEvent::Back)
            }
            Action::Close => cx.emit(PlayerEvent::Stopped),
            Action::Exit => cx.emit(PlayerEvent::CloseWindow),
            Action::Open => cx.emit(PlayerEvent::OpenFile),
            Action::Minimize => window.minimize_window(),
            Action::Maximize => crate::window_controls::toggle_maximize(window),
            Action::Play => self.toggle_pause(cx),
            Action::Stop if self.in_room => {
                self.set_paused(true, cx);
                self.user_seek(0, cx);
            }
            Action::Stop => cx.emit(PlayerEvent::Stopped),
            Action::Next => {
                self.countdown = None;
                cx.emit(PlayerEvent::Next);
            }
            Action::Previous if self.position_ms() > 3000 || self.state.ended => {
                self.user_seek(0, cx)
            }
            Action::Previous => cx.emit(PlayerEvent::Previous),
            Action::Shuffle => {
                self.shuffle = !self.shuffle;
                cx.emit(PlayerEvent::Shuffle(self.shuffle));
            }
            Action::Repeat => {
                self.repeat = match self.repeat {
                    Repeat::Off => Repeat::All,
                    Repeat::All => Repeat::One,
                    Repeat::One => Repeat::Off,
                };
                cx.emit(PlayerEvent::Loop(self.repeat));
            }
            Action::Fullscreen => {
                if self.pip.is_some() {
                    self.restore_main(cx);
                } else {
                    window.toggle_fullscreen();
                }
            }
            Action::Pip => {
                if self.pip.is_some() {
                    self.restore_main(cx);
                } else {
                    self.show_pip(window, cx);
                }
            }
            Action::Sound => {
                if self.phone_sound.take().is_some() {
                    self.volume.muted = false;
                    cx.emit(PlayerEvent::TakeSoundBack);
                } else {
                    self.volume.muted = !self.volume.muted;
                }
                self.send(Command::Muted(self.volume.muted));
                self.volume_shown = Some(Instant::now());
            }
            Action::Audio(id) => {
                self.manual_audio = true;
                self.tracks
                    .remember(self.show_key.as_deref(), false, id, &self.state.audio);
                self.send(Command::Audio(id));
                let sub = self.preferred_subtitle(Some(id), true);
                self.choose_tracks(Some(id), sub, cx);
            }
            Action::Subtitle(id) => {
                self.tracks
                    .remember(self.show_key.as_deref(), true, id, &self.state.subtitles);
                self.manual_subtitles = true;
                self.choose_tracks(None, Some(id), cx);
            }
            Action::Asset(index) => {
                self.choose_asset(index, cx);
            }
            Action::AnswerQuality(switch) => {
                self.room.offer = None;
                cx.emit(PlayerEvent::AnswerQuality(switch));
            }
            Action::Quality(index) => {
                if let Some(quality) = self.room.choices.get(index) {
                    cx.emit(PlayerEvent::Quality(quality.clone()));
                }
            }
            Action::Load => self.select_subtitle(cx),
            Action::Search => cx.emit(PlayerEvent::SearchSubtitles),
            Action::PlayIndex(i) | Action::PlayQueue(i) => cx.emit(PlayerEvent::PlayIndex(i)),
            Action::Queue => cx.emit(PlayerEvent::Queue),
            Action::RoomLibrary => cx.emit(PlayerEvent::RoomLibrary),
            Action::AddToQueue(i) => cx.emit(PlayerEvent::QueueRequest(QueueRequest::Add(i))),
            Action::Participants => cx.emit(PlayerEvent::Participants),
            Action::Voice => cx.emit(PlayerEvent::Voice),
            Action::Mic => cx.emit(PlayerEvent::ToggleMic),
            Action::Leave => cx.emit(PlayerEvent::LeaveRoom),
            Action::Copy => cx.emit(PlayerEvent::CopyInvite),
            Action::Share => {
                self.shared_controls = !self.shared_controls;
                cx.emit(PlayerEvent::SharedControls(self.shared_controls));
            }
            Action::CancelNext => {
                self.countdown = None;
                self.countdown_paused = false;
                self.update_media_controls();
            }
            Action::PlayNow => self.play_up_next(cx),
            Action::Finish => {
                cx.emit(PlayerEvent::Completed);
                if let Some(id) = &self.end_actions.next_episode {
                    cx.emit(PlayerEvent::FollowEpisode(id.clone()));
                }
            }
            Action::Menu(_)
            | Action::QueueMode(_)
            | Action::PickQueue
            | Action::SwitchQueue(_)
            | Action::CreateSeason
            | Action::SelectRow(_)
            | Action::EditQueue(_) => unreachable!(),
        }
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        if stroke.modifiers.control || stroke.modifiers.alt || stroke.modifiers.platform {
            return;
        }
        let key = stroke.key.as_str();
        if key == "space"
            && !self.focus.is_focused(window)
            && !self.seek_focus.is_focused(window)
            && !self.volume_focus.is_focused(window)
        {
            return;
        }
        if event.is_held && !matches!(key, "left" | "right" | "up" | "down") {
            return;
        }
        if self.menu_key(key, window, cx) {
            self.show_controls(cx);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        let action = match key {
            "space" => Some(Action::Play),
            "xf86audioplay" | "mediaplaypause" | "media-play-pause" => {
                if self
                    .system_button
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(400))
                {
                    return;
                }
                Some(Action::Play)
            }
            "xf86audiopause" if self.intends_playback() => Some(Action::Play),
            "xf86audionext" => Some(Action::Next),
            "xf86audioprev" => Some(Action::Previous),
            "s" => Some(Action::Stop),
            "m" => Some(Action::Sound),
            "p" => Some(Action::Previous),
            "n" => Some(Action::Next),
            "r" => Some(Action::Shuffle),
            "l" => Some(Action::Repeat),
            "f" | "f11" => Some(Action::Fullscreen),
            "i" => Some(Action::Pip),
            "v" if self.in_room && self.pip == Some(window.window_handle()) => {
                self.voice_key(true, cx);
                None
            }
            "left" | "right" => {
                self.user_seek(
                    self.position_ms() + if key == "right" { 10_000 } else { -10_000 },
                    cx,
                );
                None
            }
            "up" | "down" => {
                self.adjust_volume(if key == "up" { 5 } else { -5 }, cx);
                None
            }
            "tab" => {
                if self.controls_visible {
                    if stroke.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                }
                None
            }
            "escape" if self.countdown.is_some() => Some(Action::CancelNext),
            "escape" if self.pip.is_some() => Some(Action::Pip),
            "escape" if window.is_fullscreen() => Some(Action::Fullscreen),
            _ => return,
        };
        self.show_controls(cx);
        if let Some(action) = action {
            self.activate(action, window, cx);
        }
        cx.stop_propagation();
        cx.notify();
    }
}

// Limit the software framebuffer while preserving the viewport's aspect ratio.
pub(crate) fn output_size(window: &Window) -> (u32, u32) {
    let viewport = window.viewport_size();
    let w = f32::from(viewport.width).max(1.);
    let h = f32::from(viewport.height).max(1.);
    let scale = window.scale_factor().min(3840. / w).min(2160. / h);
    (
        (w * scale).round().max(1.) as u32,
        (h * scale).round().max(1.) as u32,
    )
}

impl Player {
    fn show_pip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let display = window.display(cx);
        let display_id = display.as_ref().map(|display| display.id());
        let work = display
            .map(|display| display.visible_bounds())
            .unwrap_or_else(|| window.bounds());
        let aspect = self.pip_ratio();
        let bounds = pip::fit(self.pip_bounds, work, aspect);
        let player = cx.entity();
        // Window creation may render synchronously. Wait until this entity is no
        // longer borrowed by the button or key handler.
        cx.defer(move |cx| {
            if player.read(cx).session.is_none() || player.read(cx).pip.is_some() {
                return;
            }
            let result = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    display_id,
                    titlebar: None,
                    window_min_size: Some(size(px(135.), px(135.))),
                    is_minimizable: false,
                    window_decorations: Some(WindowDecorations::Client),
                    // The floating player usually runs without keyboard focus.
                    inactive_frame_interval: None,
                    kind: WindowKind::Floating,
                    app_id: Some("BlackPearl".into()),
                    ..Default::default()
                },
                move |window, cx| {
                    let handle = window.window_handle();
                    window.set_window_title("BlackPearl · Picture in picture");
                    pip::set_hints(window, aspect, None);
                    player.update(cx, |this, cx| {
                        this.pip = Some(handle);
                        this.pip_aspect = aspect;
                        this.fullscreen = false;
                        this.pip_bounds = Some(bounds);
                        cx.observe_window_bounds(window, |player, window, _| {
                            if player.pip == Some(window.window_handle()) {
                                player.pip_bounds = Some(window.bounds());
                            }
                        })
                        .detach();
                        cx.observe_window_activation(window, |player, window, cx| {
                            if !window.is_window_active() {
                                player.voice_key(false, cx)
                            }
                        })
                        .detach();
                        cx.emit(PlayerEvent::Back);
                        this.focus(window, cx);
                        this.volume_hovered = None;
                        this.volume_shown = None;
                        this.controls_visible = false;
                        this.sync_subtitle_margin();
                    });
                    let weak = player.downgrade();
                    window.on_window_should_close(cx, move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if this.pip == Some(handle) {
                                this.pip = None;
                                this.restore_main(cx);
                            }
                        });
                        true
                    });
                    player.clone()
                },
            );
            cx.spawn(async move |_cx| {
                if let Err(e) = result.await {
                    eprintln!("Could not create picture-in-picture window: {e}");
                }
            })
            .detach();
        });
    }
    fn close_pip(&mut self, cx: &mut Context<Self>) {
        self.voice_key(false, cx);
        if let Some(handle) = self.pip.take() {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
            self.sync_subtitle_margin();
        }
    }
    fn restore_main(&mut self, cx: &mut Context<Self>) {
        self.close_pip(cx);
        let main = self.main;
        cx.defer(move |cx| {
            let _ = main.update(cx, |_, window, _| window.activate_window());
        });
        cx.emit(PlayerEvent::ReturnToPlayer);
    }
}

impl Player {
    pub fn set_episode_action(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.episode_action = enabled;
        cx.notify();
    }
    pub(crate) fn refresh_queue_choices(
        &mut self,
        choices: Vec<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        self.queue.data.choices = choices;
        cx.notify();
    }
    pub(crate) fn set_queue(&mut self, data: QueueData, cx: &mut Context<Self>) {
        self.queue.update(data);
        cx.notify();
    }
    pub(crate) fn queue_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.queue.error = Some(message);
        cx.notify();
    }
    pub fn set_room_status(
        &mut self,
        members: Vec<String>,
        voice: VoiceStatus,
        shared: bool,
        cx: &mut Context<Self>,
    ) {
        self.members = members;
        self.voice = voice;
        self.shared_controls = shared;
        cx.notify();
    }
    /// Only the desktop worker receives the local path. It must never enter
    /// the JSON snapshot sent to a paired phone.
    pub fn phone_sound_source(&self) -> Option<(PathBuf, Option<usize>, i64, i64, bool)> {
        if self.in_room || !self.state.ready || self.session.is_none() || self.duration_ms() <= 0 {
            return None;
        }
        let audio = self
            .state
            .audio
            .iter()
            .filter(|t| t.external.is_none())
            .position(|t| t.selected);
        let playing = !self.paused();
        // mpv's playback clock already refers to the displayed picture.
        let elapsed = if playing {
            self.room_clock.elapsed_ms()
        } else {
            0
        };
        Some((
            self.local_path.clone()?,
            audio,
            self.duration_ms(),
            self.position_ms()
                .saturating_add(elapsed)
                .min(self.duration_ms()),
            playing,
        ))
    }
    pub fn set_phone_sound(&mut self, phone: Option<String>, cx: &mut Context<Self>) {
        if self.phone_sound == phone {
            return;
        }
        self.phone_sound = phone;
        self.send(Command::Muted(
            self.volume.muted || self.phone_sound.is_some(),
        ));
        cx.notify();
    }
    pub fn phone_state(&self) -> serde_json::Value {
        use serde_json::json;
        let tracks = |tracks: &[native::Track]| {
            tracks
                .iter()
                .map(|track| {
                    let (name, detail) = languages::parts(track);
                    json!({"id":track.id, "name":name, "detail":detail})
                })
                .collect::<Vec<_>>()
        };
        let selected = |tracks: &[native::Track]| tracks.iter().find(|t| t.selected).map(|t| t.id);
        let (subtitles, selected_subtitle) = if self.in_room {
            self.room.phone_subtitles(&self.state.subtitles)
        } else {
            (
                tracks(&self.state.subtitles),
                selected(&self.state.subtitles),
            )
        };
        json!({
            "media":self.session.is_some(),"title":self.title,"detail":self.caption,
            "playing":self.intends_playback(),"positionMs":self.position_ms(),"durationMs":self.duration_ms(),
            "volume":self.volume(),"muted":self.volume.muted,"phoneSound":self.phone_sound.is_some(),"loop":match self.repeat{Repeat::Off=>"off",Repeat::All=>"all",Repeat::One=>"one"},
            "shuffle":self.shuffle,"fullscreen":self.fullscreen,
            "hasPrevious":self.can(Action::Previous),"hasNext":self.can(Action::Next),
            "canControl":self.can_control,"canChangeTracks":self.state.ready && self.may_change_tracks(),
            "audioTracks":tracks(&self.state.audio),"subtitleTracks":subtitles,
            "audioTrack":selected(&self.state.audio),"subtitleTrack":selected_subtitle.unwrap_or(-1)
        })
    }
    pub fn phone_command(
        &mut self,
        action: &str,
        value: Option<i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_none() && !matches!(action, "volume" | "mute") {
            return;
        }
        let action = match (action, value) {
            ("toggle", _) => Action::Play,
            ("play", _) if self.countdown.is_some() && !self.countdown_paused => Action::PlayNow,
            ("play", _) if !self.intends_playback() => Action::Play,
            ("pause", _) if self.intends_playback() => Action::Play,
            ("seek-by", Some(delta)) => {
                return self.user_seek(self.position_ms().saturating_add(delta), cx);
            }
            ("seek-to", Some(ms)) => return self.user_seek(ms, cx),
            ("previous", _) => Action::Previous,
            ("next", _) => Action::Next,
            ("stop", _) => Action::Stop,
            ("loop", _) => Action::Repeat,
            ("shuffle", _) => Action::Shuffle,
            ("fullscreen", _) => Action::Fullscreen,
            ("audio-track", Some(id))
                if self.may_change_tracks() && self.state.audio.iter().any(|t| t.id == id) =>
            {
                Action::Audio(id)
            }
            ("subtitle-track", Some(id)) if self.may_change_tracks() => {
                if self.in_room {
                    let Some(action) = self.room.phone_choice(&self.state.subtitles, id) else {
                        return;
                    };
                    action
                } else if id == -1 || self.state.subtitles.iter().any(|t| t.id == id) {
                    Action::Subtitle(id)
                } else {
                    return;
                }
            }
            ("mute", _) => Action::Sound,
            ("volume", Some(vol)) => return self.set_volume(vol.clamp(0, 100) as u8, cx),
            _ => return,
        };
        self.activate(action, window, cx);
    }
}

fn should_report(
    last: Option<(i64, i64, bool)>,
    now: (i64, i64, bool),
    ready: bool,
    elapsed: Duration,
) -> bool {
    ready
        && last != Some(now)
        && (now.2 || last.is_none_or(|old| old.2) || elapsed >= Duration::from_millis(450))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn picture(width: u32) -> Arc<RenderImage> {
        Arc::new(RenderImage::new([image::Frame::new(
            image::RgbaImage::new(width, 1),
        )]))
    }

    #[test]
    fn two_arrivals_before_a_refresh_get_one_paint_each() {
        let mut frames = PendingFrames::default();
        let start = Instant::now();
        let refresh = Duration::from_micros(16_667);
        let a = picture(2);
        let b = picture(2);
        frames.push(a.clone(), Some(start));
        frames.push(b.clone(), Some(start + Duration::from_millis(14)));
        let paint = start + Duration::from_millis(18);
        assert_eq!(frames.take(paint, refresh).unwrap().id, a.id);
        assert_eq!(frames.take(paint + refresh, refresh).unwrap().id, b.id);
        assert!(frames.take(paint + refresh * 2, refresh).is_none());
    }

    #[test]
    fn a_late_paused_or_resized_window_goes_straight_to_the_latest_picture() {
        for (age_ms, interval_ms, width) in [(26, 33, 2), (13, 8, 2), (9, 0, 2), (14, 16, 3)] {
            let mut frames = PendingFrames::default();
            let start = Instant::now();
            let paint = start + Duration::from_millis(age_ms);
            let refresh = Duration::from_millis(interval_ms);
            frames.push(picture(2), Some(start));
            let latest = picture(width);
            frames.push(latest.clone(), Some(paint));
            assert_eq!(frames.take(paint, refresh).unwrap().id, latest.id);
            assert!(frames.take(paint, refresh).is_none());
        }
    }

    #[test]
    fn a_hidden_window_retains_at_most_two_pending_images() {
        let mut frames = PendingFrames::default();
        let start = Instant::now();
        let first = picture(2);
        frames.push(first.clone(), Some(start));
        frames.push(picture(2), Some(start + Duration::from_millis(16)));
        let last = picture(2);
        frames.push(last.clone(), Some(start + Duration::from_millis(33)));
        assert_eq!(Arc::strong_count(&first), 1);
        let visible = start + Duration::from_secs(1);
        assert_eq!(
            frames.take(visible, Duration::from_millis(16)).unwrap().id,
            last.id
        );
        assert!(frames.latest.is_none());
    }

    #[test]
    fn paused_seeks_are_never_throttled_or_repeated() {
        let short = Duration::from_millis(90);
        let first = (12_125, 100_000, true);
        let second = (22_125, 100_000, true);
        assert!(should_report(None, first, true, short));
        assert!(should_report(Some(first), second, true, short));
        assert!(!should_report(
            Some(second),
            second,
            true,
            Duration::from_secs(2)
        ));
        let playing = (22_125, 100_000, false);
        assert!(should_report(Some(second), playing, true, short));
        assert!(!should_report(
            Some(playing),
            (22_215, 100_000, false),
            true,
            short
        ));
        assert!(should_report(
            Some(playing),
            (22_615, 100_000, false),
            true,
            Duration::from_millis(490)
        ));
        assert!(!should_report(None, first, false, short));
    }
}
