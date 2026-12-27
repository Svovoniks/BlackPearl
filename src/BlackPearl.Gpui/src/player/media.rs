//! OS controls never mutate playback from a D-Bus or WinRT callback. Commands
//! re-enter the same GPUI actions as local controls, with current room rights.
use super::*;
use std::sync::mpsc::{self, Receiver};

#[cfg(target_os = "linux")]
#[path = "media/mpris.rs"]
mod platform;
#[cfg(windows)]
#[path = "media/windows.rs"]
mod platform;
#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    use super::*;
    pub(super) struct Transport;
    impl Transport {
        pub fn new(_: &Window, _: mpsc::Sender<Request>) -> Self {
            Self
        }
        pub fn publish(&mut self, _: Snapshot) {}
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Snapshot {
    generation: u64,
    active: bool,
    playing: bool,
    can_control: bool,
    previous: bool,
    next: bool,
    music: bool,
    title: String,
    artist: String,
    album: String,
    duration_ms: i64,
    position_ms: i64,
    volume: u8,
}

#[derive(Copy, Clone)]
enum Request {
    Play(bool),
    Next,
    Previous,
    Stop,
    #[cfg(target_os = "linux")]
    Toggle,
    #[cfg(target_os = "linux")]
    Seek(i64),
    #[cfg(target_os = "linux")]
    Volume(u8),
    #[cfg(target_os = "linux")]
    Raise,
}

pub(super) struct Controls {
    transport: platform::Transport,
    rx: Receiver<Request>,
    last: Snapshot,
}
impl Controls {
    pub fn new(window: &Window) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            transport: platform::Transport::new(window, tx),
            rx,
            last: Snapshot::default(),
        }
    }
    pub fn clear(&mut self) {
        if self.last.active {
            self.transport.publish(Snapshot::default());
        }
        self.last = Snapshot::default();
        while self.rx.try_recv().is_ok() {}
    }
}

impl Player {
    pub(super) fn intends_playback(&self) -> bool {
        if self.countdown.is_some() {
            !self.countdown_paused
        } else {
            !self.paused()
        }
    }
    pub(super) fn update_media_controls(&mut self) {
        if self.session.is_none() {
            self.media.clear();
            return;
        }
        let music = self.music.as_ref();
        let state = Snapshot {
            generation: self.generation,
            active: true,
            playing: self.intends_playback(),
            can_control: self.can_control,
            previous: self.can(Action::Previous),
            next: self.can(Action::Next),
            music: music.is_some() || self.state.audio_only,
            title: self.title.clone(),
            artist: music
                .map(|m| &m.artist)
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.state.artist)
                .clone(),
            album: music
                .map(|m| &m.album)
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.state.album)
                .clone(),
            duration_ms: self.duration_ms(),
            position_ms: self.position_ms(),
            volume: if self.volume.muted {
                0
            } else {
                self.volume.level
            },
        };
        if state != self.media.last {
            self.media.transport.publish(state.clone());
            self.media.last = state;
        }
    }
    pub(super) fn process_media_requests(&mut self, cx: &mut Context<Self>) {
        for request in self.media.rx.try_iter().take(32) {
            let main = self.main;
            let player = cx.weak_entity();
            let generation = self.generation;
            cx.defer(move |cx| {
                let _ = main.update(cx, |_, window, cx| {
                    let _ = player.update(cx, |this, cx| {
                        if this.generation != generation || this.session.is_none() {
                            return;
                        }
                        let action = match request {
                            Request::Play(playing) => {
                                this.system_button = Some(Instant::now());
                                if playing && this.countdown.is_some() && !this.countdown_paused {
                                    Action::PlayNow
                                } else if playing == this.intends_playback() {
                                    return;
                                } else {
                                    Action::Play
                                }
                            }
                            Request::Next => Action::Next,
                            Request::Previous => Action::Previous,
                            Request::Stop => Action::Stop,
                            #[cfg(target_os = "linux")]
                            Request::Toggle => Action::Play,
                            #[cfg(target_os = "linux")]
                            Request::Seek(ms) => return this.user_seek(ms, cx),
                            #[cfg(target_os = "linux")]
                            Request::Volume(value) => return this.set_volume(value, cx),
                            #[cfg(target_os = "linux")]
                            Request::Raise => return window.activate_window(),
                        };
                        this.pending_click = None;
                        this.activate(action, window, cx);
                    });
                });
            });
        }
    }
}
