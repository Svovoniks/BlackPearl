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
        let only_tracks = self.file_video_width.is_some()
            && self.file_video_height.is_some()
            && self.file_runtime_minutes.is_some();
        if self.is_music()
            || self.is_virtual
            || !self.available
            || (only_tracks && !self.needs_track_headers)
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

    fn fill(&self, db: &mut Connection) -> Result<bool> {
        let Some(before) = self.signature() else {
            return Ok(false);
        };
        let mut details = MediaItem {
            path: self.path.clone(),
            file_size: Some(before.0),
            file_write_time: Some(before.1),
            ..Default::default()
        };
        let key = tracks::file_key(&details).unwrap();
        if self.only_tracks {
            return tracks::refresh_headers(db, Path::new(&self.path), &key);
        }
        let Some(list) = tracks::probe(&mut details) else {
            return tracks::refresh_headers(db, Path::new(&self.path), &key);
        };
        self.save(db, before, &details, Some((&key, &list)))
    }

    fn save(
        &self,
        db: &mut Connection,
        before: (i64, i64),
        details: &MediaItem,
        tracks: Option<(&str, &str)>,
    ) -> Result<bool> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if self.signature() != Some(before) {
            return Ok(false);
        }
        let Some(mut current) = store::raw_item(&tx, &self.id)? else {
            return Ok(false);
        };
        if current.missing_headers().as_ref() != Some(self) {
            return Ok(false);
        }
        if current.file_video_height.is_none() || current.file_video_width.is_none() {
            current.file_video_width = Some(details.file_video_width.unwrap_or_default());
            current.file_video_height = Some(details.file_video_height.unwrap_or_default());
        }
        if current.file_runtime_minutes.is_none() {
            current.file_runtime_minutes = details.file_runtime_minutes;
            current.duration_seconds = details.duration_seconds.or(current.duration_seconds);
            current.apply_runtime();
        }
        // This is the raw episode, not a projected copy of its show. Leave
        // the shared series and season rows entirely alone.
        tx.execute(
            "UPDATE media SET json=?1 WHERE id=?2",
            params![serde_json::to_string(&current)?, self.id],
        )?;
        if let Some((key, list)) = tracks {
            tracks::save_list(&tx, &self.path, key, list)?;
        }
        tx.commit()?;
        Ok(true)
    }
}

impl Library {
    pub(crate) fn backfill_headers(&self, probes: &[HeaderProbe]) -> Result<usize> {
        let mut db = self.connect()?;
        let mut count = 0;
        for probe in probes {
            count += usize::from(probe.fill(&mut db)?);
        }
        Ok(count)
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
        let mut db = library.connect()?;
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
        assert!(!probe.save(&mut db, before, &details, None)?);
        row.file_write_time = None;
        row.title = "Edited".into();
        row.runtime_minutes = Some(102);
        row.locked_fields.push("RuntimeMinutes".into());
        library.save(&row)?;
        std::fs::write(&path, b"replacement")?;
        assert!(!probe.save(&mut db, before, &details, None)?);
        let updated = probe.signature().unwrap();
        assert!(probe.save(&mut db, updated, &details, None)?);
        let item = store::raw_item(&db, &row.id)?.unwrap();
        assert_eq!(item.title, "Edited");
        assert_eq!(
            (item.runtime_minutes, item.file_runtime_minutes),
            (Some(102), Some(98))
        );
        assert_eq!(item.file_video_height, Some(800));
        assert!(item.missing_headers().is_none());
        assert!(!probe.save(&mut db, updated, &details, None)?);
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
        let mut db = library.connect()?;
        assert!(probe.save(&mut db, before, &picture, None)?);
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
