use super::*;
use serde_json::json;
use std::collections::HashSet;
use std::time::{Duration, Instant};

const SCHEMA: &str = "
    PRAGMA journal_mode=WAL;
    CREATE TABLE IF NOT EXISTS media(id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL, json TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS shows(id TEXT PRIMARY KEY, json TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS seasons(id TEXT PRIMARY KEY, show_id TEXT NOT NULL, json TEXT NOT NULL);
    CREATE INDEX IF NOT EXISTS media_show_id ON media(json_extract(json, '$.showId'));
    INSERT OR IGNORE INTO settings(key,value) SELECT 'gpui-library-import','1' WHERE NOT EXISTS (SELECT 1 FROM media);
    INSERT OR IGNORE INTO settings(key,value)
    SELECT 'filename-reader-version', CASE WHEN NOT EXISTS (SELECT 1 FROM settings WHERE key='gpui-library-import')
      AND EXISTS (SELECT 1 FROM media WHERE coalesce(json_extract(json,'$.isVirtual'),0)=0 AND coalesce(json_extract(json,'$.kind'),'')<>'Music')
      THEN 'pending' ELSE '1' END WHERE NOT EXISTS (SELECT 1 FROM settings WHERE key='filename-reader-version');
";

pub(super) fn wanted_ids(db: &Connection) -> Result<HashSet<String>> {
    Ok(db
        .prepare("SELECT substr(key,8) FROM settings WHERE key GLOB 'wanted:*'")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn busy(error: &anyhow::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    matches!(
        error
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(DatabaseBusy | DatabaseLocked)
    )
}

pub(crate) fn setting(db: &Connection, key: &str) -> Result<Option<String>> {
    Ok(db
        .query_row("SELECT value FROM settings WHERE key=?1", [key], |r| {
            r.get(0)
        })
        .optional()?)
}

pub(crate) fn put(db: &Connection, key: &str, value: &str) -> Result<()> {
    db.prepare_cached("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value")?
        .execute(params![key, value])?;
    Ok(())
}

pub(crate) fn get_json<T: DeserializeOwned + Default>(db: &Connection, key: &str) -> Result<T> {
    match setting(db, key)? {
        None => Ok(T::default()),
        Some(s) => serde_json::from_str(&s)
            .with_context(|| format!("Reading '{key}' from library settings")),
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ResumePoint {
    watched: bool,
    position_ms: i64,
    last_played: i64,
    // A short phone report may leave every visible field unchanged. This
    // revision follows the checkpoint across windows sharing the same file.
    phone_revision: i64,
    // First-view checkpoint hidden by a manual watch mark during this pause.
    before_mark: Option<i64>,
}

impl From<&MediaItem> for ResumePoint {
    fn from(item: &MediaItem) -> Self {
        Self {
            watched: item.watched,
            position_ms: item.position_ms,
            last_played: item.last_played,
            phone_revision: item.phone_revision,
            before_mark: None,
        }
    }
}

impl ResumePoint {
    fn stored(mut self) -> Self {
        // before_mark belongs only to this session's watch-mark undo.
        self.before_mark = None;
        self
    }
}

// A background commit can be delivered after the shell has already applied
// a newer phone event. Compare the whole checkpoint, including short plays
// that don't advance last_played. Synchronous saves already run on the UI.
pub(crate) struct ProgressUpdate {
    point: ResumePoint,
    expected: Option<ResumePoint>,
}

impl ProgressUpdate {
    pub fn apply(&self, item: &mut MediaItem) {
        if self
            .expected
            .is_some_and(|old| old != ResumePoint::from(&*item))
        {
            return;
        }
        item.position_ms = self.point.position_ms;
        item.watched = self.point.watched;
        item.last_played = self.point.last_played;
        item.phone_revision = self.point.phone_revision;
    }
}

#[derive(Clone, Copy)]
enum OnMatch {
    Write,
    Skip,
    Confirm,
}

enum ProgressWrite {
    Skip(Option<ResumePoint>),
    Save(ResumePoint),
}

#[derive(Clone, Copy)]
struct PlaybackSample {
    position_ms: i64,
    played_at: i64,
}

impl PlaybackSample {
    fn new(position_ms: i64) -> Self {
        Self {
            position_ms,
            played_at: now(),
        }
    }
}

fn read_progress(db: &Connection, id: &str) -> Result<Option<ResumePoint>> {
    let music = db
        .query_row(
            "SELECT json_extract(json,'$.kind')='Music' FROM media WHERE id=?1",
            [id],
            |r| r.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false);
    if music {
        return Ok(None);
    }
    let watched = setting(db, &format!("watched:{id}"))?.as_deref() == Some("true");
    let number = |key: &str| -> Result<i64> {
        Ok(setting(db, &format!("{key}:{id}"))?
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or_default()
            .max(0))
    };
    Ok(Some(ResumePoint {
        watched,
        position_ms: number(if watched { "rewatch" } else { "position" })?,
        last_played: number("played")?,
        phone_revision: number("phone-progress")?,
        before_mark: None,
    }))
}

fn progress_write(
    db: &Connection,
    id: &str,
    position_ms: i64,
    expected: Option<(ResumePoint, OnMatch)>,
) -> Result<ProgressWrite> {
    let Some(mut point) = read_progress(db, id)? else {
        return Ok(ProgressWrite::Skip(None));
    };
    if let Some((old, on_match)) = expected {
        if old.phone_revision != point.phone_revision {
            return Ok(ProgressWrite::Skip(None));
        }
        // Undoing a Details mark reveals zero, undoing a card or phone
        // mark reveals the previous place. A newer phone save takes priority.
        let toggled = old.watched != point.watched
            && (point.position_ms == 0 || old.before_mark == Some(point.position_ms))
            && old.last_played == point.last_played;
        if toggled {
            if point.watched {
                point.before_mark = Some(old.position_ms);
                return Ok(ProgressWrite::Skip(Some(point)));
            }
            if position_ms == point.position_ms {
                // Accept the restored checkpoint without updating played time.
                return Ok(ProgressWrite::Skip(Some(point)));
            }
        } else if old != point {
            return Ok(ProgressWrite::Skip(None));
        } else {
            match on_match {
                OnMatch::Write => {}
                OnMatch::Skip => return Ok(ProgressWrite::Skip(None)),
                OnMatch::Confirm => return Ok(ProgressWrite::Skip(Some(point))),
            }
        }
    }
    Ok(ProgressWrite::Save(point))
}

/// One decoder session. The shell's catalog can be reloaded from the phone
/// while paused, so keep our own record of what the desktop actually saved.
#[derive(Default)]
pub(crate) struct PlaybackProgress {
    reported: bool,
    seeking: bool,
    latest: Option<PlaybackSample>,
    last_save: Option<(Instant, i64)>,
    checkpoint: Option<ResumePoint>,
    retry: Option<ProgressRetry>,
    pending: Option<PendingSave>,
}

#[derive(Clone, Copy)]
enum ProgressRetry {
    // Only a different playing sample may build on an intervening phone save.
    Superseded(ResumePoint),
    // A write that could not run can also be retried at pause or close.
    Unwritten(ResumePoint),
}

enum PlayingSave {
    Saved(ResumePoint),
    Superseded(ResumePoint),
}

struct PendingSave {
    position_ms: i64,
    expected: ResumePoint,
    started: Instant,
    result: async_channel::Receiver<Result<Option<PlayingSave>>>,
}

impl PlaybackProgress {
    // A catalog read that began before a pause can finish after it. Take the
    // new decoder's comparison point directly from one WAL snapshot after
    // flushing the old decoder. Never wait for a writer or change the requested
    // start. If the read fails, the usual catalog comparison still applies.
    pub fn begin(library: &Library, item: Option<&MediaItem>) -> Self {
        let Some(item) = item.filter(|item| !item.is_music()) else {
            return Self::default();
        };
        let read = || -> Result<_> {
            let mut db = library.connect()?;
            db.busy_timeout(Duration::ZERO)?;
            let snapshot = db.transaction()?;
            read_progress(&snapshot, &item.id)
        };
        Self {
            checkpoint: read().ok().flatten(),
            ..Self::default()
        }
    }

    pub fn confirmed(&self) -> Option<ProgressUpdate> {
        self.checkpoint.map(|point| ProgressUpdate {
            point,
            expected: None,
        })
    }

    fn finished(&self) -> bool {
        self.last_save.is_some() && !self.reported && !self.seeking
    }

    pub fn rewatching(&self, original: &MediaItem) -> bool {
        original.watched && !self.finished()
    }

    pub fn report(&mut self, position_ms: i64, paused: bool) -> bool {
        self.due_sample(position_ms, paused).is_some()
    }

    // Continue watching compares playback time with the time of removal.
    // Keep the first observation of a position through a delayed write,
    // a busy retry, or a flush that has to wait for the previous worker.
    fn sample(&mut self, position_ms: i64) -> PlaybackSample {
        if let Some(sample) = self.latest.filter(|s| s.position_ms == position_ms) {
            return sample;
        }
        let sample = PlaybackSample::new(position_ms);
        self.latest = Some(sample);
        sample
    }

    fn due_sample(&mut self, position_ms: i64, paused: bool) -> Option<PlaybackSample> {
        // Finish can leave the credits running. Ignore them until an
        // explicit seek or replay begins a new viewing.
        if self.finished() {
            return None;
        }
        self.reported = true;
        let sample = self.sample(position_ms);
        let due = self.seeking
            || (paused && self.pending.is_some())
            || self.last_save.is_none_or(|(at, position)| {
                position != position_ms
                    && (paused || self.retry.is_some() || at.elapsed() >= Duration::from_secs(5))
            });
        due.then_some(sample)
    }

    pub fn seek(&mut self) {
        self.seeking = true;
        self.latest = None;
    }

    fn checkpoint(&self, item: &MediaItem) -> ResumePoint {
        self.checkpoint.unwrap_or_else(|| item.into())
    }

    // Only the periodic playing sample may be deferred. Keep at most one
    // transaction in flight and retry a busy library with the next sample.
    pub fn playing(
        &mut self,
        library: &Library,
        item: &MediaItem,
        position_ms: i64,
        duration_ms: i64,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>),
    ) -> Result<Option<ProgressUpdate>> {
        if self.seeking {
            return self.save(library, item, position_ms, duration_ms, false, false);
        }
        let saved = self.finish_pending(false)?;
        if position_ms < 0 {
            return Ok(saved);
        }
        let Some(sample) = self
            .due_sample(position_ms, false)
            .filter(|_| self.pending.is_none())
        else {
            return Ok(saved);
        };
        let library = library.clone();
        let id = item.id.clone();
        let watched = item.watched;
        let expected = match self.retry {
            Some(ProgressRetry::Superseded(point) | ProgressRetry::Unwritten(point)) => point,
            None => self.checkpoint(item),
        };
        let (tx, result) = async_channel::bounded(1);
        self.pending = Some(PendingSave {
            position_ms,
            expected,
            started: Instant::now(),
            result,
        });
        spawn(Box::new(move || {
            let save = || {
                let mut db = library.connect()?;
                db.busy_timeout(Duration::ZERO)?;
                // The phone may still see the last pause if playback resumed
                // between two state broadcasts. Compare under the writer lock.
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let Some(point) = read_progress(&tx, &id)? else {
                    return Ok(None);
                };
                if point != expected.stored() {
                    return Ok(Some(PlayingSave::Superseded(point)));
                }
                let saved =
                    Library::commit_progress(tx, &id, sample, duration_ms, false, watched, point)?;
                Ok(Some(PlayingSave::Saved(saved)))
            };
            let _ = tx.try_send(save());
        }));
        Ok(saved)
    }

    fn finish_pending(&mut self, wait: bool) -> Result<Option<ProgressUpdate>> {
        let Some(pending) = self.pending.take() else {
            return Ok(None);
        };
        let result = if wait {
            pending
                .result
                .recv_blocking()
                .context("Progress worker stopped")?
        } else {
            match pending.result.try_recv() {
                Ok(result) => result,
                Err(async_channel::TryRecvError::Empty) => {
                    self.pending = Some(pending);
                    return Ok(None);
                }
                Err(e) => Err(e.into()),
            }
        };
        if let Err(error) = &result {
            // Keep this attempt's comparison even if the decoder advances
            // before the ordered flush. A later phone report must still win.
            self.retry = Some(ProgressRetry::Unwritten(pending.expected));
            if busy(error) {
                return Ok(None);
            }
        }
        match result? {
            Some(PlayingSave::Saved(point)) => {
                self.last_save = Some((pending.started, pending.position_ms));
                self.checkpoint = Some(point);
                self.retry = None;
                Ok(Some(ProgressUpdate {
                    point,
                    expected: Some(pending.expected.stored()),
                }))
            }
            Some(PlayingSave::Superseded(point)) => {
                // Consume the rejected position just like a superseded pause.
                // Stop or close must not replay it. A different playing sample
                // can retry immediately using the observed database value.
                self.last_save = Some((pending.started, pending.position_ms));
                self.retry = Some(ProgressRetry::Superseded(point));
                Ok(None)
            }
            None => Ok(None),
        }
    }

    pub fn save(
        &mut self,
        library: &Library,
        item: &MediaItem,
        position_ms: i64,
        duration_ms: i64,
        paused: bool,
        ended: bool,
    ) -> Result<Option<ProgressUpdate>> {
        let sample = self.sample(position_ms);
        // Flush in order on pause, seek, navigation, completion or close. A
        // failed periodic write must not suppress this newer, explicit save.
        let previous = self.finish_pending(true);
        let unchanged = self.last_save.is_some_and(|(_, pos)| pos == position_ms);
        if !ended && !self.seeking && (!self.reported || (!paused && unchanged)) {
            return previous;
        }
        // A phone can save as soon as pause is published, before the decoder
        // reports its final position. Check in the same transaction as the write.
        let expected = if ended || self.seeking {
            None
        } else if let Some(ProgressRetry::Unwritten(point)) = self.retry {
            Some((point, OnMatch::Write))
        } else if paused {
            // An unchanged pause needs no write, but it may be the first
            // opportunity to publish the worker's result. Only do that if
            // the read-only snapshot still confirms the committed point.
            let on_match = if !unchanged {
                OnMatch::Write
            } else if matches!(previous, Ok(Some(_))) {
                OnMatch::Confirm
            } else {
                OnMatch::Skip
            };
            Some((self.checkpoint(item), on_match))
        } else {
            None
        };
        let saved = Library::write_progress(
            &mut library.connect()?,
            &item.id,
            sample,
            duration_ms,
            ended,
            item.watched,
            expected,
        )?;
        // A superseded pause is consumed too. A failed transaction, however,
        // must still be retried on navigation or close.
        self.last_save = Some((Instant::now(), position_ms));
        self.reported = !ended;
        self.seeking = false;
        if saved.is_some() {
            self.checkpoint = saved;
            self.retry = None;
        }
        Ok(saved.map(|point| ProgressUpdate {
            point,
            expected: None,
        }))
    }
}

impl Library {
    pub fn open(root: &Path) -> Result<Self> {
        ensure!(!root.as_os_str().is_empty(), "Choose a library directory");
        std::fs::create_dir_all(root).with_context(|| format!("Creating {}", root.display()))?;
        let library = Self {
            root: std::path::absolute(root)?,
            camera_folders: tokio::sync::watch::Sender::new(camera::Folders::default()),
            camera_cache: Default::default(),
            retention_checked: Default::default(),
            tmdb_relay: Default::default(),
        };
        let mut db = library.connect()?;
        db.execute_batch(SCHEMA)?;
        library.restore_wanted_cards(&mut db)?;
        library.configure_relay(&db)?;
        if let Ok(folders) = get_json(&db, "folders") {
            library
                .camera_folders
                .send_replace(camera::Folders::new(folders));
        }
        Ok(library)
    }

    pub(crate) fn connect(&self) -> Result<Connection> {
        let file = self.root.join("library.db");
        let db = Connection::open(&file).with_context(|| format!("Opening {}", file.display()))?;
        db.busy_timeout(std::time::Duration::from_secs(15))?;
        Ok(db)
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        setting(&self.connect()?, key)
    }
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let db = self.connect()?;
        put(&db, key, value)?;
        if matches!(key, "server" | "tmdb-relay") {
            self.configure_relay(&db)?;
        }
        Ok(())
    }

    fn configure_relay(&self, db: &Connection) -> Result<()> {
        let server = setting(db, "server")?.unwrap_or_default();
        let switch = setting(db, "tmdb-relay")?;
        self.tmdb_relay.configure(
            &server,
            matches!(switch.as_deref(), None | Some("true" | "on")),
        );
        Ok(())
    }

    pub fn folders(&self) -> Result<Vec<LibraryFolder>> {
        get_json(&self.connect()?, "folders")
    }
    #[cfg(test)]
    pub fn set_folders(&self, folders: &[LibraryFolder]) -> Result<()> {
        self.replace_folders(&self.folders()?, folders).map(|_| ())
    }

    pub fn replace_folders(
        &self,
        previous: &[LibraryFolder],
        folders: &[LibraryFolder],
    ) -> Result<bool> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            get_json::<Vec<LibraryFolder>>(&tx, "folders")? == previous,
            "Library folders changed. Reopen Folders to reload."
        );
        put(&tx, "folders", &serde_json::to_string(folders)?)?;
        if folders.iter().any(LibraryFolder::camera) {
            // Publish camera ownership and withdraw existing catalog entries
            // together. A later filesystem scan may fail or be cancelled.
            let plan = scan::Plan::read(&tx)?;
            let mut removed = Vec::new();
            {
                let mut query = tx.prepare(
                    "SELECT id, path FROM media
                     WHERE NOT coalesce(json_extract(json, '$.isVirtual'), 0)",
                )?;
                let mut rows = query.query([])?;
                while let Some(row) = rows.next()? {
                    let path: String = row.get(1)?;
                    if plan
                        .owner(Path::new(&path))
                        .is_some_and(LibraryFolder::camera)
                    {
                        removed.push(row.get::<_, String>(0)?);
                    }
                }
            }
            if !removed.is_empty() {
                for id in removed {
                    remove(&tx, &id, false)?;
                }
                clean_hierarchy(&tx)?;
            }
        }
        tx.commit()?;
        let changed =
            previous != folders && previous.iter().chain(folders).any(LibraryFolder::camera);
        if changed {
            self.camera_folders
                .send_replace(camera::Folders::new(folders.to_vec()));
            if previous.iter().any(|f| f.camera() && !folders.contains(f)) {
                self.camera_cache.clear(&self.root);
            }
        }
        Ok(changed)
    }
    #[cfg(test)]
    pub fn set_exclusions(&self, exclusions: &[String]) -> Result<()> {
        self.set_setting("exclusions", &serde_json::to_string(exclusions)?)
    }
    pub fn queues(&self) -> Result<Vec<SavedQueue>> {
        get_json(&self.connect()?, "queues")
    }
    #[cfg(test)]
    pub fn set_queues(&self, queues: &[SavedQueue]) -> Result<()> {
        self.set_setting("queues", &serde_json::to_string(queues)?)
    }

    pub fn hide_continue(&self, id: &str, hidden: bool) -> Result<()> {
        let key = format!("continue-hidden:{id}");
        if hidden {
            self.set_setting(&key, &now().to_string())
        } else {
            self.connect()?
                .execute("DELETE FROM settings WHERE key=?1", [key])?;
            Ok(())
        }
    }

    pub fn mark_watched(&self, id: &str, watched: bool) -> Result<()> {
        self.mark_many_watched([id], watched)
    }

    pub fn mark_many_watched<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a str>,
        watched: bool,
    ) -> Result<()> {
        self.write_watch_marks(ids.into_iter().map(|id| (id, false)), watched)
    }

    // Details and bulk selection reset directly selected movies and episodes.
    // A selected show or season can contain multiple unfinished copies.
    pub fn mark_selected_watched<'a>(
        &self,
        files: impl IntoIterator<Item = &'a str>,
        grouped: impl IntoIterator<Item = &'a str>,
    ) -> Result<()> {
        let direct = files.into_iter().map(|id| (id, true));
        let episodes = grouped.into_iter().map(|id| (id, false));
        self.write_watch_marks(direct.chain(episodes), true)
    }

    fn write_watch_marks<'a>(
        &self,
        ids: impl IntoIterator<Item = (&'a str, bool)>,
        watched: bool,
    ) -> Result<()> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (id, reset) in ids {
            put(
                &tx,
                &format!("watched:{id}"),
                if watched { "true" } else { "false" },
            )?;
            if reset {
                put(&tx, &format!("position:{id}"), "0")?;
            }
            // Card and phone marks end a rewatch. They also reach overlapping
            // files on unmark, so keep each copy's first-viewing place.
            tx.prepare_cached("DELETE FROM settings WHERE key=?1")?
                .execute([format!("rewatch:{id}")])?;
        }
        Ok(tx.commit()?)
    }

    pub fn restart_video(&self, id: &str) -> Result<()> {
        // Start over drops the old place immediately, even if the new session
        // closes before a rewatch reaches the ten-second save threshold.
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if setting(&tx, &format!("watched:{id}"))?.as_deref() != Some("true") {
            put(&tx, &format!("position:{id}"), "0")?;
        }
        tx.execute(
            "DELETE FROM settings WHERE key=?1",
            [format!("rewatch:{id}")],
        )?;
        Ok(tx.commit()?)
    }

    #[cfg(test)]
    pub fn save_progress(
        &self,
        id: &str,
        position_ms: i64,
        duration_ms: i64,
        ended: bool,
    ) -> Result<()> {
        Self::write_progress(
            &mut self.connect()?,
            id,
            PlaybackSample::new(position_ms),
            duration_ms,
            ended,
            true,
            None,
        )?;
        Ok(())
    }

    fn write_progress(
        db: &mut Connection,
        id: &str,
        sample: PlaybackSample,
        duration_ms: i64,
        ended: bool,
        watched_at_start: bool,
        expected: Option<(ResumePoint, OnMatch)>,
    ) -> Result<Option<ResumePoint>> {
        let position_ms = sample.position_ms;
        if position_ms < 0 && !ended {
            return Ok(None);
        }
        // Navigation and phone reloads can ask to save an unchanged pause
        // while a scan holds the writer. A deferred, read-only snapshot can
        // decide those cases without waiting for the scan to finish.
        if expected.is_some() {
            let snapshot = db.transaction()?;
            if let ProgressWrite::Skip(saved) =
                progress_write(&snapshot, id, position_ms, expected)?
            {
                return Ok(saved);
            }
        }
        // Drop the snapshot before acquiring the writer. A phone may have
        // advanced or marked the video in between, so check again under lock.
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let point = match progress_write(&tx, id, position_ms, expected)? {
            ProgressWrite::Skip(saved) => return Ok(saved),
            ProgressWrite::Save(point) => point,
        };
        Self::commit_progress(tx, id, sample, duration_ms, ended, watched_at_start, point).map(Some)
    }

    fn commit_progress(
        tx: rusqlite::Transaction<'_>,
        id: &str,
        sample: PlaybackSample,
        duration_ms: i64,
        ended: bool,
        watched_at_start: bool,
        mut point: ResumePoint,
    ) -> Result<ResumePoint> {
        let position_ms = sample.position_ms;
        let watched = point.watched;
        let finished = ended || (duration_ms > 0 && position_ms >= duration_ms - 2000);
        let time = if finished { 0 } else { position_ms.max(0) };
        put(
            &tx,
            &format!("position:{id}"),
            &if watched { 0 } else { time }.to_string(),
        )?;
        if !watched {
            point.position_ms = time;
        }
        if ended && !watched {
            point.watched = true;
            put(&tx, &format!("watched:{id}"), "true")?;
            tx.execute(
                "DELETE FROM settings WHERE key=?1",
                [format!("rewatch:{id}")],
            )?;
        } else if watched && watched_at_start && (finished || time >= 10_000) {
            // Marking a video watched during playback does not start a rewatch.
            point.position_ms = time;
            put(&tx, &format!("rewatch:{id}"), &time.to_string())?;
        }
        if position_ms >= 10_000 {
            point.last_played = sample.played_at;
            put(&tx, &format!("played:{id}"), &point.last_played.to_string())?;
        }
        if duration_ms > 0 {
            put(&tx, &format!("duration:{id}"), &duration_ms.to_string())?;
        }
        tx.commit()?;
        Ok(point)
    }

    pub fn all(&self) -> Result<Vec<MediaItem>> {
        Ok(self.catalog(false)?.0)
    }

    pub fn all_with_tracking(&self) -> Result<(Vec<MediaItem>, HashMap<String, Wanted>)> {
        self.catalog(true)
    }

    fn catalog(&self, with_tracking: bool) -> Result<(Vec<MediaItem>, HashMap<String, Wanted>)> {
        // A single consistent snapshot, including a concurrently edited show and playback state.
        let mut db = self.connect()?;
        self.expire_metadata(&mut db)?;
        let tx = db.transaction()?;
        let mut items = read_catalog(&tx)?;
        let mut settings = playback(&tx)?;
        let mut tracking = HashMap::new();
        let wanted = if with_tracking {
            for title in wanted::tracked(&tx)? {
                tracking.insert(title.id.clone(), title);
            }
            tracking.keys().cloned().collect()
        } else {
            wanted_ids(&tx)?
        };
        if !wanted.is_empty() {
            for m in &mut items {
                m.wanted = wanted.contains(&m.show_key());
            }
        }
        tx.commit()?;
        // WPF only stored write times on tracks and transport streams. For
        // earlier video rows prefer a unique cached key until the post-render
        // backfill records which file version is present on the local drive.
        let mut by_path = HashMap::<String, String>::new();
        for (key, path) in &settings {
            if let Some(file) = key.strip_prefix("trackLanguageFile:") {
                by_path
                    .entry(format!("trackFileByPath:{path}"))
                    .and_modify(|v| v.clear())
                    .or_insert_with(|| file.to_owned());
            }
        }
        settings.extend(by_path);
        for item in &mut items {
            item.read_settings(&settings);
        }
        items.sort_by_cached_key(|item| {
            (
                item.series.as_deref().unwrap_or(&item.title).to_lowercase(),
                item.season,
                item.episode,
            )
        });
        Ok((items, tracking))
    }

    #[cfg(test)]
    pub fn save(&self, item: &MediaItem) -> Result<()> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let previous = raw_item(&tx, &item.id)?;
        write(&tx, item.clone(), previous.as_ref())?;
        Ok(tx.commit()?)
    }

    #[cfg(test)]
    pub fn remove_unavailable(&self) -> Result<usize> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ids = tx.prepare("SELECT id FROM media WHERE json_extract(json, '$.available')=0 AND COALESCE(json_extract(json, '$.isVirtual'), 0)=0")?
            .query_map([], |r| r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for id in &ids {
            remove(&tx, id, true)?;
        }
        wanted::restore_cards(&tx, &self.root, None)?;
        clean_hierarchy(&tx)?;
        tx.commit()?;
        Ok(ids.len())
    }
}

pub(crate) fn playback(db: &Connection) -> Result<HashMap<String, String>> {
    let mut stmt = db.prepare("SELECT key, value FROM settings WHERE key GLOB 'watched:*' OR key GLOB 'position:*'
        OR key GLOB 'played:*' OR key GLOB 'phone-progress:*' OR key GLOB 'added:*' OR key GLOB 'rewatch:*' OR key GLOB 'continue-hidden:*'
        OR key GLOB 'version:*' OR key GLOB 'duration:*' OR key GLOB 'trackList:*' OR key GLOB 'trackLanguage:*'
        OR key GLOB 'trackOrdinals:*' OR key GLOB 'trackLanguageFile:*' OR key GLOB 'trackHeader:*' OR key GLOB 'trackIndex:*' OR key GLOB 'sidecars:*'")?;
    Ok(stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

impl MediaItem {
    pub fn can_resume(&self) -> bool {
        !self.is_music() && self.position_ms >= 10_000
    }

    pub(crate) fn read_settings(&mut self, settings: &HashMap<String, String>) {
        let value = |key: &str| {
            settings
                .get(&format!("{key}:{}", self.id))
                .map(String::as_str)
        };
        let number = |key: &str| {
            value(key)
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or_default()
                .max(0)
        };
        self.preferred_version = settings
            .get(&format!("version:{}", self.title_key()))
            .cloned();
        self.watched = value("watched") == Some("true");
        // WPF stores a zero when a rewatch finishes. A missing key means
        // the episode was only watched once (or its place was cleared).
        self.rewatch_finished = self.watched && value("rewatch") == Some("0");
        self.position_ms = number(if self.watched { "rewatch" } else { "position" });
        self.last_played = number("played");
        self.phone_revision = number("phone-progress");
        self.hidden_at = number("continue-hidden");
        self.added_at = number("added");
        self.duration_ms = number("duration");
        if self.duration_ms == 0 {
            self.duration_ms = self.duration_seconds.filter(|&n| n > 0).map_or_else(
                || i64::from(self.runtime_minutes.unwrap_or_default().max(0)) * 60_000,
                |n| i64::from(n) * 1_000,
            );
        }
        tracks::resolve(self, settings);
    }

    pub(super) fn apply_runtime(&mut self) {
        if !self.is_music()
            && !self.metadata_locked
            && !self
                .locked_fields
                .iter()
                .any(|name| name.eq_ignore_ascii_case("RuntimeMinutes"))
            && let Some(runtime) = self.file_runtime_minutes.filter(|&min| min > 0)
        {
            self.runtime_minutes = Some(runtime);
            if let Some(fields) = self.tmdb_fields.as_object_mut() {
                fields.remove("runtimeMinutes");
            }
        }
    }

    fn apply_hierarchy(&mut self, show: Option<&Value>, season: Option<&Value>) {
        let text = |v: &Value| v.as_str().map(str::to_owned);
        if let Some(show) = show {
            retention::transfer(
                &show["tmdbFields"],
                &mut self.tmdb_fields,
                retention::SHOW,
                false,
            );
            if !self.locked("Title") && show["title"].is_string() {
                self.series = text(&show["title"]);
            }
            if let Some(kind) = text(&show["kind"]) {
                self.kind = kind;
            }
            if !self.locked("Year") {
                self.year = show["year"].as_i64().and_then(|n| n.try_into().ok());
            }
            if let Some(order) = text(&show["numberingOrder"]) {
                self.numbering_order = order;
            }
            if !self.locked("Overview") && show["overview"].is_string() {
                self.overview = text(&show["overview"]);
            }
            if show["poster"].is_string() {
                self.series_poster = text(&show["poster"]);
            }
            if let Some(ids) = show["providerIds"].as_object() {
                for (provider, id) in ids {
                    if !self
                        .provider_ids
                        .keys()
                        .any(|p| p.eq_ignore_ascii_case(provider))
                        && let Some(id) = text(id)
                    {
                        self.provider_ids.insert(provider.to_owned(), id);
                    }
                }
            }
        }
        if let Some(season) = season {
            retention::transfer(
                &season["tmdbFields"],
                &mut self.tmdb_fields,
                retention::SEASON,
                false,
            );
            if !self.locked("SeasonTitle") && season["title"].is_string() {
                self.season_title = text(&season["title"]);
            }
            if !self.locked("SeasonOverview") && season["overview"].is_string() {
                self.season_overview = text(&season["overview"]);
            }
            if season["poster"].is_string() {
                self.season_poster = text(&season["poster"]);
            }
        }
        self.apply_runtime();
    }
}

fn hierarchy(
    db: &Connection,
    sql: &str,
    args: impl rusqlite::Params,
) -> Result<HashMap<String, Value>> {
    let mut stmt = db.prepare(sql)?;
    let mut rows = stmt.query(args)?;
    let mut result = HashMap::new();
    while let Some(row) = rows.next()? {
        result.insert(
            row.get(0)?,
            serde_json::from_str(&row.get::<_, String>(1)?)?,
        );
    }
    Ok(result)
}

pub(crate) fn read_catalog(db: &Connection) -> Result<Vec<MediaItem>> {
    read_items(
        db,
        "SELECT id,json FROM media",
        [],
        hierarchy(db, "SELECT id,json FROM shows", [])?,
        hierarchy(db, "SELECT id,json FROM seasons", [])?,
    )
}

pub(crate) fn read_show(db: &Connection, id: &str) -> Result<Vec<MediaItem>> {
    read_items(
        db,
        "SELECT id,json FROM media WHERE json_extract(json,'$.showId')=?1",
        [id],
        hierarchy(db, "SELECT id,json FROM shows WHERE id=?1", [id])?,
        hierarchy(db, "SELECT id,json FROM seasons WHERE show_id=?1", [id])?,
    )
}

// Keep SQLite and its transaction on the reader thread. Decode large
// batches on at most four workers, retaining row order (including errors)
// without buffering a second copy of the whole database.
pub(super) fn decode_rows<T: Send>(
    mut rows: rusqlite::Rows<'_>,
    decode: impl Fn(String, &str) -> Result<Option<T>> + Sync,
) -> Result<Vec<T>> {
    use rayon::prelude::*;
    let mut result = Vec::new();
    let mut batch = Vec::new();
    loop {
        while batch.len() < 512 {
            let Some(row) = rows.next()? else { break };
            batch.push((row.get::<_, String>(0)?, row.get::<_, String>(1)?));
        }
        if batch.len() < 256 {
            for (id, json) in batch {
                result.extend(decode(id, &json)?);
            }
            return Ok(result);
        }
        let decoded = batch
            .par_drain(..)
            .with_min_len(128)
            .map(|(id, json)| decode(id, &json))
            .collect::<Vec<_>>();
        for entry in decoded {
            result.extend(entry?);
        }
    }
}

fn read_items(
    db: &Connection,
    sql: &str,
    args: impl rusqlite::Params,
    shows: HashMap<String, Value>,
    seasons: HashMap<String, Value>,
) -> Result<Vec<MediaItem>> {
    let mut stmt = db.prepare(sql)?;
    decode_rows(stmt.query(args)?, |id, json| {
        let mut item: MediaItem =
            serde_json::from_str(json).with_context(|| format!("Invalid media record {id}"))?;
        let show = item.show_id.as_ref().and_then(|id| shows.get(id));
        let season = item.season_id.as_ref().and_then(|id| seasons.get(id));
        item.apply_hierarchy(show, season);
        Ok(Some(item))
    })
}

pub(crate) fn raw_item(db: &Connection, id: &str) -> Result<Option<MediaItem>> {
    let raw = db
        .prepare_cached("SELECT json FROM media WHERE id=?1")?
        .query_row([id], |r| r.get::<_, String>(0))
        .optional()?;
    Ok(raw.map(|json| serde_json::from_str(&json)).transpose()?)
}

// Read one video's current metadata, including corrected episode information,
// without loading unrelated titles or playback settings.
pub(crate) fn item_with_hierarchy(db: &Connection, id: &str) -> Result<Option<MediaItem>> {
    let mut query = db.prepare(
        "SELECT m.json, s.json, e.json FROM media m
         LEFT JOIN shows s ON s.id=json_extract(m.json, '$.showId')
         LEFT JOIN seasons e ON e.id=json_extract(m.json, '$.seasonId')
         WHERE m.id=?1",
    )?;
    let mut rows = query.query([id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut item: MediaItem = serde_json::from_str(&row.get::<_, String>(0)?)?;
    let metadata = |column: usize| -> Result<Option<Value>> {
        Ok(row
            .get::<_, Option<String>>(column)?
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?)
    };
    item.apply_hierarchy(metadata(1)?.as_ref(), metadata(2)?.as_ref());
    Ok(Some(item))
}

fn current_hierarchy(db: &Connection, sql: &str, id: &str, reset: bool) -> Result<Value> {
    if !reset {
        let raw = db
            .prepare_cached(sql)?
            .query_row([id], |r| r.get::<_, String>(0))
            .optional()?;
        if let Some(json) = raw {
            return Ok(serde_json::from_str(&json)?);
        }
    }
    Ok(json!({}))
}

pub(crate) fn write(
    db: &Connection,
    mut item: MediaItem,
    previous: Option<&MediaItem>,
) -> Result<()> {
    ensure!(
        !item.id.is_empty() && !item.path.is_empty(),
        "A media record needs an ID and path"
    );
    item.ensure_identity();
    // An editor may have opened before a background header read finished.
    // Keep the result only while the file's identity is unchanged.
    if let Some(old) = previous
        && old.path == item.path
        && old.file_size == item.file_size
        && old.file_write_time == item.file_write_time
    {
        item.file_video_width = item.file_video_width.or(old.file_video_width);
        item.file_video_height = item.file_video_height.or(old.file_video_height);
        item.file_runtime_minutes = item.file_runtime_minutes.or(old.file_runtime_minutes);
        item.duration_seconds = item.duration_seconds.or(old.duration_seconds);
    }
    item.apply_runtime();
    // Computed properties from System.Text.Json are derived from the actual
    // fields on read. Do not re-emit old captions after a metadata edit.
    for property in [
        "isMusic",
        "caption",
        "bonusLabel",
        "bonusOrder",
        "displayTitle",
        "shownName",
        "shownTitle",
        "queueTitle",
        "episodeDisplayTitle",
        "detailOverview",
    ] {
        item.extra.remove(property);
    }
    db.prepare_cached(
        "INSERT INTO media(id,path,json) VALUES(?1,?2,?3)
        ON CONFLICT(id) DO UPDATE SET path=excluded.path,json=excluded.json",
    )?
    .execute(params![item.id, item.path, serde_json::to_string(&item)?])?;
    let (Some(show_id), Some(season_id)) = (&item.show_id, &item.season_id) else {
        return Ok(());
    };
    // A repaired movie can join an existing show. Discard a superseded
    // match only where it was stored. Resetting the destination would
    // erase a sibling's metadata if the scanner encountered it first.
    let same_show = previous.filter(|p| p.show_id.as_ref() == Some(show_id));
    let reset = same_show.is_some_and(|p| {
        (p.metadata_type != item.metadata_type && item.metadata_type.is_some())
            || (p.metadata_kind != item.metadata_kind && item.metadata_kind.is_some())
            || (p.metadata_provider == item.metadata_provider
                && p.metadata_id.is_some()
                && item.metadata_id.is_some()
                && p.metadata_id != item.metadata_id)
            || (p.metadata_provider.is_some()
                && item.metadata_provider.is_none()
                && item.metadata_id.is_none()
                && item.provider_ids.is_empty())
    });
    let mut show = current_hierarchy(db, "SELECT json FROM shows WHERE id=?1", show_id, reset)?;
    let mut season = current_hierarchy(
        db,
        "SELECT json FROM seasons WHERE id=?1",
        season_id,
        reset && same_show.is_some_and(|p| p.season_id.as_ref() == Some(season_id)),
    )?;
    retention::transfer(
        &item.tmdb_fields,
        &mut show["tmdbFields"],
        retention::SHOW,
        true,
    );
    retention::transfer(
        &item.tmdb_fields,
        &mut season["tmdbFields"],
        retention::SEASON,
        true,
    );
    show["id"] = json!(show_id);
    season["id"] = json!(season_id);
    season["showId"] = json!(show_id);
    season["number"] = json!(item.season);
    for (name, value, changed) in [
        (
            "title",
            json!(item.series),
            same_show.is_some_and(|p| p.series != item.series),
        ),
        (
            "kind",
            json!(item.kind),
            same_show.is_some_and(|p| p.kind != item.kind),
        ),
        (
            "year",
            json!(item.year),
            same_show.is_some_and(|p| p.year != item.year),
        ),
        (
            "numberingOrder",
            json!(item.numbering_order),
            same_show.is_some_and(|p| p.numbering_order != item.numbering_order),
        ),
    ] {
        if show[name].is_null() || changed {
            show[name] = value;
        }
    }
    fn merge(
        target: &mut Value,
        key: &str,
        value: Option<&String>,
        previous: Option<Option<&String>>,
    ) {
        if target[key].is_null() || (value.is_some() && previous != Some(value)) {
            target[key] = json!(value);
        }
    }
    merge(
        &mut show,
        "overview",
        item.overview.as_ref(),
        previous.map(|p| p.overview.as_ref()),
    );
    merge(
        &mut show,
        "poster",
        item.series_poster.as_ref().or(item.poster.as_ref()),
        previous.map(|p| p.series_poster.as_ref().or(p.poster.as_ref())),
    );
    merge(
        &mut season,
        "title",
        item.season_title.as_ref(),
        previous.map(|p| p.season_title.as_ref()),
    );
    merge(
        &mut season,
        "poster",
        item.season_poster.as_ref(),
        previous.map(|p| p.season_poster.as_ref()),
    );
    merge(
        &mut season,
        "overview",
        item.season_overview.as_ref(),
        previous.map(|p| p.season_overview.as_ref()),
    );
    if !show["providerIds"].is_object() {
        show["providerIds"] = json!({});
    }
    for (provider, id) in &item.provider_ids {
        show["providerIds"][provider] = json!(id);
    }
    if let (Some(provider), Some(id)) = (
        &item.metadata_provider,
        item.metadata_id.filter(|&id| id > 0),
    ) {
        show["providerIds"][provider] = json!(id.to_string());
    }
    db.prepare_cached(
        "INSERT INTO shows(id,json) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET json=excluded.json",
    )?
    .execute(params![show_id, show.to_string()])?;
    db.prepare_cached(
        "INSERT INTO seasons(id,show_id,json) VALUES(?1,?2,?3)
        ON CONFLICT(id) DO UPDATE SET show_id=excluded.show_id,json=excluded.json",
    )?
    .execute(params![season_id, show_id, season.to_string()])?;
    Ok(())
}

pub(crate) fn remove(db: &Connection, id: &str, forget: bool) -> Result<()> {
    db.prepare_cached("DELETE FROM media WHERE id=?1")?
        .execute([id])?;
    if forget {
        // Keep the phone-progress counter, which contains no resume position.
        // A delayed report must stay obsolete if the same ID is added again.
        for key in [
            "position",
            "rewatch",
            "hidden",
            "continue-hidden",
            "watched",
            "played",
            "added",
            "duration",
            "sidecars",
            "trackIndex",
        ] {
            db.prepare_cached("DELETE FROM settings WHERE key=?1")?
                .execute([format!("{key}:{id}")])?;
        }
    }
    Ok(())
}

pub(crate) fn clean_hierarchy(db: &Connection) -> Result<()> {
    db.execute_batch("
        DELETE FROM seasons WHERE id NOT IN (SELECT json_extract(json,'$.seasonId') FROM media WHERE json_extract(json,'$.seasonId') IS NOT NULL);
        DELETE FROM shows WHERE id NOT IN (SELECT json_extract(json,'$.showId') FROM media WHERE json_extract(json,'$.showId') IS NOT NULL);")?;
    Ok(())
}

impl Library {
    /// Only an explicit whole-title selection can stop tracking. Offline
    /// releases may share a card with placeholders or playable copies.
    pub fn remove_selection(&self, ids: &[String], tracking_keys: &[String]) -> Result<()> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for id in ids {
            if raw_item(&tx, id)?.is_some_and(|item| !item.available && !item.is_virtual) {
                remove(&tx, id, true)?;
            }
        }
        for key in tracking_keys.iter().collect::<HashSet<_>>() {
            wanted::stop_tracking(&tx, key)?;
        }
        wanted::restore_cards(&tx, &self.root, None)?;
        clean_hierarchy(&tx)?;
        Ok(tx.commit()?)
    }
}
