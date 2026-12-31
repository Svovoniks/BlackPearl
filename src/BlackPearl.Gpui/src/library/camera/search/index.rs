//! A disposable index under the profile, separate from movie metadata.
//! Camera IDs already include path, size and modification time. Only IDs
//! from a fresh, visible gallery listing can contribute a search result.
use super::*;
use encoder::{DIM, Vector, Vision};
use rayon::prelude::*;
use rusqlite::OpenFlags;
use scenes::{MAX_SAMPLES, sample_times};
use std::collections::HashSet;

const DATABASE: &str = "frames.db";
// Timestamp, whole photo and four quadrants. No pixels or recognized text.
const FORMAT: i32 = 5;
const PACKED: usize = 4 + DIM;
const RECORD: usize = 8 + 5 * PACKED;
// Versions 3 and 4 appended a second vector or equivalent padding.
const LEGACY_RECORD: usize = RECORD + 4 + 768;

fn record_size(db: &Connection) -> Result<Option<usize>> {
    let version = db.pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0))?;
    Ok(match version {
        FORMAT => Some(RECORD),
        3 | 4 => Some(LEGACY_RECORD),
        _ => None,
    })
}

fn prepare_index(db: &Connection, cancel: &AtomicBool) -> Result<HashSet<String>> {
    let tx = db.unchecked_transaction()?;
    let size = record_size(&tx)?;
    if let Some(size) = size {
        // Drop truncated entries so the next refresh indexes them again.
        tx.execute(
            "DELETE FROM frames WHERE length(vectors) NOT BETWEEN ?1 AND ?2
             OR length(vectors) % ?1 != 0",
            params![size, size * MAX_SAMPLES],
        )?;
    } else {
        tx.execute("DELETE FROM frames", [])?;
    }
    let ids = tx
        .prepare("SELECT id FROM frames")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    if size == Some(LEGACY_RECORD) {
        // Reuse the original CLIP data. Strip the unused tail from *each*
        // video sample, keeping only one file's vectors in memory at a time.
        let mut read = tx.prepare("SELECT vectors FROM frames WHERE id=?1")?;
        let mut update = tx.prepare("UPDATE frames SET vectors=?2 WHERE id=?1")?;
        for id in &ids {
            ensure!(!cancel.load(Ordering::Relaxed), "Cancelled");
            let mut bytes: Vec<u8> = read.query_row([id], |r| r.get(0))?;
            let count = bytes.len() / LEGACY_RECORD;
            for i in 1..count {
                let start = i * LEGACY_RECORD;
                bytes.copy_within(start..start + RECORD, i * RECORD);
            }
            update.execute(params![id, &bytes[..count * RECORD]])?;
        }
    }
    if size != Some(RECORD) {
        tx.pragma_update(None, "user_version", FORMAT)?;
    }
    tx.commit()?;
    Ok(ids)
}

fn pack(bytes: &mut Vec<u8>, vector: &[f32]) {
    let peak = vector.iter().fold(0f32, |m, x| m.max(x.abs()));
    let scale = peak.max(f32::EPSILON) / 127.;
    bytes.extend(scale.to_le_bytes());
    bytes.extend(vector.iter().map(|&x| (x / scale).round() as i8 as u8));
}
fn frames(entry: &Entry, vision: &mut Vision, cancel: &AtomicBool) -> Result<Vec<u8>> {
    let times = if entry.kind == Kind::Video {
        sample_times(&entry.path)
    } else {
        vec![0.]
    };
    let mut bytes = Vec::new();
    for time in times {
        ensure!(!cancel.load(Ordering::Relaxed), "Cancelled");
        let frame = if let Some(image) = entry.thumbnail() {
            image.into_rgba8()
        } else if let Ok(mut frame) = entry.frame(false, time) {
            swap_red_blue(&mut frame);
            frame
        } else {
            continue;
        };
        let millis = (time * 1000.).round() as i64;
        bytes.extend(millis.to_le_bytes());
        for view in vision.views(&frame, cancel)? {
            pack(&mut bytes, &view);
        }
    }
    Ok(bytes)
}

pub(super) fn refresh(
    library: &Library,
    dir: &Path,
    job: &SearchJob,
    mut progress: impl FnMut(usize, usize),
) -> Result<usize> {
    let folders = library.camera_entries(None)?;
    let listing = library.camera_listing(&folders)?;
    let mut files = listing.entries;
    let cancel = &job.cancel;
    let db = Connection::open(dir.join(DATABASE))?;
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
        CREATE TABLE IF NOT EXISTS frames(id TEXT PRIMARY KEY, vectors BLOB NOT NULL) WITHOUT ROWID;")?;
    let mut old = prepare_index(&db, cancel)?;
    let mut skipped = 0;
    let mut insert = db.prepare("INSERT OR REPLACE INTO frames VALUES(?1,?2)")?;
    let total = files.len();
    files.retain(|entry| !old.remove(&entry.id));
    let mut pending = files.as_slice();
    if pending.len() > 1 {
        job.prepare_workers();
    }
    progress(total - pending.len(), total);

    // Reuse one encoder per active worker. Recheck the speed between small
    // batches, keeping all SQLite writes and progress updates on this thread.
    let mut encoders = Vec::new();
    let encode = |(encoder, entry): (&mut Vision, &Entry)| {
        ensure!(!cancel.load(Ordering::Relaxed), "Cancelled");
        if entry.validate(library).is_err() {
            return Ok(Vec::new());
        }
        frames(entry, encoder, cancel)
    };
    while !pending.is_empty() {
        ensure!(!cancel.load(Ordering::Relaxed), "Cancelled");
        let count = job.workers().min(pending.len());
        let (batch, rest) = pending.split_at(count);
        encoders.truncate(count);
        if encoders.len() < count {
            // Read and verify the weights once for all new sessions.
            let weights = download::VISION.read(dir)?;
            while encoders.len() < count {
                ensure!(!cancel.load(Ordering::Relaxed), "Cancelled");
                encoders.push(Vision::open(&weights)?);
            }
        }
        let results = if count == 1 {
            vec![encode((&mut encoders[0], &batch[0]))?]
        } else {
            encoders
                .par_iter_mut()
                .zip(batch)
                .map(encode)
                .collect::<Result<Vec<_>>>()?
        };
        for (entry, bytes) in batch.iter().zip(results) {
            ensure!(!cancel.load(Ordering::Relaxed), "Cancelled");
            if !bytes.is_empty() && entry.validate(library).is_ok() {
                insert.execute(params![entry.id, bytes])?;
            } else {
                skipped += 1;
            }
        }
        pending = rest;
        progress(total - pending.len(), total);
    }
    ensure!(!cancel.load(Ordering::Relaxed), "Cancelled");
    // An unreadable root, subfolder or file is not evidence of deletion.
    // Queries only use visible IDs. Reconcile removals on the next full walk.
    if listing.complete && !old.is_empty() {
        let tx = db.unchecked_transaction()?;
        for id in old {
            tx.execute("DELETE FROM frames WHERE id=?1", [id])?;
        }
        tx.commit()?;
    }
    Ok(skipped)
}

pub(super) fn scores(
    dir: &Path,
    files: &[Entry],
    query: &Vector,
) -> Result<HashMap<String, (f32, i64)>> {
    let db = Connection::open_with_flags(dir.join(DATABASE), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tx = db.unchecked_transaction()?;
    // Search may start before the first background refresh has committed.
    let Some(stride) = record_size(&tx)? else {
        return Ok(HashMap::new());
    };
    let mut lookup = tx.prepare("SELECT vectors FROM frames WHERE id=?1")?;
    let mut scores = HashMap::new();
    for file in files {
        let mut rows = lookup.query([&file.id])?;
        let Some(row) = rows.next()? else { continue };
        let bytes = row.get_ref(0)?.as_blob()?;
        if let Some(best) = best_frame(bytes, stride, query) {
            scores.insert(file.id.clone(), best);
        }
    }
    Ok(scores)
}

fn dot(view: &[u8], query: &[f32]) -> Option<f32> {
    let scale = f32::from_le_bytes(view[..4].try_into().unwrap());
    let value = view[4..]
        .iter()
        .zip(query)
        .map(|(&x, &q)| f32::from(x as i8) * q)
        .sum::<f32>()
        * scale;
    (scale > 0. && scale <= 0.008 && value.is_finite()).then_some(value)
}

fn best_frame(bytes: &[u8], stride: usize, query: &Vector) -> Option<(f32, i64)> {
    if !bytes.len().is_multiple_of(stride) || bytes.len() > MAX_SAMPLES * stride {
        return None;
    }
    bytes
        .chunks_exact(stride)
        .filter_map(|frame| {
            let ms = i64::from_le_bytes(frame[..8].try_into().unwrap());
            let mut views = frame[8..RECORD]
                .as_chunks::<PACKED>()
                .0
                .iter()
                .map(|v| dot(v, query));
            let whole = views.next()??;
            let best = views.try_fold(whole, |best, score| Some(best.max(score?)))?;
            // Let a region surface a small detail while keeping the context
            // of the photo. The same blend applies to every description.
            let score = whole + 0.6 * (best - whole);
            (ms >= 0 && (-1.001..=1.001).contains(&score)).then_some((score, ms))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0).then_with(|| b.1.cmp(&a.1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn regional_match_survives_a_weak_whole_frame_and_bad_records_are_rejected() {
        let mut query = [0.; DIM];
        query[0] = 1.;
        let mut bytes = 0i64.to_le_bytes().to_vec();
        for score in [0., 0., -0.12, 0.08, 0.] {
            let mut vector = [0.; DIM];
            vector[0] = score;
            pack(&mut bytes, &vector);
        }
        assert!((best_frame(&bytes, RECORD, &query).unwrap().0 - 0.048).abs() < 1e-5);
        bytes[8..12].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(best_frame(&bytes, RECORD, &query).is_none());
    }

    fn video(stride: usize) -> Vec<u8> {
        let mut bytes = vec![];
        for (ms, score) in [(0_i64, 0.19_f32), (4500, 0.32), (7500, 0.28)] {
            bytes.extend(ms.to_le_bytes());
            let mut v = [0.; DIM];
            v[0] = score;
            for _ in 0..5 {
                pack(&mut bytes, &v);
            }
            bytes.resize(bytes.len() + stride - RECORD, 0xff);
        }
        bytes
    }

    #[test]
    fn disconnected_camera_keeps_vectors_until_a_complete_walk() -> Result<()> {
        use crate::library::LibraryFolder;
        let dir = tempfile::tempdir()?;
        let library = Library::open(&dir.path().join("profile"))?;
        let online = dir.path().join("online");
        let drive = dir.path().join("drive");
        let offline = dir.path().join("offline");
        let folders = [&online, &drive].map(|root| LibraryFolder {
            path: root.to_string_lossy().into_owned(),
            kind: "Camera".into(),
        });
        for root in [&online, &drive] {
            fs::create_dir(root)?;
            fs::write(root.join("photo.jpg"), [])?;
        }
        library.set_folders(&folders)?;
        let visible = || library.camera_slides(&library.camera_entries(None)?);
        let db = Connection::open(dir.path().join(DATABASE))?;
        db.execute_batch("CREATE TABLE frames(id TEXT PRIMARY KEY, vectors BLOB NOT NULL)")?;
        db.pragma_update(None, "user_version", FORMAT)?;
        for entry in visible()? {
            db.execute(
                "INSERT INTO frames VALUES(?1,?2)",
                params![entry.id, video(RECORD)],
            )?;
        }
        let count = || db.query_row("SELECT count(*) FROM frames", [], |r| r.get::<_, i32>(0));
        // There are no model weights here. Reconnecting can only succeed by
        // reusing the stored vectors of both original files.
        let sync = || refresh(&library, dir.path(), &SearchJob::default(), |_, _| {});
        sync()?;
        assert_eq!(count()?, 2);
        fs::rename(&drive, &offline)?;
        sync()?;
        assert_eq!(count()?, 2);
        assert_eq!(scores(dir.path(), &visible()?, &[0.; DIM])?.len(), 1);
        fs::rename(&offline, &drive)?;
        sync()?;
        assert_eq!(count()?, 2);
        fs::remove_file(drive.join("photo.jpg"))?;
        sync()?;
        assert_eq!(count()?, 1);
        library.set_folders(&folders[1..])?;
        sync()?;
        assert_eq!(count()?, 0);
        Ok(())
    }

    #[test]
    fn best_sample_can_be_in_the_middle_of_a_video() {
        let mut query = [0.; DIM];
        query[0] = 1.;
        for stride in [RECORD, LEGACY_RECORD] {
            let mut bytes = video(stride);
            let (score, time) = best_frame(&bytes, stride, &query).unwrap();
            assert_eq!(time, 4500);
            assert!((score - 0.32).abs() < 1e-5);
            bytes.pop();
            assert_eq!(best_frame(&bytes, stride, &query), None);
        }
    }

    #[test]
    fn migration_preserves_every_clip_view_and_timestamp_and_is_atomic() -> Result<()> {
        for version in [3, 4] {
            let db = Connection::open_in_memory()?;
            db.execute_batch(
                "CREATE TABLE frames(id TEXT PRIMARY KEY, vectors BLOB NOT NULL) WITHOUT ROWID;",
            )?;
            db.pragma_update(None, "user_version", version)?;
            db.execute(
                "INSERT INTO frames VALUES ('video',?1), ('bad', X'00')",
                [video(LEGACY_RECORD)],
            )?;
            assert!(prepare_index(&db, &AtomicBool::new(true)).is_err());
            assert_eq!(record_size(&db)?, Some(LEGACY_RECORD));
            assert_eq!(
                db.query_row("SELECT count(*) FROM frames", [], |r| r.get::<_, i64>(0))?,
                2
            );
            for _ in 0..2 {
                let ids = prepare_index(&db, &AtomicBool::new(false))?;
                assert_eq!(ids, HashSet::from(["video".to_string()]));
                assert_eq!(record_size(&db)?, Some(RECORD));
                let bytes: Vec<u8> =
                    db.query_row("SELECT vectors FROM frames", [], |r| r.get(0))?;
                assert_eq!(bytes, video(RECORD));
            }
        }
        Ok(())
    }
}
