//! Per-TV directory and playlist snapshots. TV messages carry only IDs.
use super::*;
use crate::library::camera::{Entry, Kind, Warm};
use std::collections::{HashMap, VecDeque};

#[derive(Default)]
pub(super) struct Cameras(Mutex<HashMap<String, Folder>>);

#[derive(Default)]
struct Folder {
    trail: Vec<Entry>,
    current: Listing,
    selected: HashMap<String, Entry>,
    playlist: Option<(Vec<String>, Listing)>,
    pictures: VecDeque<(String, Arc<Vec<u8>>)>,
    thumbnails: hashlink::LinkedHashMap<String, Arc<Vec<u8>>>,
}

#[derive(Default)]
struct Listing {
    entries: Vec<Entry>,
    index: HashMap<String, usize>,
}

impl Listing {
    fn new(entries: Vec<Entry>) -> Self {
        let index = entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.id.clone(), i))
            .collect();
        Self { entries, index }
    }

    fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.get(*self.index.get(id)?)
    }

    fn page(&self, offset: usize) -> Value {
        let entries = self.entries.iter().skip(offset).take(100).map(|e| {
            json!({"id":e.id, "title":e.name, "level":e.kind, "modified":e.modified / 10000})
        }).collect::<Vec<_>>();
        json!({"type":"page", "total":self.entries.len(),"entries":entries})
    }
}

impl Folder {
    fn chosen(&self, ids: &[String]) -> Result<Vec<Entry>> {
        ids.iter()
            .map(|id| {
                self.current
                    .get(id)
                    .or_else(|| self.trail.iter().find(|f| &f.id == id))
                    .or_else(|| self.selected.get(id))
                    .filter(|e| e.kind == Kind::Folder)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("Unknown folder"))
            })
            .collect()
    }
}

impl Cameras {
    pub fn clear(&self, device: &str) {
        self.0.lock().unwrap().remove(device);
    }

    fn entry(&self, device: &str, id: &str) -> Option<Entry> {
        let map = self.0.lock().unwrap();
        let folder = map.get(device)?;
        folder
            .current
            .get(id)
            .or_else(|| folder.playlist.as_ref()?.1.get(id))
            .cloned()
    }

    pub fn browse(&self, db: &Library, device: &str, msg: &Value) -> Result<Value> {
        let id = msg["folder"].as_str().unwrap_or_default();
        let offset = msg["offset"].as_u64().unwrap_or(0) as usize;
        if let Some(folders) = msg.get("folders") {
            let ids: Vec<String> = serde_json::from_value(folders.clone())?;
            ensure!(!ids.is_empty(), "Choose folders");
            if offset == 0 {
                let chosen = self
                    .0
                    .lock()
                    .unwrap()
                    .get(device)
                    .ok_or_else(|| anyhow::anyhow!("Expired folder"))?
                    .chosen(&ids)?;
                let slides = Listing::new(db.camera_slides(&chosen)?);
                let mut map = self.0.lock().unwrap();
                let folder = map
                    .get_mut(device)
                    .ok_or_else(|| anyhow::anyhow!("Expired folder"))?;
                folder.playlist = Some((ids.clone(), slides));
            }
            let map = self.0.lock().unwrap();
            let (_, slides) = map
                .get(device)
                .and_then(|f| f.playlist.as_ref())
                .filter(|(folders, _)| folders == &ids)
                .ok_or_else(|| anyhow::anyhow!("Expired slideshow"))?;
            return Ok(slides.page(offset));
        }
        if offset == 0 {
            let mut trail = Vec::new();
            let mut selected = HashMap::new();
            {
                let map = self.0.lock().unwrap();
                if let Some(folder) = map.get(device) {
                    // Carry forward only folders the TV picked while browsing.
                    if let Some(keep) = msg.get("keep") {
                        let ids: Vec<String> = serde_json::from_value(keep.clone())?;
                        for e in folder.chosen(&ids)? {
                            selected.insert(e.id.clone(), e);
                        }
                    }
                    if !id.is_empty() {
                        trail.clone_from(&folder.trail);
                        if let Some(i) = trail.iter().position(|e| e.id == id) {
                            trail.truncate(i + 1);
                        } else {
                            let child = folder
                                .current
                                .get(id)
                                .filter(|e| e.kind == Kind::Folder)
                                .ok_or_else(|| anyhow::anyhow!("Unknown folder"))?;
                            trail.push(child.clone());
                        }
                    }
                } else {
                    ensure!(id.is_empty(), "Expired folder");
                }
            }
            let current = Listing::new(db.camera_entries(trail.last())?);
            let mut map = self.0.lock().unwrap();
            let thumbnails = map.remove(device).map(|f| f.thumbnails).unwrap_or_default();
            map.insert(
                device.to_owned(),
                Folder {
                    trail,
                    current,
                    selected,
                    thumbnails,
                    ..Default::default()
                },
            );
        }
        let map = self.0.lock().unwrap();
        let folder = map
            .get(device)
            .ok_or_else(|| anyhow::anyhow!("Expired folder"))?;
        ensure!(
            folder.trail.last().map_or("", |e| &e.id) == id,
            "Folder changed"
        );
        Ok(folder.current.page(offset))
    }

    pub fn video(&self, db: &Library, device: &str, id: &str) -> Option<MediaItem> {
        let e = self.entry(device, id)?;
        if e.kind != Kind::Video {
            return None;
        }
        e.validate(db).ok()?;
        Some(MediaItem {
            id: e.id,
            path: e.path.to_str()?.to_owned(),
            title: e.name,
            kind: "Camera".into(),
            available: true,
            ..Default::default()
        })
    }

    pub fn read(
        &self,
        db: &Library,
        device: &str,
        request: &str,
        offset: u64,
        count: usize,
    ) -> Option<(u64, Vec<u8>)> {
        let (id, size) = request.split_once('/')?;
        if size == "warm" {
            // Only the open directory is eligible, never a recursive
            // slideshow snapshot. Release the session lock before disk I/O.
            if offset != 0 || count == 0 {
                return None;
            }
            let entry = self.0.lock().unwrap().get(device)?.current.get(id)?.clone();
            if entry.kind == Kind::Folder {
                return None;
            }
            let status = match entry.warm_thumbnail(db) {
                Warm::Stop => 0,
                Warm::Next => 1,
                Warm::Retry => 2,
            };
            return Some((1, vec![status]));
        }
        let entry = self.entry(device, id)?;
        let full = match size {
            "photo" if entry.kind == Kind::Photo => true,
            "thumb" if entry.kind != Kind::Folder => false,
            _ => return None,
        };
        entry.validate(db).ok()?;
        let cached = {
            let mut map = self.0.lock().unwrap();
            let folder = map.get_mut(device)?;
            if full {
                folder
                    .pictures
                    .iter()
                    .find(|(key, _)| key == request)
                    .map(|(_, bytes)| bytes.clone())
            } else {
                folder.thumbnails.to_back(id).map(|bytes| bytes.clone())
            }
        };
        let bytes = if let Some(bytes) = cached {
            bytes
        } else {
            let bytes = Arc::new(entry.picture(db, full).ok()?);
            if !full {
                // Only reuse within this device session, after validating the
                // current listing and file above. IDs include modification time.
                let mut map = self.0.lock().unwrap();
                let cache = &mut map.get_mut(device)?.thumbnails;
                cache.insert(id.to_owned(), bytes.clone());
                if cache.len() > 128 {
                    cache.pop_front();
                }
            } else if bytes.len() > 262144 {
                // Keep multi-part photos so each 256 KiB read can reuse the JPEG.
                let mut map = self.0.lock().unwrap();
                let pictures = &mut map.get_mut(device)?.pictures;
                pictures.retain(|(key, _)| key != request);
                pictures.push_front((request.to_owned(), bytes.clone()));
                pictures.truncate(4);
            }
            bytes
        };
        let start = (offset as usize).min(bytes.len());
        Some((
            bytes.len() as u64,
            bytes[start..(start + count).min(bytes.len())].to_vec(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::LibraryFolder;

    #[test]
    fn camera_warm_only_accepts_current_tv_files_and_returns_one_byte() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = Library::open(&temp.path().join("profile"))?;
        let album = temp.path().join("Album");
        std::fs::create_dir(&album)?;
        image::RgbImage::new(60, 40).save(album.join("sample.png"))?;
        db.set_folders(&[LibraryFolder {
            path: album.to_string_lossy().into_owned(),
            kind: "Camera".into(),
        }])?;
        let cameras = Cameras::default();
        let roots = cameras.browse(&db, "tv", &json!({}))?;
        let folder = roots["entries"][0]["id"].as_str().unwrap();
        let warm = |id: &str| cameras.read(&db, "tv", &format!("{id}/warm"), 0, 262144);
        assert!(warm(folder).is_none());
        let slides = cameras.browse(&db, "tv", &json!({"folders":[folder]}))?;
        let id = slides["entries"][0]["id"].as_str().unwrap();
        assert!(warm(id).is_none());
        cameras.browse(&db, "tv", &json!({"folder": folder}))?;
        let key = format!("{id}/warm");
        assert!(cameras.read(&db, "other", &key, 0, 1).is_none());
        assert!(cameras.read(&db, "tv", &key, 1, 1).is_none());
        assert_eq!(warm(id), Some((1, vec![1])));
        assert!(cameras.0.lock().unwrap()["tv"].thumbnails.is_empty());
        assert_eq!(
            std::fs::read_dir(temp.path().join("profile/camera-thumbnails"))?.count(),
            1
        );
        cameras.browse(&db, "tv", &json!({}))?;
        assert!(warm(id).is_none());
        Ok(())
    }

    #[test]
    fn camera_cached_thumbnails_still_require_current_files_and_folder_access() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = Library::open(&temp.path().join("profile"))?;
        let album = temp.path().join("Album");
        std::fs::create_dir(&album)?;
        let file = album.join("sample.png");
        image::RgbImage::new(60, 40).save(&file)?;
        db.set_folders(&[LibraryFolder {
            path: album.to_string_lossy().into_owned(),
            kind: "Camera".into(),
        }])?;
        let cameras = Cameras::default();
        let open = || -> Result<String> {
            let roots = cameras.browse(&db, "tv", &json!({}))?;
            let folder = &roots["entries"][0]["id"];
            let page = cameras.browse(&db, "tv", &json!({"folder":folder}))?;
            Ok(page["entries"][0]["id"].as_str().unwrap().into())
        };
        let cached = |id: &str| cameras.0.lock().unwrap()["tv"].thumbnails.get(id).cloned();
        let read = |id: &str| cameras.read(&db, "tv", &format!("{id}/thumb"), 0, 262144);
        let id = open()?;
        let (_, bytes) = read(&id).unwrap();
        let preview = cached(&id).unwrap();
        cameras.browse(&db, "tv", &json!({}))?;
        assert!(read(&id).is_none());
        assert_eq!(open()?, id);
        assert_eq!(read(&id).unwrap().1, bytes);
        assert!(Arc::ptr_eq(&preview, &cached(&id).unwrap()));

        std::fs::File::options()
            .write(true)
            .open(&file)?
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(86400))?;
        assert!(read(&id).is_none());
        let next = open()?;
        assert_ne!(id, next);
        assert!(read(&next).is_some());
        db.set_folders(&[])?;
        assert!(read(&next).is_none());
        cameras.clear("tv");
        assert!(cameras.0.lock().unwrap().is_empty());
        Ok(())
    }
}
