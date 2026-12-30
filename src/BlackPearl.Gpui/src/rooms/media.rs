//! PeerTransport range protocol. A player's HTTP request is a bounded pipeline
//! of independent SCTP reads. Seeking drops the pipeline and cancels its reads.
mod rate;
mod reader;
mod switch;
use super::cache::{Bytes, Progress, Store, Window};
use super::protocol::{Media, Stream, Wire};
use anyhow::{Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
pub(super) use switch::Switch;
pub(crate) use switch::SwitchLead;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, oneshot, watch},
    task::JoinSet,
    time::{sleep, timeout},
};
use uuid::Uuid;
use webrtc::data_channel::{RTCDataChannel, data_channel_message::DataChannelMessage};

const FRAME: usize = 8192;
pub(super) const CHUNK: usize = 32768;
const WINDOW: usize = 32;
const BUSY: &str = "Too many requests";

#[derive(Clone)]
pub(super) struct Local {
    pub path: String,
    pub media: Media,
    files: HashMap<String, Arc<std::fs::File>>,
    pub subtitles: HashMap<String, String>,
    pub converter: Option<Arc<super::conversion::Converter>>,
}

impl Local {
    pub fn open(path: String, title: String) -> Result<Self> {
        fn reference(path: &Path, title: String) -> Result<(Media, Arc<std::fs::File>)> {
            let file = std::fs::File::open(path)?;
            let meta = file.metadata()?;
            ensure!(
                meta.is_file() && meta.len() > 0,
                "Choose a non-empty video file."
            );
            let extension = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| format!(".{s}"))
                .unwrap_or_default();
            let media = Media {
                id: Uuid::new_v4().simple().to_string(),
                title,
                length: meta.len(),
                extension,
                subtitles: None,
            };
            ensure!(media.valid(), "The file name is too long to share.");
            Ok((media, Arc::new(file)))
        }
        // Conversion runs in its own temporary directory. Resolve inputs
        // before any working-directory change, including bare filenames.
        let path = std::path::absolute(path)?
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow!("Invalid video file name."))?;
        let source = Path::new(&path);
        let (mut media, file) = reference(source, title)?;
        let mut files = HashMap::from([(media.id.clone(), file)]);
        let mut subtitles = Vec::new();
        let mut paths = HashMap::new();
        for sub in crate::library::shareable_subtitles(source) {
            let name = sub
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            if let Ok((asset, file)) = reference(&sub, name)
                && asset.length <= 8_388_608
            {
                paths.insert(asset.id.clone(), sub.to_string_lossy().into_owned());
                files.insert(asset.id.clone(), file);
                subtitles.push(asset);
                if subtitles.len() == 12 {
                    break;
                }
            }
        }
        media.subtitles = Some(subtitles);
        Ok(Self {
            path,
            media,
            files,
            subtitles: paths,
            converter: None,
        })
    }
    pub fn attach(&mut self, path: &Path) -> Result<String> {
        let extension = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        ensure!(
            matches!(extension.as_str(), "srt" | "ass" | "ssa" | "sub"),
            "Choose an SRT, ASS, SSA or SUB subtitle file."
        );
        let path = std::path::absolute(path)?;
        let path = path
            .to_str()
            .ok_or_else(|| anyhow!("Invalid subtitle file name."))?;
        if let Some((id, _)) = self.subtitles.iter().find(|(_, p)| p.as_str() == path) {
            return Ok(id.clone());
        }
        ensure!(
            self.subtitles.len() < 12,
            "This room already has 12 subtitle files."
        );
        let file = std::fs::File::open(path)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && (1..=8_388_608).contains(&metadata.len()),
            "Choose a non-empty subtitle file up to 8 MB."
        );
        let id = Uuid::new_v4().simple().to_string();
        let asset = Media {
            id: id.clone(),
            title: Path::new(path)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            extension: format!(".{extension}"),
            length: metadata.len(),
            subtitles: None,
        };
        ensure!(asset.valid(), "The subtitle name is too long to share.");
        self.media.subtitles.get_or_insert_default().push(asset);
        self.files.insert(id.clone(), Arc::new(file));
        self.subtitles.insert(id.clone(), path.into());
        Ok(id)
    }
    fn read(&self, req: &Read) -> Result<Vec<u8>> {
        let file = self
            .files
            .get(&req.media)
            .ok_or_else(|| anyhow!("Media unavailable"))?;
        let length = file.metadata()?.len();
        ensure!(
            (1..=CHUNK).contains(&req.count)
                && req.offset <= length
                && req.count as u64 <= length - req.offset,
            "Invalid media range"
        );
        let mut bytes = vec![0; req.count];
        let mut n = 0;
        while n < bytes.len() {
            #[cfg(unix)]
            let got = std::os::unix::fs::FileExt::read_at(
                file.as_ref(),
                &mut bytes[n..],
                req.offset + n as u64,
            )?;
            #[cfg(windows)]
            let got = std::os::windows::fs::FileExt::seek_read(
                file.as_ref(),
                &mut bytes[n..],
                req.offset + n as u64,
            )?;
            ensure!(got > 0, "Video changed while streaming");
            n += got;
        }
        Ok(bytes)
    }
}

#[derive(Serialize, Deserialize, Clone)]
struct Read {
    id: String,
    media: String,
    offset: u64,
    count: usize,
    #[serde(default)]
    binary: bool,
}
#[derive(Deserialize)]
struct Reply {
    id: String,
    bytes: Option<String>,
    error: Option<String>,
}

fn frames(id: Uuid, bytes: &[u8]) -> impl Iterator<Item = Vec<u8>> + '_ {
    bytes.chunks(FRAME).enumerate().map(move |(index, data)| {
        let mut frame = Vec::with_capacity(24 + data.len());
        // Guid.TryWriteBytes stores the first three fields as little endian.
        frame.extend(id.to_bytes_le());
        frame.extend(((index * FRAME) as u32).to_le_bytes());
        frame.extend((bytes.len() as u32).to_le_bytes());
        frame.extend(data);
        frame
    })
}

struct Pending {
    bytes: Vec<u8>,
    received: u8,
    result: oneshot::Sender<Result<Vec<u8>>>,
}
impl Pending {
    fn accept(&mut self, frame: &[u8]) -> bool {
        if !(25..=FRAME + 24).contains(&frame.len()) {
            return false;
        }
        let offset = u32::from_le_bytes(frame[16..20].try_into().unwrap()) as usize;
        let total = u32::from_le_bytes(frame[20..24].try_into().unwrap()) as usize;
        if total != self.bytes.len()
            || offset >= total
            || !offset.is_multiple_of(FRAME)
            || frame.len() - 24 != FRAME.min(total - offset)
        {
            return false;
        }
        self.bytes[offset..offset + frame.len() - 24].copy_from_slice(&frame[24..]);
        self.received |= 1 << (offset / FRAME);
        self.received.count_ones() as usize == total.div_ceil(FRAME)
    }
}

pub(super) struct Pipe {
    channel: Arc<RTCDataChannel>,
    local: Mutex<Option<Arc<Local>>>,
    serving: Mutex<HashMap<Uuid, oneshot::Sender<()>>>,
    pending: Mutex<HashMap<Uuid, Pending>>,
    meter: rate::Meter,
    reads: Semaphore,
    disk: Semaphore,
}
struct Cancel<'a>(&'a Pipe, Uuid);
impl Drop for Cancel<'_> {
    fn drop(&mut self) {
        if self.0.pending.lock().unwrap().remove(&self.1).is_some() {
            let channel = self.0.channel.clone();
            let mut msg = Wire::new("cancel-read");
            msg.data = Some(self.1.simple().to_string());
            tokio::spawn(async move {
                if let Ok(text) = msg.encode() {
                    let _ = channel.send_text(text).await;
                }
            });
        }
    }
}
impl Drop for Pipe {
    fn drop(&mut self) {
        if let Some(converter) = self
            .local
            .get_mut()
            .unwrap()
            .as_ref()
            .and_then(|f| f.converter.as_ref())
        {
            converter.viewer(false);
        }
    }
}
impl Pipe {
    pub fn new(channel: Arc<RTCDataChannel>) -> Arc<Self> {
        let pipe = Arc::new(Self {
            channel: channel.clone(),
            local: Mutex::default(),
            serving: Mutex::default(),
            pending: Mutex::default(),
            meter: Default::default(),
            reads: Semaphore::new(WINDOW),
            disk: Semaphore::new(4),
        });
        let weak = Arc::downgrade(&pipe);
        channel.on_message(Box::new(move |message| {
            if let Some(pipe) = weak.upgrade() {
                pipe.receive(message);
            }
            Box::pin(async {})
        }));
        pipe
    }
    pub fn share(&self, file: Option<Arc<Local>>) {
        let mut slot = self.local.lock().unwrap();
        if slot.as_ref().map(|s| &s.media.id) != file.as_ref().map(|s| &s.media.id) {
            self.serving.lock().unwrap().clear();
        }
        let prior = slot.as_ref().and_then(|f| f.converter.as_ref());
        let next = file.as_ref().and_then(|f| f.converter.as_ref());
        if prior.map(|c| &c.stream.id) != next.map(|c| &c.stream.id) {
            if let Some(c) = prior {
                c.viewer(false);
            }
            if let Some(c) = next {
                c.viewer(true);
            }
        }
        *slot = file;
    }
    pub fn close(&self) {
        self.share(None);
        self.pending.lock().unwrap().clear();
        self.reads.close();
    }
    fn receive(self: &Arc<Self>, msg: DataChannelMessage) {
        let bytes = msg.data.as_ref();
        if !msg.is_string {
            if !(25..=FRAME + 24).contains(&bytes.len()) {
                return;
            }
            let id = Uuid::from_bytes_le(bytes[..16].try_into().unwrap());
            let mut pending = self.pending.lock().unwrap();
            if pending.get_mut(&id).is_some_and(|p| p.accept(bytes))
                && let Some(p) = pending.remove(&id)
            {
                let _ = p.result.send(Ok(p.bytes));
            }
            return;
        }
        if bytes.len() > 65536 {
            return;
        }
        let Ok(msg) = serde_json::from_slice::<Wire>(bytes) else {
            return;
        };
        match msg.kind.as_str() {
            "bytes" => {
                if let Ok(reply) = msg.read::<Reply>()
                    && let Ok(id) = Uuid::parse_str(&reply.id)
                    && let Some(p) = self.pending.lock().unwrap().remove(&id)
                {
                    let result = match reply.error.as_deref() {
                        Some(BUSY) => Err(anyhow!(BUSY)),
                        Some(_) => Err(anyhow!("Media unavailable")),
                        None => STANDARD
                            .decode(reply.bytes.unwrap_or_default())
                            .map_err(Into::into),
                    };
                    let _ = p.result.send(result);
                }
            }
            "cancel-read" => {
                if let Ok(id) = Uuid::parse_str(msg.data.as_deref().unwrap_or("")) {
                    self.serving.lock().unwrap().remove(&id);
                }
            }
            "read" => {
                let Ok(req) = msg.read::<Read>() else { return };
                if req.id.len() != 32 || !(1..=CHUNK).contains(&req.count) {
                    return;
                }
                let Ok(id) = Uuid::parse_str(&req.id) else {
                    return;
                };
                let (cancel, canceled) = oneshot::channel();
                let mut serving = self.serving.lock().unwrap();
                if serving.contains_key(&id) {
                    return;
                }
                if serving.len() >= WINDOW * 4 {
                    // Bound outstanding error replies as well as outstanding file work.
                    if serving.len() < WINDOW * 5 {
                        serving.insert(id, cancel);
                        let pipe = self.clone();
                        tokio::spawn(async move {
                            pipe.reply(&req.id, None, Some(BUSY)).await;
                            pipe.serving.lock().unwrap().remove(&id);
                        });
                    }
                    return;
                }
                serving.insert(id, cancel);
                drop(serving);
                let pipe = self.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        biased;
                        _=canceled=>return,
                        result=pipe.serve(&req,id)=>if result.is_err(){pipe.reply(&req.id,None,Some("Media unavailable or not authorized")).await;}
                    }
                    pipe.serving.lock().unwrap().remove(&id);
                });
            }
            _ => {}
        }
    }
    async fn reply(&self, id: &str, bytes: Option<String>, error: Option<&str>) {
        let wire = Wire::new("bytes").with(&json!({"id":id,"bytes":bytes,"error":error}));
        if let Ok(text) = wire.encode() {
            let _ = self.channel.send_text(text).await;
        }
    }
    async fn serve(&self, req: &Read, id: Uuid) -> Result<()> {
        let _permit = self.disk.acquire().await?;
        let file = self
            .local
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow!("Media unavailable"))?;
        let data = if req.media.starts_with("stream/") {
            let converter = file
                .converter
                .as_ref()
                .ok_or_else(|| anyhow!("Stream unavailable"))?;
            let read = converter.read(&req.media, req.offset, req.count);
            match timeout(Duration::from_secs(5), read).await {
                Ok(data) => data?,
                Err(_) => {
                    self.reply(&req.id, None, Some(BUSY)).await;
                    return Ok(());
                }
            }
        } else {
            let read = req.clone();
            tokio::task::spawn_blocking(move || file.read(&read)).await??
        };
        if req.binary {
            for frame in frames(id, &data) {
                while self.channel.buffered_amount().await > CHUNK * WINDOW {
                    sleep(Duration::from_millis(4)).await;
                }
                self.channel.send(&frame.into()).await?;
            }
        } else {
            self.reply(&req.id, Some(STANDARD.encode(data)), None).await;
        }
        Ok(())
    }
    pub fn receive_rate(&self, max_age: Duration) -> Option<i64> {
        self.meter.rate(max_age)
    }
    async fn request(&self, media: &str, offset: u64, count: usize) -> Result<Vec<u8>> {
        let _permit = self.reads.acquire().await?;
        let mut transfer = self.meter.started();
        let id = Uuid::new_v4();
        let req = Read {
            id: id.simple().to_string(),
            media: media.to_owned(),
            offset,
            count,
            binary: true,
        };
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(
            id,
            Pending {
                bytes: vec![0; count],
                received: 0,
                result: tx,
            },
        );
        let _cancel = Cancel(self, id);
        self.channel
            .send_text(Wire::new("read").with(&req).encode()?)
            .await?;
        let bytes = timeout(Duration::from_secs(25), rx).await???;
        ensure!(bytes.len() == count, "Incomplete video read");
        transfer.bytes = bytes.len();
        Ok(bytes)
    }
}

type Link = Option<Arc<Pipe>>;
pub(super) struct Bridge {
    resources: Arc<Resources>,
    pub source: String,
    pub pipe: watch::Sender<Link>,
    pub assets: watch::Sender<Vec<Media>>,
    pub base: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Bridge {
    pub fn ready(&self) -> bool {
        self.resources
            .progress
            .window(self.resources.media.length)
            .0
    }
    pub fn progress(&self) -> Arc<Progress> {
        self.resources.progress.clone()
    }
    pub fn converted(&self) -> bool {
        self.resources.stream.is_some()
    }
    pub fn matches(&self, media: &Media, stream: Option<&Stream>) -> bool {
        self.resources.media.id == media.id && self.resources.stream.as_ref() == stream
    }
    pub async fn new(
        media: Media,
        stream: Option<Stream>,
        pipe: watch::Sender<Link>,
        store: Arc<Store>,
    ) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let root = format!("/{}/", Uuid::new_v4().simple());
        let base = format!("http://{}{root}", listener.local_addr()?);
        let path = if stream.is_some() {
            "video.m3u8".to_owned()
        } else {
            format!("video.{}", extension(&media))
        };
        let source = format!("{base}{path}");
        let (assets, subtitles) = watch::channel(media.subtitles.clone().unwrap_or_default());
        let rx = pipe.subscribe();
        let resources = Arc::new(Resources {
            root,
            path,
            media,
            stream,
            subtitles,
            store,
            progress: Default::default(),
            pipe: rx.clone(),
            reader: Default::default(),
        });
        let serving = resources.clone();
        let task = tokio::spawn(async move {
            let mut players = JoinSet::new();
            players.spawn(serving.clone().prefetch());
            loop {
                tokio::select! {
                    stream=listener.accept()=>{
                        let Ok((socket,_))=stream else{break};
                        if players.len()<=12{players.spawn(serve_http(socket,serving.clone(),rx.clone()));}
                    }
                    _=players.join_next(), if !players.is_empty()=>{}
                }
            }
        });
        Ok(Self {
            resources,
            source,
            pipe,
            assets,
            base,
            task,
        })
    }
    pub fn subtitle_url(&self, index: usize, media: &Media) -> String {
        format!("{}sub-{index}.{}", self.base, extension(media))
    }
}
fn extension(media: &Media) -> &str {
    let ext = media.extension.trim_start_matches('.');
    if ext.bytes().all(|b| b.is_ascii_alphanumeric()) && !ext.is_empty() {
        ext
    } else {
        "bin"
    }
}

struct Resources {
    root: String,
    path: String,
    media: Media,
    stream: Option<Stream>,
    subtitles: watch::Receiver<Vec<Media>>,
    store: Arc<Store>,
    progress: Arc<Progress>,
    pipe: watch::Receiver<Link>,
    reader: reader::Reader,
}

fn playlist(stream: &Stream) -> Vec<u8> {
    use std::fmt::Write;
    let mut list = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-TARGETDURATION:{}\n#EXT-X-MEDIA-SEQUENCE:0\n",
        stream.segment_ms.div_ceil(1000)
    );
    for n in 0..stream.segments {
        let duration = (stream.duration_ms - n * stream.segment_ms).min(stream.segment_ms);
        let _ = writeln!(
            list,
            "#EXTINF:{}.{:03},\n{n}.ts",
            duration / 1000,
            duration % 1000
        );
    }
    list.push_str("#EXT-X-ENDLIST\n");
    list.into_bytes()
}

fn range(value: &str, length: u64) -> Option<(u64, u64)> {
    let (start, end) = value.trim().strip_prefix("bytes=")?.split_once('-')?;
    if start.is_empty() {
        let suffix = end.parse::<u64>().ok()?;
        return (suffix > 0).then_some((length.saturating_sub(suffix), length));
    }
    let start = start.parse::<u64>().ok()?;
    let end = if end.is_empty() {
        length
    } else {
        end.parse::<u64>().ok()?.saturating_add(1).min(length)
    };
    (start < end).then_some((start, end))
}

async fn read_remote(
    mut rx: watch::Receiver<Link>,
    media: &str,
    offset: u64,
    count: usize,
) -> Result<Vec<u8>> {
    timeout(Duration::from_secs(45), async move {
        let mut busy = 0;
        loop {
            let pipe = rx.borrow_and_update().clone();
            let Some(pipe) = pipe else {
                rx.changed().await?;
                continue;
            };
            let result = tokio::select! {
                _=rx.changed()=>continue,
                data=pipe.request(media,offset,count)=>data,
            };
            match result {
                Ok(bytes) => return Ok(bytes),
                Err(e) if e.to_string() == BUSY && busy < 40 => {
                    busy += 1;
                    sleep(Duration::from_millis((busy * 25).min(500))).await;
                }
                Err(_) if pipe.reads.is_closed() => rx.changed().await?,
                Err(e) => return Err(e),
            }
        }
    })
    .await?
}

async fn serve_http(
    mut socket: TcpStream,
    resources: Arc<Resources>,
    pipe: watch::Receiver<Link>,
) -> Result<()> {
    let mut input = Vec::new();
    timeout(Duration::from_secs(5), async {
        let mut buf = [0; 1024];
        while !input.windows(4).any(|s| s == b"\r\n\r\n") {
            let n = socket.read(&mut buf).await?;
            ensure!(n > 0 && input.len() + n <= 16384, "Invalid HTTP header");
            input.extend_from_slice(&buf[..n]);
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let mut lines = std::str::from_utf8(&input)?.lines();
    let mut request = lines.next().unwrap_or("").split_ascii_whitespace();
    let method = request.next().unwrap_or("");
    let path = request
        .next()
        .and_then(|path| path.strip_prefix(&resources.root));
    let sub = path.and_then(|path| {
        resources
            .subtitles
            .borrow()
            .iter()
            .enumerate()
            .find(|(i, m)| path == format!("sub-{i}.{}", extension(m)))
            .map(|(_, m)| m.clone())
    });
    let piece = path
        .and_then(|p| p.strip_suffix(".ts"))
        .and_then(|n| n.parse::<u64>().ok())
        .zip(resources.stream.as_ref())
        .filter(|(index, s)| *index < s.segments);
    if !matches!(method, "HEAD" | "GET")
        || (path != Some(&resources.path) && sub.is_none() && piece.is_none())
    {
        socket
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await?;
        return Ok(());
    }
    let header = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case("range"));
    let media = sub.as_ref().unwrap_or(&resources.media);
    let mut body = None;
    let mut byte = [0u8];
    let (id, length, ext) = if let Some((index, _)) = piece {
        let length = if method == "HEAD" {
            resources.size(index).await?
        } else {
            resources.request(index);
            let segment = tokio::select! {
                result=resources.unit(index,true)=>result?,
                _=socket.read(&mut byte)=>return Ok(()),
            };
            let length = segment.len() as u64;
            body = Some(segment);
            length
        };
        (String::new(), length, ".ts")
    } else if let Some(stream) = &resources.stream
        && sub.is_none()
    {
        let data = playlist(stream);
        let length = data.len() as u64;
        body = Some(Arc::new(data));
        (String::new(), length, ".m3u8")
    } else {
        (media.id.clone(), media.length, media.extension.as_str())
    };
    let (start, end, status) = if let Some((_, value)) = header {
        let Some((start, end)) = range(value, length) else {
            socket.write_all(format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{length}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await?;
            return Ok(());
        };
        (
            start,
            end,
            format!(
                "206 Partial Content\r\nContent-Range: bytes {start}-{}/{length}",
                end - 1
            ),
        )
    } else {
        (0, length, "200 OK".into())
    };
    let mime = match ext.to_ascii_lowercase().as_str() {
        ".m3u8" => "application/vnd.apple.mpegurl",
        ".ts" => "video/mp2t",
        ".srt" => "application/x-subrip",
        ".mp4" | ".m4v" => "video/mp4",
        ".mkv" => "video/x-matroska",
        ".webm" => "video/webm",
        ".avi" => "video/x-msvideo",
        ".flac" => "audio/flac",
        ".mp3" => "audio/mpeg",
        ".m4a" | ".m4b" => "audio/mp4",
        ".wav" => "audio/wav",
        ".ogg" | ".oga" | ".opus" => "audio/ogg",
        ".aac" => "audio/aac",
        _ => "application/octet-stream",
    };
    socket.write_all(format!("HTTP/1.1 {status}\r\nAccept-Ranges: bytes\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",end-start).as_bytes()).await?;
    if method == "HEAD" {
        return Ok(());
    }
    if let Some(body) = body {
        socket
            .write_all(&body[start as usize..end as usize])
            .await?;
        return Ok(());
    }
    // Only the movie participates in read-ahead. Sidecars are separate
    // media resources and must never share the video's byte offsets.
    let cached = sub.is_none();
    if cached {
        resources.request(start);
    }
    let first = start / CHUNK as u64;
    let last = end.div_ceil(CHUNK as u64);
    let mut reads = stream::iter((first..last).map(|index| {
        let resources = resources.clone();
        let link = pipe.clone();
        let id = &id;
        async move {
            let offset = index * CHUNK as u64;
            let bytes = if cached {
                resources.unit(index, true).await?
            } else {
                Arc::new(
                    read_remote(
                        link,
                        id,
                        offset,
                        (length - offset).min(CHUNK as u64) as usize,
                    )
                    .await?,
                )
            };
            let from = start.saturating_sub(offset) as usize;
            let to = (end - offset).min(bytes.len() as u64) as usize;
            Ok::<_, anyhow::Error>((bytes, from..to, offset + to as u64))
        }
    }))
    .buffered(WINDOW);
    loop {
        tokio::select! {
            result=reads.next()=>match result{
                Some(data)=>{
                    let (bytes, range, position)=data?;
                    timeout(Duration::from_secs(30),socket.write_all(&bytes[range])).await??;
                    if cached && position-start >= (CHUNK*WINDOW) as u64 {
                        resources.played(position);
                    }
                },
                None=>break,
            },
            _=socket.read(&mut byte)=>break,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dotnet_frames_can_arrive_out_of_order() {
        let id = Uuid::parse_str("00112233-4455-6677-8899-aabbccddeeff").unwrap();
        let data: Vec<_> = (0..18000).map(|n| (n % 251) as u8).collect();
        let frames: Vec<_> = frames(id, &data).collect();
        assert_eq!(
            &frames[0][..16],
            &[
                0x33, 0x22, 0x11, 0x00, 0x55, 0x44, 0x77, 0x66, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
                0xee, 0xff
            ]
        );
        let mut p = Pending {
            bytes: vec![0; data.len()],
            received: 0,
            result: oneshot::channel().0,
        };
        let mut bad = frames[0].clone();
        bad[16] = 1;
        assert!(!p.accept(&bad));
        assert!(!p.accept(&frames[2]));
        assert!(!p.accept(&frames[2]));
        assert!(!p.accept(&frames[0]));
        assert!(p.accept(&frames[1]));
        assert_eq!(data, p.bytes);
    }
    #[test]
    fn range_bounds() {
        for (header, expected) in [
            ("bytes=4-9", Some((4, 10))),
            ("bytes=-2", Some((8, 10))),
            ("bytes=0-500", Some((0, 10))),
            ("bytes=7-", Some((7, 10))),
            ("bytes=10-", None),
            ("bytes=8-2", None),
            ("bytes=0-2,6-9", None),
        ] {
            assert_eq!(range(header, 10), expected);
        }
    }
    #[test]
    fn room_auto_shares_text_sidecars_but_sub_requires_an_explicit_choice() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let video = dir.path().join("Film.mkv");
        std::fs::write(&video, b"video")?;
        std::fs::write(video.with_extension("idx"), b"# VobSub index file")?;
        std::fs::write(video.with_extension("sub"), [0, 0, 1, 0xba])?;
        let text_sub = video.with_extension("en.SUB");
        std::fs::write(&text_sub, b"{1}{32}Hello")?;
        let open = || Local::open(video.to_string_lossy().into_owned(), "Film".into());
        let local = open()?;
        assert!(local.subtitles.is_empty());
        assert!(local.media.subtitles.unwrap().is_empty());
        assert_eq!(local.files.len(), 1);
        for ext in ["srt", "fr.ASS", "de.ssa"] {
            std::fs::write(video.with_extension(ext), b"text")?;
        }
        let mut local = open()?;
        assert_eq!(local.subtitles.len(), 3);
        assert_eq!(local.media.subtitles.as_ref().unwrap().len(), 3);
        let id = local.attach(&text_sub)?;
        assert_eq!(local.attach(&text_sub)?, id);
        assert_eq!(local.subtitles.len(), 4);
        assert_eq!(local.media.subtitles.as_ref().unwrap().len(), 4);
        assert!(local.files.contains_key(&id));
        Ok(())
    }

    #[test]
    fn subtitle_pack_shares_only_the_selected_episode_within_room_limits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        for folder in ["Subs/Harbor.1", "Subs/Harbor.10"] {
            std::fs::create_dir_all(root.join(folder))?;
        }
        for file in [
            "Harbor.1.mkv",
            "Harbor.10.mkv",
            "Harbor.10.fr.srt",
            "Subs/Harbor.10/2_French.srt",
            "Subs/Harbor.1/index.sub",
            "Subs/Harbor.1/notes.txt",
            "Subs/English.srt",
        ] {
            std::fs::write(root.join(file), "data")?;
        }
        for number in 2..=18 {
            std::fs::write(
                root.join(format!("Subs/Harbor.1/{number}_English.srt")),
                "data",
            )?;
        }
        let local = Local::open(
            root.join("Harbor.1.mkv").display().to_string(),
            "Episode".into(),
        )?;
        let assets = local.media.subtitles.unwrap();
        assert_eq!(assets.len(), 12);
        for (i, asset) in assets.iter().enumerate() {
            assert_eq!(asset.title, format!("{}_English.srt", i + 2));
            assert_eq!(
                Path::new(&local.subtitles[&asset.id]),
                root.join("Subs/Harbor.1").join(&asset.title)
            );
        }
        Ok(())
    }

    #[test]
    fn only_selected_video_and_matching_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        for file in ["Video.mkv", "Video.en.srt", "Other.srt"] {
            std::fs::write(dir.path().join(file), b"1234").unwrap();
        }
        let local = Local::open(
            dir.path().join("Video.mkv").to_string_lossy().into_owned(),
            "Video".into(),
        )
        .unwrap();
        assert_eq!(local.media.subtitles.as_ref().unwrap().len(), 1);
        let asset = &local.media.subtitles.as_ref().unwrap()[0];
        assert_eq!(
            local.subtitles[&asset.id],
            dir.path().join("Video.en.srt").to_str().unwrap()
        );
        let mut request = Read {
            id: "r".into(),
            media: "Other.srt".into(),
            count: 2,
            offset: 0,
            binary: true,
        };
        assert!(local.read(&request).is_err());
        request.media = local.media.id.clone();
        request.offset = 2;
        assert_eq!(local.read(&request).unwrap(), b"34");
        request.offset = u64::MAX;
        assert!(local.read(&request).is_err());
    }
}
