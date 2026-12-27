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
            || (!search && picture_known && !self.needs_track_headers)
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
        settings: &HashMap<String, String>,
        sidecars: &mut tracks::Sidecars,
    ) -> Option<Reading> {
        let before = self.signature()?;
        let path = Path::new(&self.path);
        let key = tracks::key_for(&self.path, before.0, before.1);
        let original = self.size.zip(self.modified);
        let binding = settings.get(&format!("trackIndex:{}", self.id));
        let bound = if original == Some(before) {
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
        let verified = settings.contains_key(&format!("trackList:{key}"))
            && !tracks::needs_headers(path, &key, settings);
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
        if current.header_probe(self.only_tracks).as_ref() != Some(self) {
            return Ok(false);
        }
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
        if let Some(index) = index {
            if let Some(list) = &index.tracks {
                tracks::save_list(tx, &self.path, &index.key, list)?;
                changed = true;
            }
            let original = tracks::file_key(&current).unwrap_or_default();
            let binding = format!("trackIndex:{}", self.id);
            if original != index.key {
                // The row can lack a stamp or describe an earlier copy.
                // Even an unreadable replacement must displace the old
                // languages. Leave its list absent so we retry next time.
                let file = format!("trackLanguageFile:{}", index.key);
                if index.tracks.is_none() && store::setting(tx, &file)?.as_ref() != Some(&self.path)
                {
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
        }
        Ok(changed)
    }
}

// Share the prior cache values and subtitle listing across batches. A
// folder containing hundreds of episodes needs only one enumeration.
#[derive(Default)]
pub(crate) struct HeaderBackfill {
    sidecars: tracks::Sidecars,
    settings: Option<HashMap<String, String>>,
}

impl HeaderBackfill {
    pub(crate) fn batch(&mut self, library: &Library, probes: &[HeaderProbe]) -> Result<usize> {
        let settings = match &self.settings {
            Some(settings) => settings,
            None => self.settings.insert(store::playback(&library.connect()?)?),
        };
        let mut pending = Vec::new();
        for probe in probes {
            if let Some(reading) = probe.read(settings, &mut self.sidecars) {
                pending.push((probe, reading));
            }
        }
        if pending.is_empty() {
            return Ok(0);
        }
        // All parsing is complete before taking the write lock. Commit
        // once per small batch, rechecking each file and row as we go.
        let mut db = library.connect()?;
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
            if let Some(reading) = probe.read(&settings, &mut names) {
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
        let reading = stale.read(&settings, &mut names).unwrap();
        reopened.set_setting("sidecars:Fresh", "it;pt")?;
        assert!(!stale.save(&raw, reading.before, &reading.details, Some(&reading.index))?);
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
