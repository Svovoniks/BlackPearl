//! Optional local description search. Filename matching does not depend on
//! the model, its runtime, the index or a network connection.
use super::*;
use crate::onnx::Session;
use std::sync::{Arc, Mutex, atomic::AtomicBool};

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
        cancel: &AtomicBool,
        progress: impl FnMut(usize, usize),
    ) -> Result<usize> {
        index::refresh(library, &self.dir, cancel, progress)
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
        model.refresh(&library, &AtomicBool::new(false), |_, _| {})?;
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
        let skipped = model.refresh(&library, &AtomicBool::new(false), |_, _| {})?;
        assert_eq!(skipped, 0);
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
        reopened.refresh(&library, &AtomicBool::new(false), |_, _| {})?;
        assert!(
            !reopened
                .matches(&files, "rain", DEFAULT_CONFIDENCE)?
                .is_empty()
        );
        library.set_folders(&[])?;
        reopened.refresh(&library, &AtomicBool::new(false), |_, _| {})?;
        assert!(
            reopened
                .matches(&files, "rain", DEFAULT_CONFIDENCE)?
                .is_empty()
        );
        Ok(())
    }
}
