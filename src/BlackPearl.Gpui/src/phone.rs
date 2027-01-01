//! Desktop end of BlackPearl Mobile's remote-v1 protocol (PHONE-REMOTE.md).
//! The UI exchanges snapshots and player actions with a dedicated worker. No
//! runtime, listener, identity or connections exist until the user opts in.
pub(crate) mod background;
mod camera;
mod catalog;
mod convert;
#[cfg(any(windows, test))]
pub(crate) mod firewall;
mod media;
mod peer;
mod protocol;
mod sound;
mod subtitles;
mod television;
mod titles;
mod transport;
pub(crate) use transport::LanState;
mod tv_updates;
pub(crate) use tv_updates::local::{TvController, TvInfo, TvSetup};

use crate::library::{Library, MediaItem, SavedQueue, store};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs::File,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc as ui,
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot, watch};

// A room may display the same item as the local library. Never expose a
// handoff target or saved queue while watch-room playback is active.
fn phone_state(mut state: Value) -> Value {
    if !state["room"].is_null() {
        state["mediaId"] = Value::Null;
        state["queue"] = Value::Null;
    }
    state
}

pub enum PhoneEvent {
    TitleKey(ui::SyncSender<String>),
    SubtitleAccount(ui::SyncSender<Option<crate::settings::SubtitleAccount>>),
    Rescan,
    Changed,
    Paired {
        television: bool,
    },
    Reload,
    Progress(PhoneProgress),
    Command {
        action: String,
        value: Option<i64>,
    },
    Play {
        id: String,
        // None resumes after the outgoing decoder has saved. Some(0) restarts.
        position_ms: Option<i64>,
        // Stable queue ID and original row, including unavailable entries.
        queue: Option<(String, usize)>,
    },
    TakeOver {
        id: String,
    },
}

/// Only the fields committed by a phone progress report. Keep the desktop
/// decoder's original resume point separate from this library projection.
#[derive(Clone, Debug)]
pub(crate) struct PhoneProgress {
    pub id: String,
    position_ms: i64,
    duration_ms: i64,
    last_played: i64,
    revision: i64,
    watched: bool,
    rewatch_finished: bool,
}

impl PhoneProgress {
    pub fn apply(&self, item: &mut MediaItem) -> bool {
        // A snapshot at this revision already includes the phone report
        // and can also contain a later desktop save or watch mark.
        if item.id != self.id
            || item.phone_revision >= self.revision
            || item.last_played > self.last_played
        {
            return false;
        }
        item.watched = self.watched;
        item.rewatch_finished = self.rewatch_finished;
        item.position_ms = self.position_ms;
        item.last_played = self.last_played;
        item.phone_revision = self.revision;
        if self.duration_ms > 0 {
            item.duration_ms = self.duration_ms;
        }
        true
    }
}

/// A snapshot already being read in the background may predate an event.
/// Overlay just those events when the snapshot arrives.
#[derive(Default)]
pub(crate) struct PendingProgress(Option<std::collections::HashMap<String, PhoneProgress>>);

impl PendingProgress {
    pub fn start(&mut self) {
        self.0 = Some(Default::default());
    }

    pub fn record(&mut self, progress: &PhoneProgress) {
        if let Some(changes) = &mut self.0 {
            let latest = changes
                .entry(progress.id.clone())
                .or_insert_with(|| progress.clone());
            if latest.revision < progress.revision {
                *latest = progress.clone();
            }
        }
    }

    pub fn take(&mut self) -> impl Iterator<Item = PhoneProgress> + use<> {
        self.0.take().into_iter().flat_map(|map| map.into_values())
    }

    pub fn finish(&mut self, items: &mut [MediaItem]) {
        if let Some(changes) = self.0.take().filter(|map| !map.is_empty()) {
            for item in items {
                if let Some(progress) = changes.get(&item.id) {
                    progress.apply(item);
                }
            }
        }
    }
}

pub struct Phone {
    library: Library,
    root: PathBuf,
    running: Option<Worker>,
    status: String,
    pub(crate) window: Option<background::Window>,
    background: bool,
}

struct Worker {
    host: Arc<Host>,
    stop: oneshot::Sender<()>,
    events: ui::Receiver<PhoneEvent>,
}

// Secrets and pairing links must never be logged or included in status.
struct Host {
    db: Library,
    root: PathBuf,
    server: String,
    key: String,
    id: String,
    name: String,
    can_start: bool,
    status: Mutex<String>,
    lan: Mutex<transport::LanState>,
    pairing: Mutex<Option<(String, Instant)>>,
    stopped: AtomicBool,
    background: bool,
    opening: Mutex<Option<Instant>>,
    ready: AtomicBool,
    connected: AtomicUsize,
    events: ui::SyncSender<PhoneEvent>,
    state: watch::Sender<Value>,
    media: media::Resources,
    sound: sound::Sound,
    titles: titles::State,
    tv: television::Televisions,
    updates: tv_updates::Updates,
}

impl Phone {
    pub fn new(library: Library, root: PathBuf) -> Self {
        Self::start(library, root, false)
    }

    fn start(library: Library, root: PathBuf, background: bool) -> Self {
        let mut phone = Self {
            library,
            root,
            running: None,
            status: String::new(),
            background,
            window: None,
        };
        phone.sync();
        phone
    }

    pub fn sync(&mut self) {
        self.stop();
        if self
            .library
            .setting("phoneRemote")
            .ok()
            .flatten()
            .as_deref()
            != Some("on")
        {
            return;
        }
        match self.launch() {
            Ok(worker) => self.running = Some(worker),
            Err(_) => {
                self.status =
                    "Can't start phone access. Check the server address and library settings."
                        .into()
            }
        }
    }

    fn launch(&self) -> Result<Worker> {
        let (tx, events) = ui::sync_channel(128);
        let (stop, stopped) = oneshot::channel();
        let mut host = Host::load(self.library.clone(), self.root.clone(), tx)?;
        host.background = self.background;
        let host = Arc::new(host);
        let remote = host.clone();
        std::thread::Builder::new()
            .name("phone-remote".into())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                else {
                    remote.status("Phone access could not start.");
                    return;
                };
                runtime.block_on(async {
                    tokio::select! {
                        _ = stopped => (),
                        _ = remote.clone().run() => remote.status("Phone access has stopped."),
                    }
                });
                remote.ready.store(false, Ordering::Release);
                remote.stopped.store(true, Ordering::Release);
                remote.pairing.lock().unwrap().take();
                remote.tv.stop();
                runtime.shutdown_timeout(Duration::from_secs(1));
            })?;
        Ok(Worker { host, stop, events })
    }

    pub fn active(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|w| !w.host.stopped.load(Ordering::Acquire))
    }
    pub fn status(&self) -> String {
        self.running.as_ref().map_or_else(
            || self.status.clone(),
            |w| {
                let status = w.host.status.lock().unwrap().clone();
                match w.host.connected.load(Ordering::Acquire) {
                    0 => status,
                    1 => format!("{status} One device connected."),
                    n => format!("{status} {n} devices connected."),
                }
            },
        )
    }
    pub fn pair(&self) -> Result<String> {
        let worker = self
            .running
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Turn on phone access first."))?;
        ensure!(
            worker.host.ready.load(Ordering::Acquire),
            "Wait for phone access to start."
        );
        Ok(worker.host.pair())
    }
    pub fn pairing(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|w| w.host.code().is_some())
    }
    pub fn cancel_pair(&self) {
        if let Some(worker) = &self.running {
            worker.host.pairing.lock().unwrap().take();
        }
    }
    pub fn profile(&self) -> &std::path::Path {
        &self.root
    }

    pub fn sync_sound(
        &self,
        source: Option<(PathBuf, Option<usize>, i64, i64, bool)>,
        in_room: bool,
    ) -> Option<String> {
        self.running
            .as_ref()
            .and_then(|w| w.host.sound.sync(source, in_room))
    }
    pub fn take_sound_back(&self) {
        if let Some(worker) = &self.running {
            worker.host.sound.take_back();
        }
    }
    pub fn publish(&self, state: Value) {
        if let Some(worker) = &self.running {
            // Progress checks need the current desktop position even if only
            // TVs are watching. Only phone sessions consume player updates.
            let notify = self.has_player_state_recipients();
            worker.host.state.send_if_modified(|current| {
                *current = phone_state(state);
                notify
            });
        }
    }
    pub fn poll(&self) -> Option<PhoneEvent> {
        self.running.as_ref()?.events.try_recv().ok()
    }
    pub fn stop(&mut self) {
        if let Some(worker) = self.running.take() {
            worker.host.stopped.store(true, Ordering::Release);
            worker.host.tv.stop();
            let _ = worker.stop.send(());
        }
        self.status = "Off. Phones can't connect.".into();
    }
}
impl Drop for Phone {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Host {
    fn load(db: Library, root: PathBuf, events: ui::SyncSender<PhoneEvent>) -> Result<Self> {
        let server = protocol::server(&db.setting("server")?.unwrap_or_default())?;
        // Serialise first use across windows of the same library.
        let key = protocol::host_key(&db)?;
        let id = protocol::pc_id(&key);
        let name = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .ok()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| "BlackPearl PC".into())
            .chars()
            .take(80)
            .collect();
        let can_start = db.setting("phoneRemoteCanStart")?.as_deref() != Some("off");
        let volume = crate::player::saved_level(&db, 100);
        Ok(Self {
            db,
            root,
            server,
            key,
            id,
            name,
            can_start,
            status: Mutex::new("Starting phone access…".into()),
            lan: Mutex::default(),
            pairing: Mutex::default(),
            stopped: AtomicBool::new(false),
            background: false,
            opening: Mutex::default(),
            ready: AtomicBool::new(false),
            connected: AtomicUsize::new(0),
            events,
            state: watch::channel(json!({"type":"state","media":false,"volume":volume})).0,
            media: Default::default(),
            sound: Default::default(),
            titles: Default::default(),
            tv: Default::default(),
            updates: Default::default(),
        })
    }
    async fn run(self: Arc<Self>) {
        let Ok(lock) = File::options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(self.root.join("phone-remote.lock"))
        else {
            return;
        };
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    self.wait_for_lan();
                    self.status("Your other BlackPearl window has the phone remote. This one takes over when it closes.");
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                Err(_) => return,
            }
        }
        // Do not take over a library after the other window disabled access
        // or changed its server while this one was waiting.
        let Ok(phones) = self.current_phones() else {
            return;
        };
        self.updates.start(&self, phones);
        self.ready.store(true, Ordering::Release);
        self.status("Connecting to the room server…");
        transport::run(self).await;
    }
    // A second window can remove a phone or turn access off. Read the
    // settings together, and stop if this instance no longer owns them.
    fn current_phones(&self) -> Result<Vec<protocol::Paired>> {
        ensure!(!self.stopped.load(Ordering::Acquire), "Stopped");
        let mut db = self.db.connect()?;
        let tx = db.transaction()?;
        ensure!(
            store::setting(&tx, "phoneRemote")?.as_deref() == Some("on")
                && store::setting(&tx, "phoneRemoteHostKey")?.as_ref() == Some(&self.key)
                && protocol::server(&store::setting(&tx, "server")?.unwrap_or_default())?
                    == self.server
                && (store::setting(&tx, "phoneRemoteCanStart")?.as_deref() != Some("off"))
                    == self.can_start,
            "Phone access settings changed"
        );
        store::get_json(&tx, "phoneRemotePhones")
    }
    fn event(&self, event: PhoneEvent) -> bool {
        !self.stopped.load(Ordering::Acquire) && self.events.try_send(event).is_ok()
    }
    fn status(&self, text: &str) {
        let mut current = self.status.lock().unwrap();
        if current.as_str() != text {
            *current = text.to_owned();
            self.event(PhoneEvent::Changed);
        }
    }
    fn pair(&self) -> String {
        let code = protocol::random_hex::<16>();
        let link = protocol::link(&self.id, &code, &self.server, &self.name);
        *self.pairing.lock().unwrap() = Some((code, Instant::now() + Duration::from_secs(600)));
        link
    }
    fn code(&self) -> Option<String> {
        self.pairing
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(_, until)| Instant::now() < *until)
            .map(|(code, _)| code.clone())
    }
    fn expire(&self) {
        let mut slot = self.pairing.lock().unwrap();
        if slot
            .as_ref()
            .is_some_and(|(_, until)| Instant::now() >= *until)
        {
            slot.take();
            self.event(PhoneEvent::Changed);
        }
    }
}

pub fn qr_png(link: &str) -> Result<Vec<u8>> {
    use image::{GrayImage, ImageFormat, Luma};
    let code = qrcode::QrCode::new(link.as_bytes())?;
    let side = code.width() as u32;
    let scale = (768 / (side + 8)).max(1);
    let width = (side + 8) * scale;
    let bitmap = GrayImage::from_fn(width, width, |x, y| {
        let x = (x / scale).wrapping_sub(4);
        let y = (y / scale).wrapping_sub(4);
        Luma([
            if x < side && y < side && code[(x as usize, y as usize)] == qrcode::Color::Dark {
                0
            } else {
                255
            },
        ])
    });
    let mut bytes = std::io::Cursor::new(Vec::new());
    bitmap.write_to(&mut bytes, ImageFormat::Png)?;
    Ok(bytes.into_inner())
}

#[cfg(test)]
mod tests;
