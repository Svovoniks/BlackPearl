//! The host supplies JPEG bytes, never paths. At most two transfers can be
//! pending, each matched to an exact sequence, artwork key, and byte budget.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use std::{collections::VecDeque, io::Cursor, sync::Arc};

#[derive(Deserialize)]
struct Chunk {
    key: String,
    index: usize,
    count: usize,
    data: String,
    #[serde(default)]
    paced: bool,
}
struct Download {
    key: String,
    full: bool,
    chunks: Vec<Option<String>>,
    started: Instant,
}
impl Download {
    fn push(&mut self, c: Chunk) -> Result<Option<String>, ()> {
        let (limit, size) = if c.paced { (80, 24000) } else { (25, 8000) };
        if c.key != self.key
            || (c.paced && !self.full)
            || c.count == 0
            || c.count > limit
            || c.index >= c.count
            || c.data.len() > size
            || !c.data.is_ascii()
        {
            return Err(());
        }
        if self.chunks.is_empty() {
            self.chunks.resize(c.count, None)
        }
        if c.count != self.chunks.len() || self.chunks[c.index].is_some() {
            return Err(());
        }
        self.chunks[c.index] = Some(c.data);
        if self.chunks.iter().any(Option::is_none) {
            return Ok(None);
        }
        Ok(Some(
            self.chunks.iter().flatten().map(String::as_str).collect(),
        ))
    }
}

fn key(c: &Card) -> String {
    format!(
        "{}:{}:{}",
        c.id,
        c.level,
        c.season.map(|s| s.to_string()).unwrap_or_default()
    )
}
fn image_data(encoded: &str, full: bool) -> Option<Arc<Image>> {
    let data = STANDARD.decode(encoded).ok()?;
    if data.len() > if full { 1_400_000 } else { 150_000 } {
        return None;
    }
    let (w, h) = image::ImageReader::with_format(Cursor::new(&data), image::ImageFormat::Jpeg)
        .into_dimensions()
        .ok()?;
    if w == 0 || h == 0 || w > 1920 || h > 1920 || w * h > 1920 * 1080 {
        return None;
    }
    Some(Arc::new(Image::from_bytes(ImageFormat::Jpeg, data)))
}
struct Cached {
    key: String,
    full: bool,
    image: Option<Arc<Image>>,
}
#[derive(Default)]
pub(super) struct Artwork {
    sequence: i64,
    pending: HashMap<i64, Download>,
    cache: VecDeque<Cached>,
    speed: Option<f32>,
    visible: Range<usize>,
}
impl Artwork {
    pub fn reset(&mut self) {
        self.pending.clear();
        self.cache.clear();
        self.speed = None;
        self.visible = 0..0;
    }
    fn keep(&mut self, entry: Cached) {
        while self.cache.len() >= 40 {
            self.cache.pop_front();
        }
        self.cache.push_back(entry);
    }
    pub fn image(&self, c: &Card) -> Option<Arc<Image>> {
        let k = key(c);
        self.cache
            .iter()
            .rev()
            .filter(|e| e.key == k)
            .find_map(|e| e.image.clone())
            .or_else(|| c.image.clone())
    }
    fn request(&mut self, card: &Card, detail: bool) -> Option<Wire> {
        let k = key(card);
        if self.pending.len() >= 2 || self.pending.values().any(|d| d.key == k) {
            return None;
        }
        let ready = self.cache.iter().any(|e| e.key == k && !e.full);
        let full = detail && ready && self.speed.is_some_and(|speed| speed >= 250_000.);
        if ready && (!full || self.cache.iter().any(|e| e.key == k && e.full)) {
            return None;
        }
        self.sequence -= 1;
        self.pending.insert(
            self.sequence,
            Download {
                key: k,
                full,
                chunks: vec![],
                started: Instant::now(),
            },
        );
        Some(
            Wire::new("catalog-artwork")
                .number(self.sequence)
                .with(&serde_json::json!({
                    "id":card.id,"level":card.level,"season":card.season,"fullHd":full
                })),
        )
    }
    fn finish(&mut self, n: i64, encoded: Option<String>) {
        let Some(d) = self.pending.remove(&n) else {
            return;
        };
        let image = encoded.as_deref().and_then(|s| image_data(s, d.full));
        if image.is_some()
            && let Some(s) = encoded
            && s.len() >= 20000
        {
            let chars_per_second = s.len() as f32 / d.started.elapsed().as_secs_f32().max(0.001);
            self.speed = Some(
                self.speed
                    .map_or(chars_per_second, |old| old * 0.6 + chars_per_second * 0.4),
            );
        }
        self.keep(Cached {
            key: d.key,
            full: d.full,
            image,
        });
    }
}
impl Rooms {
    pub(super) fn request_art(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let Some(owner) = self.viewing.clone().filter(|_| self.sender.is_some()) else {
            return;
        };
        let Some(page) = &self.page else { return };
        self.guest.art.visible = range.clone();
        let mut commands = vec![];
        for i in range.take(24) {
            if self.guest.art.pending.len() >= 2 {
                break;
            }
            if let Some(c) = page.entries.get(i)
                && let Some(msg) = self.guest.art.request(c, self.guest.detail.is_some())
            {
                commands.push(msg)
            }
        }
        for msg in commands {
            let seq = msg.number;
            self.send(Command::Catalog(owner.clone(), msg), cx);
            cx.spawn(async move |view, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(30))
                    .await;
                let _ = view.update(cx, |this, cx| {
                    if this.guest.art.pending.contains_key(&seq) {
                        this.guest.art.finish(seq, None);
                        this.request_art(this.guest.art.visible.clone(), cx);
                    }
                });
            })
            .detach();
        }
    }
    pub(in crate::rooms) fn guest_art(&mut self, owner: String, msg: Wire, cx: &mut Context<Self>) {
        let Some(download) = self.guest.art.pending.get_mut(&msg.number) else {
            return;
        };
        let mut ack = false;
        let result = msg.read::<Chunk>().map_err(|_| ()).and_then(|chunk| {
            ack = chunk.paced;
            download.push(chunk)
        });
        if ack && result.is_ok() {
            self.send(
                Command::Catalog(owner, Wire::new("artwork-ack").number(msg.number)),
                cx,
            );
        }
        if !matches!(result, Ok(None)) {
            self.guest.art.finish(msg.number, result.ok().flatten());
            self.request_art(self.guest.art.visible.clone(), cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn card(id: &str) -> Card {
        Card {
            id: id.into(),
            level: "season".into(),
            season: Some(1),
            ..Default::default()
        }
    }
    fn chunk(index: usize, data: &str) -> Chunk {
        Chunk {
            key: "one:season:1".into(),
            index,
            count: 2,
            data: data.into(),
            paced: false,
        }
    }
    #[::core::prelude::v1::test]
    fn guest_poster_chunks_need_the_right_card_size_and_sequence() {
        let mut art = Artwork::default();
        let request = art.request(&card("one"), false).unwrap();
        assert_eq!(request.number, -1);
        assert!(art.request(&card("one"), false).is_none());
        assert!(art.request(&card("two"), false).is_some());
        assert!(art.request(&card("three"), false).is_none());
        let d = art.pending.get_mut(&request.number).unwrap();
        assert!(
            d.push(Chunk {
                key: "other".into(),
                ..chunk(0, "bad")
            })
            .is_err()
        );
        assert!(
            d.push(Chunk {
                count: 26,
                ..chunk(0, "bad")
            })
            .is_err()
        );
        assert!(
            d.push(Chunk {
                paced: true,
                ..chunk(0, "bad")
            })
            .is_err()
        );
        assert!(d.push(chunk(2, "bad")).is_err());
        assert!(d.push(chunk(0, &"X".repeat(8001))).is_err());
        assert_eq!(d.push(chunk(1, "world")), Ok(None));
        assert!(d.push(chunk(1, "again")).is_err());
        assert_eq!(d.push(chunk(0, "hello ")), Ok(Some("hello world".into())));
        art.reset();
        assert!(art.pending.is_empty());
        assert_eq!(art.request(&card("one"), false).unwrap().number, -3);
    }
    #[::core::prelude::v1::test]
    fn only_a_fast_transfer_enables_a_paced_detail_upgrade() {
        let mut art = Artwork::default();
        let item = card("one");
        let req = art.request(&item, true).unwrap();
        assert_eq!(req.read::<serde_json::Value>().unwrap()["fullHd"], false);
        let mut bytes = Vec::new();
        let bitmap = image::RgbImage::new(240, 360);
        image::codecs::jpeg::JpegEncoder::new(&mut bytes)
            .encode_image(&bitmap)
            .unwrap();
        art.finish(req.number, Some(STANDARD.encode(bytes)));
        assert!(art.image(&item).is_some());
        assert!(art.request(&item, true).is_none());
        art.speed = Some(251000.);
        assert!(art.request(&item, false).is_none());
        let upgrade = art.request(&item, true).unwrap();
        assert_eq!(upgrade.read::<serde_json::Value>().unwrap()["fullHd"], true);
        let d = art.pending.get_mut(&upgrade.number).unwrap();
        assert!(
            d.push(Chunk {
                paced: true,
                count: 81,
                ..chunk(0, "x")
            })
            .is_err()
        );
        assert!(
            d.push(Chunk {
                paced: true,
                ..chunk(0, &"x".repeat(24001))
            })
            .is_err()
        );
        assert_eq!(
            d.push(Chunk {
                paced: true,
                ..chunk(0, "x")
            }),
            Ok(None)
        );
        art.finish(upgrade.number, None);
        assert!(art.image(&item).is_some());
        assert!(art.request(&item, true).is_none());
    }
    #[::core::prelude::v1::test]
    fn reject_invalid_or_oversized_guest_art_before_display() {
        assert!(image_data("https://example.invalid/art.jpg", true).is_none());
        assert!(image_data(&STANDARD.encode([1, 2, 3]), true).is_none());
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut bytes)
            .encode_image(&image::RgbImage::new(1921, 32))
            .unwrap();
        assert!(image_data(&STANDARD.encode(bytes), true).is_none());
    }
}
