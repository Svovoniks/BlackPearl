//! Windowless phone access. The foreground and background processes share a
//! profile, with separate locks for the windows, the host and the transport.
use super::*;
use crate::library::{FolderWatch, ScanMode};
#[cfg(any(test, target_os = "linux"))]
use std::fs;
use std::{env, fs::TryLockError, path::Path, process::Command, thread};
#[cfg(target_os = "linux")]
#[path = "background/linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "background/windows.rs"]
mod platform;
#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    use super::*;
    pub(super) struct Tray;
    impl Tray {
        pub fn new(_: bool) -> Result<Self> {
            anyhow::bail!("Phone hosting isn't available on this platform")
        }
        pub fn poll(&self, _: usize) -> Option<Action> {
            None
        }
    }
    pub fn register(_: &Path, _: bool) -> Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Open,
    Disable,
    Quit,
}

pub(crate) fn allowed(root: &Path) -> bool {
    crate::background_profile(root)
        && !crate::profile::setting("PHONE_HOST")
            .is_some_and(|s| s.to_string_lossy().trim().eq_ignore_ascii_case("off"))
}

fn file(root: &Path, name: &str) -> std::io::Result<File> {
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(name))
}
fn busy(file: &File) -> bool {
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(_) => true,
    }
}
const WINDOWS: &str = "gpui-windows.lock";
const HOST: &str = "gpui-phone-host.lock";

pub(crate) struct Window(File);
impl Window {
    pub fn claim(root: &Path) -> Option<Self> {
        if !allowed(root) {
            return None;
        }
        Self::open(root).ok()
    }
    fn open(root: &Path) -> Result<Self> {
        let lock = file(root, WINDOWS)?;
        lock.lock_shared()?;
        Ok(Self(lock))
    }
    fn last(self) -> bool {
        self.0.unlock().is_ok() && !busy(&self.0)
    }
}

#[derive(Debug, Default)]
struct Policy {
    keep: bool,
    sign_in: bool,
    paired: bool,
}
impl Policy {
    fn read(db: &Library) -> Result<Self> {
        let mut connection = db.connect()?;
        let tx = connection.transaction()?;
        let on = |key| -> Result<bool> { Ok(store::setting(&tx, key)?.as_deref() == Some("on")) };
        let keep = on("phoneRemote")?
            && store::setting(&tx, "phoneRemoteWhileClosed")?.as_deref() != Some("off");
        let sign_in = keep && on("phoneRemoteAtSignIn")?;
        let valid = |id: &str, n: usize| id.len() == n && id.bytes().all(|b| b.is_ascii_hexdigit());
        let paired = keep
            && store::setting(&tx, "phoneRemoteHostKey")?.is_some_and(|id| valid(&id, 64))
            && store::get_json::<Vec<protocol::Paired>>(&tx, "phoneRemotePhones")?
                .iter()
                .any(|p| valid(&p.id, 32) && valid(&p.secret, 64));
        Ok(Self {
            keep,
            sign_in,
            paired,
        })
    }
    fn needed(&self, signed_in: bool) -> bool {
        self.keep && self.paired && (!signed_in || self.sign_in)
    }
}

fn sync_startup(db: &Library) -> Result<()> {
    static SYNC: Mutex<()> = Mutex::new(());
    let _guard = SYNC.lock().unwrap();
    let policy = Policy::read(db)?;
    platform::register(&env::current_exe()?, policy.sign_in)
}

impl Phone {
    pub fn sync_startup(&self) {
        if self.window.is_none() {
            return;
        }
        let db = self.library.clone();
        thread::spawn(move || {
            if let Err(e) = sync_startup(&db) {
                eprintln!("Cannot update phone startup. {e}");
            }
        });
    }
    pub fn close_window(&mut self, installing_update: bool) {
        #[cfg(windows)]
        let suppress_host = installing_update || {
            use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};
            // SAFETY: this system metric takes no pointers and reports the current session.
            unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
        };
        #[cfg(not(windows))]
        let suppress_host = installing_update;
        self.close_with(suppress_host, launch);
    }
    fn close_with(&mut self, suppress_host: bool, start: impl FnOnce(&[String]) -> Result<()>) {
        self.stop();
        // Always relinquish this window's lock, even when setup needs
        // every copy of the old executable to exit.
        if self.window.take().is_some_and(Window::last)
            && !suppress_host
            && Policy::read(&self.library).is_ok_and(|p| p.needed(false))
            && let Err(e) = start(&["--phone-host".into()])
        {
            eprintln!("Cannot start phone host. {e}");
        }
    }
}

impl Host {
    pub(super) fn reserve_open(&self) -> bool {
        let mut opening = self.opening.lock().unwrap();
        if opening.is_some_and(|t| t.elapsed() < Duration::from_secs(15))
            || file(&self.root, WINDOWS).map_or(true, |lock| busy(&lock))
        {
            return false;
        }
        *opening = Some(Instant::now());
        true
    }
}

fn launch(args: &[String]) -> Result<()> {
    let exe = env::current_exe()?;
    let mut command = Command::new(&exe);
    if let Some(parent) = exe.parent() {
        command.current_dir(parent);
    }
    let child = command.args(args).spawn()?;
    #[cfg(unix)]
    thread::spawn(move || {
        let mut child = child;
        let _ = child.wait();
    });
    #[cfg(not(unix))]
    drop(child);
    Ok(())
}
fn play_args(id: String, position: Option<i64>, queue: Option<(String, usize)>) -> Vec<String> {
    let mut args = vec!["--play-id".into(), id];
    if let Some(ms) = position {
        args.extend(["--play-position".into(), ms.max(0).to_string()]);
    }
    if let Some(queue) = queue {
        args.extend(["--play-queue".into(), json!(queue).to_string()]);
    }
    args
}

fn claim_host(root: &Path, deadline: Instant) -> Result<Option<File>> {
    let lock = file(root, HOST)?;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(Some(lock)),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(100))
            }
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

// Consume one request at a time. The watcher retains a single pending request
// if files arrive during a scan. Closing the watcher cancels the active walk.
fn watch(db: Library) -> FolderWatch {
    let (watch, scans) = FolderWatch::start(db.clone());
    thread::spawn(move || {
        while scans.recv_blocking().is_ok() && !scans.is_closed() {
            if let Err(e) = db.scan_with_progress(ScanMode::Automatic, |_, _| !scans.is_closed())
                && !scans.is_closed()
            {
                eprintln!("Phone host scan interrupted. {e}");
            }
        }
    });
    watch
}

pub(crate) fn run(root: &Path, signed_in: bool) -> Result<()> {
    if !allowed(root) || !root.join("library.db").is_file() {
        return Ok(());
    }
    let Some(claim) = claim_host(root, Instant::now() + Duration::from_secs(10))? else {
        return Ok(());
    };
    let windows = file(root, WINDOWS)?;
    if busy(&windows) {
        return Ok(());
    }
    let db = Library::open(root)?;
    if !Policy::read(&db)?.needed(signed_in) {
        return Ok(());
    }
    let intro = db.setting("phoneHostIntroduced")?.is_none();
    // Never serve a library invisibly when the desktop has no tray.
    let tray = platform::Tray::new(intro)?;
    if busy(&windows) {
        return Ok(());
    }
    let mut phone = Phone::start(db.clone(), root.to_owned(), true);
    let Some(worker) = &phone.running else {
        return Ok(());
    };
    let host = worker.host.clone();
    if intro {
        let _ = db.set_setting("phoneHostIntroduced", "1");
    }
    let watcher = watch(db.clone());
    let mut checked = Instant::now();
    while phone.active() && !busy(&windows) {
        if checked.elapsed() >= Duration::from_secs(2) {
            if !Policy::read(&db).is_ok_and(|p| p.needed(false)) {
                break;
            }
            checked = Instant::now();
        }
        match tray.poll(host.connected.load(Ordering::Acquire)) {
            Some(Action::Disable) => {
                if db.set_setting("phoneRemoteWhileClosed", "off").is_ok() {
                    let _ = sync_startup(&db);
                }
                break;
            }
            Some(Action::Quit) => break,
            Some(Action::Open) if host.reserve_open() => {
                let _ = launch(&[]);
            }
            _ => (),
        }
        for _ in 0..32 {
            let Some(event) = phone.poll() else { break };
            match event {
                PhoneEvent::SubtitleAccount(reply) => {
                    #[cfg(windows)]
                    let account = crate::settings::host_subtitle_account(root);
                    #[cfg(not(windows))]
                    let account = Some(crate::settings::SubtitleAccount::default());
                    let _ = reply.try_send(account);
                }
                PhoneEvent::TitleKey(reply) => {
                    #[cfg(windows)]
                    let key = crate::settings::host_tmdb_key(root);
                    #[cfg(not(windows))]
                    let key = String::new();
                    let _ = reply.try_send(key);
                }
                PhoneEvent::Rescan => watcher.request_scan(),
                PhoneEvent::Play {
                    id,
                    position_ms,
                    queue,
                } if host.can_start => {
                    if host.current_phones().is_ok()
                        && !busy(&windows)
                        && launch(&play_args(id, position_ms, queue)).is_err()
                    {
                        host.opening.lock().unwrap().take();
                    }
                }
                _ => (),
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    drop(watcher);
    phone.stop();
    drop(tray);
    claim.unlock()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_watch_scans_plugin_results_and_later_file_changes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Library::open(&dir.path().join("profile"))?;
        let root = dir.path().join("movies");
        fs::create_dir(&root)?;
        db.set_folders(&[crate::library::LibraryFolder {
            path: root.display().to_string(),
            kind: "Movie".into(),
        }])?;
        let movie = root.join("Harbor.mkv");
        fs::write(&movie, "video")?;
        let watcher = watch(db.clone());
        let wait = |available| -> Result<()> {
            let start = Instant::now();
            while !db.all()?.iter().any(|item| item.available == available) {
                assert!(
                    start.elapsed() < Duration::from_secs(15),
                    "host did not scan"
                );
                thread::sleep(Duration::from_millis(50));
            }
            Ok(())
        };
        watcher.request_scan();
        wait(true)?;
        fs::remove_file(movie)?;
        wait(false)?;
        drop(watcher);
        Ok(())
    }

    #[test]
    fn host_requires_pairing_while_closed_and_separate_signin_opt_in() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Library::open(dir.path())?;
        assert!(!Policy::read(&db)?.needed(false));
        db.set_setting("phoneRemote", "on")?;
        assert!(!Policy::read(&db)?.needed(false));
        let (tx, _) = ui::sync_channel(4);
        let host = Host::load(db.clone(), dir.path().to_owned(), tx)?;
        assert!(!Policy::read(&db)?.needed(false));
        host.pair();
        host.greet("pair", &host.code().unwrap(), "Fixture")?;
        assert!(Policy::read(&db)?.needed(false));
        assert!(!Policy::read(&db)?.needed(true));
        db.set_setting("phoneRemoteAtSignIn", "on")?;
        assert!(Policy::read(&db)?.needed(true));
        // Even a scratch copy of a fully paired, opted-in profile cannot
        // host, create a notification icon or modify autostart entries.
        assert!(Window::claim(dir.path()).is_none());
        run(dir.path(), true)?;
        assert!(!dir.path().join(HOST).exists());
        db.set_setting("phoneRemoteWhileClosed", "off")?;
        assert!(!Policy::read(&db)?.needed(false));
        assert!(!Policy::read(&db)?.sign_in);
        db.set_setting("phoneRemoteWhileClosed", "on")?;
        db.set_setting("phoneRemote", "off")?;
        assert!(!Policy::read(&db)?.sign_in);
        Ok(())
    }
    #[test]
    fn closing_for_an_update_releases_the_last_window_without_starting_the_old_host() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let db = Library::open(dir.path())?;
        let mut phone = Phone::new(db.clone(), dir.path().to_owned());
        db.set_setting("phoneRemote", "on")?;
        db.set_setting("phoneRemoteAtSignIn", "on")?;
        let (tx, _) = ui::sync_channel(4);
        let host = Host::load(db.clone(), dir.path().to_owned(), tx)?;
        host.pair();
        host.greet("pair", &host.code().unwrap(), "Fixture")?;
        let lock = file(dir.path(), WINDOWS)?;
        for updating in [true, false] {
            let mut launches = 0;
            phone.window = Some(Window::open(dir.path())?);
            assert!(busy(&lock));
            let mut record = |args: &[String]| {
                assert_eq!(args, &["--phone-host"]);
                launches += 1;
                Ok(())
            };
            phone.close_with(updating, &mut record);
            assert!(!busy(&lock));
            // A late native close callback cannot hand off a second time.
            phone.close_with(false, &mut record);
            assert_eq!(launches, usize::from(!updating));
            assert!(Policy::read(&db)?.needed(true));
        }
        Ok(())
    }

    #[test]
    fn one_host_and_only_the_last_window_can_handoff() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let app = file(dir.path(), WINDOWS)?;
        let first = Window::open(dir.path())?;
        let second = Window::open(dir.path())?;
        assert!(busy(&app));
        assert!(!first.last());
        assert!(busy(&app));
        assert!(second.last());
        assert!(!busy(&app));
        let host = claim_host(dir.path(), Instant::now())?.unwrap();
        assert!(claim_host(dir.path(), Instant::now())?.is_none());
        // Release explicitly. A concurrent fork for the ffmpeg tests may
        // share the file description until exec closes inherited handles.
        host.unlock()?;
        assert!(claim_host(dir.path(), Instant::now())?.is_some());
        Ok(())
    }
    #[test]
    fn launch_preserves_resume_restart_and_explicit_positions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for queue in [None, Some(("list".to_owned(), 1))] {
            for position in [None, Some(0), Some(85_000)] {
                let args = play_args("film".into(), position, queue.clone());
                assert_eq!(
                    args.iter().any(|arg| arg == "--play-position"),
                    position.is_some()
                );
                let mut launch = vec!["--data-dir".into(), dir.path().as_os_str().to_owned()];
                launch.extend(args.into_iter().map(std::ffi::OsString::from));
                let Some(PhoneEvent::Play {
                    id,
                    position_ms,
                    queue: selected,
                }) = crate::Options::parse_args(launch)?.play
                else {
                    panic!("expected a play request")
                };
                assert_eq!(id, "film");
                assert_eq!(position_ms, position);
                assert_eq!(selected, queue);
            }
        }
        Ok(())
    }

    #[test]
    fn continue_on_pc_carries_queue_and_prevents_double_open() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Library::open(dir.path())?;
        db.set_setting("phoneRemote", "on")?;
        let (tx, rx) = ui::sync_channel(4);
        let mut host = Host::load(db.clone(), dir.path().to_owned(), tx)?;
        host.background = true;
        let clip = dir.path().join("clip.mkv");
        fs::write(&clip, [])?;
        db.save(&MediaItem {
            id: "demo".into(),
            path: clip.to_string_lossy().into_owned(),
            title: "Demo".into(),
            kind: "Movie".into(),
            available: true,
            ..Default::default()
        })?;
        db.set_queues(&[SavedQueue {
            id: "list".into(),
            name: "Sample".into(),
            media_ids: vec!["demo".into(), "demo".into()],
        }])?;
        let play =
            json!({"type":"play","id":"demo","queue":"list","queueIndex":1,"positionMs":14567});
        let window = Window::open(dir.path())?;
        assert_eq!(
            catalog::request(&host, "test", &play).unwrap()["code"],
            "opening"
        );
        assert!(window.last());
        assert_eq!(
            catalog::request(&host, "test", &play).unwrap()["type"],
            "done"
        );
        assert_eq!(
            catalog::request(&host, "test", &play).unwrap()["code"],
            "opening"
        );
        let PhoneEvent::Play {
            id,
            position_ms,
            queue,
        } = rx.try_recv()?
        else {
            panic!("Expected a playback handoff")
        };
        let args = play_args(id, position_ms, queue);
        assert_eq!(
            &args[..5],
            [
                "--play-id",
                "demo",
                "--play-position",
                "14567",
                "--play-queue"
            ]
        );
        assert_eq!(serde_json::from_str::<Value>(&args[5])?, json!(["list", 1]));
        Ok(())
    }
}
