//! libmpv is loaded only when a file is opened. Each playback owns a pair of threads:
//! libmpv's render API must never wait on a call to the player API. The only frame
//! retained between the renderer and GPUI is the newest, even if the window is hidden.
use std::{
    ffi::{CStr, CString, c_char, c_int, c_ulong, c_void},
    path::{Path, PathBuf},
    ptr,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

type Handle = *mut c_void;
type Str = *const c_char;
type Result<T> = std::result::Result<T, String>;

// Definitions from the stable libmpv 2.x client.h and render.h C ABI. Only the
// common prefix of end_file is read. Event storage is owned by mpv until wait_event.
#[repr(C)]
struct Event {
    kind: c_int,
    error: c_int,
    userdata: u64,
    data: Handle,
}
#[repr(C)]
struct EndFile {
    reason: c_int,
    error: c_int,
}
#[repr(C)]
struct Hook {
    name: Str,
    id: u64,
}
#[repr(C)]
struct FrameInfo {
    flags: u64,
    target_time: i64,
}
#[repr(C)]
struct Param(c_int, Handle);
impl Param {
    const END: Self = Self(0, ptr::null_mut());
}

fn open_library() -> Result<libloading::Library> {
    #[cfg(target_os = "windows")]
    let names = ["libmpv-2.dll", "mpv-2.dll"];
    #[cfg(target_os = "macos")]
    let names = ["libmpv.2.dylib"];
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let names = ["libmpv.so.2"];
    let dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_owned));
    let mut paths = Vec::new();
    if let Some(dir) = dir {
        paths.extend(names.iter().map(|name| dir.join(name)));
    }
    #[cfg(not(target_os = "windows"))]
    paths.extend(names.map(PathBuf::from));
    for path in paths {
        // SAFETY: resolve the bundled library or the OS library by SONAME. Never
        // look for DLLs beside user-supplied media or in the Windows working directory.
        if let Ok(lib) = unsafe { libloading::Library::new(path) } {
            return Ok(lib);
        }
    }
    Err(format!(
        "Playback requires {}. Install libmpv or put the library beside BlackPearl.",
        names[0]
    ))
}

// Each symbol's type is stated once. Keep the library loaded for the lifetime of
// the process, including while old sessions shut down on their background threads.
macro_rules! api {
    ($($name:ident: ($($arg:ty),*) $(-> $ret:ty)?),* $(,)?) => {
        struct Api {
            _library: libloading::Library,
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }
        impl Api {
            fn load() -> Result<Self> {
                let lib = open_library()?;
                // SAFETY: types below match the named C exports. No symbol outlives lib.
                let api = unsafe {
                    Self {
                        $($name: *lib.get(concat!("mpv_",stringify!($name),"\0").as_bytes())
                            .map_err(|e| format!("Incompatible libmpv: {e}"))?,)*
                        _library: lib,
                    }
                };
                if unsafe { (api.client_api_version)() } >> 16 != 2 {
                    return Err("Unsupported libmpv. BlackPearl requires the libmpv 2.x API.".into());
                }
                Ok(api)
            }
        }
    }
}
api! {
    client_api_version: () -> c_ulong,
    create: () -> Handle,
    initialize: (Handle) -> c_int,
    terminate_destroy: (Handle),
    error_string: (c_int) -> Str,
    set_option_string: (Handle, Str, Str) -> c_int,
    command: (Handle, *const Str) -> c_int,
    get_property_string: (Handle, Str) -> *mut c_char,
    free: (Handle),
    wait_event: (Handle, f64) -> *const Event,
    hook_add: (Handle, u64, Str, c_int) -> c_int,
    hook_continue: (Handle, u64) -> c_int,
    render_context_create: (*mut Handle, Handle, *mut Param) -> c_int,
    render_context_set_update_callback: (Handle, Option<unsafe extern "C" fn(Handle)>, Handle),
    render_context_update: (Handle) -> u64,
    render_context_get_info: (Handle, Param) -> c_int,
    render_context_render: (Handle, *mut Param) -> c_int,
    render_context_free: (Handle),
}
impl Api {
    fn check(&self, code: i32) -> Result<()> {
        if code < 0 {
            // mpv_error_string is a static non-null, null-terminated string.
            let error = unsafe { CStr::from_ptr((self.error_string)(code)) };
            return Err(error.to_string_lossy().into_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub enum LanguageStatus {
    #[default]
    Tagged,
    Named,
    Pending,
    Detected,
    Unknown,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Track {
    pub status: LanguageStatus,
    pub id: i64,
    pub selected: bool,
    pub label: String,
    pub language: String,
    pub external: Option<String>,
    pub bitmap: bool,
}

impl Track {
    // FFmpeg and libmpv can synthesize English. Correct that before
    // formatting the label or deciding whether identification is needed.
    pub(super) fn apply_headers(
        tracks: &mut [Self],
        audio: bool,
        headers: &crate::library::TrackHeaders,
    ) {
        let count = tracks.iter().filter(|t| t.external.is_none()).count();
        let embedded = tracks.iter_mut().filter(|t| t.external.is_none());
        for (index, track) in embedded.enumerate() {
            track.language = headers
                .language(audio, count, index, &track.language)
                .to_owned();
        }
    }
}
pub(super) fn bitmap_subtitle(codec: &str) -> bool {
    matches!(
        codec,
        "hdmv_pgs_subtitle" | "pgssub" | "dvd_subtitle" | "dvdsub" | "dvb_subtitle" | "xsub"
    )
}

// Only plain text reliably follows sub-margin-y. ASS can carry absolute
// coordinates and bitmap cues are already laid out on the video canvas.
pub(super) fn positioned_subtitle(codec: &str) -> bool {
    !matches!(codec, "subrip" | "srt" | "text")
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Playback {
    pub position: i64,
    pub duration: i64,
    pub paused: bool,
    pub ready: bool,
    pub ended: bool,
    pub audio_only: bool,
    pub aspect: Option<f32>,
    pub artist: String,
    pub album: String,
    pub audio: Vec<Track>,
    pub subtitles: Vec<Track>,
    pub positioned_subtitles: bool,
}

pub struct Frame {
    seek_epoch: u64,
    published: Instant,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Default)]
pub struct Updates {
    seek_epoch: u64,
    pub frame: Option<Frame>,
    pub state: Option<Playback>,
    pub error: Option<String>,
}
type Inbox = Arc<Mutex<Updates>>;

#[derive(Debug)]
pub enum Command {
    Pause(bool),
    Volume(u8),
    Muted(bool),
    Seek(i64),
    Speed(f64),
    Audio(i64),
    Subtitle(i64),
    AddSubtitle(PathBuf),
    SubtitleMargin(u32),
    Stop,
}

pub struct Options {
    pub paused: bool,
    pub path: PathBuf,
    pub start_ms: i64,
    pub volume: u8,
    pub muted: bool,
    pub width: u32,
    pub height: u32,
    pub audio_languages: String,
    pub subtitle_languages: String,
    pub subtitles: bool,
    #[cfg(test)]
    pub silent: bool,
}

struct Output {
    inbox: Inbox,
    size: AtomicU64,
    stop: AtomicBool,
    wake: SyncSender<()>,
    // A render can outlive a seek. Stamp it when work starts, before
    // libmpv can block waiting for the presentation time.
    render_epoch: AtomicU64,
    frame_ready: async_channel::Sender<()>,
}
impl Output {
    fn publish(&self, seek_epoch: u64, width: u32, height: u32, bgra: Vec<u8>) {
        self.inbox.lock().unwrap().frame = Some(Frame {
            seek_epoch,
            width,
            height,
            bgra,
            published: Instant::now(),
        });
        // The UI takes the latest picture. One outstanding wake is enough,
        // even when the window is hidden or the compositor falls behind.
        let _ = self.frame_ready.try_send(());
    }

    fn resize(&self, w: u32, h: u32) {
        let size = ((w.clamp(1, 7680) as u64) << 32) | h.clamp(1, 4320) as u64;
        if self.size.swap(size, Ordering::Relaxed) != size {
            let _ = self.wake.try_send(());
        }
    }
}

pub struct Session {
    seek_epoch: std::cell::Cell<u64>,
    tx: Sender<Command>,
    output: Arc<Output>,
    pub frame_ready: async_channel::Receiver<()>,
    worker: Option<thread::JoinHandle<()>>,
}

// Changing files must not wait for a demuxer or audio driver. Keep the
// outstanding joins until the windows have closed. Otherwise process exit
// can unload a video driver while mpv_terminate_destroy is still inside it.
static RETIRING: Mutex<Vec<thread::JoinHandle<()>>> = Mutex::new(Vec::new());

pub(crate) fn finish_shutdown() {
    let retiring = std::mem::take(&mut *RETIRING.lock().unwrap());
    for worker in retiring {
        let _ = worker.join();
    }
}

impl Session {
    pub fn start(options: Options) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let (wake, updates) = mpsc::sync_channel(1);
        let (frame_ready, frames) = async_channel::bounded(1);
        let output = Arc::new(Output {
            inbox: Default::default(),
            size: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            render_epoch: AtomicU64::new(0),
            wake,
            frame_ready,
        });
        output.resize(options.width, options.height);
        let sink = output.clone();
        let worker = thread::Builder::new()
            .name("BlackPearl media".into())
            .spawn(move || {
                if let Err(error) = Client::run(options, rx, &sink, updates) {
                    sink.inbox.lock().unwrap().error = Some(error);
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            tx,
            output,
            frame_ready: frames,
            worker: Some(worker),
            seek_epoch: Default::default(),
        })
    }
    pub fn resize(&self, w: u32, h: u32) {
        self.output.resize(w, h);
    }
    pub fn send(&self, cmd: Command) {
        let seeking = matches!(cmd, Command::Seek(_));
        if self.tx.send(cmd).is_ok() && seeking {
            self.seek_epoch.set(self.seek_epoch.get().wrapping_add(1));
        }
    }
    pub fn take(&self) -> Updates {
        let mut updates = std::mem::take(&mut *self.output.inbox.lock().unwrap());
        // A seek moves the thumb immediately. A sample in flight or a
        // previously queued seek must not undo it, even for one paint.
        if updates.seek_epoch != self.seek_epoch.get() {
            updates.state = None;
        }
        updates
    }
    // A frame from before the seek may be the only picture available
    // (especially on a paused seek). Never keep it ahead of a newer one.
    pub(super) fn pacing_time(&self, frame: &Frame) -> Option<Instant> {
        (frame.seek_epoch == self.seek_epoch.get()).then_some(frame.published)
    }

    pub fn finished(&self) -> bool {
        self.worker
            .as_ref()
            .is_none_or(thread::JoinHandle::is_finished)
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.send(Command::Stop);
        let mut retiring = RETIRING.lock().unwrap();
        retiring.retain(|worker| !worker.is_finished());
        if let Some(worker) = self.worker.take() {
            retiring.push(worker);
        }
    }
}

struct Client {
    api: &'static Api,
    handle: Handle,
}
impl Drop for Client {
    fn drop(&mut self) {
        // The render thread is scoped inside run() and has already freed its context.
        unsafe { (self.api.terminate_destroy)(self.handle) };
    }
}

fn yes(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}
fn seconds(ms: i64) -> String {
    format!("{:.3}", ms.max(0) as f64 / 1000.)
}
fn cstring(value: &str) -> Result<CString> {
    CString::new(value).map_err(|_| "Invalid null character in player argument.".to_owned())
}
fn path_string(path: &Path) -> Result<CString> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        CString::new(path.as_os_str().as_bytes()).map_err(|_| "Invalid media path.".to_owned())
    }
    #[cfg(not(unix))]
    cstring(path.to_str().ok_or("Invalid media path.")?)
}
pub(crate) fn check_player() -> anyhow::Result<()> {
    Api::load().map(drop).map_err(anyhow::Error::msg)
}
impl Client {
    fn init(o: &Options) -> Result<Self> {
        static API: OnceLock<Result<Api>> = OnceLock::new();
        let api = API.get_or_init(Api::load).as_ref().map_err(Clone::clone)?;
        let handle = unsafe { (api.create)() };
        if handle.is_null() {
            return Err("Could not initialize libmpv.".into());
        }
        let client = Client { api, handle };
        for (k, v) in [
            ("config", "no"),
            ("load-scripts", "no"),
            ("ytdl", "no"),
            ("terminal", "no"),
            ("vo", "libmpv"),
            // The software renderer can crop in rotated coordinates against
            // unrotated pixels, aborting inside mp_image_crop. Rotate the
            // pixels before rendering, including the very first paused frame.
            ("video-rotate", "no"),
            // On Linux auto-copy probes Vulkan even when VA-API is ultimately
            // selected. Repeated probes can crash the Vulkan loader while
            // GPUI is drawing. Keep copy-back decoding and software fallback.
            #[cfg(target_os = "linux")]
            ("hwdec", "vaapi-copy,nvdec-copy,vdpau-copy"),
            #[cfg(not(target_os = "linux"))]
            ("hwdec", "auto-copy"),
            ("audio-display", "no"),
            ("keep-open", "yes"),
            ("pause", yes(o.paused)),
            ("osd-level", "0"),
            (
                "sub-auto",
                if crate::library::audio_path(&o.path) {
                    "fuzzy"
                } else {
                    "no"
                },
            ),
            ("volume", &o.volume.min(100).to_string()),
            ("mute", yes(o.muted)),
            ("start", &seconds(o.start_ms)),
            ("sub-visibility", yes(o.subtitles)),
        ] {
            client.option(k, v)?;
        }
        if !o.audio_languages.is_empty() {
            client.option("alang", &o.audio_languages)?;
        }
        if !o.subtitle_languages.is_empty() {
            client.option("slang", &o.subtitle_languages)?;
        }
        #[cfg(test)]
        if o.silent {
            client.option("ao", "null")?;
            client.option("hwdec", "no")?;
        }
        api.check(unsafe { (api.initialize)(handle) })?;
        // At on_preloaded the container tracks are known and decoding has
        // not started. A file-loaded notification would race the renderer.
        api.check(unsafe { (api.hook_add)(handle, 0, c"on_preloaded".as_ptr(), 50) })?;
        Ok(client)
    }
    fn option(&self, key: &str, value: &str) -> Result<()> {
        let (key, value) = (cstring(key)?, cstring(value)?);
        self.api
            .check(unsafe {
                (self.api.set_option_string)(self.handle, key.as_ptr(), value.as_ptr())
            })
            .map_err(|e| format!("Invalid player option {}: {e}", key.to_string_lossy()))
    }
    fn command(&self, args: &[&CStr]) -> Result<()> {
        // mpv_command takes separate arguments. Filenames never enter a command parser.
        let argv: Vec<_> = args
            .iter()
            .map(|s| s.as_ptr())
            .chain([ptr::null()])
            .collect();
        self.api
            .check(unsafe { (self.api.command)(self.handle, argv.as_ptr()) })
    }
    fn set(&self, key: &CStr, value: &str) -> Result<()> {
        self.command(&[c"set", key, &cstring(value)?])
    }
    fn property(&self, key: &str) -> String {
        let Ok(key) = cstring(key) else {
            return String::new();
        };
        // SAFETY: copy libmpv's allocated result before freeing exactly once.
        unsafe {
            let val = (self.api.get_property_string)(self.handle, key.as_ptr());
            if val.is_null() {
                return String::new();
            }
            let result = CStr::from_ptr(val).to_string_lossy().into_owned();
            (self.api.free)(val.cast());
            result
        }
    }
    fn millis(&self, key: &str) -> Option<i64> {
        let value = self.property(key).parse::<f64>().ok()?;
        value
            .is_finite()
            .then(|| (value.max(0.) * 1000.).round() as i64)
    }
    fn track_count(&self) -> usize {
        self.property("track-list/count")
            .parse::<usize>()
            .unwrap_or(0)
            .min(512)
    }

    fn orient_video(&self) -> Result<()> {
        // Track selection is still pending. Prefer the default video, then
        // the first real video, skipping any embedded album artwork.
        let mut video = None;
        for i in 0..self.track_count() {
            let get = |key: &str| self.property(&format!("track-list/{i}/{key}"));
            if get("type") != "video" || get("albumart") == "yes" {
                continue;
            }
            video.get_or_insert(i);
            if get("default") == "yes" {
                video = Some(i);
                break;
            }
        }
        let Some(i) = video else {
            return Ok(());
        };
        // mpv expresses demux-rotation in clockwise degrees. Transpose also
        // swaps the dimensions and pixel aspect ratio before scaling.
        let degrees = self
            .property(&format!("track-list/{i}/demux-rotation"))
            .parse::<i32>()
            .unwrap_or(0)
            .rem_euclid(360);
        let filter = match degrees {
            0 => return Ok(()),
            90 => "lavfi=[transpose=clock]",
            180 => "lavfi=[hflip,vflip]",
            270 => "lavfi=[transpose=cclock]",
            other => &format!(
                "lavfi=[rotate={other}*PI/180:ow=rotw({other}*PI/180):oh=roth({other}*PI/180)]"
            ),
        };
        self.set(c"file-local-options/vf", filter)
    }

    fn tracks(&self, state: &mut Playback, headers: &crate::library::TrackHeaders) {
        let mut channels = Vec::new();
        state.audio.clear();
        state.subtitles.clear();
        state.positioned_subtitles = false;
        state.audio_only = true;
        for i in 0..self.track_count() {
            let get = |k: &str| self.property(&format!("track-list/{i}/{k}"));
            let kind = get("type");
            let list = match kind.as_str() {
                "audio" => &mut state.audio,
                "sub" => &mut state.subtitles,
                "video" => {
                    if get("albumart") != "yes" && get("image") != "yes" {
                        state.audio_only = false;
                    }
                    continue;
                }
                _ => continue,
            };
            let Ok(id) = get("id").parse::<i64>() else {
                continue;
            };
            if kind == "audio" {
                channels.push(get("audio-channels"));
            }
            let selected = get("selected") == "yes"
                && (kind != "sub" || self.property("sub-visibility") != "no");
            let external = (get("external") == "yes").then(|| get("external-filename"));
            let codec = get("codec");
            if kind == "sub" && selected {
                state.positioned_subtitles |= positioned_subtitle(&codec);
            }
            let bitmap = bitmap_subtitle(&codec);
            list.push(Track {
                status: LanguageStatus::Tagged,
                id,
                selected,
                label: get("title"),
                language: get("lang"),
                external,
                bitmap,
            });
        }
        Track::apply_headers(&mut state.audio, true, headers);
        Track::apply_headers(&mut state.subtitles, false, headers);
        for track in state.audio.iter_mut().chain(&mut state.subtitles) {
            let language = &track.language;
            if track.label.is_empty() {
                track.label = if language.is_empty() {
                    format!("Track {}", track.id)
                } else {
                    language.clone()
                };
            } else if !language.is_empty()
                && !track
                    .label
                    .to_lowercase()
                    .contains(&language.to_lowercase())
            {
                track.label.push_str(&format!(" · {language}"));
            }
        }
        for (track, channels) in state.audio.iter_mut().zip(channels) {
            match channels.as_str() {
                "6" => track.label.push_str(" 5.1"),
                "8" => track.label.push_str(" 7.1"),
                _ => (),
            }
        }
        if state.audio_only {
            state.artist = self.property("metadata/by-key/artist");
            state.album = self.property("metadata/by-key/album");
        }
    }
    fn execute(&self, cmd: Command) -> Result<()> {
        match cmd {
            Command::Pause(paused) => self.set(c"pause", yes(paused)),
            Command::Volume(level) => self.set(c"volume", &level.min(100).to_string()),
            Command::Muted(muted) => self.set(c"mute", yes(muted)),
            Command::Seek(ms) => {
                self.command(&[c"seek", &cstring(&seconds(ms))?, c"absolute+exact"])
            }
            Command::Speed(speed) if speed.is_finite() => {
                self.set(c"speed", &speed.clamp(0.1, 4.).to_string())
            }
            Command::Audio(id) => self.set(c"aid", &id.to_string()),
            Command::Subtitle(id) => {
                self.set(c"sid", &if id < 0 { "no".into() } else { id.to_string() })?;
                self.set(c"sub-visibility", yes(id >= 0))
            }
            Command::AddSubtitle(path) => {
                self.command(&[c"sub-add", &path_string(&path)?, c"select"])?;
                self.set(c"sub-visibility", "yes")
            }
            Command::SubtitleMargin(margin) => self.set(c"sub-margin-y", &margin.to_string()),
            Command::Speed(_) | Command::Stop => Ok(()),
        }
    }

    fn run(
        o: Options,
        rx: Receiver<Command>,
        output: &Arc<Output>,
        updates: Receiver<()>,
    ) -> Result<()> {
        let client = Self::init(&o)?;
        let render = Renderer::new(&client, output.clone())?;
        thread::scope(|scope| {
            let renderer = scope.spawn(move || render.run(updates));
            let result = client.control(&o, rx, output);
            output.stop.store(true, Ordering::Release);
            let _ = output.wake.try_send(());
            renderer
                .join()
                .map_err(|_| "Video renderer stopped unexpectedly.".to_owned())??;
            result
        })
    }
    fn control(&self, options: &Options, rx: Receiver<Command>, output: &Output) -> Result<()> {
        let inbox = &output.inbox;
        let path = options.path.as_path();
        // Register the same files that Details offers before track selection.
        // Append one path per argument so list separators remain literal.
        if !path.to_string_lossy().contains("://") && !crate::library::audio_path(path) {
            for file in crate::library::subtitle_files(path) {
                self.command(&[
                    c"change-list",
                    c"sub-files",
                    c"append",
                    &path_string(&file)?,
                ])?;
            }
        }
        self.command(&[c"loadfile", &path_string(path)?])?;
        // This is the decoder worker. Read once, never on the UI thread or
        // again for a later audio switch or added sidecar.
        let headers = crate::library::track_headers(path).unwrap_or_default();
        let mut state = Playback {
            position: options.start_ms.max(0),
            ..Default::default()
        };
        let mut loaded = false;
        let mut dirty = false;
        let mut refresh_tracks = false;
        let mut last_update = Instant::now();
        let mut deferred_seek = None;
        let mut seek_epoch = 0_u64;
        let mut seek_started = false;
        loop {
            loop {
                // Only this thread calls wait_event. Copy all fields before the next poll.
                let event = unsafe { &*(self.api.wait_event)(self.handle, 0.) };
                match event.kind {
                    0 => break,
                    1 => return Ok(()),
                    7 if !event.data.is_null() => {
                        let end = unsafe { &*event.data.cast::<EndFile>() };
                        match end.reason {
                            0 => {
                                state.ended = true;
                                state.paused = true;
                                dirty = true;
                            }
                            4 => {
                                return Err(format!(
                                    "Could not play this file: {}.",
                                    self.api
                                        .check(end.error)
                                        .err()
                                        .unwrap_or("unknown error".into())
                                ));
                            }
                            _ => {}
                        }
                    }
                    25 if !event.data.is_null() => {
                        // MPV_EVENT_HOOK. Copy the id before polling again,
                        // and always release the hook, even on filter errors.
                        let id = unsafe { (*event.data.cast::<Hook>()).id };
                        let result = self.orient_video();
                        self.api
                            .check(unsafe { (self.api.hook_continue)(self.handle, id) })?;
                        result?;
                    }
                    8 => {
                        loaded = true;
                        refresh_tracks = true;
                        dirty = true;
                    }
                    17 if loaded => {
                        state.aspect = None;
                        refresh_tracks = true;
                    }
                    18 if loaded => refresh_tracks = true,
                    // MPV_EVENT_SEEK then MPV_EVENT_PLAYBACK_RESTART.
                    // A queued startup restart alone cannot settle a new seek.
                    20 => seek_started = true,
                    21 => {
                        if seek_started {
                            output.render_epoch.store(seek_epoch, Ordering::Release);
                            seek_started = false;
                        }
                        dirty = true;
                    }
                    _ => {}
                }
            }
            if loaded && let Some(ms) = deferred_seek.take() {
                self.execute(Command::Seek(ms))?;
            }
            if loaded && refresh_tracks {
                self.tracks(&mut state, &headers);
                refresh_tracks = false;
                dirty = true;
            }
            if loaded && (dirty || last_update.elapsed() >= Duration::from_millis(120)) {
                if !state.audio_only && state.aspect.is_none() {
                    state.aspect = self
                        .property("video-out-params/aspect")
                        .parse::<f32>()
                        .ok()
                        .filter(|n| n.is_finite() && *n > 0.);
                }
                // mpv can briefly report the old demux position or no
                // timestamp while decoding up to the requested frame.
                let seeking = self.property("seeking") == "yes";
                if !seeking && let Some(position) = self.millis("time-pos") {
                    state.position = position;
                }
                if let Some(duration) = self.millis("duration").filter(|d| *d > 0) {
                    state.duration = duration;
                }
                state.ready = self.property("paused-for-cache") != "yes";
                state.paused = self.property("pause") == "yes";
                state.ended = !seeking && self.property("eof-reached") == "yes" && state.paused;
                let mut updates = inbox.lock().unwrap();
                updates.state = Some(state.clone());
                updates.seek_epoch = seek_epoch;
                last_update = Instant::now();
                dirty = false;
            }
            let cmd = match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(cmd) => cmd,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
            };
            match cmd {
                Command::Stop => return Ok(()),
                Command::Seek(ms) => {
                    // One FIFO consumer counts even superseded startup seeks.
                    seek_epoch = seek_epoch.wrapping_add(1);
                    seek_started = false;
                    state.position = ms;
                    if !loaded {
                        deferred_seek = Some(ms);
                        continue;
                    }
                }
                Command::Audio(_) | Command::Subtitle(_) | Command::AddSubtitle(_) => {
                    refresh_tracks = true
                }
                _ => {}
            }
            let seek = matches!(cmd, Command::Seek(_));
            if let Err(e) = self.execute(cmd) {
                if seek {
                    // A failed command has no corresponding restart.
                    output.render_epoch.store(seek_epoch, Ordering::Release);
                }
                inbox.lock().unwrap().error = Some(e);
            }
            dirty = true;
        }
    }
}

// SAFETY: the render context moves once to its dedicated renderer. All calls
// and destruction are serialized there, and Client lives through the scoped join.
struct Renderer {
    api: &'static Api,
    handle: Handle,
    output: Arc<Output>,
}
unsafe impl Send for Renderer {}
impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            (self.api.render_context_set_update_callback)(self.handle, None, ptr::null_mut());
            (self.api.render_context_free)(self.handle);
        }
    }
}
impl Renderer {
    fn new(client: &Client, output: Arc<Output>) -> Result<Self> {
        let mut handle = ptr::null_mut();
        let mut params = [Param(1, c"sw".as_ptr().cast_mut().cast()), Param::END];
        let api = client.api;
        api.check(unsafe {
            (api.render_context_create)(&mut handle, client.handle, params.as_mut_ptr())
        })?;
        let renderer = Self {
            api,
            handle,
            output,
        };
        // The callback has no dependency on the UI or control thread. Output's
        // allocation remains stable until after the callback has been unregistered.
        unsafe extern "C" fn wake(data: Handle) {
            let out = unsafe { &*data.cast::<Output>() };
            let _ = out.wake.try_send(());
        }
        unsafe {
            (api.render_context_set_update_callback)(
                handle,
                Some(wake),
                Arc::as_ptr(&renderer.output).cast_mut().cast(),
            )
        };
        Ok(renderer)
    }
    fn run(self, rx: Receiver<()>) -> Result<()> {
        let mut last = 0;
        let mut decoded = false;
        while rx.recv().is_ok() && !self.output.stop.load(Ordering::Acquire) {
            let seek_epoch = self.output.render_epoch.load(Ordering::Acquire);
            let size = self.output.size.load(Ordering::Relaxed);
            let flags = unsafe { (self.api.render_context_update)(self.handle) };
            if flags & 1 == 0 && last == size {
                continue;
            }
            last = size;
            if !decoded {
                // mpv requests a redraw when the render surface is created,
                // before it has a picture. Never replace a held image with
                // that blank surface. NEXT_FRAME_INFO describes the pending
                // frame, so query it before consuming the update in render.
                let mut info = FrameInfo {
                    flags: 0,
                    target_time: 0,
                };
                let param = Param(11, ptr::from_mut(&mut info).cast());
                // SAFETY: info is live for the synchronous libmpv call.
                let result = unsafe { (self.api.render_context_get_info)(self.handle, param) };
                decoded = result < 0 || info.flags & 1 != 0;
            }
            let width = (size >> 32) as u32;
            let height = size as u32;
            let mut dimensions = [width as c_int, height as c_int];
            let mut pitch = width as usize * 4;
            let mut bgra = vec![0u8; pitch * height as usize];
            if !bgra.as_ptr().cast::<u32>().is_aligned() {
                return Err("Video buffer is not pixel-aligned.".into());
            }
            let mut params = [
                Param(17, dimensions.as_mut_ptr().cast()),
                Param(18, c"bgr0".as_ptr().cast_mut().cast()),
                Param(19, ptr::from_mut(&mut pitch).cast()),
                Param(20, bgra.as_mut_ptr().cast()),
                Param::END,
            ];
            // SAFETY: size, stride and writable buffer stay live through render.
            self.api.check(unsafe {
                (self.api.render_context_render)(self.handle, params.as_mut_ptr())
            })?;
            if !decoded {
                continue;
            }
            // bgr0 leaves the high byte undefined. GPUI expects premultiplied BGRA.
            for pixel in bgra.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
            self.output.publish(seek_epoch, width, height, bgra);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command as Tool};

    #[test]
    fn signed_millis_to_timestamp() {
        assert_eq!(seconds(-10), "0.000");
        assert_eq!(seconds(124005), "124.005");
        assert_eq!(seconds(1), "0.001");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_video_preloads_do_not_probe_vulkan_while_gpui_is_rendering() {
        if open_library().is_err() {
            return;
        }
        // Exercise the same options as a paused camera preload. The silent
        // test player forces software decoding and would mask this regression.
        let client = Client::init(&Options {
            path: "clip.mp4".into(),
            paused: true,
            start_ms: 0,
            volume: 0,
            muted: true,
            width: 640,
            height: 360,
            audio_languages: String::new(),
            subtitle_languages: String::new(),
            subtitles: false,
            silent: false,
        })
        .unwrap();
        let decoders = client.property("hwdec");
        assert!(
            decoders.split(',').all(|decoder| matches!(
                decoder,
                "vaapi-copy" | "nvdec-copy" | "vdpau-copy" | "no"
            )),
            "unexpected Linux decoder selection: {decoders}"
        );
    }

    fn test_session() -> (Session, Receiver<Command>) {
        let (tx, rx) = mpsc::channel();
        let (wake, _) = mpsc::sync_channel(1);
        let (frame_ready, frames) = async_channel::bounded(1);
        let session = Session {
            seek_epoch: Default::default(),
            tx,
            output: Arc::new(Output {
                inbox: Default::default(),
                size: AtomicU64::new(0),
                stop: AtomicBool::new(false),
                render_epoch: AtomicU64::new(0),
                wake,
                frame_ready,
            }),
            frame_ready: frames,
            worker: None,
        };
        (session, rx)
    }

    #[test]
    fn a_slow_window_gets_one_wake_and_the_latest_picture() {
        let (session, _rx) = test_session();
        let publish = |level| session.output.publish(0, 1, 1, vec![level, 0, 0, 255]);
        publish(1);
        publish(2);
        assert_eq!(session.frame_ready.try_recv(), Ok(()));
        assert!(session.frame_ready.try_recv().is_err());
        assert_eq!(session.take().frame.unwrap().bgra[0], 2);
        publish(3);
        assert_eq!(session.frame_ready.try_recv(), Ok(()));
        assert_eq!(session.take().frame.unwrap().bgra[0], 3);
    }

    #[test]
    fn playing_seek_never_keeps_an_in_flight_picture_ahead_of_the_target() {
        let (session, _rx) = test_session();
        let mut frames = super::super::PendingFrames::default();
        let red = vec![0, 0, 255, 255];
        let blue = vec![255, 0, 0, 255];
        // The old render finishes after the seek and playback restart.
        let before = session.output.render_epoch.load(Ordering::Acquire);
        session.send(Command::Seek(4000));
        session.output.render_epoch.store(1, Ordering::Release);
        session.output.publish(before, 1, 1, red);
        assert!(frames.receive(&session, session.take().frame.unwrap()));
        session.output.publish(1, 1, 1, blue.clone());
        assert!(frames.receive(&session, session.take().frame.unwrap()));
        let paint = frames
            .take(Instant::now(), Duration::from_micros(16_667))
            .unwrap();
        assert_eq!(paint.as_bytes(0).unwrap(), blue);
        assert!(frames.latest.is_none());
    }

    #[test]
    fn a_delayed_inbox_read_does_not_reset_picture_age() {
        let (session, _rx) = test_session();
        let mut frames = super::super::PendingFrames::default();
        session.output.publish(0, 1, 1, vec![1, 0, 0, 255]);
        // Simulate 33 ms waiting for the UI and another 16 ms before paint.
        let mut old = session.take().frame.unwrap();
        old.published -= Duration::from_millis(33);
        assert!(frames.receive(&session, old));
        session.output.publish(0, 1, 1, vec![2, 0, 0, 255]);
        assert!(frames.receive(&session, session.take().frame.unwrap()));
        let paint = Instant::now() + Duration::from_millis(16);
        let selected = frames.take(paint, Duration::from_micros(16_667)).unwrap();
        assert_eq!(selected.as_bytes(0).unwrap()[0], 2);
    }

    #[test]
    fn later_seeks_supersede_in_flight_progress_but_keep_errors() {
        let (session, _rx) = test_session();
        let publish = |epoch, ms| {
            let mut inbox = session.output.inbox.lock().unwrap();
            inbox.seek_epoch = epoch;
            inbox.state = Some(Playback {
                position: ms,
                ..Default::default()
            });
        };
        publish(0, 22000);
        session.send(Command::Seek(60000));
        assert!(session.take().state.is_none());
        session.send(Command::Pause(true));
        session.send(Command::Seek(0));
        publish(1, 60000);
        session.output.inbox.lock().unwrap().error = Some("audio".into());
        let stale = session.take();
        assert_eq!(stale.error.as_deref(), Some("audio"));
        assert!(stale.state.is_none());
        publish(2, 0);
        assert_eq!(session.take().state.unwrap().position, 0);
    }

    fn wait(session: &Session, name: &str, condition: impl Fn(&Updates) -> bool) {
        let until = Instant::now() + Duration::from_secs(9);
        let mut last = None;
        while Instant::now() < until {
            let update = session.take();
            assert!(update.error.is_none(), "{:?}", update.error);
            if condition(&update) {
                return;
            }
            if update.state.is_some() {
                last = update.state;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("Timed out waiting for {name}, last playback state {last:?}");
    }

    #[test]
    #[ignore = "requires libmpv and ffmpeg"]
    fn rotates_video_before_rendering_the_first_paused_frame() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.mp4");
        assert!(Tool::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i",
                "color=red:size=320x180:rate=12,drawbox=x=160:y=0:w=160:h=180:color=blue:t=fill",
                "-t", "1", "-c:v", "mpeg4"])
            .arg(&source)
            .status().unwrap().success());

        // FFmpeg's matrix angles are counterclockwise. A clockwise quarter
        // turn puts the red left half at the top and the blue half below.
        for angle in [-90, 90, 180, 0] {
            let path = dir.path().join(format!("rotated-{angle}.mp4"));
            assert!(
                Tool::new("ffmpeg")
                    .args(["-v", "error", "-display_rotation", &angle.to_string(), "-i"])
                    .arg(&source)
                    .args(["-c", "copy"])
                    .arg(&path)
                    .status()
                    .unwrap()
                    .success()
            );
            let session = Session::start(Options {
                path,
                paused: true,
                start_ms: 0,
                volume: 0,
                muted: true,
                width: 320,
                height: 240,
                audio_languages: String::new(),
                subtitle_languages: String::new(),
                subtitles: false,
                silent: true,
            })
            .unwrap();
            let check = |w, h| {
                wait(&session, &format!("rotation {angle} at {w}x{h}"), |u| {
                    let Some(f) = &u.frame else {
                        return false;
                    };
                    if f.width != w || f.height != h {
                        return false;
                    }
                    let color = |x, y| {
                        let i = ((y * w + x) * 4) as usize;
                        (f.bgra[i + 2] > 220, f.bgra[i] > 220)
                    };
                    let red = (true, false);
                    let blue = (false, true);
                    let black = (false, false);
                    let halves = if angle == -90 || angle == 0 {
                        (red, blue)
                    } else {
                        (blue, red)
                    };
                    if angle == -90 || angle == 90 {
                        color(8, h / 2) == black
                            && (color(w / 2, h / 4), color(w / 2, 3 * h / 4)) == halves
                    } else {
                        color(w / 2, 8) == black
                            && (color(w / 4, h / 2), color(3 * w / 4, h / 2)) == halves
                    }
                });
            };
            check(320, 240);
            session.resize(240, 320);
            check(240, 320);
        }
    }

    // Uses a generated MKV and a null audio output. Run with --ignored --exact
    // player::native::tests::decodes_seeks_and_resizes on machines with FFmpeg + libmpv.
    #[test]
    #[ignore = "requires libmpv and ffmpeg"]
    fn decodes_seeks_and_resizes() {
        let root = std::env::temp_dir().join(format!(
            "blackpearl-mpv-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let file = root.join("Playback [1] 'Пример'.mkv");
        let subs = root.join("Other 'captions'.srt");
        fs::write(&subs, "1\n00:00:00,100 --> 00:00:06,200\nTest\n").unwrap();
        let status = Tool::new("ffmpeg")
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=160x90:r=60,drawbox=c=blue:t=fill:enable='between(t,4,6)'",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=cl=stereo:r=48000",
                "-map",
                "0",
                "-map",
                "1",
                "-map",
                "1",
                "-map",
                "1",
                "-metadata:s:a:0",
                "language=fra",
                "-metadata:s:a:1",
                "language=eng",
                "-t",
                "7",
                "-c:v",
                "mpeg4",
                "-c:a",
                "aac",
            ])
            .arg(&file)
            .status()
            .unwrap();
        assert!(status.success());
        let s = Session::start(Options {
            paused: false,
            path: file,
            start_ms: 500,
            volume: 0,
            muted: true,
            width: 320,
            height: 180,
            audio_languages: "eng".into(),
            subtitle_languages: String::new(),
            subtitles: true,
            silent: true,
        })
        .unwrap();
        let state = |s: &Updates| {
            s.state.as_ref().is_some_and(|v| {
                v.ready
                    && !v.paused
                    && v.position >= 500
                    && v.duration > 6800
                    && v.aspect.is_some_and(|n| (n - 16. / 9.).abs() < 0.01)
                    && v.audio.len() == 3
                    && crate::library::language(&v.audio[2].language).is_none()
                    && v.audio[1].selected
            })
        };
        wait(&s, "play", state);
        let red = |u: &Updates| {
            u.frame.as_ref().is_some_and(|f| {
                let i = (f.width as usize * f.height as usize / 2 + f.width as usize / 2) * 4;
                f.bgra[i] < 10 && f.bgra[i + 2] > 240 && f.bgra[i + 3] == 255
            })
        };
        wait(&s, "video frames", red);
        s.send(Command::Seek(4500));
        let mut frames = super::super::PendingFrames::default();
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < until, "no blue frame after playing seek");
            let Some(frame) = s.take().frame else {
                thread::sleep(Duration::from_millis(1));
                continue;
            };
            let blue = frame.bgra[0] > 240 && frame.bgra[2] < 10;
            assert!(frames.receive(&s, frame));
            if blue {
                let picture = frames
                    .take(Instant::now(), Duration::from_micros(16_667))
                    .unwrap();
                assert!(picture.as_bytes(0).unwrap()[0] > 240);
                break;
            }
        }
        wait(&s, "frame pacing resumes after seek", |u| {
            u.frame
                .as_ref()
                .is_some_and(|frame| s.pacing_time(frame).is_some())
        });
        s.send(Command::Pause(true));
        wait(&s, "pause", |u| u.state.as_ref().is_some_and(|x| x.paused));
        s.send(Command::Seek(3300));
        wait(&s, "paused seek", |u| {
            u.state
                .as_ref()
                .is_some_and(|x| x.paused && (x.position - 3300).abs() < 150)
        });
        s.resize(256, 144);
        wait(&s, "resize", |u| {
            red(u) && u.frame.as_ref().unwrap().width == 256
        });
        s.send(Command::Audio(1));
        wait(&s, "switch audio", |u| {
            u.state.as_ref().is_some_and(|x| x.audio[0].selected)
        });
        s.send(Command::AddSubtitle(subs));
        wait(&s, "load subtitles", |u| {
            u.state
                .as_ref()
                .is_some_and(|x| x.subtitles.iter().any(|t| t.selected))
        });
        s.send(Command::Subtitle(-1));
        wait(&s, "disable subtitles", |u| {
            u.state
                .as_ref()
                .is_some_and(|x| x.subtitles.iter().all(|t| !t.selected))
        });
        s.send(Command::Seek(6500));
        s.send(Command::Pause(false));
        wait(&s, "end", |u| u.state.as_ref().is_some_and(|x| x.ended));
        s.send(Command::Seek(0));
        s.send(Command::Pause(false));
        wait(&s, "replay", |u| {
            u.state
                .as_ref()
                .is_some_and(|x| !x.ended && !x.paused && x.position < 1000)
        });
        let output = Arc::downgrade(&s.output);
        drop(s);
        finish_shutdown();
        assert!(
            output.upgrade().is_none(),
            "media thread still owns the output"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
