//! Session-scoped video, subtitle and poster reads. Resource names are opaque
//! handles into the host's catalogue. No part of a phone request is a path.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
};
use webrtc::data_channel::{RTCDataChannel, data_channel_state::RTCDataChannelState};

const MAX_READ: usize = 262144;
const FRAME: usize = 16384;
const HEADER: usize = 24;
const STREAM_GRACE: Duration = Duration::from_secs(120);
const VIEWING_GAP: Duration = Duration::from_secs(6 * 60 * 60);

struct Stream {
    id: String,
    file: Arc<Mutex<File>>,
    conversion: Option<Arc<convert::Conversion>>,
    rewatch: bool,
    disconnected: Option<Instant>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Some(plan) = &self.conversion {
            plan.stop();
        }
    }
}

// Keep only the viewing identity after releasing the file and conversion.
// A delayed progress report cannot use this to update a rewatch.
struct ExpiredViewing {
    id: String,
    rewatch: bool,
    until: Instant,
}

#[derive(Default)]
struct Streams {
    active: HashMap<String, Stream>,
    // At most one speculative title per TV. It cannot save progress,
    // affect rewatch state or replace the current viewing.
    prepared: HashMap<String, (Instant, Stream)>,
    expired: HashMap<String, ExpiredViewing>,
}

impl Streams {
    fn expire_at(&mut self, now: Instant) {
        self.prepared.retain(|_, (until, _)| now < *until);
        self.active.retain(|device, stream| {
            let Some(drop) = stream.disconnected else {
                return true;
            };
            if now.duration_since(drop) < STREAM_GRACE {
                return true;
            }
            self.expired.insert(
                device.clone(),
                ExpiredViewing {
                    id: stream.id.clone(),
                    rewatch: stream.rewatch,
                    until: drop + STREAM_GRACE + VIEWING_GAP,
                },
            );
            false
        });
        self.expired.retain(|_, viewing| now < viewing.until);
    }
}

/// Created as soon as a watch is accepted, before it enters the serial
/// worker. A queued replacement can interrupt probing or font extraction.
#[derive(Clone, Default)]
pub(super) struct Watch(Option<Arc<AtomicBool>>);

impl Watch {
    pub fn replaced(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    }
}

#[derive(Default)]
struct Pending {
    watches: HashMap<String, Arc<AtomicBool>>,
    preparations: HashMap<String, Arc<AtomicBool>>,
}

#[derive(Default)]
pub(super) struct Resources {
    pub(super) cameras: camera::Cameras,
    subtitles: convert::SubtitleFiles,
    pub(super) probes: convert::Probes,
    preparing: Mutex<Pending>,
    streams: Mutex<Streams>,
    art: Mutex<HashMap<String, PathBuf>>,
    images: Mutex<HashMap<String, Arc<Vec<u8>>>>,
}

impl Resources {
    pub fn accept(&self, id: &str, kind: &str) -> Watch {
        if !matches!(
            kind,
            "watch" | "prepare-stream" | "discard-stream" | "stream-stop" | "play"
        ) {
            return Watch::default();
        }
        let mut pending = self.preparing.lock().unwrap();
        // A Play interrupts any speculative work. Browsing or closing a
        // detail page must never interrupt a Play queued ahead of it.
        if let Some(old) = pending.preparations.remove(id) {
            old.store(true, Ordering::Release);
        }
        if !matches!(kind, "prepare-stream" | "discard-stream")
            && let Some(old) = pending.watches.remove(id)
        {
            old.store(true, Ordering::Release);
        }
        if matches!(kind, "watch" | "prepare-stream") {
            let token = Arc::new(AtomicBool::new(false));
            let slot = if kind == "watch" {
                &mut pending.watches
            } else {
                &mut pending.preparations
            };
            slot.insert(id.to_owned(), token.clone());
            Watch(Some(token))
        } else {
            Watch::default()
        }
    }
    pub fn connected(&self, id: &str) {
        self.accept(id, "stream-stop");
        let mut streams = self.streams.lock().unwrap();
        // The reconnect can arrive between two expiry checks.
        streams.expire_at(Instant::now());
        streams.prepared.remove(id);
        if let Some(stream) = streams.active.get_mut(id) {
            stream.disconnected = None;
        }
    }
    pub fn disconnected(&self, id: &str) {
        self.cameras.clear(id);
        self.accept(id, "stream-stop");
        self.discard(id);
        if let Some(stream) = self.streams.lock().unwrap().active.get_mut(id) {
            stream.disconnected = Some(Instant::now());
        }
    }
    pub fn expire(&self) {
        self.expire_at(Instant::now());
    }
    pub(super) fn expire_at(&self, now: Instant) {
        self.streams.lock().unwrap().expire_at(now);
    }
    pub fn stop(&self, id: &str) {
        self.cameras.clear(id);
        self.accept(id, "stream-stop");
        self.end_stream(id);
    }
    // Requests in the serial queue already cancelled the previous watch on
    // receipt. Do not also cancel a later watch waiting behind the stop.
    pub fn end_stream(&self, id: &str) {
        let mut streams = self.streams.lock().unwrap();
        streams.active.remove(id);
        streams.prepared.remove(id);
        streams.expired.remove(id);
    }
    pub fn discard(&self, id: &str) {
        self.streams.lock().unwrap().prepared.remove(id);
    }
    pub fn prepare(
        &self,
        id: &str,
        item: &MediaItem,
        file: File,
        conversion: convert::Conversion,
        watch: &Watch,
    ) -> bool {
        let _pending = self.preparing.lock().unwrap();
        if watch.replaced() {
            return false;
        }
        let mut streams = self.streams.lock().unwrap();
        streams.prepared.insert(
            id.to_owned(),
            (
                Instant::now() + Duration::from_secs(30),
                Stream {
                    id: item.id.clone(),
                    file: Arc::new(Mutex::new(file)),
                    conversion: Some(Arc::new(conversion)),
                    rewatch: false,
                    disconnected: None,
                },
            ),
        );
        true
    }
    pub fn matches_prepared(
        &self,
        id: &str,
        item: &str,
        token: &str,
        plan: &convert::Conversion,
    ) -> bool {
        let streams = self.streams.lock().unwrap();
        streams.prepared.get(id).is_some_and(|(until, s)| {
            *until > Instant::now()
                && s.id == item
                && s.conversion
                    .as_ref()
                    .is_some_and(|c| c.id == token && c.same_plan(plan))
        })
    }
    pub fn start(
        &self,
        id: &str,
        item: &MediaItem,
        file: File,
        conversion: Option<convert::Conversion>,
        desktop_rewatch: Option<bool>,
        watch: &Watch,
    ) -> bool {
        // Serialize the last validity check and publication with acceptance.
        let _pending = self.preparing.lock().unwrap();
        if watch.replaced() {
            return false;
        }
        let mut streams = self.streams.lock().unwrap();
        // Takeover continues the PC's viewing. A quality change or reconnect
        // continues the phone's viewing. Only a new viewing uses today's mark.
        let previous = if let Some(stream) = streams.active.get(id) {
            (stream.id == item.id).then_some(stream.rewatch)
        } else {
            streams
                .expired
                .remove(id)
                .filter(|s| s.id == item.id && Instant::now() < s.until)
                .map(|s| s.rewatch)
        };
        let rewatch = desktop_rewatch
            .or(previous)
            .unwrap_or_else(|| !item.is_music() && item.watched);
        // Transfer ownership of a matching prepared job and its cache.
        // Dropping any other job also interrupts a pending FFmpeg read.
        let mut prepared = streams.prepared.remove(id);
        let conversion = conversion.map(|plan| {
            prepared
                .as_mut()
                .and_then(|(_, p)| p.conversion.take_if(|c| c.id == plan.id))
                .unwrap_or_else(|| Arc::new(plan))
        });
        streams.active.insert(
            id.into(),
            Stream {
                id: item.id.clone(),
                file: Arc::new(Mutex::new(file)),
                conversion,
                rewatch,
                disconnected: None,
            },
        );
        true
    }
    // Phone progress may outlive playback. A TV can only update the
    // exact conversion it is currently watching, even on a rewatch.
    pub fn progress(
        &self,
        id: &str,
        item: &str,
        ended: bool,
        expected_stream: Option<&str>,
    ) -> Option<bool> {
        let mut streams = self.streams.lock().unwrap();
        let Some(stream) = streams.active.get_mut(id).filter(|s| s.id == item) else {
            return expected_stream.is_none().then_some(false);
        };
        if let Some(expected) = expected_stream
            && stream.conversion.as_ref()?.id != expected
        {
            return None;
        }
        let rewatch = stream.rewatch;
        if ended {
            stream.rewatch = false
        }
        Some(rewatch)
    }
    pub fn artwork(&self, path: Option<&str>) -> Option<String> {
        let path = path.filter(|s| !s.is_empty())?;
        let token = format!("{:x}", Sha256::digest(path.as_bytes()))[..24].to_owned();
        let mut art = self.art.lock().unwrap();
        if art.len() >= 60000 {
            art.clear()
        }
        art.insert(token.clone(), PathBuf::from(path));
        Some(token)
    }
    fn picture(&self, token: &str, width: u32) -> Option<Arc<Vec<u8>>> {
        let path = self.art.lock().unwrap().get(token)?.clone();
        self.picture_path(path, width)
    }
    fn picture_path(&self, path: PathBuf, width: u32) -> Option<Arc<Vec<u8>>> {
        let key = format!(
            "{:x}/{width}",
            Sha256::digest(path.as_os_str().as_encoded_bytes())
        );
        if let Some(bytes) = self.images.lock().unwrap().get(&key).cloned() {
            return Some(bytes);
        }
        let reader = image::ImageReader::open(path)
            .ok()?
            .with_guessed_format()
            .ok()?;
        let img = reader.decode().ok()?;
        let img = if img.width() > width {
            img.resize(width, u32::MAX, image::imageops::FilterType::Triangle)
        } else {
            img
        };
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 85)
            .encode_image(&img.to_rgb8())
            .ok()?;
        let bytes = Arc::new(bytes);
        let mut cache = self.images.lock().unwrap();
        if cache.values().map(|b| b.len()).sum::<usize>() + bytes.len() > 16 * 1024 * 1024 {
            cache.clear()
        }
        cache.insert(key, bytes.clone());
        Some(bytes)
    }
    #[cfg(test)]
    pub(super) fn has_subtitle_job(&self) -> bool {
        !self.subtitles.is_empty()
    }

    pub(super) fn subtitle(
        &self,
        phone: &str,
        resource: &str,
        offset: u64,
        count: usize,
        stopped: &AtomicBool,
    ) -> Result<Option<(u64, Vec<u8>)>, convert::Busy> {
        if !(1..=MAX_READ).contains(&count) || offset > i64::MAX as u64 {
            return Ok(None);
        }
        let Some((id, index)) = resource
            .strip_prefix("subtitle/")
            .and_then(|s| s.split_once('/'))
        else {
            return Ok(None);
        };
        let Some(index) = index.parse::<usize>().ok() else {
            return Ok(None);
        };
        let Some(conversion) = self
            .streams
            .lock()
            .unwrap()
            .active
            .get(phone)
            .and_then(|s| s.conversion.clone())
        else {
            return Ok(None);
        };
        let Some(data) = conversion.subtitle(&self.subtitles, id, index, stopped)? else {
            return Ok(None);
        };
        let start = offset.min(data.len() as u64) as usize;
        Ok(Some((
            data.len() as u64,
            data[start..(start + count).min(data.len())].to_vec(),
        )))
    }

    pub(super) fn read(
        &self,
        phone: &str,
        resource: &str,
        offset: u64,
        count: usize,
    ) -> Option<(u64, Vec<u8>)> {
        if !(1..=MAX_READ).contains(&count) || offset > i64::MAX as u64 {
            return None;
        }
        let parts: Vec<_> = resource.split('/').collect();
        match parts.as_slice() {
            ["file", id] => {
                let file = self
                    .streams
                    .lock()
                    .unwrap()
                    .active
                    .get(phone)
                    .filter(|s| s.id == *id && s.conversion.is_none())?
                    .file
                    .clone();
                let mut file = file.lock().unwrap();
                let length = file.metadata().ok()?.len();
                let size = length.saturating_sub(offset).min(count as u64) as usize;
                let mut data = vec![0; size];
                if size > 0 {
                    file.seek(SeekFrom::Start(offset)).ok()?;
                    file.read_exact(&mut data).ok()?;
                }
                Some((length, data))
            }
            #[cfg(test)]
            ["subtitle", _, _] => self
                .subtitle(phone, resource, offset, count, &AtomicBool::new(false))
                .ok()
                .flatten(),
            ["stream", id, index] => {
                let (file, conversion) = {
                    let streams = self.streams.lock().unwrap();
                    let prepared = streams
                        .prepared
                        .get(phone)
                        .filter(|(until, _)| Instant::now() < *until)
                        .map(|(_, s)| s);
                    streams
                        .active
                        .get(phone)
                        .into_iter()
                        .chain(prepared)
                        .find_map(|s| {
                            let c = s.conversion.as_ref().filter(|c| c.id == *id)?;
                            Some((s.file.clone(), c.clone()))
                        })?
                };
                // Each original-file block is a small resource in its own
                // right, even for files larger than the TV's 32-bit limit.
                if let Some(block) = index.strip_prefix('b') {
                    if !conversion.direct {
                        return None;
                    }
                    let base = block.parse::<u64>().ok()?.checked_mul(MAX_READ as u64)?;
                    let mut file = file.lock().unwrap();
                    let length = file
                        .metadata()
                        .ok()?
                        .len()
                        .checked_sub(base)?
                        .min(MAX_READ as u64);
                    if length == 0 {
                        return None;
                    }
                    let offset = offset.min(length);
                    let size = (length - offset).min(count as u64) as usize;
                    let mut bytes = vec![0; size];
                    file.seek(SeekFrom::Start(base + offset)).ok()?;
                    file.read_exact(&mut bytes).ok()?;
                    return Some((length, bytes));
                }
                let data = conversion.piece(id, index.parse().ok()?)?;
                let start = offset.min(data.len() as u64) as usize;
                Some((
                    data.len() as u64,
                    data[start..(start + count).min(data.len())].to_vec(),
                ))
            }
            ["art", token, width] => {
                let width = width.parse::<u32>().ok()?.clamp(64, 1280);
                let bytes = self.picture(token, width)?;
                let start = offset.min(bytes.len() as u64) as usize;
                Some((
                    bytes.len() as u64,
                    bytes[start..(start + count).min(bytes.len())].to_vec(),
                ))
            }
            _ => None,
        }
    }
}

pub(super) fn frame(id: u32, offset: usize, length: u64, data: &[u8]) -> Vec<u8> {
    let chunk = &data[offset..(offset + FRAME).min(data.len())];
    let mut buffer = Vec::with_capacity(HEADER + chunk.len());
    buffer.extend(id.to_le_bytes());
    buffer.extend((offset as u32).to_le_bytes());
    buffer.extend((data.len() as u32).to_le_bytes());
    buffer.extend([0; 4]);
    buffer.extend(length.to_le_bytes());
    buffer.extend(chunk);
    buffer
}

struct ReadRequest {
    phone: String,
    id: u32,
    resource: String,
    offset: u64,
    count: usize,
    canceled: Arc<AtomicBool>,
}

async fn fail(channel: &RTCDataChannel, id: u32, code: &str, message: &str) {
    let _ = channel
        .send_text(json!({"type":"read-error","id":id,"code":code,"message":message}).to_string())
        .await;
}

pub(super) fn attach(
    channel: Arc<RTCDataChannel>,
    host: Arc<Host>,
    identity: watch::Receiver<Option<String>>,
    tv_session: Option<String>,
) -> tokio::task::JoinHandle<()> {
    let (send, reads) = async_channel::bounded::<ReadRequest>(64);
    let (thumb_send, thumbs) = async_channel::bounded::<ReadRequest>(32);
    let active = Arc::new(Mutex::new(HashMap::<u32, Arc<AtomicBool>>::new()));
    let pending = active.clone();
    let weak = Arc::downgrade(&channel);
    channel.on_message(Box::new(move |msg| {
        let send = send.clone();
        let thumb_send = thumb_send.clone();
        let pending = pending.clone();
        let weak = weak.clone();
        let authorized = identity.borrow().clone();
        Box::pin(async move {
            let (Some(phone), Some(channel)) = (authorized, weak.upgrade()) else {
                return;
            };
            if !msg.is_string || msg.data.len() > 4096 {
                return;
            }
            let Ok(body) = serde_json::from_slice::<Value>(&msg.data) else {
                return;
            };
            let Some(id) = body["id"].as_u64().and_then(|n| u32::try_from(n).ok()) else {
                return;
            };
            if body["type"] == "cancel" {
                if let Some(flag) = pending.lock().unwrap().remove(&id) {
                    flag.store(true, Ordering::Release)
                }
                return;
            }
            if body["type"] != "read" {
                return;
            }
            let (Some(resource), Some(offset), Some(count)) = (
                body["resource"]
                    .as_str()
                    .filter(|s| (1..=512).contains(&s.len())),
                body["offset"].as_u64().filter(|n| *n <= i64::MAX as u64),
                body["count"]
                    .as_u64()
                    .filter(|n| (1..=MAX_READ as u64).contains(n)),
            ) else {
                return fail(&channel, id, "invalid", "That request isn't valid.").await;
            };
            let canceled = Arc::new(AtomicBool::new(false));
            {
                let mut map = pending.lock().unwrap();
                if map.contains_key(&id) {
                    return;
                }
                map.insert(id, canceled.clone());
            }
            let read = ReadRequest {
                phone,
                id,
                resource: resource.into(),
                offset,
                count: count as usize,
                canceled,
            };
            let queue = if resource.starts_with("camera/")
                && (resource.ends_with("/thumb") || resource.ends_with("/warm"))
            {
                &thumb_send
            } else {
                &send
            };
            if queue.try_send(read).is_err() {
                pending.lock().unwrap().remove(&id);
                fail(&channel, id, "busy", "The PC is busy. Ask again.").await;
            }
        })
    }));
    tokio::spawn(async move {
        let worker = async |queue: &async_channel::Receiver<ReadRequest>| -> Result<()> {
            while let Ok(read) = queue.recv().await {
                if read.canceled.load(Ordering::Acquire) {
                    continue;
                }
                let result = tokio::time::timeout(
                    Duration::from_secs(30),
                    serve(&host, &channel, &read, tv_session.as_deref()),
                )
                .await;
                let mut active = active.lock().unwrap();
                if active
                    .get(&read.id)
                    .is_some_and(|flag| Arc::ptr_eq(flag, &read.canceled))
                {
                    active.remove(&read.id);
                }
                result??;
            }
            Ok(())
        };
        // Each response frame carries a request ID. Decode a few independent
        // tiles concurrently without putting playback behind a gallery scroll.
        // Dropping the session cancels all workers together.
        let _ = tokio::try_join!(
            worker(&reads),
            worker(&thumbs),
            worker(&thumbs),
            worker(&thumbs),
            worker(&thumbs)
        );
    })
}

impl Host {
    fn read_media(
        &self,
        phone: &str,
        resource: &str,
        offset: u64,
        count: usize,
    ) -> Option<(u64, Vec<u8>)> {
        if !(1..=MAX_READ).contains(&count) || offset > i64::MAX as u64 {
            return None;
        }
        if let Some(request) = resource.strip_prefix("camera/") {
            return self.is_tv(phone).then(|| {
                self.media
                    .cameras
                    .read(&self.db, phone, request, offset, count)
            })?;
        }
        if let Some(request) = resource.strip_prefix("art/")
            && let Some((token, width)) = request.split_once('/')
            && token.len() == 24
            && token.starts_with('p')
            && token[1..].bytes().all(|b| b.is_ascii_hexdigit())
        {
            let width = width.parse::<u32>().ok()?.clamp(64, 1280);
            let path = titles::poster(self, phone, token)?;
            let bytes = self.media.picture_path(path, width)?;
            let start = offset.min(bytes.len() as u64) as usize;
            return Some((
                bytes.len() as u64,
                bytes[start..(start + count).min(bytes.len())].to_vec(),
            ));
        }
        self.media.read(phone, resource, offset, count)
    }
}

async fn serve(
    host: &Arc<Host>,
    channel: &RTCDataChannel,
    read: &ReadRequest,
    tv_session: Option<&str>,
) -> Result<()> {
    let allowed = || {
        !read.canceled.load(Ordering::Acquire)
            && !host.stopped.load(Ordering::Acquire)
            && host.allow_resource(&read.phone, &read.resource)
            && tv_session.is_none_or(|session| host.tv.current(&read.phone, session))
    };
    if !allowed() {
        return Ok(());
    }
    let media = host.clone();
    let phone = read.phone.clone();
    let resource = read.resource.clone();
    let (offset, count) = (read.offset, read.count);
    let job = tokio::task::spawn_blocking(move || {
        if resource.starts_with("subtitle/") {
            return media
                .media
                .subtitle(&phone, &resource, offset, count, &media.stopped);
        }
        Ok(media
            .sound
            .read(&phone, &resource, offset, count)
            .or_else(|| media.read_media(&phone, &resource, offset, count)))
    });
    let data = tokio::time::timeout(Duration::from_secs(5), job).await;
    if !allowed() {
        return Ok(());
    }
    let Ok(data) = data else {
        // A conversion continues in the blocking pool and populates the
        // stream cache, so the phone can retry the same piece.
        fail(
            channel,
            read.id,
            "busy",
            "The PC is preparing this piece. Ask again.",
        )
        .await;
        return Ok(());
    };
    let Ok(data) = data? else {
        fail(
            channel,
            read.id,
            "busy",
            "The PC is reading the subtitles. Ask again.",
        )
        .await;
        return Ok(());
    };
    let Some((length, bytes)) = data else {
        fail(
            channel,
            read.id,
            "gone",
            "That resource isn't available on this PC.",
        )
        .await;
        return Ok(());
    };
    for offset in (0..bytes.len().max(1)).step_by(FRAME) {
        while channel.buffered_amount().await > 1024 * 1024 {
            ensure!(
                channel.ready_state() == RTCDataChannelState::Open,
                "Closed media channel"
            );
            if read.canceled.load(Ordering::Acquire) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if !allowed() {
            break;
        }
        channel
            .send(&frame(read.id, offset, length, &bytes).into())
            .await?;
    }
    Ok(())
}
