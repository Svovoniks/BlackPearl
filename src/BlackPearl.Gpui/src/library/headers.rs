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
        self.header_probe(false)
    }

    pub(crate) fn search_headers(&self) -> Option<HeaderProbe> {
        self.header_probe(true)
    }

    fn header_probe(&self, search: bool) -> Option<HeaderProbe> {
        let picture_known = self.file_video_width.is_some()
            && self.file_video_height.is_some()
            && self.file_runtime_minutes.is_some();
        if self.is_music()
            || self.is_virtual
            || !self.available
            || (!search
                && (self.track_file_missing || (picture_known && !self.needs_track_headers)))
            || !unc::indexable(&self.path)
        {
            return None;
        }
        Some(HeaderProbe {
            id: self.id.clone(),
            path: self.path.clone(),
            size: self.file_size,
            modified: self.file_write_time,
            only_tracks: search || picture_known,
        })
    }
}

struct Index {
    key: String,
    tracks: Option<String>,
    sidecars: String,
    previous_sidecars: Option<String>,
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

    fn read(
        &self,
        before: (i64, i64),
        settings: &HashMap<String, String>,
        sidecars: &mut tracks::Sidecars,
    ) -> Option<Reading> {
        let path = Path::new(&self.path);
        let supported = tracks::container::version(path).is_some();
        let key = tracks::key_for(&self.path, before.0, before.1);
        let original = self.size.zip(self.modified);
        let binding = settings.get(&format!("trackIndex:{}", self.id));
        let bound = if !supported || original == Some(before) {
            binding.is_none()
        } else {
            let source = original
                .map(|(size, time)| tracks::key_for(&self.path, size, time))
                .unwrap_or_default();
            binding == Some(&format!("{source}:{key}"))
                && settings.get(&format!("trackLanguageFile:{key}")) == Some(&self.path)
        };
        let previous_sidecars = settings.get(&format!("sidecars:{}", self.id));
        let names = sidecars.list(path, None);
        // Search checks the signature and directory listing every time. A
        // sidecar change or a return to a known copy requires no header I/O.
        let verified = !supported
            || (settings.contains_key(&format!("trackList:{key}"))
                && !tracks::needs_headers(path, &key, settings));
        if self.only_tracks && verified && bound && previous_sidecars == Some(&names) {
            return None;
        }
        let mut details = MediaItem {
            path: self.path.clone(),
            file_size: Some(before.0),
            file_write_time: Some(before.1),
            ..Default::default()
        };
        let list = if !self.only_tracks {
            tracks::probe(&mut details).or_else(|| tracks::container::read(path).map(|h| h.list()))
        } else if verified {
            None
        } else {
            tracks::container::read(path)
                .map(|h| h.list())
                .or_else(|| tracks::probe(&mut details))
        };
        Some(Reading {
            before,
            details,
            index: Index {
                key,
                tracks: list,
                sidecars: names,
                previous_sidecars: previous_sidecars.cloned(),
            },
        })
    }

    fn save(&self, tx: &Connection, reading: Option<&Reading>) -> Result<bool> {
        let Some(mut current) = store::raw_item(tx, &self.id)? else {
            return Ok(false);
        };
        // The raw row lacks the projected cache flags. Compare its identity
        // and existing dimensions with the snapshot that queued this work.
        if current.header_probe(self.only_tracks).as_ref() != Some(self) {
            return Ok(false);
        }
        let binding = format!("trackIndex:{}", self.id);
        let Some(Reading { details, index, .. }) = reading else {
            // Invalidate the projection only. If this copy returns, its
            // per-file list and detections can be reused after validation.
            let marker = format!("missing:{}", self.path);
            if store::setting(tx, &binding)?.as_ref() == Some(&marker) {
                return Ok(false);
            }
            store::put(tx, &binding, &marker)?;
            return Ok(true);
        };
        let mut changed = !self.only_tracks
            && (details.file_runtime_minutes.is_some() || details.file_video_width.is_some());
        if changed {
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
        if let Some(list) = &index.tracks {
            tracks::save_list(tx, &self.path, &index.key, list)?;
            changed = true;
        }
        let original = tracks::file_key(&current).unwrap_or_default();
        if original != index.key && tracks::container::version(Path::new(&self.path)).is_some() {
            // The row can lack a stamp or describe an earlier copy.
            // Even an unreadable replacement must displace the old
            // languages. Leave its list absent so we retry next time.
            let file = format!("trackLanguageFile:{}", index.key);
            if index.tracks.is_none() && store::setting(tx, &file)?.as_ref() != Some(&self.path) {
                store::put(tx, &file, &self.path)?;
                changed = true;
            }
            let value = format!("{original}:{}", index.key);
            if store::setting(tx, &binding)?.as_ref() != Some(&value) {
                store::put(tx, &binding, &value)?;
                changed = true;
            }
        } else {
            changed |= tx.execute("DELETE FROM settings WHERE key=?1", [&binding])? != 0;
        }
        // The directory listing may predate a simultaneous subtitle
        // download. Replace only the value seen at the start of the pass.
        let key = format!("sidecars:{}", self.id);
        if index.previous_sidecars.as_ref() != Some(&index.sidecars)
            && store::setting(tx, &key)? == index.previous_sidecars
        {
            store::put(tx, &key, &index.sidecars)?;
            changed = true;
        }
        Ok(changed)
    }
}

/// A background Search result. Do not replace the rest of a live media row
/// when updating language filters during playback or metadata editing.
pub(crate) struct LanguageUpdate {
    pub id: String,
    path: String,
    size: Option<i64>,
    modified: Option<i64>,
    audio: Vec<String>,
    subtitles: Vec<String>,
    has_subtitles: bool,
    known: bool,
    sidecars_checked: bool,
    missing: bool,
    needs_headers: bool,
}

impl LanguageUpdate {
    fn project(probe: HeaderProbe, settings: &HashMap<String, String>) -> Self {
        let mut item = MediaItem {
            id: probe.id,
            path: probe.path,
            file_size: probe.size,
            file_write_time: probe.modified,
            ..Default::default()
        };
        tracks::resolve(&mut item, settings);
        Self {
            id: item.id,
            path: item.path,
            size: item.file_size,
            modified: item.file_write_time,
            audio: item.audio_languages,
            subtitles: item.subtitle_languages,
            has_subtitles: item.has_subtitles,
            known: item.tracks_known,
            sidecars_checked: item.sidecars_checked,
            missing: item.track_file_missing,
            needs_headers: item.needs_track_headers,
        }
    }

    pub(crate) fn apply_to(&self, item: &mut MediaItem) -> bool {
        if item.id != self.id
            || item.path != self.path
            || item.file_size != self.size
            || item.file_write_time != self.modified
            || item.is_music()
            || item.is_virtual
            || !item.available
        {
            return false;
        }
        let changed = item.audio_languages != self.audio
            || item.subtitle_languages != self.subtitles
            || item.has_subtitles != self.has_subtitles
            || item.tracks_known != self.known
            || item.sidecars_checked != self.sidecars_checked;
        if changed {
            item.audio_languages.clone_from(&self.audio);
            item.subtitle_languages.clone_from(&self.subtitles);
        }
        item.sidecars_checked = self.sidecars_checked;
        item.has_subtitles = self.has_subtitles;
        item.tracks_known = self.known;
        item.track_file_missing = self.missing;
        item.needs_track_headers = self.needs_headers;
        changed
    }
}

// Share the prior cache values and subtitle listing across batches. A
// folder containing hundreds of episodes needs only one enumeration.
#[derive(Default)]
pub(crate) struct HeaderBackfill {
    sidecars: tracks::Sidecars,
    settings: Option<HashMap<String, String>>,
    shares: unc::Shares,
    changes: Vec<HeaderProbe>,
}

impl HeaderBackfill {
    pub(crate) fn take_changes(&mut self, library: &Library) -> Result<Vec<LanguageUpdate>> {
        if self.changes.is_empty() {
            return Ok(Vec::new());
        }
        let settings = store::playback(&library.connect()?)?;
        Ok(self
            .changes
            .drain(..)
            .map(|probe| LanguageUpdate::project(probe, &settings))
            .collect())
    }

    pub(crate) fn batch(&mut self, library: &Library, probes: &[HeaderProbe]) -> Result<usize> {
        let settings = match &self.settings {
            Some(settings) => settings,
            None => self.settings.insert(store::playback(&library.connect()?)?),
        };
        let mut pending = Vec::new();
        for probe in probes {
            let network = unc_candidate(Path::new(&probe.path));
            let online = if network {
                let Some(online) = self.shares.online(library, &probe.path)? else {
                    continue;
                };
                online
            } else {
                true
            };
            let Some(before) = online.then(|| probe.signature()).flatten() else {
                let missing = settings
                    .get(&format!("trackIndex:{}", probe.id))
                    .and_then(|value| value.strip_prefix("missing:"));
                if missing != Some(probe.path.as_str()) {
                    pending.push((probe, None));
                }
                continue;
            };
            if let Some(reading) = probe.read(before, settings, &mut self.sidecars) {
                pending.push((probe, Some(reading)));
            } else {
                // The player or Details may have identified an untagged
                // track since the visible catalog loaded. Publish the saved
                // languages even when this pass has nothing to write.
                self.changes.push(probe.clone());
            }
        }
        self.commit(library, pending)
    }

    fn commit(
        &mut self,
        library: &Library,
        mut pending: Vec<(&HeaderProbe, Option<Reading>)>,
    ) -> Result<usize> {
        // A local-looking drive can be a network mount. Finish all file
        // access before taking the write lock. Do not retry a failed share
        // for every file when the entire root is offline.
        pending.retain(|(probe, reading)| match reading {
            Some(reading) => probe.signature() == Some(reading.before),
            None => unc_candidate(Path::new(&probe.path)) || probe.signature().is_none(),
        });
        if pending.is_empty() {
            return Ok(0);
        }
        let mut db = library.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut changed = Vec::new();
        for (probe, reading) in pending {
            if probe.save(&tx, reading.as_ref())? {
                changed.push(probe.clone());
            }
        }
        tx.commit()?;
        let count = changed.len();
        self.changes.extend(changed);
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

    fn commit_picture(
        db: &Library,
        probe: &HeaderProbe,
        before: (i64, i64),
        details: &MediaItem,
    ) -> Result<bool> {
        let mut reading = probe
            .read(before, &HashMap::new(), &mut tracks::Sidecars::default())
            .unwrap();
        reading.details = details.clone();
        Ok(HeaderBackfill::default().commit(db, vec![(probe, Some(reading))])? != 0)
    }

    #[test]
    fn search_publishes_detections_saved_after_the_catalog_was_loaded() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Library::open(dir.path())?;
        let path = dir.path().join("Film.mkv");
        std::fs::write(&path, b"movie")?;
        let row = MediaItem {
            id: "film".into(),
            path: path.to_string_lossy().into_owned(),
            available: true,
            ..Default::default()
        };
        db.save(&row)?;
        let probe = row.search_headers().unwrap();
        let (size, ticks) = probe.signature().unwrap();
        let key = tracks::key_for(&row.path, size, ticks);
        tracks::save_list(&db.connect()?, &row.path, &key, "a1=;s2=")?;
        db.set_setting("sidecars:film", "")?;
        db.set_setting("trackIndex:film", &format!(":{key}"))?;
        let mut visible = db.all()?.remove(0);
        assert!(visible.audio_languages.is_empty() && visible.subtitle_languages.is_empty());
        db.cache_track_language(&path, false, 1, Some("en"))?;
        db.cache_track_language(&path, true, 1, Some("ja"))?;
        let mut search = HeaderBackfill::default();
        assert_eq!(search.batch(&db, std::slice::from_ref(&probe))?, 0);
        let updates = search.take_changes(&db)?;
        assert_eq!(updates.len(), 1);
        assert!(updates[0].apply_to(&mut visible));
        assert_eq!(visible.audio_languages, ["ja"]);
        assert_eq!(visible.subtitle_languages, ["en"]);
        db.cache_track_language(&path, false, 1, None)?;
        let mut next = HeaderBackfill::default();
        assert_eq!(next.batch(&db, &[probe])?, 0);
        assert!(next.take_changes(&db)?[0].apply_to(&mut visible));
        assert!(visible.subtitle_languages.is_empty());
        assert!(visible.has_subtitles);
        Ok(())
    }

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
        assert!(!commit_picture(&library, &probe, before, &details)?);
        row.file_write_time = None;
        row.title = "Edited".into();
        row.runtime_minutes = Some(102);
        row.locked_fields.push("RuntimeMinutes".into());
        library.save(&row)?;
        std::fs::write(&path, b"replacement")?;
        assert!(!commit_picture(&library, &probe, before, &details)?);
        let updated = probe.signature().unwrap();
        assert!(commit_picture(&library, &probe, updated, &details)?);
        let item = store::raw_item(&db, &row.id)?.unwrap();
        assert_eq!(item.title, "Edited");
        assert_eq!(
            (item.runtime_minutes, item.file_runtime_minutes),
            (Some(102), Some(98))
        );
        assert_eq!(item.file_video_height, Some(800));
        assert!(item.missing_headers().is_none());
        assert!(!commit_picture(&library, &probe, updated, &details)?);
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
        assert!(commit_picture(&library, &probe, before, &picture)?);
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
        // Reopening the library does no filesystem work on warmed videos.
        // Search enumerates external subtitles, even for cached empty lists.
        fs::rename(folder.join("Fresh.fr.srt"), folder.join("Fresh.it.srt"))?;
        fs::remove_file(folder.join("Subs/Cached.fr.srt"))?;
        fs::create_dir(folder.join("Subtitles"))?;
        fs::copy(
            dir.path().join("text.srt"),
            folder.join("Subtitles/NoSidecar.de.srt"),
        )?;
        let reopened = Library::open(&profile)?;
        let items = reopened.all_with_tracking()?.0;
        assert!(items.iter().all(|item| item.missing_headers().is_none()));
        let probes = items
            .iter()
            .filter_map(MediaItem::search_headers)
            .collect::<Vec<_>>();
        let settings = store::playback(&raw)?;
        let mut names = tracks::Sidecars::default();
        for probe in &probes {
            if let Some(reading) = probe.read(probe.signature().unwrap(), &settings, &mut names) {
                assert!(reading.index.tracks.is_none(), "should reuse verified list");
            }
        }
        assert_eq!(reopened.backfill_headers(&probes)?, 3);
        assert_eq!(reopened.backfill_headers(&probes)?, 0);
        for item in reopened.all_with_tracking()?.0 {
            assert_eq!(item.audio_languages, ["ja"]);
            match item.id.as_str() {
                "Fresh" => assert_eq!(item.subtitle_languages, ["es", "it"]),
                "Cached" => assert_eq!(item.subtitle_languages, ["es"]),
                "NoSidecar" => assert_eq!(item.subtitle_languages, ["es", "de"]),
                _ => assert_eq!(item.subtitle_languages, ["es", "fr"]),
            }
        }
        // A download recorded after the folder was read must survive.
        let stale = probes.iter().find(|probe| probe.id == "Fresh").unwrap();
        let reading = stale
            .read(stale.signature().unwrap(), &settings, &mut names)
            .unwrap();
        reopened.set_setting("sidecars:Fresh", "it;pt")?;
        assert!(!stale.save(&raw, Some(&reading))?);
        assert_eq!(
            reopened.setting("sidecars:Fresh")?.as_deref(),
            Some("it;pt")
        );
        Ok(())
    }

    #[test]
    fn search_follows_a_replaced_video_and_the_return_of_the_original_copy() -> Result<()> {
        use std::{fs, time::Duration};
        // A minimal Matroska segment with one video, audio and subtitle.
        let video = |audio: &[u8; 3], subtitle: &[u8; 3]| {
            [
                b"\x1a\x45\xdf\xa3\x80\x18\x53\x80\x67\xff\x16\x54\xae\x6b\x9d\
              \xae\x83\x83\x81\x01\xae\x8a\x83\x81\x02\x22\xb5\x9c\x83"
                    .as_slice(),
                audio,
                b"\xae\x8a\x83\x81\x11\x22\xb5\x9c\x83",
                subtitle,
            ]
            .concat()
        };
        for stamped in [false, true] {
            let dir = tempfile::tempdir()?;
            let db = Library::open(dir.path())?;
            let path = dir.path().join("Film.mkv");
            let saved = dir.path().join("original");
            fs::write(&path, video(b"jpn", b"spa"))?;
            fs::write(dir.path().join("Film.it.srt"), "text")?;
            let modified = path.metadata()?.modified()?;
            db.save(&MediaItem {
                id: "film".into(),
                path: path.to_string_lossy().into_owned(),
                available: true,
                file_video_width: Some(160),
                file_video_height: Some(90),
                file_runtime_minutes: Some(1),
                file_size: Some(path.metadata()?.len() as i64),
                file_write_time: stamped.then(|| scan::ticks(modified)),
                ..Default::default()
            })?;
            let item = || -> Result<MediaItem> { Ok(db.all_with_tracking()?.0.remove(0)) };
            let refresh =
                || -> Result<usize> { db.backfill_headers(&[item()?.search_headers().unwrap()]) };
            assert_eq!(
                db.backfill_headers(&[item()?.missing_headers().unwrap()])?,
                1
            );
            assert_eq!(item()?.audio_languages, ["ja"]);
            assert_eq!(item()?.subtitle_languages, ["es", "it"]);
            fs::rename(&path, &saved)?;
            // Same size, different timestamp. No rescan or metadata rewrite.
            fs::write(&path, video(b"deu", b"por"))?;
            fs::File::options()
                .write(true)
                .open(&path)?
                .set_modified(modified + Duration::from_secs(10))?;
            assert!(item()?.missing_headers().is_none());
            assert_eq!(refresh()?, 1);
            assert_eq!(item()?.audio_languages, ["de"]);
            assert_eq!(item()?.subtitle_languages, ["pt", "it"]);
            assert_eq!(refresh()?, 0);
            // A partial replacement must not inherit the former languages.
            fs::write(&path, b"partial")?;
            assert_eq!(refresh()?, 1);
            assert!(item()?.audio_languages.is_empty());
            assert_eq!(item()?.subtitle_languages, ["it"]);
            assert!(!item()?.tracks_known);
            fs::remove_file(&path)?;
            fs::rename(&saved, &path)?;
            assert_eq!(refresh()?, 1);
            assert_eq!(item()?.audio_languages, ["ja"]);
            assert_eq!(item()?.subtitle_languages, ["es", "it"]);
            assert_eq!(refresh()?, 0);
            assert_eq!(db.setting("trackIndex:film")?.is_none(), stamped);
        }
        Ok(())
    }

    #[test]
    fn a_missing_video_stops_matching_until_search_or_scan_revalidates_it() -> Result<()> {
        use std::fs;
        for stamped in [false, true] {
            let dir = tempfile::tempdir()?;
            let folder = dir.path().join("videos");
            let profile = dir.path().join("profile");
            fs::create_dir(&folder)?;
            let path = folder.join("Film.mkv");
            let removed = dir.path().join("away");
            fs::write(&path, b"film")?;
            let stamp = scan::ticks(path.metadata()?.modified()?);
            let db = Library::open(&profile)?;
            db.set_folders(&[LibraryFolder {
                path: folder.to_string_lossy().into_owned(),
                kind: "Mixed".into(),
            }])?;
            let row = MediaItem {
                id: "film".into(),
                title: "Saved title".into(),
                path: path.to_string_lossy().into_owned(),
                available: true,
                file_video_width: Some(160),
                file_video_height: Some(90),
                file_runtime_minutes: Some(1),
                file_size: Some(4),
                file_write_time: stamped.then_some(stamp),
                ..Default::default()
            };
            db.save(&row)?;
            let key = tracks::key_for(&row.path, 4, stamp);
            let list = if stamped { "a1=" } else { "a1=;s2=es" };
            tracks::save_list(&db.connect()?, &row.path, &key, list)?;
            db.cache_track_language(&path, true, 1, Some("jpn"))?;
            if !stamped {
                fs::write(folder.join("Film.fr.srt"), "text")?;
                db.set_setting("trackIndex:film", &format!(":{key}"))?;
            }
            db.set_setting("sidecars:film", if stamped { "" } else { "fr" })?;
            let reopened = || -> Result<MediaItem> {
                Ok(Library::open(&profile)?.all_with_tracking()?.0.remove(0))
            };
            let mut original = reopened()?;
            assert_eq!(original.audio_languages, ["ja"]);
            assert!(original.tracks_known);
            assert_eq!(original.has_subtitles, !stamped);
            let before = store::raw_item(&db.connect()?, "film")?.unwrap();
            fs::rename(&path, &removed)?;
            let check = [reopened()?.search_headers().unwrap()];
            let mut search = HeaderBackfill::default();
            assert_eq!(search.batch(&db, &check)?, 1);
            let updates = search.take_changes(&db)?;
            assert!(search.take_changes(&db)?.is_empty());
            assert_eq!(updates.len(), 1);
            original.position_ms = 1234;
            assert!(updates[0].apply_to(&mut original));
            assert_eq!(original.position_ms, 1234);
            assert_eq!(original.title, "Saved title");
            assert!(!updates[0].apply_to(&mut original));
            let mut moved = row.clone();
            moved.path.push_str(".other");
            assert!(!updates[0].apply_to(&mut moved));
            for item in [original, reopened()?] {
                assert!(item.available);
                assert!(!item.tracks_known && !item.has_subtitles);
                assert!(item.audio_languages.is_empty() && item.subtitle_languages.is_empty());
                assert!(item.missing_headers().is_none());
            }
            assert_eq!(db.backfill_headers(&check)?, 0);
            assert_eq!(store::raw_item(&db.connect()?, "film")?.unwrap(), before);
            assert_eq!(
                db.setting(&format!("trackList:{key}"))?.as_deref(),
                Some(list)
            );
            fs::rename(&removed, &path)?;
            assert_eq!(db.backfill_headers(&check)?, 1);
            let restored = reopened()?;
            assert_eq!(restored.audio_languages, ["ja"]);
            assert!(restored.tracks_known);
            if stamped {
                assert!(!restored.has_subtitles);
            } else {
                assert_eq!(restored.subtitle_languages, ["es", "fr"]);
            }
            assert_eq!(db.backfill_headers(&check)?, 0);
            fs::rename(&path, &removed)?;
            assert_eq!(db.backfill_headers(&check)?, 1);
            fs::rename(&removed, &path)?;
            db.scan()?;
            assert!(db.setting("trackIndex:film")?.is_none());
            assert_eq!(reopened()?.audio_languages, ["ja"]);
        }
        Ok(())
    }

    #[test]
    fn legacy_avi_indexes_only_sidecars_without_running_an_embedded_track_probe() -> Result<()> {
        if crate::media_tools::location("ffmpeg").is_none() {
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let db = Library::open(dir.path())?;
        let path = dir.path().join("Film.avi");
        let output = crate::media_tools::command("ffmpeg")
            .args([
                "-v",
                "error",
                "-nostdin",
                "-f",
                "lavfi",
                "-i",
                "color=s=160x90:r=12",
                "-frames:v",
                "1",
                "-c:v",
                "mpeg4",
                "-threads",
                "1",
            ])
            .arg(&path)
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::write(dir.path().join("Film.fr.srt"), "text")?;
        let row = MediaItem {
            id: "film".into(),
            path: path.to_string_lossy().into_owned(),
            available: true,
            file_video_width: Some(160),
            file_video_height: Some(90),
            file_runtime_minutes: Some(1),
            file_size: Some(path.metadata()?.len() as i64),
            ..Default::default()
        };
        db.save(&row)?;
        let probe = db.all()?.remove(0).missing_headers().unwrap();
        let key = tracks::key_for(
            &row.path,
            row.file_size.unwrap(),
            probe.signature().unwrap().1,
        );
        assert_eq!(db.backfill_headers(&[probe])?, 1);
        let indexed = db.all()?.remove(0);
        assert_eq!(indexed.subtitle_languages, ["fr"]);
        assert!(indexed.missing_headers().is_none());
        assert!(!indexed.tracks_known);
        assert!(db.setting(&format!("trackList:{key}"))?.is_none());
        // The completed sidecar listing determines the subtitle result,
        // independently of any ffprobe list previously saved by a scan.
        tracks::save_list(&db.connect()?, &row.path, &key, "a1=ja")?;
        std::fs::remove_file(dir.path().join("Film.fr.srt"))?;
        assert_eq!(
            db.backfill_headers(&[indexed.search_headers().unwrap()])?,
            1
        );
        let refreshed = db.all()?.remove(0);
        assert!(!refreshed.tracks_known && !refreshed.has_subtitles);
        assert!(refreshed.audio_languages.is_empty());
        assert_eq!(
            db.backfill_headers(&[refreshed.search_headers().unwrap()])?,
            0
        );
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
