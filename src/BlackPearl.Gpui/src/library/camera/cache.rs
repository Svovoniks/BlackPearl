//! One lossless grid thumbnail per file, shared by the desktop and TV host.
//! Workers validate the live entry before decoding or serving any pixels.
use super::*;
use image::RgbaImage;
use std::{
    io::{Read, Write},
    sync::Mutex,
    time::{Duration, SystemTime},
};

const DIRECTORY: &str = "camera-thumbnails";
const LIMIT: u64 = 512 * 1024 * 1024;
const DAY: Duration = Duration::from_secs(86400);
// Bound the number of directory entries too, even for tiny or solid-color images.
const MIN_CHARGE: u64 = 64 * 1024;
const MAX_BYTES: u64 = (THUMB_WIDTH * THUMB_HEIGHT * 5) as u64 + 22 + 32;

// A conservative byte count, shared across Library clones. No directory walk
// at startup or on a hit. Only the first write and a full cache need a sweep.
#[derive(Debug, Default)]
pub(in crate::library) struct Cache {
    used: Mutex<Option<u64>>,
    // One idle decode across all windows and paired TVs. Interactive reads
    // never acquire this lock.
    warming: Mutex<()>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Warm {
    Next,
    Retry,
    Stop,
}

impl Entry {
    /// Fill only the shared disk cache. Leave decoded images, the TV JPEG
    /// cache and the eviction order of existing files alone.
    pub(crate) fn warm_thumbnail(&self, library: &Library) -> Warm {
        if self.kind == Kind::Folder || self.modified == 0 {
            return Warm::Next;
        }
        let cache = &library.camera_cache;
        let Ok(_worker) = cache.warming.try_lock() else {
            return Warm::Retry;
        };
        let dir = library.root.join(DIRECTORY);
        let path = dir.join(format!("v1-{}.qoi", hash(&self.id)));
        // An existing preview will be verified and repaired on the next
        // real read. Avoid reading every cached file on each album visit.
        if is_directory(&dir) && fs::symlink_metadata(&path).is_ok() {
            return Warm::Next;
        }
        if cache
            .used
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|used| used + MIN_CHARGE > LIMIT)
        {
            return Warm::Stop;
        }
        if self.validate(library).is_err() {
            return Warm::Next;
        }
        let Ok(image) = self.make_thumbnail() else {
            return Warm::Next;
        };
        let Ok(data) = qoi::encode_to_vec(image.as_raw(), image.width(), image.height()) else {
            return Warm::Next;
        };
        if cache
            .store(library, self, &dir, &path, &data, true)
            .is_err()
        {
            // No space, read-only profile, or the root was removed. Don't
            // spend the remainder of this visit decoding unusable previews.
            return Warm::Stop;
        }
        Warm::Next
    }
}

impl Cache {
    pub(super) fn get_or_create(
        &self,
        library: &Library,
        entry: &Entry,
        make: impl FnOnce() -> Result<RgbaImage>,
    ) -> Result<RgbaImage> {
        if entry.modified == 0 {
            return make();
        }
        let dir = library.root.join(DIRECTORY);
        let path = dir.join(format!("v1-{}.qoi", hash(&entry.id)));
        if is_directory(&dir)
            && let Ok(image) = read(&path, &entry.id)
        {
            return Ok(image);
        }

        // Decoding and compression may run in parallel. A read-only profile,
        // damaged thumbnail or full disk must never cost the user a tile.
        let image = make()?;
        if let Ok(data) = qoi::encode_to_vec(image.as_raw(), image.width(), image.height()) {
            let _ = self.store(library, entry, &dir, &path, &data, false);
        }
        Ok(image)
    }

    fn store(
        &self,
        library: &Library,
        entry: &Entry,
        dir: &Path,
        path: &Path,
        data: &[u8],
        idle: bool,
    ) -> Result<()> {
        let digest = checksum(&entry.id, data);
        let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        // A folder removal can race a slow video decode. Never put it back
        // in the cache after the removal has cleared it.
        ensure!(
            scan::owner(&library.camera_folders.borrow().0, &entry.path)
                .is_some_and(LibraryFolder::camera),
            "Folder removed"
        );
        if !is_directory(dir) {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(dir)?;
            *used = Some(0);
        }
        let charge = ((data.len() + digest.len()) as u64).max(MIN_CHARGE);
        if idle {
            // A foreground read may have finished the same file. Never let
            // background work replace a tile or evict a working album.
            if fs::symlink_metadata(path).is_ok() {
                return Ok(());
            }
            if used.is_none() {
                *used = Some(trim(dir, u64::MAX)?);
            }
        } else if used.is_none_or(|n| n + charge > LIMIT) {
            *used = Some(trim(dir, LIMIT * 9 / 10)?);
        }
        let total = used.unwrap() + charge;
        ensure!(total <= LIMIT, "Thumbnail cache full");
        let mut file = tempfile::Builder::new()
            .prefix("camera-")
            .suffix(".tmp")
            .tempfile_in(dir)?;
        file.write_all(data)?;
        file.write_all(&digest)?;
        file.persist(path)?;
        *used = Some(total);
        Ok(())
    }

    pub(in crate::library) fn clear(&self, root: &Path) {
        let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        let dir = root.join(DIRECTORY);
        if is_directory(&dir) {
            *used = trim(&dir, 0).ok();
        }
    }
}

pub(super) fn is_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !link(&m))
}

fn checksum(id: &str, data: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(id)
        .chain_update(data)
        .finalize()
        .into()
}

fn read(path: &Path, id: &str) -> Result<RgbaImage> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && !link(&meta) && (33..=MAX_BYTES).contains(&meta.len()),
        "Invalid cache file"
    );
    let file = fs::File::open(path)?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    (&file).take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == meta.len(), "Incomplete thumbnail");
    let (data, digest) = bytes.split_at(bytes.len() - 32);
    ensure!(checksum(id, data) == digest, "Damaged thumbnail");
    let mut decoder = qoi::Decoder::new(data)?;
    let header = *decoder.header();
    ensure!(
        (1..=THUMB_WIDTH).contains(&header.width)
            && (1..=THUMB_HEIGHT).contains(&header.height)
            && header.channels == qoi::Channels::Rgba,
        "Invalid thumbnail dimensions"
    );
    let pixels = decoder.decode_to_vec()?;
    // Refresh recency at most once a day, never rewrite the image on a hit.
    if meta.modified()?.elapsed().is_ok_and(|age| age >= DAY)
        && let Ok(writable) = fs::OpenOptions::new().write(true).open(path)
    {
        let _ = writable.set_modified(SystemTime::now());
    }
    RgbaImage::from_raw(header.width, header.height, pixels).context("Incomplete thumbnail")
}

fn trim(dir: &Path, target: u64) -> Result<u64> {
    static OWNED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^v1-[0-9A-F]{32}\.qoi$").unwrap());
    static PARTIAL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^camera-[a-zA-Z0-9]{6}\.tmp$").unwrap());
    let mut files = Vec::new();
    let mut total = 0;
    for file in fs::read_dir(dir)? {
        let file = file?;
        let name = file.file_name();
        let name = name.to_string_lossy();
        let meta = file.metadata()?;
        if !meta.is_file() || link(&meta) {
            continue;
        }
        let modified = meta.modified()?;
        if OWNED.is_match(&name) {
            let charge = meta.len().max(MIN_CHARGE);
            total += charge;
            files.push((modified, charge, file.path()));
        } else if PARTIAL.is_match(&name) && modified.elapsed().is_ok_and(|age| age >= DAY) {
            let _ = fs::remove_file(file.path());
        }
    }
    if total > target {
        files.sort_unstable_by_key(|f| f.0);
        for (_, charge, path) in files {
            if fs::remove_file(path).is_ok() {
                total -= charge;
                if total <= target {
                    break;
                }
            }
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_cache_reopens_losslessly_and_repairs_damaged_tiles() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("profile");
        let album = temp.path().join("album");
        fs::create_dir(&album)?;
        let photo = RgbaImage::from_fn(100, 80, |x, y| image::Rgba([34, x as u8, 154, y as u8]));
        photo.save(album.join("image.png"))?;
        let db = Library::open(&root)?;
        db.set_folders(&[LibraryFolder {
            path: album.to_string_lossy().into_owned(),
            kind: "Camera".into(),
        }])?;
        let source = db.camera_slides(&db.camera_entries(None)?)?.remove(0);
        let desktop = source.desktop_picture(&db, false)?;
        assert_eq!(desktop.get_pixel(0, 1).0, [154, 0, 34, 1]);
        drop(db);

        let db = Library::open(&root)?;
        let entry = db.camera_slides(&db.camera_entries(None)?)?.remove(0);
        let hit = || {
            db.camera_cache
                .get_or_create(&db, &entry, || panic!("decoded the original on a hit"))
        };
        assert_eq!(hit()?, photo);
        let dir = root.join(DIRECTORY);
        let file = fs::read_dir(&dir)?.next().unwrap()?.path();
        let mut damaged = fs::read(&file)?;
        damaged[20] ^= 1;
        fs::write(&file, &damaged)?;
        let tv = entry.picture(&db, false)?;
        assert_eq!(
            image::load_from_memory(&tv)?.into_rgb8().dimensions(),
            photo.dimensions()
        );
        assert_eq!(hit()?, photo);
        assert_eq!(fs::read_dir(&dir)?.count(), 1);

        // Folder removal may finish while a worker is decoding.
        fs::remove_file(&file)?;
        db.camera_cache.get_or_create(&db, &entry, || {
            db.set_folders(&[])?;
            Ok(photo)
        })?;
        assert!(!file.exists());
        Ok(())
    }

    #[test]
    fn idle_previews_yield_to_other_workers_and_never_evict() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("profile");
        let album = temp.path().join("album");
        fs::create_dir_all(album.join("subfolder"))?;
        let photo = RgbaImage::from_pixel(64, 48, image::Rgba([15, 20, 25, 255]));
        for name in ["a.png", "b.png", "c.png", "subfolder/d.png"] {
            photo.save(album.join(name))?;
        }
        let db = Library::open(&root)?;
        db.set_folders(&[LibraryFolder {
            path: album.to_string_lossy().into_owned(),
            kind: "Camera".into(),
        }])?;
        let entries = db.camera_entries(Some(&db.camera_entries(None)?[0]))?;
        let [folder, first, second, changed] = entries.as_slice() else {
            panic!("expected a folder and three photos");
        };
        let dir = root.join(DIRECTORY);
        assert_eq!(folder.warm_thumbnail(&db), Warm::Next);
        fs::write(album.join(".nomedia"), b"")?;
        assert_eq!(first.warm_thumbnail(&db), Warm::Next);
        fs::remove_file(album.join(".nomedia"))?;
        fs::write(album.join("c.png"), b"changed")?;
        assert_eq!(changed.warm_thumbnail(&db), Warm::Next);
        assert!(!dir.exists());

        assert_eq!(first.warm_thumbnail(&db), Warm::Next);
        let file = fs::read_dir(&dir)?.next().unwrap()?.path();
        fs::File::options()
            .write(true)
            .open(&file)?
            .set_modified(SystemTime::now() - DAY * 2)?;
        let modified = file.metadata()?.modified()?;
        assert_eq!(first.warm_thumbnail(&db), Warm::Next);
        assert_eq!(file.metadata()?.modified()?, modified);
        drop(db);

        let db = Library::open(&root)?;
        let cache = &db.camera_cache;
        let idle = cache.warming.lock().unwrap();
        assert_eq!(second.warm_thumbnail(&db), Warm::Retry);
        // A real read can use the idle result even while the worker is busy.
        assert_eq!(
            cache.get_or_create(&db, first, || panic!("decoded twice"))?,
            photo
        );
        drop(idle);
        *cache.used.lock().unwrap() = Some(LIMIT - MIN_CHARGE + 1);
        assert_eq!(second.warm_thumbnail(&db), Warm::Stop);
        assert_eq!(fs::read_dir(&dir)?.count(), 1);
        assert!(file.exists());
        assert_eq!(second.grid_thumbnail(&db)?, photo);
        assert_eq!(fs::read_dir(&dir)?.count(), 2);
        db.set_folders(&[])?;
        assert_eq!(first.warm_thumbnail(&db), Warm::Next);
        assert_eq!(fs::read_dir(&dir)?.count(), 0);
        Ok(())
    }

    #[test]
    fn camera_cache_evicts_oldest_and_only_deletes_its_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let old = dir.join(format!("v1-{}.qoi", hash("old")));
        let recent = dir.join(format!("v1-{}.qoi", hash("recent")));
        let other = dir.join("family.qoi");
        for path in [&old, &recent, &other] {
            fs::write(path, b"sample")?;
        }
        fs::File::options()
            .write(true)
            .open(&old)?
            .set_modified(SystemTime::now() - DAY * 2)?;
        assert_eq!(trim(dir, MIN_CHARGE)?, MIN_CHARGE);
        assert!(!old.exists() && recent.exists());
        assert_eq!(trim(dir, 0)?, 0);
        assert!(!recent.exists() && other.exists());
        Ok(())
    }
}
