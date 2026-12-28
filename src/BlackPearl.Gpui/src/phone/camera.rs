//! Per-TV directory and playlist snapshots. TV messages carry only IDs.
use super::*;
use crate::library::camera::{Entry, Kind};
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
            self.0.lock().unwrap().insert(
                device.to_owned(),
                Folder {
                    trail,
                    current,
                    selected,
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
        let entry = self.entry(device, id)?;
        let full = match size {
            "photo" if entry.kind == Kind::Photo => true,
            "thumb" if entry.kind != Kind::Folder => false,
            _ => return None,
        };
        entry.validate(db).ok()?;
        let cached = self
            .0
            .lock()
            .unwrap()
            .get(device)?
            .pictures
            .iter()
            .find(|(key, _)| key == request)
            .map(|(_, bytes)| bytes.clone());
        let bytes = if let Some(bytes) = cached {
            bytes
        } else {
            let bytes = Arc::new(entry.picture(full).ok()?);
            // Foreground and speculative reads can interleave. Keep a few
            // multi-part JPEGs so each 256 KiB read doesn't re-run FFmpeg.
            if bytes.len() > 262144 {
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
