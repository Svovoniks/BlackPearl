//! A converted offer uses the same stream/<id>/<index>[/size] resources
//! as the desktop client. One encoder per offer gives viewer reads priority
//! over a bounded five-minute window of speculative work.
use super::{
    media::Local,
    protocol::{MAX_TIME, Media, Stream, Track, Tracks},
};
use anyhow::{Result, anyhow, bail, ensure};
use regex::Regex;
use std::{
    collections::VecDeque,
    fs,
    io::{Read, Seek},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

const SEGMENT: u64 = 4000;
const PRESETS: [(&str, u32, u32, u32); 3] = [
    ("1080p", 1080, 5000, 3200),
    ("720p", 720, 2800, 1900),
    ("480p", 480, 1400, 1000),
];

pub(super) fn ffmpeg() -> Result<PathBuf> {
    crate::media_tools::location("ffmpeg").ok_or_else(|| anyhow!("FFmpeg is unavailable."))
}
fn command(path: &Path) -> Command {
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args(["-hide_banner", "-nostdin", "-y"]);
    cmd
}
fn run(cmd: &mut Command, cancel: &AtomicBool, limit: u64) -> Result<bool> {
    run_until(cmd, || cancel.load(Ordering::Acquire), limit)
}
fn run_until(cmd: &mut Command, stopped: impl Fn() -> bool, limit: u64) -> Result<bool> {
    ensure!(!stopped(), "Conversion stopped.");
    let mut child = cmd
        .spawn()
        .map_err(|_| anyhow!("FFmpeg could not start."))?;
    let start = Instant::now();
    loop {
        if let Some(result) = child.try_wait()? {
            return Ok(result.success());
        }
        if start.elapsed().as_secs() >= limit || stopped() {
            let _ = child.kill();
            let _ = child.wait();
            bail!("The converter did not finish in time.");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Probe {
    format: String,
    origin: f64,
    duration: u64,
    width: u32,
    height: u32,
    hdr: bool,
    audio: usize,
    images: Vec<bool>,
    fonts: Vec<u32>,
}
impl Probe {
    fn parse(text: &str) -> Result<Self> {
        let duration = Regex::new(r"Duration: (\d+):(\d\d):(\d\d(?:\.\d+)?)")?
            .captures(text)
            .ok_or_else(|| anyhow!("FFmpeg could not read the video length."))?;
        let duration = ((duration[1].parse::<f64>()? * 3600.
            + duration[2].parse::<f64>()? * 60.
            + duration[3].parse::<f64>()?)
            * 1000.)
            .round() as u64;
        ensure!(
            (1..=MAX_TIME as u64).contains(&duration),
            "Unsupported video length."
        );
        let size = Regex::new(r"[, ](\d{2,5})x(\d{2,5})(?:[, \[]|$)")?;
        let mut p = Self {
            format: text
                .lines()
                .find_map(|l| {
                    l.trim()
                        .strip_prefix("Input #0, ")?
                        .split_once(',')
                        .map(|v| v.0.to_string())
                })
                .unwrap_or_default(),
            origin: text
                .lines()
                .find_map(|l| {
                    l.trim()
                        .strip_prefix("Duration: ")?
                        .split_once("start: ")?
                        .1
                        .split(',')
                        .next()?
                        .trim()
                        .parse()
                        .ok()
                })
                .unwrap_or_default(),
            duration,
            width: 0,
            height: 0,
            hdr: false,
            audio: 0,
            images: vec![],
            fonts: vec![],
        };
        for line in text.lines().filter(|l| l.trim().starts_with("Stream #0:")) {
            if line.contains(": Video: ")
                && !line.contains("(attached pic)")
                && p.height == 0
                && let Some(s) = size.captures(line)
            {
                p.width = s[1].parse()?;
                p.height = s[2].parse()?;
                p.hdr = line.contains("smpte2084") || line.contains("arib-std-b67");
            } else if line.contains(": Audio: ") {
                p.audio += 1;
            } else if let Some((_, codec)) = line.split_once(": Subtitle: ") {
                p.images.push(
                    codec
                        .split_ascii_whitespace()
                        .next()
                        .is_some_and(crate::media_tools::image_subtitle),
                );
            } else if (line.contains(": Attachment: ttf") || line.contains(": Attachment: otf"))
                && let Some(index) = line
                    .split("#0:")
                    .nth(1)
                    .and_then(|v| v.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok())
                && p.fonts.len() < 64
            {
                p.fonts.push(index);
            }
        }
        ensure!(
            p.height >= 144 && p.width > 0,
            "No convertible picture was found."
        );
        Ok(p)
    }
    fn read(tool: &Path, path: &str, cancel: &AtomicBool) -> Result<Self> {
        let mut file = tempfile::tempfile()?;
        // The probe deliberately supplies no output, so FFmpeg reports an
        // error after describing the input. Its exit code is immaterial.
        run(
            command(tool).stderr(file.try_clone()?).args([
                "-protocol_whitelist",
                "file,pipe",
                "-i",
                path,
            ]),
            cancel,
            30,
        )?;
        file.rewind()?;
        let mut data = Vec::new();
        file.take(2 * 1024 * 1024).read_to_end(&mut data)?;
        Self::parse(&String::from_utf8_lossy(&data))
    }
    fn class(&self) -> u32 {
        self.height.max((self.width * 9 + 8) / 16)
    }
    fn plan(&self, media: &Media, choice: &str, hevc: bool) -> Option<Stream> {
        let height = PRESETS.iter().find(|q| q.0 == choice)?.1;
        let (quality, target, h264, hevc_rate) = PRESETS
            .into_iter()
            .find(|q| q.1 <= height && q.1 - 8 <= self.class().max(480))?;
        let video_kbps = if hevc { hevc_rate } else { h264 };
        if media.length.saturating_mul(8) / self.duration <= u64::from(video_kbps + 160) {
            return None;
        }
        let height = ((self.height as f64 * target as f64 / self.class().max(target) as f64)
            .round_ties_even() as u32)
            .min(self.height)
            / 2
            * 2;
        let stream = Stream {
            id: Uuid::new_v4().simple().to_string(),
            media_id: media.id.clone(),
            quality: quality.into(),
            height,
            video_kbps,
            duration_ms: self.duration,
            segment_ms: SEGMENT,
            segments: self.duration.div_ceil(SEGMENT),
            preparing: false,
        };
        stream.valid(media).then_some(stream)
    }
}

fn encoder(tool: &Path, cancel: &AtomicBool) -> Result<&'static str> {
    let h264 =
        crate::profile::setting("STREAM_CODEC").is_some_and(|s| s.eq_ignore_ascii_case("h264"));
    for codec in [
        "hevc_nvenc",
        "hevc_qsv",
        "hevc_amf",
        "h264_nvenc",
        "h264_qsv",
        "h264_amf",
        "libx264",
        "h264_mf",
    ] {
        if h264 && codec.starts_with("hevc") {
            continue;
        }
        if run(
            command(tool).args([
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=24,format=yuv420p",
                "-frames:v",
                "2",
                "-c:v",
                codec,
                "-b:v",
                "1900k",
                "-f",
                "null",
                "-",
            ]),
            cancel,
            8,
        )? {
            return Ok(codec);
        }
    }
    bail!("This copy of FFmpeg has no working video encoder.")
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Selection {
    media: String,
    quality: &'static str,
    audio: Option<i32>,
    subtitles: Option<Track>,
}
impl Selection {
    pub fn new(file: &Local, quality: &'static str, tracks: Option<&Tracks>) -> Self {
        let quality = if file.media.audio_only() {
            "original"
        } else {
            quality
        };
        let tracks = tracks.filter(|_| quality != "original");
        Self {
            media: file.media.id.clone(),
            quality,
            audio: tracks.and_then(|t| t.audio.as_ref()).map(|t| t.index),
            subtitles: tracks.and_then(|t| t.subtitles.clone()),
        }
    }
    pub fn preparing(&self) -> Option<Stream> {
        (self.quality != "original").then(|| Stream {
            id: "preparing".into(),
            media_id: self.media.clone(),
            quality: self.quality.into(),
            height: 0,
            video_kbps: 0,
            duration_ms: 0,
            segment_ms: 0,
            segments: 0,
            preparing: true,
        })
    }
}
pub(super) struct Prepared {
    pub class: u32,
    pub offer: Option<Arc<Converter>>,
    pub notice: Option<String>,
    pub failed: bool,
}
pub(super) struct Job {
    pub selection: Selection,
    cancel: Arc<AtomicBool>,
    pub task: Option<tokio::task::JoinHandle<Prepared>>,
}
impl Drop for Job {
    fn drop(&mut self) {
        // Once published, a converter can still be serving viewers while
        // its replacement starts. Pipe::share stops it at the last detach.
        if let Some(task) = self.task.take() {
            self.cancel.store(true, Ordering::Release);
            task.abort();
        }
    }
}
impl Job {
    pub fn start(selection: Selection, file: Arc<Local>) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let wanted = selection.clone();
        let task = tokio::spawn(async move {
            if wanted.quality != "original" {
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            tokio::task::spawn_blocking(move || {
                let mut prepared = Prepared {
                    class: u32::MAX,
                    offer: None,
                    notice: None,
                    failed: false,
                };
                if let Err(e) = prepared.prepare(&file, &wanted, flag)
                    && wanted.quality != "original"
                {
                    prepared.failed = true;
                    prepared.notice = Some(format!("{e} Streaming the original file."));
                }
                prepared
            })
            .await
            .unwrap_or(Prepared {
                class: u32::MAX,
                offer: None,
                failed: true,
                notice: Some("Could not prepare the video. Streaming the original file.".into()),
            })
        });
        Self {
            selection,
            cancel,
            task: Some(task),
        }
    }
}

impl Prepared {
    fn prepare(&mut self, file: &Local, wanted: &Selection, cancel: Arc<AtomicBool>) -> Result<()> {
        let tool = ffmpeg()?;
        let probe = Probe::read(&tool, &file.path, &cancel)?;
        self.class = probe.class();
        if wanted.quality == "original" {
            return Ok(());
        }
        let codec = encoder(&tool, &cancel)?;
        let Some(stream) = probe.plan(&file.media, wanted.quality, codec.starts_with("hevc"))
        else {
            self.notice = Some(
                "The original file already takes less bandwidth. Streaming it as it is.".into(),
            );
            return Ok(());
        };
        let dir = tempfile::Builder::new().prefix("bp-stream-").tempdir()?;
        use crate::media_tools::DrawSubtitle;
        let mut subtitle = None;
        if let Some(track) = &wanted.subtitles
            && track.index >= 0
        {
            let index = track.index as usize;
            if track.asset_id.is_none() && probe.images.get(index) == Some(&true) {
                subtitle = Some(DrawSubtitle::Image(index));
            } else {
                // Use constant filter filenames. User paths only occur as
                // input arguments, never inside FFmpeg's filter language.
                let mut sub = command(&tool);
                sub.current_dir(dir.path())
                    .args(["-protocol_whitelist", "file,pipe", "-copyts"]);
                if let Some(id) = &track.asset_id {
                    sub.arg("-i")
                        .arg(
                            file.subtitles
                                .get(id)
                                .ok_or_else(|| anyhow!("Subtitle file unavailable."))?,
                        )
                        .args(["-map", "0:s:0"]);
                } else {
                    ensure!(index < probe.images.len(), "Subtitle track unavailable.");
                    sub.args(["-i", &file.path, "-map", &format!("0:s:{index}")]);
                }
                ensure!(
                    run(
                        sub.args(["-c:s", "ass", "-f", "ass", "subtitle.ass"]),
                        &cancel,
                        120
                    )?,
                    "Could not convert the selected subtitles."
                );
                subtitle = Some(DrawSubtitle::Text {
                    fonts: !probe.fonts.is_empty(),
                });
                if !probe.fonts.is_empty() {
                    let fonts = dir.path().join("fonts");
                    fs::create_dir(&fonts)?;
                    let mut fonts_cmd = command(&tool);
                    fonts_cmd.current_dir(&fonts);
                    for i in probe.fonts {
                        fonts_cmd.args([format!("-dump_attachment:{i}"), format!("font{i}")]);
                    }
                    run(
                        fonts_cmd.args(["-protocol_whitelist", "file,pipe", "-i", &file.path]),
                        &cancel,
                        30,
                    )?;
                }
            }
        }
        let input = crate::media_tools::SegmentInput::new(
            &probe.format,
            probe.origin,
            matches!(subtitle, Some(DrawSubtitle::Image(_))),
        );
        let graph = crate::media_tools::video_filter(
            None,
            probe.height,
            stream.height,
            probe.hdr,
            subtitle,
        );
        let audio = usize::try_from(wanted.audio.unwrap_or(0))
            .ok()
            .filter(|_| probe.audio > 0)
            .map(|i| i.min(probe.audio - 1));
        self.offer = Some(Arc::new(Converter {
            stream,
            tool,
            dir,
            graph,
            input,
            audio,
            path: file.path.clone(),
            cache: Mutex::new(Cache::new(codec)),
            cancel,
            failed: AtomicBool::new(false),
        }));
        Ok(())
    }
}

const AHEAD: u64 = 75;
const NEAR: u64 = 10;
const MAX_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PIECE: u64 = 256 * 1024 * 1024;

struct Piece {
    path: tempfile::TempPath,
    length: u64,
}

type Waiting = (u64, tokio::sync::oneshot::Sender<Arc<Piece>>);
struct Cache {
    pieces: VecDeque<(u64, Arc<Piece>)>,
    bytes: u64,
    codec: &'static str,
    viewers: usize,
    waiting: VecDeque<Waiting>,
    active: Option<(u64, Arc<AtomicBool>)>,
    ahead: std::ops::Range<u64>,
    anchor: u64,
    running: bool,
}

impl Cache {
    fn new(codec: &'static str) -> Self {
        Self {
            pieces: VecDeque::new(),
            bytes: 0,
            codec,
            viewers: 0,
            waiting: VecDeque::new(),
            active: None,
            ahead: 0..0,
            anchor: 0,
            running: false,
        }
    }
    fn get(&self, index: u64) -> Option<Arc<Piece>> {
        self.pieces
            .iter()
            .find(|(i, _)| *i == index)
            .map(|(_, p)| p.clone())
    }
    fn demand(&mut self, index: u64, count: u64) {
        self.waiting.retain(|(_, tx)| !tx.is_closed());
        let end = (index + AHEAD + 1).min(count);
        if self.ahead.end == 0 || self.anchor.abs_diff(index) > NEAR {
            self.ahead = index + 1..end;
            self.anchor = index;
        } else {
            self.ahead.end = self.ahead.end.max(end);
            self.anchor = self.anchor.max(index);
        }
        // Interrupt a speculative encode when a viewer seeks outside the
        // nearby pieces. An actual viewer waiting on it keeps its turn.
        if let Some((current, stop)) = &self.active
            && (index < *current || index > *current + NEAR)
            && !self
                .waiting
                .iter()
                .any(|(n, tx)| n == current && !tx.is_closed())
            && self.get(index).is_none()
        {
            stop.store(true, Ordering::Release);
        }
    }
    fn next(&mut self) -> Option<u64> {
        self.waiting.retain(|(_, tx)| !tx.is_closed());
        if let Some((index, _)) = self.waiting.front() {
            return Some(*index);
        }
        while let Some(index) = self.ahead.next() {
            if self.get(index).is_none() {
                return Some(index);
            }
        }
        None
    }
    fn publish(&mut self, index: u64, piece: Arc<Piece>) {
        self.bytes += piece.length;
        self.pieces.push_back((index, piece.clone()));
        // Keep the five-minute window plus a small history for interleaved
        // range reads. In-flight readers own a lease even after eviction.
        while self.pieces.len() > AHEAD as usize + 12 || self.bytes > MAX_BYTES {
            let (_, old) = self.pieces.pop_front().unwrap();
            self.bytes -= old.length;
        }
        let mut remaining = VecDeque::new();
        for (wanted, tx) in self.waiting.drain(..) {
            if wanted == index {
                let _ = tx.send(piece.clone());
            } else if !tx.is_closed() {
                remaining.push_back((wanted, tx));
            }
        }
        self.waiting = remaining;
    }
}

pub(super) struct Converter {
    pub stream: Stream,
    tool: PathBuf,
    path: String,
    dir: tempfile::TempDir,
    graph: String,
    input: crate::media_tools::SegmentInput,
    audio: Option<usize>,
    cache: Mutex<Cache>,
    cancel: Arc<AtomicBool>,
    failed: AtomicBool,
}
impl Converter {
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }
    pub fn viewer(&self, joined: bool) {
        let mut cache = self.cache.lock().unwrap();
        if joined {
            cache.viewers += 1;
        } else {
            cache.viewers = cache.viewers.saturating_sub(1);
            if cache.viewers == 0 {
                cache.ahead = 0..0;
                cache.waiting.clear();
                if let Some((_, stop)) = &cache.active {
                    stop.store(true, Ordering::Release);
                }
            }
        }
    }
    fn encode(&self, index: u64, codec: &str, stop: &AtomicBool) -> Result<Piece> {
        let start = index * self.stream.segment_ms;
        let target = self.stream.video_kbps;
        let mut cmd = command(&self.tool);
        cmd.current_dir(self.dir.path()).args([
            "-loglevel",
            "error",
            "-threads",
            "2",
            "-filter_complex_threads",
            "2",
            "-protocol_whitelist",
            "file,pipe",
        ]);
        self.input.append(
            &mut cmd,
            Path::new(&self.path),
            &self.graph,
            start,
            self.audio.map(|i| format!("0:a:{i}")),
        );
        cmd.args(["-sn", "-dn", "-c:v", codec, "-threads:v", "2"]);
        if codec == "libx264" {
            cmd.args(["-preset", "veryfast", "-crf", "22", "-sc_threshold", "0"]);
        } else {
            cmd.args(["-b:v", &format!("{target}k")]);
        }
        // With -copyts, -to uses absolute source timestamps. Limit the
        // input duration instead, and retain PTS across independent seeks.
        let output = tempfile::NamedTempFile::new_in(self.dir.path())?;
        ensure!(
            super::cache::free_bytes(output.as_file(), self.dir.path())
                .is_none_or(|n| n > super::cache::RESERVE + MAX_PIECE),
            "The disk has no room to convert the video."
        );
        let output = output.into_temp_path();
        cmd.args([
            "-maxrate",
            &format!("{target}k"),
            "-bufsize",
            &format!("{}k", target * 2),
            "-fs",
            &MAX_PIECE.to_string(),
            "-output_ts_offset",
            "10",
            "-muxdelay",
            "0",
            "-muxpreload",
            "0",
            "-mpegts_flags",
            "+resend_headers+initial_discontinuity",
            "-f",
            "mpegts",
        ])
        .arg(&output);
        ensure!(
            run_until(
                &mut cmd,
                || self.cancel.load(Ordering::Acquire) || stop.load(Ordering::Acquire),
                60
            )?,
            "Video conversion failed."
        );
        let mut length = output.metadata()?.len();
        if length == 0 {
            let padding = crate::media_tools::empty_segment();
            fs::write(&output, padding)?;
            length = padding.len() as u64;
        }
        ensure!(length < MAX_PIECE, "Oversized stream segment.");
        Ok(Piece {
            path: output,
            length,
        })
    }

    // One worker owns FFmpeg. It returns when the window is full, on loss
    // of the last viewer, or on cancellation. The cache mutex is never
    // held while encoding, so a hit or a seek need not wait for FFmpeg.
    fn pump(self: Arc<Self>) {
        loop {
            let (index, mut codec, stop) = {
                let mut cache = self.cache.lock().unwrap();
                if self.cancel.load(Ordering::Acquire) || cache.viewers == 0 {
                    cache.waiting.clear();
                    cache.running = false;
                    return;
                }
                let Some(index) = cache.next() else {
                    cache.running = false;
                    return;
                };
                let stop = Arc::new(AtomicBool::new(false));
                cache.active = Some((index, stop.clone()));
                (index, cache.codec, stop)
            };
            let stopped = || self.cancel.load(Ordering::Acquire) || stop.load(Ordering::Acquire);
            let mut encoded = self.encode(index, codec, &stop);
            if encoded.is_err() && codec != "libx264" && !stopped() {
                codec = "libx264";
                encoded = self.encode(index, codec, &stop);
            }
            let mut cache = self.cache.lock().unwrap();
            cache.active = None;
            if stopped() {
                continue;
            }
            match encoded {
                Ok(piece) => {
                    cache.codec = codec;
                    cache.publish(index, Arc::new(piece));
                }
                Err(_) => {
                    // A speculative failure must not interrupt playback of
                    // an earlier segment. Retry it only on actual demand.
                    cache.ahead = 0..0;
                    if cache
                        .waiting
                        .iter()
                        .any(|(i, tx)| *i == index && !tx.is_closed())
                    {
                        self.failed.store(true, Ordering::Release);
                        cache.waiting.clear();
                        cache.running = false;
                        return;
                    }
                }
            }
        }
    }
    async fn piece(self: &Arc<Self>, index: u64, probe: bool) -> Result<Arc<Piece>> {
        ensure!(index < self.stream.segments, "Unknown piece");
        let rx = {
            let mut cache = self.cache.lock().unwrap();
            ensure!(
                cache.viewers > 0 && !self.failed() && !self.cancel.load(Ordering::Acquire),
                "Conversion stopped."
            );
            let hit = cache.get(index);
            if probe || hit.is_none() {
                cache.demand(index, self.stream.segments);
            }
            let rx = if hit.is_none() {
                let (tx, rx) = tokio::sync::oneshot::channel();
                cache.waiting.push_back((index, tx));
                Some(rx)
            } else {
                None
            };
            if !cache.running && (rx.is_some() || !cache.ahead.is_empty()) {
                cache.running = true;
                let converter = self.clone();
                tokio::task::spawn_blocking(move || converter.pump());
            }
            if let Some(hit) = hit {
                return Ok(hit);
            }
            rx.unwrap()
        };
        rx.await.map_err(|_| anyhow!("Conversion stopped."))
    }
    pub async fn read(
        self: &Arc<Self>,
        resource: &str,
        offset: u64,
        count: usize,
    ) -> Result<Vec<u8>> {
        let mut parts = resource.split('/');
        ensure!(
            parts.next() == Some("stream") && parts.next() == Some(&self.stream.id),
            "Unknown stream"
        );
        let index = parts
            .next()
            .ok_or_else(|| anyhow!("Missing piece"))?
            .parse::<u64>()?;
        let size = match parts.next() {
            None => false,
            Some("size") if parts.next().is_none() && offset == 0 && count == 8 => true,
            _ => bail!("Invalid resource"),
        };
        ensure!(
            (1..=super::media::CHUNK).contains(&count),
            "Invalid stream range"
        );
        let piece = self.piece(index, size).await?;
        if size {
            return Ok(piece.length.to_le_bytes().to_vec());
        }
        ensure!(
            offset.saturating_add(count as u64) <= piece.length,
            "Invalid stream range"
        );
        tokio::task::spawn_blocking(move || {
            let mut file = fs::File::open(&piece.path)?;
            file.seek(std::io::SeekFrom::Start(offset))?;
            let mut bytes = vec![0; count];
            file.read_exact(&mut bytes)?;
            Ok(bytes)
        })
        .await?
    }
}

// Match StreamQuality.Suggest, including its 20% margin for bursts.
// Before conversion starts, use the conservative H.264 limits.
pub(super) fn advice(
    state: &super::protocol::Snapshot,
    duration: i64,
    class: u32,
    rate: i64,
) -> Option<Advice> {
    let media = state.media.as_ref().filter(|_| duration > 0 && rate > 0)?;
    let file = media.length.saturating_mul(8) / (duration as u64);
    let stream = state.stream.as_ref().filter(|s| !s.preparing);
    let hevc = stream.is_some_and(|s| {
        PRESETS
            .iter()
            .any(|q| q.0 == s.quality && q.3 == s.video_kbps)
    });
    let needed = stream.map_or(file, |s| u64::from(s.video_kbps + 160));
    let fits = |kbps: u64| kbps.saturating_mul(6) <= rate as u64 * 5;
    if fits(needed) {
        return None;
    }
    let candidates: Vec<_> = PRESETS
        .iter()
        .filter(|(_, height, _, _)| *height - 8 <= class.max(480))
        .map(|(name, _, avc, hvc)| (*name, u64::from(if hevc { *hvc } else { *avc }) + 160))
        .filter(|(_, kbps)| *kbps < needed && *kbps < file)
        .collect();
    let (name, kbps) = candidates
        .iter()
        .find(|(_, kbps)| fits(*kbps))
        .or_else(|| candidates.last())?;
    let reason = if fits(*kbps) {
        "would keep up"
    } else {
        "is the smallest available"
    };
    Some(Advice {
        name,
        kbps: *kbps,
        needed,
        reason,
    })
}

pub(super) struct Advice {
    pub name: &'static str,
    kbps: u64,
    needed: u64,
    reason: &'static str,
}
impl Advice {
    pub fn hint(&self) -> String {
        format!(
            " The current stream needs about {:.1} Mbps. {} {}.",
            self.needed as f64 / 1000.,
            self.name,
            self.reason
        )
    }
    pub fn offer(&self, guest: &str, rate: i64) -> (&'static str, String) {
        (
            self.name,
            format!(
                "{guest} is receiving about {:.1} Mbps. The current stream needs about {:.1} Mbps. {} (up to {:.1} Mbps) {}.",
                rate as f64 / 1000.,
                self.needed as f64 / 1000.,
                self.name,
                self.kbps as f64 / 1000.,
                self.reason
            ),
        )
    }
}

// A short slowdown should not interrupt playback. Show only one offer per
// title, with a short grace period if a rate report arrives late.
#[derive(Default)]
pub(super) struct Offer {
    slow: Option<Instant>,
    fine: Option<Instant>,
    since: Option<Instant>,
    answered: bool,
    pub shown: Option<(&'static str, String)>,
}
impl Offer {
    pub fn observe(&mut self, now: Instant, suggestion: Option<(&'static str, String)>) {
        if self.answered {
            return;
        }
        if let Some(suggestion) = suggestion {
            self.fine = None;
            let slow = *self.slow.get_or_insert(now);
            if self.shown.is_some() || now.duration_since(slow) >= Duration::from_secs(10) {
                let since = *self.since.get_or_insert(now);
                if now.duration_since(since) > Duration::from_secs(45) {
                    self.answer();
                } else {
                    self.shown = Some(suggestion);
                }
            }
        } else {
            self.slow = None;
            let fine = *self.fine.get_or_insert(now);
            if now.duration_since(fine) >= Duration::from_secs(5) {
                self.shown = None;
                self.since = None;
            }
        }
    }
    pub fn answer(&mut self) -> Option<&'static str> {
        let (target, _) = self.shown.take()?;
        self.answered = true;
        Some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brief_slowdowns_do_not_offer_and_answering_or_expiry_suppresses_repeats() {
        let mut state = Offer::default();
        let tick = Instant::now();
        let now = |n| tick + Duration::from_secs(n);
        let suggestion = || Some(("720p", "Test".to_owned()));
        state.observe(now(0), suggestion());
        state.observe(now(9), None);
        state.observe(now(10), suggestion());
        assert!(state.shown.is_none());
        state.observe(now(20), suggestion());
        state.observe(now(21), None);
        state.observe(now(25), None);
        assert!(state.shown.is_some());
        state.observe(now(26), None);
        assert!(state.shown.is_none());
        state.observe(now(27), suggestion());
        state.observe(now(37), suggestion());
        assert_eq!(state.answer(), Some("720p"));
        state.observe(now(80), suggestion());
        assert!(state.shown.is_none());
        let mut timeout = Offer::default();
        for n in [0, 10, 56, 78, 160] {
            timeout.observe(now(n), suggestion());
        }
        assert!(timeout.shown.is_none() && timeout.answered);
    }
    #[test]
    fn advice_reserves_headroom_and_only_offers_a_smaller_supported_resolution() {
        let state = super::super::protocol::Snapshot {
            media: Some(Media {
                id: "sample".into(),
                title: "Test".into(),
                extension: ".mkv".into(),
                length: 5_000_000_000,
                subtitles: None,
            }),
            ..Default::default()
        };
        let quality_advice = |state, duration, class, rate| {
            advice(state, duration, class, rate)
                .map(|a| a.hint())
                .unwrap_or_default()
        };
        assert_eq!(quality_advice(&state, 5_000_000, 1080, 9600), "");
        assert!(quality_advice(&state, 5_000_000, 1080, 4050).contains("720p would keep up"));
        assert!(quality_advice(&state, 5_000_000, 480, 4050).contains("480p would keep up"));
        assert!(quality_advice(&state, 5_000_000, 1080, 500).contains("480p is the smallest"));
    }
    #[test]
    fn cropped_hdr_movie_uses_picture_class_and_skips_larger_encodes() {
        let probe = Probe::parse(
            "Input #0, mpegts, from 'stream.ts':
  Duration: 00:01:00.25, start: 1.462000
  Stream #0:0: Video: mjpeg, yuvj420p, 300x300 (attached pic)
  Stream #0:1: Video: hevc, yuv420p10le(tv, bt2020nc/bt2020/smpte2084), 1920x800 [SAR 1:1 DAR 12:5]
  Stream #0:2(eng): Audio: aac, 48000 Hz, stereo
  Stream #0:3: Subtitle: hdmv_pgs_subtitle
  Stream #0:4: Subtitle: ass
  Stream #0:5: Attachment: ttf",
        )
        .unwrap();
        assert_eq!(probe.format, "mpegts");
        assert_eq!(probe.origin, 1.462);
        assert_eq!(probe.class(), 1080);
        assert!(probe.hdr);
        assert_eq!(probe.audio, 1);
        assert_eq!(probe.images, [true, false]);
        assert_eq!(probe.fonts, [5]);
        let mut media = Media {
            id: "id".into(),
            title: "Movie".into(),
            length: 50_000_000,
            extension: ".mkv".into(),
            subtitles: None,
        };
        let plan = probe.plan(&media, "720p", false).unwrap();
        assert_eq!(
            (plan.height, plan.video_kbps, plan.segments),
            (532, 2800, 16)
        );
        assert_eq!(probe.plan(&media, "720p", true).unwrap().video_kbps, 1900);
        media.length = 1_000_000;
        assert!(probe.plan(&media, "480p", false).is_none());
    }
}

#[cfg(test)]
mod read_ahead_tests {
    use super::*;

    #[test]
    fn only_active_demand_advances_the_five_minute_window() {
        let mut cache = Cache::new("libx264");
        assert_eq!(cache.next(), None);
        cache.demand(0, 500);
        for n in 1..=75 {
            assert_eq!(cache.next(), Some(n));
        }
        assert_eq!(cache.next(), None);
        cache.demand(0, 500);
        assert_eq!(cache.next(), None);
        cache.demand(1, 500);
        assert_eq!(cache.next(), Some(76));
        assert_eq!(cache.next(), None);
        cache.demand(497, 500);
        assert_eq!(cache.next(), Some(498));
        assert_eq!(cache.next(), Some(499));
        assert_eq!(cache.next(), None);
        cache.demand(20, 500);
        assert_eq!(cache.next(), Some(21));
    }

    #[test]
    fn a_seek_interrupts_speculation_but_keeps_another_viewers_request() {
        let mut cache = Cache::new("libx264");
        let interrupted = Arc::new(AtomicBool::new(false));
        cache.active = Some((7, interrupted.clone()));
        let (tx, rx) = tokio::sync::oneshot::channel();
        cache.waiting.push_back((7, tx));
        cache.demand(105, 300);
        assert!(!interrupted.load(Ordering::Acquire));
        drop(rx);
        cache.demand(110, 300);
        assert!(interrupted.load(Ordering::Acquire));
        let (tx, _rx) = tokio::sync::oneshot::channel();
        cache.waiting.push_back((130, tx));
        assert_eq!(cache.next(), Some(130));
    }

    #[test]
    fn eviction_caps_both_disk_space_and_file_count_and_preserves_in_flight_reads() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let piece = |length| -> Result<_> {
            Ok(Arc::new(Piece {
                path: tempfile::NamedTempFile::new_in(dir.path())?.into_temp_path(),
                length,
            }))
        };
        let mut cache = Cache::new("libx264");
        // Simulate the byte accounting without allocating a half gigabyte.
        cache.publish(0, piece(MAX_PIECE - 1)?);
        let reading = cache.get(0).unwrap();
        let file = reading.path.to_path_buf();
        cache.publish(1, piece(MAX_PIECE - 1)?);
        cache.publish(2, piece(100)?);
        assert!(cache.get(0).is_none() && cache.bytes <= MAX_BYTES);
        assert!(file.exists());
        drop(reading);
        assert!(!file.exists());
        for index in 3..100 {
            cache.publish(index, piece(10)?);
        }
        assert_eq!(cache.pieces.len(), 87);
        assert_eq!(cache.bytes, 870);
        drop(cache);
        assert_eq!(fs::read_dir(dir.path())?.count(), 0);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires FFmpeg with libx264 and room for the stream cache"]
    async fn synthetic_movie_prefetches_then_goes_idle_and_cancels() -> Result<()> {
        let tool = ffmpeg()?;
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("sample.mkv");
        let generated = command(&tool)
            .args([
                "-f",
                "lavfi",
                "-i",
                "color=red:size=96x64:rate=5:duration=796",
                "-threads",
                "1",
                "-c:v",
                "ffv1",
            ])
            .arg(&input)
            .status()?;
        assert!(generated.success());
        let converter = Arc::new(Converter {
            stream: Stream {
                id: "test".into(),
                media_id: "example".into(),
                quality: "480p".into(),
                height: 480,
                video_kbps: 1400,
                duration_ms: 800_000,
                segment_ms: SEGMENT,
                segments: 200,
                preparing: false,
            },
            tool,
            path: input.to_string_lossy().into_owned(),
            dir,
            graph: "[0:V:0]format=yuv420p[out]".into(),
            input: Default::default(),
            audio: None,
            cache: Mutex::new(Cache::new("libx264")),
            cancel: Default::default(),
            failed: Default::default(),
        });
        // The advertised last piece starts exactly at EOF. A successful
        // empty encode is playable padding, not an encoder failure.
        let tail = converter.encode(199, "libx264", &AtomicBool::new(false))?;
        assert_eq!(tail.length, 376);
        assert!(
            fs::read(tail.path)?
                .as_chunks::<188>()
                .0
                .iter()
                .all(|p| p[..4] == [0x47, 0x1f, 0xff, 0x10])
        );
        let idle = || async {
            tokio::time::timeout(Duration::from_secs(40), async {
                while converter.cache.lock().unwrap().running {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        };
        converter.viewer(true);
        assert!(converter.cache.lock().unwrap().pieces.is_empty());
        let size = converter.read("stream/test/0/size", 0, 8).await?;
        assert!(u64::from_le_bytes(size.try_into().unwrap()) > 188);
        idle().await;
        {
            let cache = converter.cache.lock().unwrap();
            assert_eq!(cache.pieces.len(), 76);
            assert!(cache.get(75).is_some() && cache.get(76).is_none());
            assert!(cache.bytes < MAX_BYTES);
        }
        let bytes = converter.read("stream/test/75", 0, 188).await?;
        assert_eq!(bytes[0], 0x47);
        converter.read("stream/test/119/size", 0, 8).await?;
        // Seek again while the preceding window is filling. Foreground
        // requests for a single piece share one completed output.
        let (first, second) = tokio::join!(converter.piece(153, true), converter.piece(153, true));
        assert!(Arc::ptr_eq(&first?, &second?));
        converter.viewer(false);
        idle().await;
        assert!(!converter.failed());
        assert!(converter.read("stream/test/119", 0, 188).await.is_err());
        converter.viewer(true);
        converter.read("stream/test/165/size", 0, 8).await?;
        converter.cancel.store(true, Ordering::Release);
        idle().await;
        assert!(!converter.failed());
        assert!(converter.cache.lock().unwrap().get(199).is_none());
        Ok(())
    }
}
