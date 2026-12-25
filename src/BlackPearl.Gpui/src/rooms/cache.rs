//! Guest buffering for original video and converted streams. A unit is one
//! aligned file block or a complete HLS segment. Only this room's session
//! retains the temporary files. Reopening an offer keeps the downloaded units.
use super::media::CHUNK;
use super::protocol::{Media, Stream};
use std::{
    collections::{HashMap, VecDeque},
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Notify;

pub(super) const RESERVE: u64 = 4 * 1024 * 1024 * 1024;
const SPACE_CHECK: u64 = 256 * CHUNK as u64;
const MEMORY: usize = 16 * 1024 * 1024;
const MAX_AHEAD: usize = 256 * 1024 * 1024;
const PIECES: usize = 12;

pub(super) type Bytes = Arc<Vec<u8>>;

#[derive(Default)]
pub(super) struct Progress {
    state: Mutex<ProgressState>,
    pub wake: Notify,
}

#[derive(Default)]
struct ProgressState {
    ready: bool,
    duration: i64,
    extent: Option<Extent>,
}

#[derive(Clone, Copy)]
enum Extent {
    Time(u64),
    File {
        ahead: u64,
        length: u64,
        complete: bool,
    },
}

impl Progress {
    pub fn set_player(&self, ready: bool, duration: i64) {
        let mut state = self.state.lock().unwrap();
        if (ready, duration) != (state.ready, state.duration) {
            state.ready = ready;
            state.duration = duration;
            self.wake.notify_one();
        }
    }

    pub fn window(&self, length: u64) -> (bool, usize) {
        let state = self.state.lock().unwrap();
        let bytes = if state.duration > 0 {
            // 30 seconds at average bitrate with a quarter extra for peaks.
            (length as u128 * 37500 / state.duration as u128).min(MAX_AHEAD as u128) as usize
        } else {
            0
        };
        (state.ready, bytes)
    }

    pub fn update(&self, stream: Option<&Stream>, length: u64, position: u64, until: u64) {
        let extent = if let Some(stream) = stream {
            Extent::Time((until * stream.segment_ms).min(stream.duration_ms))
        } else {
            let end = (until * CHUNK as u64).min(length);
            Extent::File {
                ahead: end.saturating_sub(position),
                length,
                complete: end == length,
            }
        };
        self.state.lock().unwrap().extent = Some(extent);
    }

    pub fn until_ms(&self, position: i64, duration: i64) -> Option<i64> {
        if duration <= 0 {
            return None;
        }
        let position = position.clamp(0, duration);
        let extent = self.state.lock().unwrap().extent?;
        Some(match extent {
            Extent::Time(ms) => (ms as i64).clamp(position, duration),
            Extent::File { complete: true, .. } => duration,
            Extent::File { ahead, length, .. } => position
                .saturating_add((ahead as u128 * duration as u128 / length as u128) as i64)
                .min(duration),
        })
    }
}

#[cfg(target_os = "linux")]
pub(super) fn free_bytes(file: &File, _: &Path) -> Option<u64> {
    let space = rustix::fs::fstatvfs(file).ok()?;
    Some(space.f_bavail.saturating_mul(space.f_frsize))
}
#[cfg(windows)]
pub(super) fn free_bytes(_: &File, dir: &Path) -> Option<u64> {
    use windows::{Win32::Storage::FileSystem::GetDiskFreeSpaceExW, core::HSTRING};
    let path = HSTRING::from(dir.as_os_str());
    let mut available = 0;
    // SAFETY: Both the directory and the output slot live through the call.
    unsafe { GetDiskFreeSpaceExW(&path, Some(&mut available), None, None) }.ok()?;
    Some(available)
}
#[cfg(not(any(target_os = "linux", windows)))]
pub(super) fn free_bytes(_: &File, _: &Path) -> Option<u64> {
    None
}

struct Disk {
    file: File,
    dir: std::path::PathBuf,
    offset: u64,
    budget: u64,
    reserve: u64,
}
impl Disk {
    fn new(dir: &Path, reserve: u64) -> Option<Self> {
        // Anonymous on Unix, delete-on-close on Windows. Appending in arrival
        // order means an index probe near EOF costs only one block.
        let file = tempfile::tempfile_in(dir).ok()?;
        Some(Self {
            file,
            dir: dir.into(),
            offset: 0,
            budget: 0,
            reserve,
        })
    }
    fn space(&mut self, count: u64) -> bool {
        if self.budget < count {
            self.budget = free_bytes(&self.file, &self.dir)
                .unwrap_or_default()
                .saturating_sub(self.reserve)
                .min(SPACE_CHECK.max(count));
        }
        self.budget >= count
    }
    fn append(&mut self, bytes: &[u8]) -> std::io::Result<Option<u64>> {
        if !self.space(bytes.len() as u64) {
            return Ok(None);
        }
        let offset = self.offset;
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.write_all(bytes)?;
        self.offset += bytes.len() as u64;
        self.budget -= bytes.len() as u64;
        Ok(Some(offset))
    }
    fn read(&mut self, offset: u64, len: usize) -> std::io::Result<Bytes> {
        self.file.seek(SeekFrom::Start(offset))?;
        let mut bytes = vec![0; len];
        self.file.read_exact(&mut bytes)?;
        Ok(Arc::new(bytes))
    }
}

#[derive(Clone)]
enum Unit {
    Memory(Bytes),
    File(u64, usize),
}
#[derive(Default)]
struct Index {
    units: HashMap<u64, Unit>,
    recent: VecDeque<u64>,
    bytes: usize,
    max_piece: usize,
    // A continuous run already checked by the prefetch loop.
    run: std::ops::Range<u64>,
    retry: Option<Instant>,
    failed: bool,
}
impl Index {
    fn until(&mut self, start: u64) -> u64 {
        if !self.run.contains(&start) {
            self.run = start..start;
        }
        while self.units.contains_key(&self.run.end) {
            self.run.end += 1;
        }
        self.run.end
    }
    fn forget(&mut self, index: u64) {
        if let Some(Unit::Memory(bytes)) = self.units.remove(&index) {
            self.bytes -= bytes.len();
        }
        if self.run.contains(&index) {
            self.run.end = index;
        }
    }
    fn keep(&mut self, index: u64, bytes: Bytes, window: Window) {
        self.recent.push_back(index);
        self.bytes += bytes.len();
        let len = bytes.len();
        self.units.insert(index, Unit::Memory(bytes));
        let (max_bytes, max_units) = if window.segments {
            self.max_piece = self.max_piece.max(len);
            (MAX_AHEAD, PIECES)
        } else {
            (MEMORY + window.ahead, usize::MAX)
        };
        while self.bytes > max_bytes || self.recent.len() > max_units {
            let candidate = self
                .recent
                .iter()
                .position(|i| *i < window.from || *i >= window.limit())
                .unwrap_or(0);
            let oldest = self.recent.remove(candidate).unwrap();
            self.forget(oldest);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Window {
    pub from: u64,
    pub ahead: usize,
    pub segments: bool,
}
impl Window {
    pub fn limit(&self) -> u64 {
        self.from
            + if self.segments {
                (PIECES - 3) as u64
            } else {
                self.ahead.div_ceil(CHUNK) as u64
            }
    }
}

pub(super) struct Store {
    disk: Option<Arc<Mutex<Disk>>>,
    index: Mutex<Index>,
}
impl Store {
    fn new(disk: Option<Disk>) -> Self {
        Self {
            disk: disk.map(|d| Arc::new(Mutex::new(d))),
            index: Default::default(),
        }
    }
    pub fn until(&self, start: u64) -> u64 {
        self.index.lock().unwrap().until(start)
    }
    pub fn length(&self, index: u64) -> Option<usize> {
        let data = self.index.lock().unwrap();
        Some(match data.units.get(&index)? {
            Unit::Memory(bytes) => bytes.len(),
            Unit::File(_, len) => *len,
        })
    }
    pub fn has(&self, index: u64) -> bool {
        self.index.lock().unwrap().units.contains_key(&index)
    }
    pub fn limit(&self, window: Window, count: u64) -> u64 {
        if self.accepting() {
            return count;
        }
        let mut limit = window.limit().min(count);
        if window.segments {
            // Variable-rate pieces can exceed the memory cap before twelve
            // pieces fit. Don't evict and immediately re-fetch the anchor.
            let largest = self.index.lock().unwrap().max_piece.max(1);
            limit = limit.min(window.from + (MAX_AHEAD / largest).max(1) as u64);
        }
        limit
    }
    pub fn accepting(&self) -> bool {
        let data = self.index.lock().unwrap();
        self.disk.is_some() && !data.failed && data.retry.is_none()
    }
    pub async fn retry(&self) {
        let Some(disk) = self.disk.clone() else {
            return;
        };
        if !self
            .index
            .lock()
            .unwrap()
            .retry
            .is_some_and(|at| at <= Instant::now())
        {
            return;
        }
        let available =
            tokio::task::spawn_blocking(move || disk.lock().unwrap().space(CHUNK as u64))
                .await
                .unwrap_or(false);
        self.index.lock().unwrap().retry =
            (!available).then(|| Instant::now() + Duration::from_secs(10));
    }
    pub async fn get(&self, index: u64) -> Option<Bytes> {
        let (offset, len) = {
            let mut data = self.index.lock().unwrap();
            match data.units.get(&index)?.clone() {
                Unit::File(offset, len) => (offset, len),
                Unit::Memory(bytes) => {
                    if let Some(idx) = data.recent.iter().position(|i| *i == index) {
                        data.recent.remove(idx);
                        data.recent.push_back(index);
                    }
                    return Some(bytes);
                }
            }
        };
        let file = self.disk.clone()?;
        let bytes = tokio::task::spawn_blocking(move || file.lock().unwrap().read(offset, len))
            .await
            .ok()?
            .ok();
        if bytes.is_none() {
            let mut data = self.index.lock().unwrap();
            data.forget(index);
            data.failed = true;
        }
        bytes
    }
    pub async fn put(&self, index: u64, bytes: Bytes, window: Window) {
        if let Some(file) = self.disk.clone().filter(|_| self.accepting()) {
            let data = bytes.clone();
            let stored =
                tokio::task::spawn_blocking(move || file.lock().unwrap().append(&data)).await;
            let mut data = self.index.lock().unwrap();
            match stored {
                Ok(Ok(Some(at))) => {
                    data.units
                        .entry(index)
                        .or_insert(Unit::File(at, bytes.len()));
                    return;
                }
                Ok(Ok(None)) => data.retry = Some(Instant::now() + Duration::from_secs(10)),
                _ => data.failed = true,
            }
        }
        let mut data = self.index.lock().unwrap();
        if !data.units.contains_key(&index) {
            data.keep(index, bytes, window);
        }
    }
}

struct Kept {
    media: Media,
    stream: Option<Stream>,
    store: Arc<Store>,
    last_used: Instant,
}

#[derive(Default)]
pub(super) struct Buffers {
    original: Option<Kept>,
    converted: Option<Kept>,
}
impl Buffers {
    pub async fn open(&mut self, dir: &Path, media: &Media, stream: Option<&Stream>) -> Arc<Store> {
        let slot = if stream.is_some() {
            &mut self.converted
        } else {
            &mut self.original
        };
        if let Some(held) = slot
            && held.media.id == media.id
            && held.media.length == media.length
            && held.media.title == media.title
            && held.media.extension.eq_ignore_ascii_case(&media.extension)
            && held.stream.as_ref() == stream
        {
            held.last_used = Instant::now();
            return held.store.clone();
        }
        let directory = dir.to_owned();
        let disk = tokio::task::spawn_blocking(move || Disk::new(&directory, RESERVE))
            .await
            .ok()
            .flatten();
        let store = Arc::new(Store::new(disk));
        if let Some(old) = slot.take() {
            tokio::task::spawn_blocking(move || drop(old));
        }
        *slot = Some(Kept {
            media: media.clone(),
            stream: stream.cloned(),
            store: store.clone(),
            last_used: Instant::now(),
        });
        store
    }
    pub fn expire(&mut self, reconnecting: bool) {
        for slot in [&mut self.original, &mut self.converted] {
            if let Some(held) = slot {
                if reconnecting || Arc::strong_count(&held.store) > 1 {
                    held.last_used = Instant::now();
                } else if held.last_used.elapsed() >= Duration::from_secs(120) {
                    let old = slot.take();
                    tokio::task::spawn_blocking(move || drop(old));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ORIGINAL: Window = Window {
        from: 0,
        ahead: 0,
        segments: false,
    };
    const CONVERTED: Window = Window {
        from: 3,
        ahead: 0,
        segments: true,
    };
    fn media() -> Media {
        Media {
            id: "id".into(),
            title: "Video".into(),
            extension: ".mkv".into(),
            length: CHUNK as u64 * 4,
            subtitles: None,
        }
    }
    fn converted() -> Stream {
        Stream {
            id: "stream".into(),
            media_id: "id".into(),
            quality: "480p".into(),
            height: 480,
            video_kbps: 1000,
            duration_ms: 9700,
            segment_ms: 4000,
            segments: 3,
            preparing: false,
        }
    }

    #[tokio::test]
    async fn random_seeks_use_compact_storage_and_do_not_claim_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Store::new(Disk::new(dir.path(), 0));
        for (index, bytes) in [
            (500_000_000, b"tail".as_slice()),
            (2, b"last"),
            (0, b"first"),
        ] {
            cache.put(index, Arc::new(bytes.to_vec()), ORIGINAL).await;
        }
        assert!(cache.accepting());
        assert_eq!(cache.until(0), 1);
        cache.put(1, Arc::new(b"middle".to_vec()), ORIGINAL).await;
        assert_eq!(cache.until(0), 3);
        assert_eq!(cache.until(1), 3);
        assert_eq!(&**cache.get(500_000_000).await.unwrap(), b"tail");
        assert_eq!(&**cache.get(0).await.unwrap(), b"first");
        assert_eq!(
            cache
                .disk
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .file
                .metadata()
                .unwrap()
                .len(),
            19
        );
        drop(cache);
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }

    #[tokio::test]
    async fn low_space_falls_back_to_memory_and_recovers_without_losing_previous_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Store::new(Disk::new(dir.path(), u64::MAX));
        cache.put(0, Arc::new(vec![7; CHUNK]), ORIGINAL).await;
        assert!(!cache.accepting());
        assert_eq!(cache.limit(ORIGINAL, 200), 0);
        assert_eq!(cache.limit(CONVERTED, 200), 12);
        cache.disk.as_ref().unwrap().lock().unwrap().reserve = 0;
        cache.index.lock().unwrap().retry = Some(Instant::now());
        cache.retry().await;
        assert!(cache.accepting());
        cache.put(1, Arc::new(vec![8; CHUNK]), ORIGINAL).await;
        assert_eq!(cache.until(0), 2);
        assert_eq!(cache.get(0).await.unwrap()[0], 7);
        assert_eq!(cache.get(1).await.unwrap()[0], 8);
    }

    #[tokio::test]
    async fn memory_eviction_protects_the_playback_window() {
        let cache = Store::new(None);
        let bytes = Arc::new(vec![9; CHUNK]);
        let window = Window {
            from: 2,
            ahead: CHUNK * 2,
            ..ORIGINAL
        };
        for index in [2, 3, 0, 1]
            .into_iter()
            .chain(4..=(MEMORY / CHUNK + 2) as u64)
        {
            cache.put(index, bytes.clone(), window).await;
        }
        assert!(cache.has(2) && cache.has(3));
        assert!(!cache.has(0));
        assert_eq!(cache.index.lock().unwrap().bytes, MEMORY + 2 * CHUNK);
        let converted = Store::new(None);
        for index in 0..20 {
            converted.put(index, bytes.clone(), CONVERTED).await
        }
        assert_eq!(converted.index.lock().unwrap().units.len(), PIECES);
        assert_eq!(converted.until(3), 12);
    }

    #[tokio::test]
    async fn reconnect_keeps_only_the_same_offer_and_expires_after_grace() {
        let dir = tempfile::tempdir().unwrap();
        let mut buffers = Buffers::default();
        let mut video = media();
        let original = buffers.open(dir.path(), &video, None).await;
        let mut stream = converted();
        let pieces = buffers.open(dir.path(), &video, Some(&stream)).await;
        assert!(!Arc::ptr_eq(&original, &pieces));
        assert!(Arc::ptr_eq(
            &original,
            &buffers.open(dir.path(), &video, None).await
        ));
        assert!(Arc::ptr_eq(
            &pieces,
            &buffers.open(dir.path(), &video, Some(&stream)).await
        ));
        video.id = "new".into();
        stream.id = "new-stream".into();
        assert!(!Arc::ptr_eq(
            &original,
            &buffers.open(dir.path(), &video, None).await
        ));
        assert!(!Arc::ptr_eq(
            &pieces,
            &buffers.open(dir.path(), &video, Some(&stream)).await
        ));
        buffers.original.as_mut().unwrap().last_used -= Duration::from_secs(121);
        buffers.expire(true);
        assert!(buffers.original.is_some());
        buffers.original.as_mut().unwrap().last_used -= Duration::from_secs(121);
        buffers.expire(false);
        assert!(buffers.original.is_none());
    }

    #[test]
    fn memory_window_and_timeline_match_file_estimates_and_segment_boundaries() {
        let progress = Progress::default();
        assert_eq!(progress.window(1000), (false, 0));
        progress.set_player(true, 75_000);
        assert_eq!(progress.window(1000), (true, 500));
        assert_eq!(progress.window(i64::MAX as u64), (true, MAX_AHEAD));
        let length = media().length;
        progress.update(None, length, CHUNK as u64, 3);
        assert_eq!(progress.until_ms(2000, 10000), Some(7000));
        progress.update(None, length, CHUNK as u64, 4);
        assert_eq!(progress.until_ms(2000, 10000), Some(10000));
        progress.update(Some(&converted()), length, 1, 2);
        assert_eq!(progress.until_ms(5000, 9700), Some(8000));
        progress.update(Some(&converted()), length, 1, 3);
        assert_eq!(progress.until_ms(5000, 9700), Some(9700));
    }
}
