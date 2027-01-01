//! A text track is read from the entire source. The media link can return
//! busy after five seconds without cancelling the underlying extraction.
//! Replacing a stream for another quality keeps the same file and track.
use super::*;
use std::{fs::Metadata, path::Path, time::SystemTime};

fn external_metadata(path: &Path) -> Option<Metadata> {
    path.symlink_metadata()
        .ok()
        .filter(|meta| meta.is_file() && (1..=8_388_608).contains(&meta.len()))
}

// Resolve selection against this video's allowed files after each rescan.
// Adding a new sidecar can move every external track index.
pub(in crate::phone) fn subtitle_key(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()))[..32].to_owned()
}

pub(super) fn append(video: &Path, root: &Path, tracks: &mut Vec<Track>) {
    let mut files = crate::library::shareable_subtitles(video);
    let fallback = crate::lookup::subs::fallback_dir(root, video);
    if let Some(name) = video.file_name()
        && fallback.symlink_metadata().is_ok_and(|m| m.is_dir())
    {
        files.extend(crate::library::shareable_subtitles(&fallback.join(name)));
    }
    for path in files {
        if tracks.len() >= 64 {
            break;
        }
        if external_metadata(&path).is_none() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let title: String = name.chars().take(100).collect();
        let codec = if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("srt"))
        {
            "subrip"
        } else {
            "ass"
        };
        let language = crate::library::subtitle_language(&path);
        tracks.push(Track {
            stream: 0,
            external: Some(path),
            label: json!({"index": tracks.len(), "language": language, "title": title,
                "codec": codec, "default": false, "forced": false, "burn": false}),
        });
    }
}

#[derive(Debug)]
pub(in crate::phone) struct Busy;

#[derive(PartialEq, Eq, Clone)]
struct Key {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    stream: u64,
}

struct Entry {
    key: Key,
    bytes: Option<Arc<Vec<u8>>>,
}

#[derive(Default)]
pub(in crate::phone) struct SubtitleFiles(Mutex<VecDeque<Entry>>);

type Read = std::result::Result<Option<Arc<Vec<u8>>>, Busy>;

impl SubtitleFiles {
    #[cfg(test)]
    pub(in crate::phone) fn is_empty(&self) -> bool {
        self.0.lock().unwrap().is_empty()
    }

    fn extract(&self, key: Key, read: impl FnOnce() -> Option<Vec<u8>>) -> Read {
        let mut files = self.0.lock().unwrap();
        if let Some(file) = files.iter().find(|entry| entry.key == key) {
            return file.bytes.clone().map(Some).ok_or(Busy);
        }
        // Do not let repeated requests for different tracks start an
        // unbounded number of full reads on the same drive.
        if files.iter().filter(|e| e.bytes.is_none()).count() >= 4 {
            return Err(Busy);
        }
        files.push_back(Entry {
            key: key.clone(),
            bytes: None,
        });
        drop(files);
        let bytes = read().map(Arc::new);
        let mut files = self.0.lock().unwrap();
        files.retain(|e| e.key != key);
        if let Some(data) = &bytes {
            while files.len() >= 40
                || files
                    .iter()
                    .filter_map(|f| f.bytes.as_ref())
                    .map(|b| b.len())
                    .sum::<usize>()
                    + data.len()
                    > 32 * 1024 * 1024
            {
                let Some(index) = files.iter().position(|e| e.bytes.is_some()) else {
                    break;
                };
                files.remove(index);
            }
            files.push_back(Entry {
                key,
                bytes: Some(data.clone()),
            });
        }
        Ok(bytes)
    }
}

impl Conversion {
    pub(in crate::phone) fn subtitle(
        &self,
        files: &SubtitleFiles,
        id: &str,
        index: usize,
        stopped: &AtomicBool,
    ) -> Read {
        let Some(track) = self
            .subtitles
            .get(index)
            .filter(|track| self.id == id && track.label["burn"] != true)
        else {
            return Ok(None);
        };
        let (path, metadata) = match &track.external {
            Some(path) => (path, external_metadata(path)),
            None => (&self.path, self.path.metadata().ok()),
        };
        let Some(metadata) = metadata else {
            return Ok(None);
        };
        let key = Key {
            path: path.clone(),
            len: metadata.len(),
            modified: metadata.modified().ok(),
            stream: track.stream,
        };
        files.extract(key, || {
            let styled = matches!(track.label["codec"].as_str(), Some("ass" | "ssa"));
            let mut cmd = tool("ffmpeg");
            cmd.args(["-nostdin", "-protocol_whitelist", "file"]);
            if track.external.is_some() {
                // A separate file must be text of the advertised format.
                cmd.args(["-f", if styled { "ass" } else { "srt" }]);
            } else {
                cmd.args(["-format_whitelist", FORMATS]);
            }
            cmd.arg("-i").arg(path).args([
                "-map",
                &format!("0:{}", track.stream),
                "-map_metadata",
                "-1",
                "-c:s",
                if styled { "copy" } else { "srt" },
                "-f",
                if styled { "ass" } else { "srt" },
                "pipe:1",
            ]);
            run_until(&mut cmd, 15 * 60, 16 * 1024 * 1024, || {
                stopped.load(Ordering::Acquire)
            })
            .filter(|bytes| !bytes.is_empty())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_join_pending_extraction_and_changes_invalidate_successes() {
        let files = SubtitleFiles::default();
        let key = Key {
            path: "film.mkv".into(),
            len: 100,
            modified: None,
            stream: 3,
        };
        let read = files
            .extract(key.clone(), || {
                assert!(
                    files
                        .extract(key.clone(), || panic!("duplicate extraction"))
                        .is_err()
                );
                Some(b"subtitle".to_vec())
            })
            .unwrap()
            .unwrap();
        let hit = files
            .extract(key.clone(), || panic!("cache miss"))
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&read, &hit));
        let changed = Key {
            len: 101,
            ..key.clone()
        };
        assert!(files.extract(changed.clone(), || None).unwrap().is_none());
        assert_eq!(
            files
                .extract(changed, || Some(vec![1]))
                .unwrap()
                .unwrap()
                .as_slice(),
            &[1]
        );
        let second = Key { stream: 4, ..key };
        assert!(files.extract(second, || None).unwrap().is_none());
    }
}
