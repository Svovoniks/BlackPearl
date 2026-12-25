//! BlackPearl's player owns playback independently of the current page. The full
//! player and picture-in-picture use the same entity, decoder, and playback clock.
mod controls;
mod detection;
mod languages;
mod media;
mod native;
mod room;
mod sync;

use crate::theme::Theme;
use gpui::{
    AnyWindowHandle, App, Bounds, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    PathPromptOptions, RenderImage, Task, Window, WindowBounds, WindowDecorations, WindowKind,
    WindowOptions, prelude::*, px, size,
};
use languages::Preferences;
pub(crate) use native::finish_shutdown;
use native::{Command, Playback, Session};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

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
        subtitles: Option<i32>,
    },
    SubtitleAsset(String),
    AddRoomSubtitle(PathBuf),
    Quality(String),
    Ready(bool),
    LeaveRoom,
    CopyInvite,
    SharedControls(bool),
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
    Asset(usize),
    Quality(usize),
    Queue,
    Participants,
    Voice,
    Mic,
    Copy,
    Leave,
    Share,
    Open,
    CancelNext,
    PlayNow,
}

#[derive(Default)]
struct Music {
    cover: Option<PathBuf>,
    artist: String,
    album: String,
}

const COUNTDOWN: Duration = Duration::from_secs(15);
const HIDE_CONTROLS: Duration = Duration::from_millis(2600);
const HIDE_VOLUME: Duration = Duration::from_millis(1500);

pub struct Player {
    focus: FocusHandle,
    library: Option<crate::library::Library>,
    detector: detection::Detector,
    audio_detector: detection::Detector,
    voice_pressed: bool,
    voice_duck: f32,
    media: media::Controls,
    system_button: Option<Instant>,
    countdown_paused: Option<Instant>,
    theme: Theme,
    session: Option<Session>,
    poller: Option<Task<()>>,
    frame: Option<Arc<RenderImage>>,
    state: Playback,
    generation: u64,
    title: String,
    caption: String,
    music: Option<Music>,
    error: Option<String>,
    volume: u8,
    muted: bool,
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
    queue_rows: Vec<(String, bool)>,
    queue_detail: String,
    queue_current: Option<usize>,
    queue_mode: bool,
    members: Vec<String>,
    voice: bool,
    mic_muted: bool,
    fullscreen: bool,
    episode_action: bool,
    has_previous: bool,
    has_next: bool,
    in_room: bool,
    can_control: bool,
    is_host: bool,
    shared_controls: bool,
    next: Option<(String, String, Option<PathBuf>)>,
    countdown: Option<Instant>,
    handled_end: bool,
    menu: Option<Menu>,
    drag: Option<Drag>,
    scrub: Option<i64>,
    volume_shown: Option<Instant>,
    volume_hovered: bool,
    pending_click: Option<Instant>,
    last_move: Instant,
    controls_visible: bool,
    over_controls: bool,
    last_progress: Instant,
    reported: Option<(i64, i64, bool)>,
    viewport_height: f32,
    size: (u32, u32),
    pip: Option<AnyWindowHandle>,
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
            if let Some(frame) = this.frame.take() {
                cx.drop_image(frame, None);
            }
        })
        .detach();
        Self {
            focus: cx.focus_handle(),
            library: None,
            detector: Default::default(),
            audio_detector: Default::default(),
            voice_pressed: false,
            voice_duck: 1.,
            media: media::Controls::new(window),
            system_button: None,
            countdown_paused: None,
            theme: Theme::new("sage", false),
            session: None,
            poller: None,
            frame: None,
            state: Playback {
                paused: true,
                ..Default::default()
            },
            generation: 0,
            title: String::new(),
            caption: String::new(),
            music: None,
            error: None,
            volume: 80,
            muted: false,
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
            queue_rows: Vec::new(),
            queue_detail: String::new(),
            queue_current: None,
            queue_mode: false,
            members: vec![],
            voice: false,
            mic_muted: false,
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
            next: None,
            countdown: None,
            handled_end: false,
            menu: None,
            drag: None,
            scrub: None,
            volume_shown: None,
            volume_hovered: false,
            pending_click: None,
            last_move: Instant::now(),
            controls_visible: true,
            over_controls: false,
            last_progress: Instant::now(),
            reported: None,
            viewport_height: window.viewport_size().height.into(),
            size: output_size(window),
            pip: None,
            main: window.window_handle(),
        }
    }

    pub fn set_library(&mut self, library: crate::library::Library) {
        self.library = Some(library);
    }
    pub fn open(&mut self, path: PathBuf, title: String, start_ms: i64, cx: &mut Context<Self>) {
        self.clear_session(cx);
        self.title = title;
        self.local_path = (!path.to_string_lossy().contains("://")).then(|| path.clone());
        self.detector = detection::Detector::new(path.clone(), false);
        self.audio_detector = detection::Detector::new(path.clone(), true);
        self.state.position = start_ms.max(0);
        self.state.paused = false;
        self.last_progress = Instant::now();
        cx.emit(PlayerEvent::Ready(false));
        let options = native::Options {
            path,
            start_ms,
            volume: self.effective_volume(),
            muted: self.muted || self.phone_sound.is_some(),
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
        self.session = Some(session);
        self.sync_subtitle_margin();
        self.poller = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(15))
                    .await;
                if !matches!(this.update(cx, |this, cx| this.tick(cx)), Ok(true)) {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn clear_session(&mut self, cx: &mut Context<Self>) {
        self.voice_key(false, cx);
        self.generation = self.generation.wrapping_add(1);
        self.poller = None;
        self.session = None;
        if let Some(frame) = self.frame.take() {
            cx.drop_image(frame, None);
        }
        self.state = Playback {
            paused: true,
            ..Default::default()
        };
        self.reported = None;
        self.title.clear();
        self.local_path = None;
        self.detector = Default::default();
        self.audio_detector = Default::default();
        self.caption.clear();
        self.music = None;
        self.error = None;
        self.episode_action = false;
        self.tracks_set = false;
        self.show_key = None;
        self.room_clock = Default::default();
        self.room = Default::default();
        self.manual_subtitles = false;
        self.manual_audio = false;
        self.default_subtitle = -1;
        self.countdown = None;
        self.countdown_paused = None;
        self.handled_end = false;
        self.menu = None;
        self.drag = None;
        self.scrub = None;
        self.volume_shown = None;
        self.pending_click = None;
        self.volume_hovered = false;
        self.last_move = Instant::now();
        self.controls_visible = true;
        self.over_controls = false;
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.clear_session(cx);
        self.media.clear();
        self.close_pip(cx);
        self.next = None;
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
        self.can_control = can_control || self.is_host;
        if !is_host {
            self.shared_controls = can_control;
        }
        cx.notify();
    }
    pub fn set_up_next(
        &mut self,
        next: Option<(String, String, Option<PathBuf>)>,
        cx: &mut Context<Self>,
    ) {
        self.next = next;
        if self.next.is_none() {
            self.countdown = None;
        }
        cx.notify();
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
        self.volume
    }
    pub fn set_rate(&mut self, rate: f64, _: &mut Context<Self>) {
        self.send(Command::Speed(rate));
    }
    fn effective_volume(&self) -> u8 {
        (self.voice_duck * f32::from(self.volume)).round() as u8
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
        self.volume = volume.min(100);
        self.send(Command::Volume(self.effective_volume()));
        if self.muted && self.volume > 0 && self.phone_sound.is_none() {
            self.muted = false;
            self.send(Command::Muted(false));
        }
        cx.notify();
    }
    fn adjust_volume(&mut self, delta: i32, cx: &mut Context<Self>) {
        self.set_volume((i32::from(self.volume) + delta).clamp(0, 100) as u8, cx);
        self.volume_shown = Some(Instant::now());
        self.show_controls(cx);
    }
    pub fn seek(&mut self, position_ms: i64, cx: &mut Context<Self>) {
        let duration = self.duration_ms();
        let ms = position_ms.clamp(0, if duration > 0 { duration } else { i64::MAX });
        self.countdown = None;
        self.state.position = ms;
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
        if let Some(start) = self.countdown {
            if let Some(paused) = self.countdown_paused.take() {
                self.countdown = Some(start + paused.elapsed());
            } else {
                self.countdown_paused = Some(Instant::now());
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
    fn fail(&mut self, error: String, cx: &mut Context<Self>) {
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

    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        self.process_media_requests(cx);
        let Some(session) = &self.session else {
            return false;
        };
        let finished = session.finished();
        let updates = session.take();
        let mut redraw = false;
        if let Some(frame) = updates.frame
            && let Some(rgba) = image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra)
        {
            // GPUI's sprite atlas expects BGRA bytes in an image::Frame.
            let image = Arc::new(RenderImage::new([image::Frame::new(rgba)]));
            if let Some(previous) = self.frame.replace(image) {
                cx.drop_image(previous, None);
            }
            redraw = true;
        }
        let sampled = updates.state.is_some();
        if let Some(mut state) = updates.state {
            let audio_detected = state.ready
                && self.music.is_none()
                && self
                    .audio_detector
                    .enrich(&mut state.audio, self.library.as_ref());
            let detected = state.ready
                && self
                    .detector
                    .enrich(&mut state.subtitles, self.library.as_ref());
            if state.ready != self.state.ready {
                cx.emit(PlayerEvent::Ready(state.ready));
            }
            let changed = state != self.state;
            redraw |= changed;
            self.state = state;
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
                    if self.repeat == Repeat::One {
                        self.set_paused(false, cx);
                    } else if self.next.is_some() && self.music.is_none() && !self.state.audio_only
                    {
                        self.countdown = Some(Instant::now());
                        self.countdown_paused = None;
                    } else {
                        cx.emit(PlayerEvent::Ended);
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
            && self.countdown_paused.is_none()
        {
            if started.elapsed() >= COUNTDOWN {
                self.countdown = None;
                cx.emit(PlayerEvent::Ended);
            }
            redraw = true;
        }
        if !self.volume_hovered
            && self.drag != Some(Drag::Volume)
            && self
                .volume_shown
                .is_some_and(|t| t.elapsed() >= HIDE_VOLUME)
        {
            self.volume_shown = None;
            redraw = true;
        }
        let visible = self.paused()
            || self.music.is_some()
            || self.state.audio_only
            || self.menu.is_some()
            || self.over_controls
            || self.drag.is_some()
            || self.last_move.elapsed() < HIDE_CONTROLS;
        if visible != self.controls_visible {
            self.controls_visible = visible;
            self.sync_subtitle_margin();
            redraw = true;
        }
        if redraw {
            cx.notify();
        }
        true
    }
    fn show_controls(&mut self, cx: &mut Context<Self>) {
        self.last_move = Instant::now();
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
            Action::PlayNow => live && self.is_host && self.state.ready,

            Action::Repeat | Action::Shuffle => live && self.is_host,
            Action::Play | Action::Stop => live && self.can_control,
            Action::Audio(_) | Action::Subtitle(_) | Action::Asset(_) => {
                live && self.may_change_tracks()
            }
            Action::Quality(_) => live && self.in_room && self.is_host,
            Action::Search | Action::Load => live && self.is_host,
            Action::Pip => live,
            Action::PlayIndex(i) => self.is_host && self.queue_rows.get(i).is_some_and(|r| r.1),
            Action::Share => self.in_room && self.is_host,
            _ => true,
        }
    }
    fn activate(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can(action) {
            return;
        }
        self.show_controls(cx);
        if let Action::Menu(menu) = action {
            self.menu = if self.menu == Some(menu) {
                None
            } else {
                Some(menu)
            };
            self.volume_shown = None;
            cx.notify();
            return;
        }
        self.menu = None;
        match action {
            Action::Back => cx.emit(PlayerEvent::Back),
            Action::Close => cx.emit(PlayerEvent::Stopped),
            Action::Exit => cx.emit(PlayerEvent::CloseWindow),
            Action::Open => cx.emit(PlayerEvent::OpenFile),
            Action::Minimize => window.minimize_window(),
            Action::Maximize => window.zoom_window(),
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
                    self.muted = false;
                    cx.emit(PlayerEvent::TakeSoundBack);
                } else {
                    self.muted = !self.muted;
                }
                self.send(Command::Muted(self.muted));
                self.volume_shown = Some(Instant::now());
            }
            Action::Audio(id) => {
                self.manual_audio = true;
                self.tracks
                    .remember(self.show_key.as_deref(), false, id, &self.state.audio);
                self.send(Command::Audio(id));
                let sub = self.preferred_subtitle(Some(id), true);
                if let Some(sub) = sub {
                    self.send(Command::Subtitle(sub));
                }
                self.publish_tracks(Some(id), sub, cx);
            }
            Action::Subtitle(id) => {
                self.tracks
                    .remember(self.show_key.as_deref(), true, id, &self.state.subtitles);
                self.manual_subtitles = true;
                self.send(Command::Subtitle(id));
                self.publish_tracks(None, Some(id), cx);
            }
            Action::Asset(index) => {
                if let Some((id, _, _)) = self.room.assets.get(index) {
                    self.manual_subtitles = true;
                    cx.emit(PlayerEvent::SubtitleAsset(id.clone()));
                }
            }
            Action::Quality(index) => {
                if let Some(quality) = self.room.choices.get(index) {
                    cx.emit(PlayerEvent::Quality(quality.clone()));
                }
            }
            Action::Load => self.select_subtitle(cx),
            Action::Search => cx.emit(PlayerEvent::SearchSubtitles),
            Action::PlayIndex(i) => cx.emit(PlayerEvent::PlayIndex(i)),
            Action::Queue => cx.emit(PlayerEvent::Queue),
            Action::Participants => cx.emit(PlayerEvent::Participants),
            Action::Voice => cx.emit(PlayerEvent::Voice),
            Action::Mic => cx.emit(PlayerEvent::ToggleMic),
            Action::Leave => cx.emit(PlayerEvent::LeaveRoom),
            Action::Copy => cx.emit(PlayerEvent::CopyInvite),
            Action::Share => {
                self.shared_controls = !self.shared_controls;
                cx.emit(PlayerEvent::SharedControls(self.shared_controls));
            }
            Action::CancelNext => self.countdown = None,
            Action::PlayNow => {
                self.countdown = None;
                cx.emit(PlayerEvent::Ended);
            }
            Action::Menu(_) => unreachable!(),
        }
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        if stroke.modifiers.control || stroke.modifiers.alt || stroke.modifiers.platform {
            return;
        }
        let key = stroke.key.as_str();
        if event.is_held && !matches!(key, "left" | "right" | "up" | "down") {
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
            "tab" => None,
            "escape" if self.menu.is_some() => {
                self.menu = None;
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
fn output_size(window: &Window) -> (u32, u32) {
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
        let bounds = window
            .display(cx)
            .map(|display| display.bounds())
            .unwrap_or_else(|| window.bounds());
        let dimensions = size(px(448.), px(252.));
        let origin = gpui::point(
            bounds.right() - dimensions.width - px(28.),
            bounds.bottom() - dimensions.height - px(70.),
        );
        let player = cx.entity();
        // Window creation may render synchronously. Wait until this entity is no
        // longer borrowed by the button or key handler.
        cx.defer(move |cx| {
            if player.read(cx).session.is_none() || player.read(cx).pip.is_some() {
                return;
            }
            let result = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, dimensions))),
                    titlebar: None,
                    window_min_size: Some(size(px(248.), px(140.))),
                    window_decorations: Some(WindowDecorations::Client),
                    kind: WindowKind::Floating,
                    app_id: Some("BlackPearl".into()),
                    ..Default::default()
                },
                move |window, cx| {
                    let handle = window.window_handle();
                    player.update(cx, |this, cx| {
                        this.pip = Some(handle);
                        cx.observe_window_activation(window, |player, window, cx| {
                            if !window.is_window_active() {
                                player.voice_key(false, cx)
                            }
                        })
                        .detach();
                        cx.emit(PlayerEvent::Back);
                        this.focus(window, cx);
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
    pub fn set_queue(
        &mut self,
        rows: Vec<(String, bool)>,
        detail: String,
        current: Option<usize>,
        queue_mode: bool,
        cx: &mut Context<Self>,
    ) {
        self.queue_rows = rows;
        self.queue_detail = detail;
        self.queue_current = current;
        self.queue_mode = queue_mode;
        cx.notify();
    }
    pub fn set_room_status(
        &mut self,
        members: Vec<String>,
        voice: bool,
        muted: bool,
        shared: bool,
        cx: &mut Context<Self>,
    ) {
        self.members = members;
        self.voice = voice;
        self.mic_muted = muted;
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
        self.send(Command::Muted(self.muted || self.phone_sound.is_some()));
        cx.notify();
    }
    pub fn phone_state(&self) -> serde_json::Value {
        use serde_json::json;
        let tracks = |tracks: &[native::Track]| {
            tracks.iter().map(|track|
            json!({"id":track.id,"name":languages::label(track),"detail":track.language})).collect::<Vec<_>>()
        };
        let selected = |tracks: &[native::Track]| tracks.iter().find(|t| t.selected).map(|t| t.id);
        json!({
            "media":self.session.is_some(),"title":self.title,"detail":self.caption,
            "playing":!self.paused(),"positionMs":self.position_ms(),"durationMs":self.duration_ms(),
            "volume":self.volume(),"muted":self.muted,"phoneSound":self.phone_sound.is_some(),"loop":match self.repeat{Repeat::Off=>"off",Repeat::All=>"all",Repeat::One=>"one"},
            "shuffle":self.shuffle,"fullscreen":self.fullscreen,
            "hasPrevious":self.can(Action::Previous),"hasNext":self.can(Action::Next),
            "canControl":self.can_control,"canChangeTracks":self.state.ready && self.may_change_tracks(),
            "audioTracks":tracks(&self.state.audio),"subtitleTracks":tracks(&self.state.subtitles),
            "audioTrack":selected(&self.state.audio),"subtitleTrack":selected(&self.state.subtitles).unwrap_or(-1)
        })
    }
    pub fn phone_command(
        &mut self,
        action: &str,
        value: Option<i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_none() && !(action == "mute" && self.phone_sound.is_some()) {
            return;
        }
        let action = match (action, value) {
            ("toggle", _) => Action::Play,
            ("play", _) if self.paused() => Action::Play,
            ("pause", _) if !self.paused() => Action::Play,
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
            ("subtitle-track", Some(id))
                if self.may_change_tracks()
                    && (id == -1 || self.state.subtitles.iter().any(|t| t.id == id)) =>
            {
                Action::Subtitle(id)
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
