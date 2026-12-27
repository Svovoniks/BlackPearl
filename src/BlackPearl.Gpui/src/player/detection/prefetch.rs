//! Identify the next video's embedded streams one at a time. Never start a
//! second prefetch worker while a cancelled one is winding down on a slow disk.
use super::*;
use crate::player::DetailTracks;
use std::sync::{LazyLock, Mutex};

// Only live work is registered. The library's file-versioned cache remains
// the source of truth, including for a file replaced during identification.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    library: PathBuf,
    file: PathBuf,
    audio: bool,
    ordinal: i64,
}

static ACTIVE: LazyLock<Mutex<HashSet<Key>>> = LazyLock::new(Default::default);

pub(super) struct Claim(Key);

impl Claim {
    pub(super) fn acquire(db: &Library, sample: &Sample, cancel: &AtomicBool) -> Detection<Self> {
        let key = Key {
            library: db.root.clone(),
            file: sample.path.clone(),
            audio: sample.audio,
            ordinal: sample.ordinal,
        };
        while !cancel.load(Ordering::Acquire) {
            if ACTIVE.lock().unwrap().insert(key.clone()) {
                return Ok(Self(key));
            }
            thread::sleep(Duration::from_millis(35));
        }
        Err(UNREADABLE)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        ACTIVE.lock().unwrap().remove(&self.0);
    }
}

#[derive(Default)]
struct Signals {
    cancel: AtomicBool,
    finish_current: AtomicBool,
    paused: AtomicBool,
}

struct Job {
    path: PathBuf,
    signals: Arc<Signals>,
    worker: Option<thread::JoinHandle<()>>,
}

#[derive(Default)]
pub(in crate::player) struct Prefetch(Option<Job>);

impl Drop for Prefetch {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Prefetch {
    pub fn cancel(&self) {
        if let Some(job) = &self.0 {
            job.signals.cancel.store(true, Ordering::Release);
        }
    }

    pub fn opening(&self, path: &Path) {
        if let Some(job) = &self.0
            && job.path == path
        {
            // Playback can join this track via Claim. Leave all further
            // work to its detectors, which prioritize the selected tracks.
            job.signals.finish_current.store(true, Ordering::Release);
        } else {
            self.cancel();
        }
    }

    pub fn update(&mut self, next: Option<&Path>, db: &Library, ready: bool) {
        if let Some(job) = &self.0 {
            if !job.signals.finish_current.load(Ordering::Acquire) {
                // Remember completed attempts, including failures, until
                // the offer changes. Playback can always retry failures.
                if next == Some(job.path.as_path()) && !job.signals.cancel.load(Ordering::Acquire) {
                    job.signals.paused.store(!ready, Ordering::Release);
                    return;
                }
                self.cancel();
            }
            if job
                .worker
                .as_ref()
                .is_some_and(|worker| !worker.is_finished())
            {
                return;
            }
            self.0 = None;
        }
        let Some(path) = next.filter(|p| ready && candidate(p, Some(db))) else {
            return;
        };
        let signals = Arc::<Signals>::default();
        let flags = signals.clone();
        let file = path.to_owned();
        let library = db.clone();
        let worker = thread::Builder::new()
            .name("BlackPearl next track languages".into())
            .spawn(move || {
                let _ = identify_next(&file, &library, &flags);
            })
            .ok();
        self.0 = Some(Job {
            path: path.into(),
            signals,
            worker,
        });
    }
}

fn identify_next(file: &Path, db: &Library, flags: &Signals) -> Detection<()> {
    let stop =
        || flags.cancel.load(Ordering::Acquire) || flags.finish_current.load(Ordering::Acquire);
    if stop() || !allowed(file, Some(db)) {
        return Ok(());
    }
    let Some(version) = file_version(file) else {
        return Ok(());
    };
    let mut probe = local_input("ffprobe");
    probe
        .args([
            "-probesize",
            "3000000",
            "-analyzeduration",
            "3000000",
            "-of",
            "json",
            "-show_entries",
            "stream=codec_type,codec_name:stream_tags=language",
            "-i",
        ])
        .arg(file);
    let bytes = run(
        probe,
        None,
        512 * 1024,
        MISSING_FFMPEG,
        &flags.cancel,
        false,
    )?;
    if stop() {
        return Ok(());
    }
    let data = serde_json::from_slice(&bytes).map_err(|_| UNREADABLE)?;
    let tracks = DetailTracks::embedded(file, &data);
    // Details corrects FFmpeg's implied English using container headers.
    // Its embedded IDs are one-based ordinals within each stream type.
    for (audio, list) in [(false, tracks.subtitles), (true, tracks.audio)] {
        if audio && !speech::available() {
            break;
        }
        for track in list
            .into_iter()
            .filter(|t| language(&t.language).is_none())
            .take(MAX_TRACKS)
        {
            // Yield between tracks to any newly opened page or foreground
            // playback. Never wait for another detector on the UI thread.
            while !stop()
                && (flags.paused.load(Ordering::Acquire)
                    || ACTIVE
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|key| key.library == db.root))
            {
                thread::sleep(Duration::from_millis(100));
            }
            if stop() || file_version(file) != Some(version) {
                return Ok(());
            }
            if track.bitmap && crate::media_tools::location("tesseract").is_none() {
                continue;
            }
            let sample = Sample {
                audio,
                id: track.id,
                ordinal: track.id,
                path: file.into(),
                bitmap: track.bitmap,
                external: false,
            };
            let _ = detect(&sample, Some(db), &flags.cancel);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_joins_the_running_sample_and_rechecks_its_cache() {
        let dir = tempfile::tempdir().unwrap();
        let db = Library::open(dir.path()).unwrap();
        let file = dir.path().join("episode.mkv");
        std::fs::write(&file, b"unreadable").unwrap();
        let sample = Sample {
            audio: true,
            id: 2,
            ordinal: 1,
            path: file.clone(),
            bitmap: false,
            external: false,
        };
        let cancel = AtomicBool::new(false);
        let running = Claim::acquire(&db, &sample, &cancel).unwrap();
        thread::scope(|scope| {
            let worker = scope.spawn(|| detect(&sample, Some(&db), &cancel));
            thread::sleep(Duration::from_millis(100));
            assert!(!worker.is_finished());
            db.cache_track_language(&file, true, 1, Some("ja")).unwrap();
            drop(running);
            assert_eq!(worker.join().unwrap().unwrap().as_deref(), Some("ja"));
        });
    }

    #[test]
    fn prefetch_waits_for_playback_and_stops_on_a_changed_target_or_drop() {
        let dir = tempfile::tempdir().unwrap();
        let db = Library::open(dir.path()).unwrap();
        let path = dir.path().join("next.mkv");
        let mut prefetch = Prefetch::default();
        prefetch.update(Some(&path), &db, false);
        assert!(prefetch.0.is_none());
        prefetch.update(Some(Path::new("https://example.invalid/video")), &db, true);
        assert!(prefetch.0.is_none());
        prefetch.update(Some(&path), &db, true);
        let signals = prefetch.0.as_ref().unwrap().signals.clone();
        prefetch.update(Some(&path), &db, true);
        assert!(Arc::ptr_eq(&signals, &prefetch.0.as_ref().unwrap().signals));
        prefetch.update(None, &db, true);
        assert!(signals.cancel.load(Ordering::Acquire));
        let mut prefetch = Prefetch::default();
        prefetch.update(Some(&path), &db, true);
        let signals = prefetch.0.as_ref().unwrap().signals.clone();
        prefetch.opening(&path);
        assert!(signals.finish_current.load(Ordering::Acquire));
        assert!(!signals.cancel.load(Ordering::Acquire));
        drop(prefetch);
        assert!(signals.cancel.load(Ordering::Acquire));
    }
}
