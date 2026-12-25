//! A converted offer uses the same stream/<id>/<index>[/size] resources
//! as the desktop client. Encode on demand, so a seek never has to wait for
//! an entire film. Only one encoder runs per offer, shared by every viewer.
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
    ensure!(!cancel.load(Ordering::Acquire), "Conversion stopped.");
    let mut child = cmd
        .spawn()
        .map_err(|_| anyhow!("FFmpeg could not start."))?;
    let start = Instant::now();
    loop {
        if let Some(result) = child.try_wait()? {
            return Ok(result.success());
        }
        if start.elapsed().as_secs() >= limit || cancel.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("The converter did not finish in time.");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Probe {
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
                p.images.push(matches!(
                    codec.split_ascii_whitespace().next(),
                    Some("hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle" | "xsub")
                ));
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
        std::env::var("BLACKPEARL_STREAM_CODEC").is_ok_and(|s| s.eq_ignore_ascii_case("h264"));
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
        self.cancel.store(true, Ordering::Release);
        if let Some(task) = self.task.take() {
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
        let mut graph = format!("[0:V:0]scale=-2:{}:flags=bicubic", stream.height);
        if probe.hdr {
            graph.push_str(",zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv");
        }
        if let Some(track) = &wanted.subtitles
            && track.index >= 0
        {
            let index = track.index as usize;
            if track.asset_id.is_none() && probe.images.get(index) == Some(&true) {
                let factor = stream.height as f64 / probe.height as f64;
                graph.push_str(&format!("[v];[0:s:{index}]scale=iw*{factor}:ih*{factor}[s];[v][s]overlay=(W-w)/2:(H-h)/2:eof_action=pass"));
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
                graph.push_str(",subtitles=filename=subtitle.ass");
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
                    graph.push_str(":fontsdir=fonts");
                }
            }
        }
        graph
            .push_str(",scale=trunc(ih*dar/2+0.5)*2:ih:flags=bicubic,setsar=1,format=yuv420p[out]");
        let audio = usize::try_from(wanted.audio.unwrap_or(0))
            .ok()
            .filter(|_| probe.audio > 0)
            .map(|i| i.min(probe.audio - 1));
        self.offer = Some(Arc::new(Converter {
            stream,
            tool,
            dir,
            graph,
            audio,
            path: file.path.clone(),
            cache: Mutex::new(Cache {
                pieces: VecDeque::new(),
                codec,
            }),
            cancel,
            failed: AtomicBool::new(false),
        }));
        Ok(())
    }
}

struct Cache {
    pieces: VecDeque<(u64, Arc<Vec<u8>>)>,
    codec: &'static str,
}
pub(super) struct Converter {
    pub stream: Stream,
    tool: PathBuf,
    path: String,
    dir: tempfile::TempDir,
    graph: String,
    audio: Option<usize>,
    cache: Mutex<Cache>,
    cancel: Arc<AtomicBool>,
    failed: AtomicBool,
}
impl Converter {
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }
    fn encode(&self, index: u64, codec: &str) -> Result<Vec<u8>> {
        let start = index * self.stream.segment_ms;
        let target = self.stream.video_kbps;
        let mut cmd = command(&self.tool);
        cmd.current_dir(self.dir.path()).args([
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-ss",
            &format!("{:.3}", start as f64 / 1000.),
            "-t",
            "4",
            "-copyts",
            "-i",
            &self.path,
            "-filter_complex",
            &self.graph,
            "-map",
            "[out]",
        ]);
        if let Some(audio) = self.audio {
            cmd.args([
                "-map",
                &format!("0:a:{audio}"),
                "-c:a",
                "aac",
                "-b:a",
                "160k",
                "-ac",
                "2",
                "-ar",
                "48000",
            ]);
        }
        cmd.args(["-sn", "-dn", "-c:v", codec]);
        if codec == "libx264" {
            cmd.args(["-preset", "veryfast", "-crf", "22", "-sc_threshold", "0"]);
        } else {
            cmd.args(["-b:v", &format!("{target}k")]);
        }
        // With -copyts, -to uses absolute source timestamps. Limit the
        // input duration instead, and retain PTS across independent seeks.
        let output = self.dir.path().join("segment.ts");
        cmd.args([
            "-maxrate",
            &format!("{target}k"),
            "-bufsize",
            &format!("{}k", target * 2),
            "-output_ts_offset",
            "10",
            "-muxdelay",
            "0",
            "-muxpreload",
            "0",
            "-mpegts_flags",
            "+resend_headers",
            "-f",
            "mpegts",
        ])
        .arg(&output);
        ensure!(run(&mut cmd, &self.cancel, 60)?, "Video conversion failed.");
        let size = output.metadata()?.len();
        ensure!(
            (1..=256 * 1024 * 1024).contains(&size),
            "Empty or oversized stream segment."
        );
        let bytes = fs::read(&output)?;
        let _ = fs::remove_file(output);
        Ok(bytes)
    }
    fn piece(&self, index: u64) -> Result<Arc<Vec<u8>>> {
        ensure!(index < self.stream.segments, "Unknown piece");
        let mut cache = self.cache.lock().unwrap();
        ensure!(
            !self.failed() && !self.cancel.load(Ordering::Acquire),
            "Conversion stopped."
        );
        if let Some((_, piece)) = cache.pieces.iter().find(|(i, _)| *i == index) {
            return Ok(piece.clone());
        }
        let mut result = self.encode(index, cache.codec);
        if result.is_err() && cache.codec != "libx264" && !self.cancel.load(Ordering::Acquire) {
            cache.codec = "libx264";
            result = self.encode(index, cache.codec);
        }
        if result.is_err() {
            self.failed.store(true, Ordering::Release);
        }
        let piece = Arc::new(result?);
        if cache.pieces.len() >= 12 {
            cache.pieces.pop_front();
        }
        cache.pieces.push_back((index, piece.clone()));
        Ok(piece)
    }
    pub fn read(&self, resource: &str, offset: u64, count: usize) -> Result<Vec<u8>> {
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
        let piece = self.piece(index)?;
        if size {
            return Ok((piece.len() as u64).to_le_bytes().to_vec());
        }
        let start = usize::try_from(offset)?;
        Ok(piece
            .get(start..start.saturating_add(count))
            .ok_or_else(|| anyhow!("Invalid stream range"))?
            .to_vec())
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
            "Duration: 00:01:00.25, start: 0.000000
  Stream #0:0: Video: mjpeg, yuvj420p, 300x300 (attached pic)
  Stream #0:1: Video: hevc, yuv420p10le(tv, bt2020nc/bt2020/smpte2084), 1920x800 [SAR 1:1 DAR 12:5]
  Stream #0:2(eng): Audio: aac, 48000 Hz, stereo
  Stream #0:3: Subtitle: hdmv_pgs_subtitle
  Stream #0:4: Subtitle: ass
  Stream #0:5: Attachment: ttf",
        )
        .unwrap();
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
