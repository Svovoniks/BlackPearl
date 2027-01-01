//! On-demand MPEG-TS pieces for BlackPearl Mobile. Inputs and stream indexes
//! come from the selected local library file and its probe, never the phone.
//! Each piece has its own keyframe, a 4 s clock and the desktop's +10 s origin.
mod languages;
mod probe;
mod subtitle_files;
pub(super) use subtitle_files::{Busy, SubtitleFiles, subtitle_key};

pub(super) use probe::Probes;

use super::*;
use crate::media_tools::{self, DrawSubtitle, image_subtitle};
use std::{
    collections::VecDeque,
    io::{Read, Seek},
    process::{Command, Stdio},
    sync::{LazyLock, OnceLock},
};

const QUALITIES: [(&str, u32, u32); 3] = [
    ("1080p", 1080, 5000),
    ("720p", 720, 2800),
    ("480p", 480, 1400),
];
const FORMATS: &str = "matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,flv,avi,mpeg,mpegts,asf,ogg";
const SEGMENT_MS: u64 = 4000;

fn tool(name: &str) -> Command {
    let mut cmd = crate::media_tools::command(name);
    cmd.stdin(Stdio::null())
        .stderr(Stdio::null())
        .args(["-v", "error"]);
    cmd
}

// Avoid a blocked pipe on large frames. The scratch file has no persistent
// path and the child is reaped on both timeout and oversized output.
fn run(cmd: &mut Command, seconds: u64, cap: u64, watch: &media::Watch) -> Option<Vec<u8>> {
    run_until(cmd, seconds, cap, || watch.replaced()).filter(|bytes| !bytes.is_empty())
}

fn run_until(
    cmd: &mut Command,
    seconds: u64,
    cap: u64,
    stopped: impl Fn() -> bool,
) -> Option<Vec<u8>> {
    if stopped() {
        return None;
    }
    let mut out = tempfile::tempfile().ok()?;
    let mut child = cmd.stdout(out.try_clone().ok()?).spawn().ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None)
                if !stopped()
                    && start.elapsed() < Duration::from_secs(seconds)
                    && out.metadata().is_ok_and(|m| m.len() <= cap) =>
            {
                std::thread::sleep(Duration::from_millis(15));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    if out.metadata().ok()?.len() > cap {
        return None;
    }
    out.rewind().ok()?;
    let mut bytes = Vec::new();
    out.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

fn has_encoder() -> bool {
    run(
        tool("ffmpeg").args(["-hide_banner", "-encoders"]),
        3,
        1024 * 1024,
        &media::Watch::default(),
    )
    .is_some_and(|s| {
        String::from_utf8_lossy(&s)
            .split_whitespace()
            .any(|token| token == "libx264")
    })
}

// Shared by all phones and TV conversions. Starting the check must not hold
// the serial request worker hostage to a slow FFmpeg installation.
static ENCODER: LazyLock<Arc<OnceLock<bool>>> = LazyLock::new(|| {
    let result = Arc::new(OnceLock::new());
    let worker = result.clone();
    if std::thread::Builder::new()
        .name("phone-encoder".into())
        .spawn(move || {
            let _ = worker.set(has_encoder());
        })
        .is_err()
    {
        let _ = result.set(false);
    }
    result
});

#[derive(PartialEq)]
struct Track {
    stream: u64,
    external: Option<PathBuf>,
    label: Value,
}
fn tracks(probe: &Value, kind: &str, fonts: bool) -> Vec<Track> {
    let mut result = Vec::new();
    for stream in probe["streams"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["codec_type"] == kind)
        .take(64)
    {
        let Some(index) = stream["index"].as_u64() else {
            continue;
        };
        let codec = stream["codec_name"].as_str().unwrap_or_default();
        // Never filter a stream out of the list. The wire index, FFmpeg's
        // subtitle ordinal and the desktop's saved detections must agree.
        let burn = kind == "subtitle"
            && (image_subtitle(codec) || (fonts && matches!(codec, "ass" | "ssa")));
        let language = stream["tags"]["language"]
            .as_str()
            .filter(|s| s.len() <= 16 && *s != "und");
        let title = stream["tags"]["title"]
            .as_str()
            .map(|s| s.chars().take(100).collect::<String>());
        let label = json!({"index":result.len(),"language":language,"title":title,"codec":codec,
            "layout":stream["channel_layout"],"default":stream["disposition"]["default"]==1,
            "forced":stream["disposition"]["forced"]==1,"burn":burn});
        result.push(Track {
            stream: index,
            external: None,
            label,
        });
    }
    result
}

// Extract the selected styled track and its fonts once, before serving
// pieces. Attachment names from the container never become file paths.
fn prepare_text(
    path: &std::path::Path,
    fonts: &[&Value],
    track: &Track,
    watch: &media::Watch,
) -> Option<tempfile::TempDir> {
    let dir = tempfile::Builder::new()
        .prefix("bp-subtitles-")
        .tempdir()
        .ok()?;
    std::fs::create_dir(dir.path().join("fonts")).ok()?;
    let mut cmd = tool("ffmpeg");
    cmd.current_dir(dir.path()).args([
        "-nostdin",
        "-protocol_whitelist",
        "file",
        "-format_whitelist",
        FORMATS,
        "-copyts",
    ]);
    let mut remaining = 64 * 1024 * 1024_u64;
    for font in fonts.iter().take(64) {
        let index = font["index"].as_u64()?;
        remaining = remaining.checked_sub(font["extradata_size"].as_u64()?)?;
        cmd.args([
            format!("-dump_attachment:{index}"),
            format!("fonts/font{index}"),
        ]);
    }
    cmd.arg("-i").arg(path).args([
        "-map",
        &format!("0:{}", track.stream),
        "-c:s",
        "copy",
        "-f",
        "ass",
        "pipe:1",
    ]);
    let ass = run(&mut cmd, 25, 16 * 1024 * 1024, watch)?;
    std::fs::write(dir.path().join("subtitle.ass"), ass).ok()?;
    Some(dir)
}

pub(super) struct Conversion {
    pub(super) id: String,
    path: PathBuf,
    modified: Option<std::time::SystemTime>,
    length: u64,
    subtitle: Option<usize>,
    pub(super) direct: bool,
    audio_only: bool,
    stopped: AtomicBool,
    graph: String,
    input: media_tools::SegmentInput,
    directory: Option<tempfile::TempDir>,
    kbps: u32,
    audio: Option<u64>,
    audio_ordinal: Option<usize>,
    subtitles: Vec<Track>,
    segments: u64,
    // Serialise conversion on each stream and reuse pieces across media links.
    cache: Mutex<VecDeque<(u64, Arc<Vec<u8>>)>>,
}

impl Conversion {
    pub(super) fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    // Re-probe on revision changes and re-run track selection on Play.
    // An id supplied by a client is never enough to revive a stream.
    pub(super) fn same_plan(&self, other: &Self) -> bool {
        self.modified.is_some()
            && self.modified == other.modified
            && self.path == other.path
            && self.length == other.length
            && self.audio == other.audio
            && self.subtitle == other.subtitle
            && self.subtitles == other.subtitles
            && self.direct == other.direct
            && self.audio_only == other.audio_only
            && self.graph == other.graph
            && self.kbps == other.kbps
    }

    pub fn plan(
        host: &Host,
        m: &MediaItem,
        file: &std::fs::Metadata,
        msg: &Value,
        reply: &mut Value,
        television: bool,
        watch: &media::Watch,
    ) -> Option<Self> {
        let known = m
            .file_video_width
            .zip(m.file_video_height)
            .filter(|(w, h)| (1..=16384).contains(w) && (1..=16384).contains(h));
        if let Some((width, height)) = known {
            reply["width"] = json!(width);
            reply["height"] = json!(height);
        }
        if watch.replaced() || m.is_music() {
            return None;
        }
        let wanted = match msg["quality"].as_str().unwrap_or("auto") {
            "auto" | "original" if television => Some("1080p"),
            "original" => None,
            "auto" if msg["network"] == "home" => None,
            "auto" => Some("720p"),
            s => Some(s),
        };
        if wanted.is_some() {
            reply["note"] = json!("This PC can stream the original file only.");
        }
        let len = file.len();
        let can_copy = television && (msg["directAvc"] == true || msg["directHevc"] == true);
        if len < 512 || !probe::available(can_copy) {
            return None;
        }
        let wait = match (wanted, known) {
            (None, Some(_)) => Duration::ZERO,
            (None, None) => Duration::from_secs(2),
            // Allow for both bounded subprocesses on first use.
            (Some(_), _) => Duration::from_secs(7),
        };
        let deadline = Instant::now() + wait;
        let info = host.media.probes.get(&m.path, file, wait, watch);
        let (width, height) = if wanted.is_none()
            && let Some((w, h)) = known
        {
            if m.duration_ms <= 0
                && let Some(p) = &info
            {
                reply["durationMs"] = json!(p.duration);
            }
            (w as u32, h as u32)
        } else {
            let p = info.as_ref()?;
            reply["width"] = json!(p.width);
            reply["height"] = json!(p.height);
            reply["durationMs"] = json!(p.duration);
            (p.width, p.height)
        };
        // A sized original must return immediately. For a probed phone stream,
        // confirm libx264 before advertising any resolutions or retry options.
        if !television && !wait.is_zero() && !probe::encoder_ready(&ENCODER, deadline, watch) {
            return None;
        }
        let class = height.max((width * 9 + 8) / 16);
        let mut qualities = if television {
            Vec::new()
        } else {
            vec!["original"]
        };
        qualities.extend(
            QUALITIES
                .iter()
                .filter(|(_, h, _)| *h <= class.max(480) + 8)
                .map(|q| q.0),
        );
        reply["qualities"] = json!(qualities);
        let wanted = wanted?;
        let info = info?;
        let probe = &info.details;
        let video = &probe["streams"][info.video];
        let duration = info.duration;
        let requested = QUALITIES.iter().find(|q| q.0 == wanted)?.1;
        let &(quality, h, kbps) = QUALITIES
            .iter()
            .find(|(q, h, _)| *h <= requested && qualities.contains(q))?;
        let file_kbps = len.saturating_mul(8) / duration;
        if !television && file_kbps <= u64::from(kbps + 160) && msg["convertAnyway"] != true {
            reply["convertible"] = json!(true);
            reply["note"] = json!("The original file is already smaller than this conversion.");
            return None;
        }
        // Cap fallback encodes at the source bitrate, with the same
        // 300 kbps floor as WPF.
        let kbps = file_kbps.clamp(300, u64::from(kbps)) as u32;
        let fonts: Vec<_> = probe["streams"]
            .as_array()?
            .iter()
            .filter(|s| {
                s["codec_type"] == "attachment"
                    && matches!(s["codec_name"].as_str(), Some("ttf" | "otf"))
            })
            .collect();
        let mut audio = tracks(probe, "audio", false);
        let mut subtitles = tracks(probe, "subtitle", !fonts.is_empty());
        languages::apply(&host.db, m, &mut audio, &mut subtitles);
        let path = std::path::absolute(&m.path).ok()?;
        // Append after matching embedded ordinals, before applying preferences.
        if m.kind != "Camera" {
            subtitle_files::append(&path, &host.db.root, &mut subtitles);
        }
        let (chosen, mut subtitle) = languages::choose(&audio, &subtitles, msg, &reply["tracks"]);
        if television && let Some(key) = msg["subtitleKey"].as_str() {
            subtitle = subtitles
                .iter()
                .position(|t| t.external.as_ref().is_some_and(|p| subtitle_key(p) == key));
        }
        let mut directory = None;
        let mut draw = None;
        if let Some(index) = subtitle
            && subtitles[index].label["burn"] == true
        {
            let track = &subtitles[index];
            if track.label["codec"].as_str().is_some_and(image_subtitle) {
                draw = Some(DrawSubtitle::Image(index));
            } else if let Some(dir) = prepare_text(&path, &fonts, track, watch) {
                directory = Some(dir);
                draw = Some(DrawSubtitle::Text { fonts: true });
            } else {
                subtitle = None;
            }
        }
        let target =
            ((height as f64 * h as f64 / class.max(h) as f64).round_ties_even() as u32 / 2 * 2)
                .max(2);
        let hdr = matches!(
            video["color_transfer"].as_str(),
            Some("smpte2084" | "arib-std-b67")
        );
        // Only negotiate originals for the paired TV's indexed player.
        // The client also checks the exact codec string against MSE.
        // Burn-in, tone mapping and explicit downscaling still require HLS.
        let start_time = |s: &Value| {
            s["start_time"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or_default()
        };
        let origin = start_time(&probe["format"]);
        let direct = can_copy
            && start_time(video) - origin < 0.1
            && !hdr
            && draw.is_none()
            && (matches!(msg["quality"].as_str(), None | Some("auto" | "original"))
                || requested + 8 >= class)
            && matches!(
                probe["format"]["format_name"].as_str(),
                Some("mov,mp4,m4a,3gp,3g2,mj2" | "matroska,webm")
            )
            && probe["streams"]
                .as_array()?
                .iter()
                .filter(|s| s["codec_type"] == "video")
                .count()
                == 1
            && match video["codec_name"].as_str() {
                Some("h264") => msg["directAvc"] == true && video["pix_fmt"] == "yuv420p",
                Some("hevc") => {
                    msg["directHevc"] == true
                        && matches!(video["pix_fmt"].as_str(), Some("yuv420p" | "yuv420p10le"))
                }
                _ => false,
            };
        let audio_only = direct
            && chosen.is_some_and(|i| {
                let selected = &probe["streams"][audio[i].stream as usize];
                selected["codec_name"] != "aac"
                    // Insert leading silence on the shared clock. Otherwise MSE
                    // can wait forever for the first overlapping media samples.
                    || start_time(selected) - origin >= 0.1
                    || selected["profile"] != "LC"
                    || selected["channels"].as_u64().unwrap_or(0) > 2
            });
        // Compatible tracks need only ffprobe. Check the video encoder
        // only for routes that actually encode video.
        if (!direct && !probe::encoder_ready(&ENCODER, deadline, watch))
            || (audio_only && media_tools::location("ffmpeg").is_none())
        {
            return None;
        }
        let mut input = media_tools::SegmentInput::new(
            probe["format"]["format_name"].as_str().unwrap_or_default(),
            origin,
            matches!(draw, Some(DrawSubtitle::Image(_))),
        );
        input.pad_audio_until = television.then_some(duration);
        let graph =
            media_tools::video_filter(Some(video["index"].as_u64()?), height, target, hdr, draw);
        let id = protocol::random_hex::<16>();
        let segments = duration.div_ceil(SEGMENT_MS);
        let conversion = Self {
            id: id.clone(),
            path,
            length: len,
            modified: file.modified().ok(),
            subtitle,
            direct,
            audio_only,
            stopped: AtomicBool::new(false),
            graph,
            input,
            directory,
            kbps,
            audio_ordinal: chosen,
            audio: chosen.map(|i| audio[i].stream),
            subtitles,
            segments,
            cache: Mutex::default(),
        };
        let metadata = json!({"kind":"hls","streamId":id,"segments":segments,"segmentMs":SEGMENT_MS,"quality":quality,"note":null,
            "audioTracks":audio.iter().map(|t|&t.label).collect::<Vec<_>>(),"audioTrack":chosen,
            "subtitleTracks":conversion.subtitles.iter().map(|t|&t.label).collect::<Vec<_>>(),"subtitleTrack":subtitle});
        let fields = reply.as_object_mut()?;
        for key in [
            "resource",
            "length",
            "width",
            "height",
            "extension",
            "convertible",
        ] {
            fields.remove(key);
        }
        fields.extend(metadata.as_object()?.clone());
        if direct {
            fields.insert("kind".into(), json!("direct"));
            fields.insert("quality".into(), json!(format!("{height}p")));
            fields.insert("length".into(), json!(len));
            fields.insert("audioOnly".into(), json!(audio_only));
        }
        Some(conversion)
    }

    fn encode_piece(
        &self,
        index: u64,
        input: &media_tools::SegmentInput,
        seconds: u64,
    ) -> Option<Vec<u8>> {
        let mut cmd = tool("ffmpeg");
        cmd.args([
            "-nostdin",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            FORMATS,
            "-threads",
            "2",
        ]);
        let start = index * SEGMENT_MS;
        if self.audio_only {
            // Keep the original video packets. Use the existing AAC clock,
            // including its lead-in and packet cuts, for the selected audio.
            media_tools::sound_piece(
                &mut cmd,
                &self.path,
                self.audio_ordinal?,
                start,
                SEGMENT_MS,
                self.input.pad_audio_until,
            );
            cmd.args(["-vn", "-sn", "-dn", "-f", "adts", "pipe:1"]);
        } else {
            if let Some(dir) = &self.directory {
                cmd.current_dir(dir.path());
            }
            cmd.args(["-filter_complex_threads", "2"]);
            input.append(
                &mut cmd,
                &self.path,
                &self.graph,
                start,
                self.audio.map(|i| format!("0:{i}")),
            );
            cmd.args([
                "-map_metadata",
                "-1",
                "-map_chapters",
                "-1",
                "-sn",
                "-dn",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-threads",
                "2",
                "-crf",
                "22",
                "-sc_threshold",
                "0",
                "-maxrate",
                &format!("{}k", self.kbps),
                "-bufsize",
                &format!("{}k", self.kbps * 2),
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
                "pipe:1",
            ]);
        }
        run_until(&mut cmd, seconds, 16 * 1024 * 1024, || {
            self.stopped.load(Ordering::Acquire)
        })
    }

    pub fn piece(&self, id: &str, index: u64) -> Option<Arc<Vec<u8>>> {
        if self.id != id
            || self.stopped.load(Ordering::Acquire)
            || index >= self.segments
            || (self.direct && !self.audio_only)
        {
            return None;
        }
        let key = index;
        let mut cache = self.cache.lock().unwrap();
        if let Some((_, data)) = cache.iter().find(|(k, _)| *k == key) {
            return Some(data.clone());
        }
        let started = Instant::now();
        let mut result = self.encode_piece(index, &self.input, 20);
        if index > 0
            && !self.direct
            && self.audio.is_some()
            && result.as_ref().is_none_or(Vec::is_empty)
            && let Some(earlier) = self.input.earlier_tv_input()
        {
            let remaining = Duration::from_secs(20)
                .saturating_sub(started.elapsed())
                .as_secs();
            if remaining > 0 {
                result = self.encode_piece(index, &earlier, remaining).or(result);
            }
        }
        let mut data = result?;
        if data.is_empty() {
            if self.direct {
                return None;
            }
            data.extend_from_slice(&media_tools::empty_segment());
        }
        let bytes = Arc::new(data);
        while cache.len() >= 8
            || cache.iter().map(|(_, data)| data.len()).sum::<usize>() + bytes.len()
                > 24 * 1024 * 1024
        {
            cache.pop_front();
        }
        cache.push_back((key, bytes.clone()));
        Some(bytes)
    }
}
