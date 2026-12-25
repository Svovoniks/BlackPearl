use super::{Request, Snapshot};
use gpui::Window;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        mpsc::{self, Sender},
    },
};
use zbus::{
    blocking::{Connection, connection::Builder},
    zvariant::{ObjectPath, Value},
};

const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
type Properties = HashMap<&'static str, Value<'static>>;
type State = Arc<Mutex<Snapshot>>;

pub(super) struct Transport {
    state: State,
    tx: Sender<Request>,
    worker: Option<mpsc::SyncSender<()>>,
}
impl Transport {
    pub fn new(_: &Window, tx: Sender<Request>) -> Self {
        Self {
            state: Default::default(),
            tx,
            worker: None,
        }
    }
    pub fn publish(&mut self, next: Snapshot) {
        let active = next.active;
        *self.state.lock().unwrap() = next;
        if !active {
            self.worker = None;
            return;
        }
        let tx = self.tx.clone();
        let state = self.state.clone();
        let wake = self.worker.get_or_insert_with(|| {
            let (wake, rx) = mpsc::sync_channel(1);
            // Creating a bus connection may block on the desktop session.
            // An unavailable bus must never block the decoder or UI.
            let _ = std::thread::Builder::new()
                .name("BlackPearl MPRIS".into())
                .spawn(move || {
                    let Ok(connection) = connect(state.clone(), tx) else {
                        return;
                    };
                    let mut last = Snapshot::default();
                    while rx.recv().is_ok() {
                        let state = state.lock().unwrap().clone();
                        if !state.active {
                            break;
                        }
                        let changed = changes(&last, &state);
                        if !changed.is_empty() {
                            let _ = connection.emit_signal(
                                None::<&str>,
                                PATH,
                                "org.freedesktop.DBus.Properties",
                                "PropertiesChanged",
                                &(PLAYER, changed, Vec::<String>::new()),
                            );
                        }
                        if last.active && last.position_ms.abs_diff(state.position_ms) > 1500 {
                            let _ = connection.emit_signal(
                                None::<&str>,
                                PATH,
                                PLAYER,
                                "Seeked",
                                &(state.position_ms.saturating_mul(1000),),
                            );
                        }
                        last = state;
                    }
                });
            wake
        });
        let _ = wake.try_send(());
    }
}

fn connect(state: State, tx: Sender<Request>) -> zbus::Result<Connection> {
    Builder::session()?
        .name(format!(
            "org.mpris.MediaPlayer2.BlackPearl.instance{}",
            std::process::id()
        ))?
        .serve_at(PATH, Application(tx.clone()))?
        .serve_at(PATH, Playback { tx, state })?
        .build()
}
fn status(state: &Snapshot) -> &'static str {
    if !state.active {
        "Stopped"
    } else if state.playing {
        "Playing"
    } else {
        "Paused"
    }
}
fn track_id(state: &Snapshot) -> ObjectPath<'static> {
    ObjectPath::try_from(format!(
        "/org/mpris/MediaPlayer2/track/{}",
        state.generation
    ))
    .unwrap()
}
fn metadata(state: &Snapshot) -> Properties {
    let mut m = HashMap::from([
        ("mpris:trackid", Value::from(track_id(state))),
        (
            "mpris:length",
            Value::from(state.duration_ms.saturating_mul(1000)),
        ),
        ("xesam:title", Value::from(state.title.clone())),
    ]);
    if !state.artist.is_empty() {
        m.insert("xesam:artist", Value::from(vec![state.artist.clone()]));
    }
    if !state.album.is_empty() {
        m.insert("xesam:album", Value::from(state.album.clone()));
    }
    m
}
fn changes(old: &Snapshot, state: &Snapshot) -> Properties {
    let mut props = HashMap::new();
    if old.generation != state.generation
        || old.duration_ms != state.duration_ms
        || old.title != state.title
        || old.artist != state.artist
        || old.album != state.album
    {
        props.insert("Metadata", Value::from(metadata(state)));
    }
    if status(old) != status(state) {
        props.insert("PlaybackStatus", Value::from(status(state)));
    }
    if old.volume != state.volume {
        props.insert("Volume", Value::from(f64::from(state.volume) / 100.));
    }
    if old.previous != state.previous {
        props.insert("CanGoPrevious", Value::from(state.previous));
    }
    if old.next != state.next {
        props.insert("CanGoNext", Value::from(state.next));
    }
    if old.can_control != state.can_control {
        for key in ["CanPlay", "CanPause", "CanSeek"] {
            props.insert(key, Value::from(state.can_control));
        }
    }
    props
}

struct Application(Sender<Request>);
#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Application {
    fn raise(&self) {
        let _ = self.0.send(Request::Raise);
    }
    fn quit(&self) {}
    #[zbus(property)]
    fn can_quit(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn can_raise(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn identity(&self) -> &str {
        "BlackPearl"
    }
    #[zbus(property, name = "SupportedUriSchemes")]
    fn schemes(&self) -> Vec<String> {
        Vec::new()
    }
    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct Playback {
    state: State,
    tx: Sender<Request>,
}
impl Playback {
    fn send(&self, event: Request) {
        let _ = self.tx.send(event);
    }
}
#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Playback {
    fn play(&self) {
        self.send(Request::Play(true));
    }
    fn pause(&self) {
        self.send(Request::Play(false));
    }
    fn play_pause(&self) {
        self.send(Request::Toggle);
    }
    fn previous(&self) {
        self.send(Request::Previous);
    }
    fn next(&self) {
        self.send(Request::Next);
    }
    fn stop(&self) {
        self.send(Request::Stop);
    }
    fn seek(&self, offset: i64) {
        let now = self.state.lock().unwrap().position_ms;
        self.send(Request::Seek(now.saturating_add(offset / 1000)));
    }
    fn set_position(&self, id: ObjectPath<'_>, position: i64) {
        let state = self.state.lock().unwrap();
        if id == track_id(&state) && position >= 0 && position / 1000 <= state.duration_ms {
            self.send(Request::Seek(position / 1000));
        }
    }
    fn open_uri(&self, _uri: &str) -> zbus::fdo::Result<()> {
        Err(zbus::fdo::Error::NotSupported(
            "Open videos in BlackPearl.".into(),
        ))
    }
    #[zbus(property)]
    fn playback_status(&self) -> String {
        status(&self.state.lock().unwrap()).into()
    }
    #[zbus(property)]
    fn metadata(&self) -> Properties {
        metadata(&self.state.lock().unwrap())
    }
    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        self.state.lock().unwrap().position_ms.saturating_mul(1000)
    }
    #[zbus(property)]
    fn volume(&self) -> f64 {
        f64::from(self.state.lock().unwrap().volume) / 100.
    }
    #[zbus(property)]
    fn set_volume(&mut self, value: f64) {
        if value.is_finite() {
            self.send(Request::Volume((value.clamp(0., 1.) * 100.).round() as u8));
        }
    }
    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.
    }
    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.
    }
    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.
    }
    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.state.lock().unwrap().can_control
    }
    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.state.lock().unwrap().can_control
    }
    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.state.lock().unwrap().can_control
    }
    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.state.lock().unwrap().next
    }
    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.state.lock().unwrap().previous
    }
}
