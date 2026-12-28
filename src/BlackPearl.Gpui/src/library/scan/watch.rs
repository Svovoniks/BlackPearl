//! Both the window and the phone host debounce native filesystem events. Only
//! the configured roots are probed periodically, to reattach removable drives.
use super::*;
use notify::{
    Config, Event, EventKind, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher,
    event::{CreateKind, ModifyKind, RemoveKind, RenameMode},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

enum Message {
    Settings,
    Scan,
    Event(notify::Result<Event>),
}

#[derive(Clone)]
struct Inbox {
    tx: SyncSender<Message>,
    overflow: Arc<AtomicBool>,
}

impl Inbox {
    fn send(&self, message: Message) {
        if self.tx.try_send(message).is_err() {
            // A large move can fill the queue while a disk wakes up. One
            // settings read and catch-up scan cover any lost notifications.
            self.overflow.store(true, Ordering::Release);
        }
    }
}

pub(crate) struct FolderWatch {
    inbox: Inbox,
    scans: async_channel::Sender<()>,
}

impl FolderWatch {
    pub fn start(db: Library) -> (Self, async_channel::Receiver<()>) {
        Self::spawn(db, Duration::from_secs(3), Duration::from_secs(30))
    }

    fn spawn(db: Library, delay: Duration, retry: Duration) -> (Self, async_channel::Receiver<()>) {
        let (tx, rx) = mpsc::sync_channel(512);
        let inbox = Inbox {
            tx,
            overflow: Default::default(),
        };
        let (scans, requests) = async_channel::bounded(1);
        let handle = Self {
            inbox: inbox.clone(),
            scans: scans.clone(),
        };
        thread::spawn(move || {
            let mut roots = Roots::default();
            let mut probe = Instant::now();
            let mut due = None;
            let mut reload = false;
            while !scans.is_closed() {
                let now = Instant::now();
                if inbox.overflow.swap(false, Ordering::AcqRel) {
                    reload = true;
                    due = Some(now + delay);
                }
                if now >= probe {
                    if roots.refresh(&db, &inbox) {
                        due = Some(Instant::now() + delay);
                    }
                    probe = Instant::now() + retry;
                }
                if due.is_some_and(|when| Instant::now() >= when) {
                    if std::mem::take(&mut reload) {
                        roots.refresh(&db, &inbox);
                    }
                    let _ = scans.try_send(());
                    due = None;
                }
                let wake = due.map_or(probe, |when| probe.min(when));
                let changed = match rx.recv_timeout(wake.saturating_duration_since(Instant::now()))
                {
                    Ok(Message::Settings) => {
                        // The settings action itself starts a scan.
                        roots.refresh(&db, &inbox);
                        false
                    }
                    Ok(Message::Scan) => true,
                    Ok(Message::Event(Ok(event))) if !event.need_rescan() => {
                        roots.changed(&db.root, &event)
                    }
                    Ok(Message::Event(_)) => {
                        // A failed watch or OS buffer overflow may lose events
                        // for newly created directories. Re-arm at the next probe.
                        roots.watcher = None;
                        roots.active.clear();
                        true
                    }
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                if changed {
                    due = Some(Instant::now() + delay);
                }
            }
        });
        (handle, requests)
    }

    pub fn settings_changed(&self) {
        self.inbox.send(Message::Settings);
    }

    pub fn request_scan(&self) {
        self.inbox.send(Message::Scan);
    }
}

impl Drop for FolderWatch {
    fn drop(&mut self) {
        self.scans.close();
        self.inbox.send(Message::Scan); // Wake the worker without waiting for a sleeping disk.
    }
}

#[derive(Default)]
struct Roots {
    plan: Option<Plan>,
    watcher: Option<RecommendedWatcher>,
    active: HashMap<PathBuf, RootId>,
}

#[cfg(unix)]
type RootId = (u64, u64);
#[cfg(not(unix))]
type RootId = Option<SystemTime>;

pub(super) fn root_id(path: &Path) -> Option<RootId> {
    let info = path.symlink_metadata().ok().filter(|m| m.is_dir())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((info.dev(), info.ino()))
    }
    #[cfg(not(unix))]
    {
        Some(info.created().ok())
    }
}

impl Roots {
    fn changed(&mut self, profile: &Path, event: &Event) -> bool {
        // A drive can disappear and come back with the same identity between
        // probes. Never trust a registration after a root delete or rename.
        if matches!(
            event.kind,
            EventKind::Remove(_)
                | EventKind::Modify(ModifyKind::Name(RenameMode::From | RenameMode::Both))
        ) && let Some(path) = event.paths.first()
            && self.active.remove(path).is_some()
            && let Some(watcher) = &mut self.watcher
        {
            let _ = watcher.unwatch(path);
        }
        self.plan
            .as_ref()
            .is_some_and(|plan| plan.affects(profile, event))
    }

    fn refresh(&mut self, db: &Library, inbox: &Inbox) -> bool {
        let plan = match db.connect().and_then(|mut db| {
            let tx = db.transaction()?;
            Plan::read(&tx)
        }) {
            Ok(plan) => plan,
            Err(error) => {
                eprintln!("Cannot read watched folders. {error}");
                return false;
            }
        };
        let initial = self.plan.is_none();
        let mut changed = self.plan.as_ref().is_some_and(|old| {
            old.folders != plan.folders
                || old.excluded != plan.excluded
                || old.mixed_music != plan.mixed_music
        });
        let online: HashMap<_, _> = plan
            .folders
            .iter()
            .filter(|f| !f.camera() && !import::foreign(&f.path))
            .filter_map(|f| {
                let path = Path::new(&f.path);
                root_id(path).map(|id| (path.to_owned(), id))
            })
            .collect();
        self.plan = Some(plan);
        if online.is_empty() {
            self.watcher = None;
            self.active.clear();
            return changed;
        }
        if self.watcher.is_none() {
            let config = Config::default()
                .with_follow_symlinks(false)
                .with_event_kinds(
                    EventKindMask::CREATE | EventKindMask::REMOVE | EventKindMask::MODIFY_NAME,
                );
            let sender = inbox.clone();
            match RecommendedWatcher::new(move |ev| sender.send(Message::Event(ev)), config) {
                Ok(watcher) => self.watcher = Some(watcher),
                Err(error) => {
                    eprintln!("Cannot start folder notifications. {error}");
                    return changed;
                }
            }
        }
        let watcher = self.watcher.as_mut().unwrap();
        self.active.retain(|path, id| {
            if online.get(path) == Some(id) {
                return true;
            }
            let _ = watcher.unwatch(path);
            false
        });
        for (path, id) in online {
            if let std::collections::hash_map::Entry::Vacant(entry) = self.active.entry(path) {
                match watcher.watch(entry.key(), RecursiveMode::Recursive) {
                    Ok(()) => {
                        entry.insert(id);
                        changed |= !initial;
                    }
                    Err(error) => eprintln!("Cannot watch library folder. {error}"),
                }
            }
        }
        changed
    }
}

const IGNORED: &[&str] = &[
    "tmp",
    "part",
    "crdownload",
    "download",
    "partial",
    "!qb",
    "!ut",
    "aria2",
    "nfo",
    "srt",
    "ass",
    "ssa",
    "sub",
    "idx",
    "vtt",
    "sup",
    "jpg",
    "jpeg",
    "png",
    "webp",
    "gif",
    "bmp",
    "tbn",
    "txt",
    "url",
    "ini",
    "db",
    "json",
    "xml",
    "log",
    "torrent",
    "parts",
];

impl Plan {
    fn affects(&self, profile: &Path, event: &Event) -> bool {
        if !matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
        ) {
            return false;
        }
        event.paths.iter().enumerate().any(|(index, path)| {
            let Some(root) = self.owner(path) else {
                return false;
            };
            if root.camera()
                || self.excluded(path)
                || (within(profile, Path::new(&root.path)) && within(path, profile))
            {
                return false;
            }
            if names::name(path).eq_ignore_ascii_case(".nomedia") {
                return true;
            }
            let deleted = match event.kind {
                EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(RenameMode::From)) => {
                    true
                }
                EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => index == 0,
                _ => false,
            };
            // Windows can report a removal or rename without the file type.
            // A deleted directory may contain videos even if its name has dots.
            let directory = match event.kind {
                EventKind::Create(CreateKind::Folder) | EventKind::Remove(RemoveKind::Folder) => {
                    true
                }
                EventKind::Create(CreateKind::File) | EventKind::Remove(RemoveKind::File) => false,
                _ if deleted => {
                    !names::audio(path)
                        && !names::video(path)
                        && !IGNORED.contains(&names::extension(path).as_str())
                }
                _ => path.is_dir(),
            };
            if !directory && !self.lists(root, path) {
                return false;
            }
            if path
                .ancestors()
                .skip(1)
                .take_while(|dir| within(dir, Path::new(&root.path)))
                .any(|dir| dir.join(".nomedia").is_file())
            {
                return false;
            }
            directory
                || deleted
                || names::extension(path) != "ts"
                || names::transport_stream(path) != Some(false)
        })
    }
}

#[cfg(test)]
mod tests;
