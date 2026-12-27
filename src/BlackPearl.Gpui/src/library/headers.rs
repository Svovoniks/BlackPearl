//! Fill legacy rows after the library is visible. Only file identity crosses
//! the probe boundary. Metadata and locks are read again when saving.
use super::*;

#[derive(Clone, PartialEq)]
pub(crate) struct HeaderProbe {
    id: String,
    path: String,
    size: Option<i64>,
    modified: Option<i64>,
    only_tracks: bool,
}

impl MediaItem {
    pub(crate) fn missing_headers(&self) -> Option<HeaderProbe> {
        self.header_probe(self.needs_track_headers)
    }

    fn header_probe(&self, include_tracks: bool) -> Option<HeaderProbe> {
        let only_tracks = self.file_video_width.is_some()
            && self.file_video_height.is_some()
            && self.file_runtime_minutes.is_some();
        if self.is_music()
            || self.is_virtual
            || !self.available
            || (only_tracks && !include_tracks)
            || !Path::new(&self.path).is_absolute()
            || self.path.starts_with("//")
            || self.path.starts_with(r"\\")
            || self.path.contains("://")
        {
            return None;
        }
        Some(HeaderProbe {
            id: self.id.clone(),
            path: self.path.clone(),
            size: self.file_size,
            modified: self.file_write_time,
            only_tracks,
        })
    }
}

struct Index {
    key: String,
    tracks: Option<String>,
    sidecars: String,
}

struct Reading {
    before: (i64, i64),
    details: MediaItem,
    index: Index,
}

impl HeaderProbe {
    fn signature(&self) -> Option<(i64, i64)> {
        let file = std::fs::metadata(&self.path).ok()?;
        let size = i64::try_from(file.len()).ok()?;
        let modified = scan::ticks(file.modified().ok()?);
        // An imported path can now point to another copy. Compare the
        // actual file before and after probing. The saved size and time
        // guard against concurrent database edits separately in save().
        file.is_file().then_some((size, modified))
    }

    fn read(&self, db: &Connection, sidecars: &mut tracks::Sidecars) -> Result<Option<Reading>> {
        let Some(before) = self.signature() else {
            return Ok(None);
        };
        let mut details = MediaItem {
            path: self.path.clone(),
            file_size: Some(before.0),
            file_write_time: Some(before.1),
            ..Default::default()
        };
        let key = tracks::file_key(&details).unwrap();
        let path = Path::new(&self.path);
        // A WPF row can have its runtime and picture dimensions without
        // ever having been indexed by Search. Prefer the cheap container
        // reader when the picture is already known.
        let list = if self.only_tracks {
            let verified = if let Some(version) = tracks::container::version(path) {
                store::setting(db, &format!("trackHeader:{key}"))?.as_deref() == Some(version)
            } else {
                store::setting(db, &format!("trackList:{key}"))?.is_some()
            };
            if verified {
                None
            } else {
                tracks::container::read(path)
                    .map(|h| h.list())
                    .or_else(|| tracks::probe(&mut details))
            }
        } else {
            tracks::probe(&mut details).or_else(|| tracks::container::read(path).map(|h| h.list()))
        };
        Ok(Some(Reading {
            before,
            details,
            index: Index {
                key,
                tracks: list,
                sidecars: sidecars.list(path, None),
            },
        }))
    }

    fn save(
        &self,
        tx: &Connection,
        before: (i64, i64),
        details: &MediaItem,
        index: Option<&Index>,
    ) -> Result<bool> {
        if self.signature() != Some(before) {
            return Ok(false);
        }
        let Some(mut current) = store::raw_item(tx, &self.id)? else {
            return Ok(false);
        };
        // The raw row lacks the projected cache flags. Compare its identity
        // and existing dimensions with the snapshot that queued this work.
        if current.header_probe(true).as_ref() != Some(self) {
            return Ok(false);
        }
        if !self.only_tracks
            && (details.file_runtime_minutes.is_some() || details.file_video_width.is_some())
        {
            if current.file_video_height.is_none() || current.file_video_width.is_none() {
                current.file_video_width = details.file_video_width;
                current.file_video_height = details.file_video_height;
            }
            if current.file_runtime_minutes.is_none() {
                current.file_runtime_minutes = details.file_runtime_minutes;
                current.duration_seconds = details.duration_seconds.or(current.duration_seconds);
                current.apply_runtime();
            }
            // This is the raw episode, not a projected copy of its show.
            tx.execute(
                "UPDATE media SET json=?1 WHERE id=?2",
                params![serde_json::to_string(&current)?, self.id],
            )?;
        }
        if let Some(index) = index {
            if let Some(list) = &index.tracks {
                tracks::save_list(tx, &self.path, &index.key, list)?;
            }
            let original = tracks::file_key(&current).unwrap_or_default();
            if original != index.key {
                // A WPF file stamp can be absent or refer to the previous
                // copy. Bind this result to the original row stamp without
                // changing the metadata used for replacement checks.
                store::put(
                    tx,
                    &format!("trackIndex:{}", self.id),
                    &format!("{original}:{}", index.key),
                )?;
            }
            // An empty value records a completed check. Do not overwrite a
            // newer download that finished while the background job ran.
            tx.execute(
                "INSERT OR IGNORE INTO settings(key,value) VALUES(?1,?2)",
                params![format!("sidecars:{}", self.id), index.sidecars],
            )?;
        }
        Ok(true)
    }
}

// Carry only the subtitle names across batches, so a folder containing
// hundreds of episodes needs a single directory enumeration per pass.
#[derive(Default)]
pub(crate) struct HeaderBackfill {
    sidecars: tracks::Sidecars,
}

impl HeaderBackfill {
    pub(crate) fn batch(&mut self, library: &Library, probes: &[HeaderProbe]) -> Result<usize> {
        let mut db = library.connect()?;
        let mut pending = Vec::new();
        for probe in probes {
            if let Some(reading) = probe.read(&db, &mut self.sidecars)? {
                pending.push((probe, reading));
            }
        }
        if pending.is_empty() {
            return Ok(0);
        }
        // All parsing is complete before taking the write lock. Commit
        // once per small batch, rechecking each file and row as we go.
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut count = 0;
        for (probe, reading) in pending {
            count += usize::from(probe.save(
                &tx,
                reading.before,
                &reading.details,
                Some(&reading.index),
            )?);
        }
        tx.commit()?;
        Ok(count)
    }
}

#[cfg(test)]
impl Library {
    pub(crate) fn backfill_headers(&self, probes: &[HeaderProbe]) -> Result<usize> {
        HeaderBackfill::default().batch(self, probes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_background_probe_cannot_replace_newer_metadata_or_a_replaced_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let library = Library::open(dir.path())?;
        let path = dir.path().join("Example.mkv");
        std::fs::write(&path, b"movie")?;
        let mut row = MediaItem {
            id: "id".into(),
            path: path.to_string_lossy().into_owned(),
            available: true,
            title: "Original title".into(),
            ..Default::default()
        };
        library.save(&row)?;
        let db = library.connect()?;
        let probe = row.missing_headers().unwrap();
        let before = probe.signature().unwrap();
        let details = MediaItem {
            file_video_width: Some(1920),
            file_video_height: Some(800),
            file_runtime_minutes: Some(98),
            duration_seconds: Some(5870),
            ..Default::default()
        };
        // A rescan can change just the timestamp while the probe runs.
        row.file_write_time = Some(before.1 + 1);
        library.save(&row)?;
        assert!(!probe.save(&db, before, &details, None)?);
        row.file_write_time = None;
        row.title = "Edited".into();
        row.runtime_minutes = Some(102);
        row.locked_fields.push("RuntimeMinutes".into());
        library.save(&row)?;
        std::fs::write(&path, b"replacement")?;
        assert!(!probe.save(&db, before, &details, None)?);
        let updated = probe.signature().unwrap();
        assert!(probe.save(&db, updated, &details, None)?);
        let item = store::raw_item(&db, &row.id)?.unwrap();
        assert_eq!(item.title, "Edited");
        assert_eq!(
            (item.runtime_minutes, item.file_runtime_minutes),
            (Some(102), Some(98))
        );
        assert_eq!(item.file_video_height, Some(800));
        assert!(item.missing_headers().is_none());
        assert!(!probe.save(&db, updated, &details, None)?);
        // An editor opened before the probe must also retain the header.
        library.save(&row)?;
        assert_eq!(
            store::raw_item(&db, &row.id)?.unwrap().file_video_width,
            Some(1920)
        );
        Ok(())
    }

    #[test]
    fn stale_imported_size_does_not_mask_the_local_video() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let library = Library::open(dir.path())?;
        let path = dir.path().join("Harbour.mp4");
        std::fs::write(&path, b"new local file")?;
        let item = MediaItem {
            id: "mapped".into(),
            path: path.to_string_lossy().into_owned(),
            available: true,
            file_size: Some(10_000),
            file_write_time: Some(1234),
            ..Default::default()
        };
        library.save(&item)?;
        let probe = item.missing_headers().unwrap();
        let before = probe.signature().expect("the local file can be probed");
        assert_eq!(before.0, 14);
        let picture = MediaItem {
            file_video_width: Some(480),
            file_video_height: Some(270),
            ..Default::default()
        };
        let db = library.connect()?;
        assert!(probe.save(&db, before, &picture, None)?);
        let saved = store::raw_item(&db, &item.id)?.unwrap();
        assert_eq!(
            (saved.file_video_width, saved.file_video_height),
            (Some(480), Some(270))
        );
        // A subsequent scan still has to see the original stamp so it can
        // invalidate cached metadata from the former copy.
        assert_eq!(saved.file_size, item.file_size);
        assert_eq!(saved.file_write_time, item.file_write_time);
        Ok(())
    }

    #[test]
    fn legacy_videos_with_known_dimensions_index_languages_and_sidecars_once() -> Result<()> {
        use std::fs;
        if crate::media_tools::location("ffmpeg").is_none() {
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let folder = dir.path().join("videos");
        let profile = dir.path().join("profile");
        fs::create_dir_all(folder.join("Subs"))?;
        fs::write(
            dir.path().join("text.srt"),
            "1\n00:00:00,000 --> 00:00:01,000\nCaption\n",
        )?;
        let output = crate::media_tools::command("ffmpeg")
            .current_dir(dir.path())
            .args([
                "-v",
                "error",
                "-nostdin",
                "-f",
                "lavfi",
                "-i",
                "color=s=160x90:r=12",
                "-f",
                "lavfi",
                "-i",
                "anullsrc",
                "-i",
                "text.srt",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:s",
                "-t",
                "1",
                "-c:v",
                "mpeg4",
                "-threads",
                "1",
                "-c:a",
                "aac",
                "-c:s",
                "srt",
                "-metadata:s:a:0",
                "language=jpn",
                "-metadata:s:s:0",
                "language=spa",
                "source.mkv",
            ])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let db = Library::open(&profile)?;
        let raw = db.connect()?;
        for id in ["Fresh", "Cached", "Stale", "NoSidecar", "Mapped"] {
            let path = folder.join(format!("{id}.mkv"));
            let size = fs::copy(dir.path().join("source.mkv"), &path)?;
            if id != "NoSidecar" {
                let parent = if id == "Cached" {
                    folder.join("Subs")
                } else {
                    folder.clone()
                };
                fs::copy(
                    dir.path().join("text.srt"),
                    parent.join(format!("{id}.fr.srt")),
                )?;
            }
            // Core stores these fields for video, without fileWriteTime.
            let mut json = serde_json::json!({
                "id":id,"path":path,"title":id,"kind":"Movie","available":true,
                "fileSize":size,"fileRuntimeMinutes":1,"fileVideoWidth":160,"fileVideoHeight":90,
            });
            if id == "Mapped" {
                json["fileWriteTime"] = 123.into();
                json["fileSize"] = (size + 500).into();
            }
            raw.execute(
                "INSERT INTO media(id,path,json) VALUES(?1,?2,?3)",
                params![id, path.to_string_lossy(), json.to_string()],
            )?;
            if id == "Cached" || id == "Stale" {
                let mut stamp: MediaItem = serde_json::from_value(json)?;
                stamp.file_write_time = Some(scan::ticks(path.metadata()?.modified()?));
                let key = if id == "Cached" {
                    tracks::file_key(&stamp).unwrap()
                } else {
                    "old".to_string()
                };
                db.set_setting(&format!("trackLanguageFile:{key}"), &stamp.path)?;
                db.set_setting(&format!("trackList:{key}"), "a1=ja;s2=es")?;
            }
        }
        let before = db.all_with_tracking()?.0;
        let pending = before
            .iter()
            .filter_map(MediaItem::missing_headers)
            .collect::<Vec<_>>();
        assert_eq!(pending.len(), 5);
        assert_eq!(db.backfill_headers(&pending)?, 5);
        for _ in 0..2 {
            let reopened = Library::open(&profile)?;
            let items = reopened.all_with_tracking()?.0;
            assert_eq!(items.len(), 5);
            for item in &items {
                assert_eq!(item.file_write_time, (item.id == "Mapped").then_some(123));
                assert_eq!(item.audio_languages, ["ja"]);
                if item.id == "NoSidecar" {
                    assert_eq!(item.subtitle_languages, ["es"]);
                } else {
                    assert_eq!(item.subtitle_languages, ["es", "fr"]);
                }
                assert!(item.missing_headers().is_none(), "{}", item.id);
            }
        }
        Ok(())
    }

    #[test]
    fn skip_nonlocal_unavailable_and_nonvideo_rows() {
        let mut row = MediaItem {
            available: true,
            path: "https://example.invalid/test.mp4".into(),
            ..Default::default()
        };
        assert!(row.missing_headers().is_none());
        row.path = std::env::temp_dir()
            .join("Example.mkv")
            .to_string_lossy()
            .into_owned();
        assert!(row.missing_headers().is_some());
        row.available = false;
        assert!(row.missing_headers().is_none());
        row.available = true;
        row.is_virtual = true;
        assert!(row.missing_headers().is_none());
        row.is_virtual = false;
        row.kind = "Music".into();
        assert!(row.missing_headers().is_none());
    }
}
