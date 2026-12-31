//! Optional local description search. Filename matching does not depend on
//! the model, its runtime, the index or a network connection.
use super::*;
use crate::onnx::Session;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};

mod confidence;
mod download;
mod encoder;
mod index;
mod people;
mod scenes;
pub(crate) mod spelling;

const DIRECTORY: &str = "camera-search-v1";

// One minimum estimated match percentage for the entire gallery.
pub(crate) const DEFAULT_CONFIDENCE: u8 = 25;
pub(crate) const BROAD_CONFIDENCE: u8 = 15;

// One refresh owns its speed setting. A later automatic refresh starts quietly.
#[derive(Default)]
pub(crate) struct SearchJob {
    pub cancel: AtomicBool,
    pub boost: AtomicBool,
    parallelism: OnceLock<usize>,
}

impl SearchJob {
    // Detect resources on the indexing thread before the first progress update.
    fn prepare_workers(&self) {
        self.parallelism.get_or_init(|| {
            let cpus = std::thread::available_parallelism().map_or(1, usize::from);
            worker_limit(cpus, available_mib()).min(rayon::current_num_threads())
        });
    }

    pub fn can_boost(&self) -> bool {
        self.parallelism.get().is_some_and(|&n| n > 1)
    }

    fn workers(&self) -> usize {
        if self.boost.load(Ordering::Relaxed) {
            self.parallelism.get().copied().unwrap_or(1)
        } else {
            1
        }
    }
}

fn worker_limit(cpus: usize, available_mib: Option<u64>) -> usize {
    // Leave about a quarter of larger CPUs for playback, the UI and decoders.
    let cpu_limit = if cpus <= 4 { cpus } else { cpus - cpus / 4 };
    // Each worker owns a vision session (~110 MiB) and can run a video
    // decoder. Budget 512 MiB each and keep the old cap if RAM is unknown.
    let memory_limit = available_mib.map_or(4, |mib| (mib / 512) as usize);
    cpu_limit.min(memory_limit).max(1)
}

#[cfg(target_os = "linux")]
fn available_mib() -> Option<u64> {
    let info = fs::read_to_string("/proc/meminfo").ok()?;
    let available = info
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?;
    Some(available.split_whitespace().next()?.parse::<u64>().ok()? / 1024)
}

#[cfg(windows)]
fn available_mib() -> Option<u64> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: status is writable for the call and advertises its exact size.
    unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
    Some(status.ullAvailPhys / (1024 * 1024))
}

#[cfg(not(any(target_os = "linux", windows)))]
fn available_mib() -> Option<u64> {
    None
}

#[derive(Clone)]
pub(crate) struct Model {
    dir: PathBuf,
    // Load on the first query, off the UI thread. Indexing doesn't need it.
    text: Arc<Mutex<Option<encoder::Text>>>,
}

impl Model {
    pub fn installed(library: &Library) -> Option<Self> {
        let dir = library.root.join(DIRECTORY);
        cache::is_directory(&dir).then(|| Self {
            dir,
            text: Default::default(),
        })
    }

    pub fn install(library: &Library, progress: impl FnMut(u8) -> bool) -> Result<Self> {
        download::install(&library.root, progress)?;
        Self::installed(library).context("Model directory unavailable")
    }

    pub fn refresh(
        &self,
        library: &Library,
        job: &SearchJob,
        progress: impl FnMut(usize, usize),
    ) -> Result<usize> {
        index::refresh(library, &self.dir, job, progress)
    }

    pub fn remove(&self) -> Result<()> {
        let mut text = self.text.lock().unwrap_or_else(|e| e.into_inner());
        *text = None;
        ensure!(
            cache::is_directory(&self.dir),
            "Model directory unavailable"
        );
        // Only remove our own assets. Never recursively delete a profile directory.
        for file in [
            "frames.db",
            "frames.db-wal",
            "frames.db-shm",
            "frames.db-journal",
            // Files from the former two-model download.
            "sig-tokenizer.json",
            "sig-text_model_quantized.onnx",
            "sig-vision_model_quantized.onnx",
        ] {
            remove_file(&self.dir.join(file))?;
        }
        for asset in download::ASSETS {
            remove_file(&asset.file(&self.dir))?;
        }
        fs::remove_dir(&self.dir)?;
        Ok(())
    }
}

fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

pub(crate) fn filenames(files: &[Entry], query: &str) -> Vec<Entry> {
    let query = query.nfc().collect::<String>().to_lowercase();
    let words: Vec<_> = query.split_whitespace().collect();
    files
        .iter()
        .filter(|file| {
            let name = file.name.nfc().collect::<String>().to_lowercase();
            // Match words at filename boundaries. Keep literal fragments of
            // camera counters, extensions and structured IDs such as VID_41.
            words.iter().all(|word| {
                if word.chars().all(char::is_alphabetic) {
                    name.split(|c: char| !c.is_alphanumeric())
                        .any(|part| part == *word)
                } else {
                    name.contains(word)
                }
            })
        })
        .cloned()
        .collect()
}

// A filename, extension or camera counter can get surprisingly high CLIP
// scores despite having no visual meaning. Never dilute those literal hits.
pub(crate) fn description(query: &str) -> bool {
    query.len() <= 1024
        && query.chars().any(char::is_alphabetic)
        && !query.starts_with('.')
        && extension_kind(Path::new(query)).is_none()
        && !(query.split_whitespace().count() == 1 && query.chars().any(char::is_numeric))
}

impl Model {
    pub fn matches(&self, files: &[Entry], query: &str, minimum: u8) -> Result<Vec<Entry>> {
        if files.is_empty() || !description(query) {
            return Ok(Vec::new());
        }
        // Removal takes the same lock before deleting the index.
        let (confidence, scores) = {
            let mut text = self.text.lock().unwrap_or_else(|e| e.into_inner());
            if text.is_none() {
                *text = Some(encoder::Text::open(&self.dir)?);
            }
            let encoder = text.as_mut().unwrap();
            let vector = encoder.query(query)?;
            let scores = index::scores(&self.dir, files, &vector)?;
            if scores.is_empty() {
                return Ok(Vec::new());
            }
            let confidence = confidence::Calibration::fit(
                scores.values().map(|&(score, _)| score),
                &vector,
                encoder.generic(),
            );
            (confidence, scores)
        };
        let mut found: Vec<_> = files
            .iter()
            .filter_map(|f| {
                let &(score, ms) = scores.get(&f.id)?;
                if !confidence.accepts(score, minimum) {
                    return None;
                }
                let mut hit = f.clone();
                if f.kind == Kind::Video {
                    hit.match_ms = Some(ms);
                }
                Some(hit)
            })
            .collect();
        found.sort_by(|a, b| scores[&b.id].0.total_cmp(&scores[&a.id].0));
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_indexing_scales_with_cpu_and_memory() {
        for (cpus, workers) in [(1, 1), (2, 2), (4, 4), (6, 5), (8, 6), (16, 12), (32, 24)] {
            assert_eq!(worker_limit(cpus, Some(16384)), workers);
        }
        assert_eq!(worker_limit(16, Some(3072)), 6);
        assert_eq!(worker_limit(16, Some(0)), 1);
        assert_eq!(worker_limit(16, None), 4);
        assert_eq!(worker_limit(2, None), 2);
    }

    #[test]
    fn indexing_speed_is_limited_to_the_current_job_and_available_cpus() {
        let job = SearchJob {
            parallelism: 3.into(),
            ..SearchJob::default()
        };
        assert_eq!(job.workers(), 1);
        job.boost.store(true, Ordering::Relaxed);
        assert_eq!(job.workers(), 3);
        assert_eq!(SearchJob::default().workers(), 1);
        job.boost.store(false, Ordering::Relaxed);
        assert_eq!(job.workers(), 1);
        let single = SearchJob {
            parallelism: 1.into(),
            ..job
        };
        assert!(!single.can_boost());
    }

    #[test]
    #[ignore = "downloads the pinned 228 MB camera model into an explicit scratch directory"]
    fn download_camera_model() -> Result<()> {
        let dest = std::env::var_os("BLACKPEARL_TEST_CAMERA_MODEL")
            .context("Choose a scratch directory")?;
        let mut last = 0;
        download::install(Path::new(&dest), |n| {
            if n != last {
                eprintln!("{n}%");
                last = n;
            }
            true
        })
    }

    #[test]
    fn literal_queries_skip_visual_scoring() {
        assert!(!description("1234"));
        assert!(!description("IMG_3135"));
        assert!(!description("dog.JPG"));
        assert!(description("猫"));
        assert!(description("2 dogs in the snow"));
    }

    #[test]
    fn incompatible_indexes_are_rebuilt_offline() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let library = Library::open(temp.path())?;
        let dir = library.root.join(DIRECTORY);
        fs::create_dir(&dir)?;
        let db = Connection::open(dir.join("frames.db"))?;
        db.execute_batch(
            "CREATE TABLE frames(id TEXT PRIMARY KEY, vectors BLOB NOT NULL);
                          PRAGMA user_version=1;",
        )?;
        let model = Model::installed(&library).unwrap();
        model.refresh(&library, &SearchJob::default(), |_, _| {})?;
        let version = || db.pragma_query_value(None, "user_version", |r| r.get::<_, i32>(0));
        assert_ne!(version()?, 1);
        Ok(())
    }

    #[test]
    fn removing_model_deletes_its_index_and_leaves_media_alone() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Library::open(dir.path())?;
        assert!(Model::installed(&db).is_none());
        let folder = db.root.join(DIRECTORY);
        fs::create_dir(&folder)?;
        fs::write(folder.join("frames.db"), "index")?;
        fs::write(folder.join("sig-tokenizer.json"), "legacy")?;
        fs::write(folder.join("sig-text_model_quantized.onnx"), "legacy")?;
        fs::write(folder.join("sig-vision_model_quantized.onnx"), "legacy")?;
        fs::write(download::TEXT.file(&folder), "damaged")?;
        fs::write(db.root.join("photo.jpg"), "keep")?;
        assert!(download::TEXT.read(&folder).is_err());
        Model::installed(&db).unwrap().remove()?;
        assert!(!folder.exists());
        assert_eq!(fs::read(db.root.join("photo.jpg"))?, b"keep");
        Ok(())
    }

    #[test]
    #[ignore = "requires the pinned camera model and sample album described in README.md"]
    fn camera_scores() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let library = Library::open(scratch.path())?;
        let dir = scratch.path().join(DIRECTORY);
        fs::create_dir(&dir)?;
        let source = PathBuf::from(std::env::var("BLACKPEARL_TEST_CAMERA_MODEL")?).join(DIRECTORY);
        for asset in download::ASSETS {
            if asset.file(&source).is_file() {
                fs::copy(asset.file(&source), asset.file(&dir))?;
            }
        }
        library.set_folders(&[LibraryFolder {
            path: std::env::var("BLACKPEARL_TEST_CAMERA_IMAGES")?,
            kind: "Camera".into(),
        }])?;
        let model = Model::installed(&library).unwrap();
        let files = library.camera_slides(&library.camera_entries(None)?)?;
        let skipped = model.refresh(&library, &SearchJob::default(), |_, _| {})?;
        assert_eq!(skipped, 0);
        // Speed changes during a run must preserve the exact vectors, file
        // associations and video sample times produced by a serial run.
        {
            let db = Connection::open(dir.join("frames.db"))?;
            let rows = || -> rusqlite::Result<Vec<(String, Vec<u8>)>> {
                db.prepare("SELECT id, vectors FROM frames ORDER BY id")?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect()
            };
            let serial = rows()?;
            assert_eq!(serial.len(), files.len());
            db.execute("DELETE FROM frames", [])?;
            let job = SearchJob {
                parallelism: 3.into(),
                ..SearchJob::default()
            };
            let mut progress = Vec::new();
            let skipped = model.refresh(&library, &job, |done, total| {
                assert_eq!(total, files.len());
                progress.push(done);
                job.boost.store((1..7).contains(&done), Ordering::Relaxed);
            })?;
            assert_eq!(skipped, 0);
            assert!(progress.starts_with(&[0, 1, 4, 7, 8]));
            assert_eq!(progress.last(), Some(&files.len()));
            assert!(rows()? == serial, "Speed changes altered the index");
        }
        for (photo, q) in [
            ("camera.png", "man"),
            ("camera.png", "мужчина"),
            ("camera.png", "person"),
            ("astronaut.png", "people"),
            ("astronaut.png", "WOMAN"),
            ("chelsea.png", "cat"),
            ("chelsea.png", "кошка"),
            ("chelsea.png", "猫"),
            ("page.png", "documents"),
            ("page.png", "документы"),
            ("dog.jpg", "dog"),
            ("dog.jpg", "grass"),
            ("dog.jpg", "трава"),
            ("page.png", "document"),
            ("page.png", "документ"),
            ("page.png", "DOCUMENTS"),
            ("dog.jpg", "собака"),
            ("rain.jpg", "rain"),
            ("rain.jpg", "дождь за окном"),
            ("dog.jpg", "a white dog on green grass"),
            ("coffee.png", "a cup of coffee on a table"),
            ("camera.png", "a person holding a camera"),
            ("dog.jpg", "белая собака на зелёной траве"),
            ("coffee.png", "чашка кофе на столе"),
            ("camera.png", "человек с фотоаппаратом"),
        ] {
            let matches = model.matches(&files, q, DEFAULT_CONFIDENCE)?;
            eprintln!(
                "{q} {:?}",
                matches.iter().map(|e| &e.name).collect::<Vec<_>>()
            );
            assert!(matches.iter().any(|e| e.name == photo), "{q}");
            if q == "дождь за окном" {
                assert!(
                    matches
                        .iter()
                        .any(|e| e.kind == Kind::Video && matches!(e.match_ms, Some(4000..=7999)))
                );
            }
        }
        for q in [
            "girl",
            "boy",
            "child",
            "beach",
            "a red car in the snow",
            "fireworks",
            "elephant",
            "1234",
            "sunset",
        ] {
            assert!(
                model.matches(&files, q, DEFAULT_CONFIDENCE)?.is_empty(),
                "{q}"
            );
        }
        // A second pass must use the persistent embeddings, even after a
        // restart. The vision encoder should not be opened at all.
        fs::remove_file(download::VISION.file(&dir))?;
        let reopened = Model::installed(&library).unwrap();
        reopened.refresh(&library, &SearchJob::default(), |_, _| {})?;
        assert!(
            !reopened
                .matches(&files, "rain", DEFAULT_CONFIDENCE)?
                .is_empty()
        );
        library.set_folders(&[])?;
        reopened.refresh(&library, &SearchJob::default(), |_, _| {})?;
        assert!(
            reopened
                .matches(&files, "rain", DEFAULT_CONFIDENCE)?
                .is_empty()
        );
        Ok(())
    }
}
