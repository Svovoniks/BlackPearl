//! On-demand MPEG-TS pieces for BlackPearl Mobile. Inputs and stream indexes
//! come from the selected local library file and its probe, never the phone.
//! Each piece has its own keyframe, a 4 s clock and the desktop's +10 s origin.
use super::*;
use std::{
    collections::VecDeque,
    io::{Read, Seek},
    process::{Command, Stdio},
    sync::LazyLock,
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
fn run(cmd: &mut Command, seconds: u64, cap: u64) -> Option<Vec<u8>> {
    let mut out = tempfile::tempfile().ok()?;
    let mut child = cmd.stdout(out.try_clone().ok()?).spawn().ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None)
                if start.elapsed() < Duration::from_secs(seconds)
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
    (!bytes.is_empty()).then_some(bytes)
}

static ENCODER: LazyLock<bool> = LazyLock::new(|| {
    run(
        tool("ffmpeg").args(["-hide_banner", "-encoders"]),
        3,
        1024 * 1024,
    )
    .is_some_and(|s| {
        String::from_utf8_lossy(&s)
            .split_whitespace()
            .any(|token| token == "libx264")
    })
});

struct Track {
    stream: u64,
    label: Value,
}
fn tracks(probe: &Value, kind: &str) -> Vec<Track> {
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
        if kind == "subtitle"
            && !matches!(
                codec,
                "subrip" | "ass" | "ssa" | "mov_text" | "webvtt" | "text"
            )
        {
            continue;
        }
        let language = stream["tags"]["language"]
            .as_str()
            .filter(|s| s.len() <= 16 && *s != "und");
        let title = stream["tags"]["title"]
            .as_str()
            .map(|s| s.chars().take(100).collect::<String>());
        let label = json!({"index":result.len(),"language":language,"title":title,"codec":codec,
            "layout":stream["channel_layout"],"default":stream["disposition"]["default"]==1,
            "forced":stream["disposition"]["forced"]==1,"burn":false});
        result.push(Track {
            stream: index,
            label,
        });
    }
    result
}

fn language(value: &Value) -> Option<&str> {
    let code = value.as_str()?.split(['-', '_']).next()?;
    isolang::Language::from_639_3(code)
        .and_then(|lang| lang.to_639_1())
        .or(Some(code))
}

fn choose(tracks: &[Track], msg: &Value, key: &str, prefs: &Value) -> Option<usize> {
    if let Some(index) = msg[key].as_i64() {
        if index == -1 && key == "subtitle" {
            return None;
        }
        if (0..tracks.len() as i64).contains(&index) {
            return Some(index as usize);
        }
    }
    let hinted = language(&msg[format!("{key}Language")]);
    let title = &msg[format!("{key}Title")];
    let by_lang = |code: &str| {
        tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| {
                language(&track.label["language"]).is_some_and(|s| s.eq_ignore_ascii_case(code))
            })
            .min_by_key(|(_, track)| &track.label["title"] != title)
            .map(|(i, _)| i)
    };
    if let Some(i) = hinted.and_then(by_lang) {
        return Some(i);
    }
    for pref in prefs.as_array().into_iter().flatten().filter_map(language) {
        if pref == "off" && key == "subtitle" {
            return None;
        }
        if let Some(i) = by_lang(pref) {
            return Some(i);
        }
    }
    tracks
        .iter()
        .position(|t| t.label["default"] == true)
        .or_else(|| (key == "audio" && !tracks.is_empty()).then_some(0))
}

pub(super) struct Conversion {
    pub(super) id: String,
    path: PathBuf,
    height: u32,
    kbps: u32,
    video: u64,
    audio: Option<u64>,
    subtitles: Vec<Track>,
    segments: u64,
    // Serialise conversion on each stream and reuse pieces across media links.
    cache: Mutex<VecDeque<(String, Arc<Vec<u8>>)>>,
}

impl Conversion {
    pub fn plan(
        m: &MediaItem,
        len: u64,
        msg: &Value,
        reply: &mut Value,
        television: bool,
    ) -> Option<Self> {
        if len < 512 || m.is_music() || !*ENCODER {
            return None;
        }
        let probe:Value=serde_json::from_slice(&run(tool("ffprobe").args([
            "-protocol_whitelist","file","-format_whitelist",FORMATS,"-probesize","3000000","-analyzeduration","3000000",
            "-of","json","-show_entries","format=duration:stream=index,codec_type,width,height,codec_name,channel_layout:stream_tags=language,title:stream_disposition=default,forced,attached_pic","-i"
        ]).arg(&m.path),3,1024*1024)?).ok()?;
        let video = probe["streams"]
            .as_array()?
            .iter()
            .find(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] != 1)?;
        let width = video["width"]
            .as_u64()
            .filter(|n| (2..=16384).contains(n))? as u32;
        let height = video["height"]
            .as_u64()
            .filter(|n| (2..=16384).contains(n))? as u32;
        let duration = probe["format"]["duration"].as_str()?.parse::<f64>().ok()?;
        if !(0.001..=604800.).contains(&duration) {
            return None;
        }
        let duration = (duration * 1000.).round() as u64;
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
        reply["width"] = json!(width);
        reply["height"] = json!(height);
        reply["durationMs"] = json!(duration);
        let wanted = match msg["quality"].as_str().unwrap_or("auto") {
            "auto" | "original" if television => "1080p",
            "auto" if msg["network"] != "home" => "720p",
            s => s,
        };
        let requested = QUALITIES.iter().find(|q| q.0 == wanted)?.1;
        let &(quality, h, kbps) = QUALITIES
            .iter()
            .find(|(q, h, _)| *h <= requested && qualities.contains(q))?;
        if !television
            && len.saturating_mul(8) / duration <= u64::from(kbps + 160)
            && msg["convertAnyway"] != true
        {
            reply["convertible"] = json!(true);
            reply["note"] = json!("The original file is already smaller than this conversion.");
            return None;
        }
        let audio = tracks(&probe, "audio");
        let subtitles = tracks(&probe, "subtitle");
        let prefs = &reply["tracks"];
        let chosen = choose(&audio, msg, "audio", &prefs["audio"]);
        let rule = chosen
            .and_then(|i| language(&audio[i].label["language"]))
            .and_then(|lang| {
                prefs["rules"]
                    .as_array()?
                    .iter()
                    .find(|rule| language(&rule["audio"]) == Some(lang))
            });
        let subtitle = choose(
            &subtitles,
            msg,
            "subtitle",
            rule.map_or(&prefs["subtitles"], |r| &r["languages"]),
        );
        let id = protocol::random_hex::<16>();
        let segments = duration.div_ceil(SEGMENT_MS);
        let conversion = Self {
            id: id.clone(),
            path: PathBuf::from(&m.path),
            height: (height * h / class.max(h) / 2 * 2).max(2),
            kbps,
            video: video["index"].as_u64()?,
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
        Some(conversion)
    }

    pub fn piece(&self, kind: &str, id: &str, index: u64) -> Option<Arc<Vec<u8>>> {
        if self.id != id {
            return None;
        }
        let key = format!("{kind}/{index}");
        let mut cache = self.cache.lock().unwrap();
        if let Some((_, data)) = cache.iter().find(|(k, _)| *k == key) {
            return Some(data.clone());
        }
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
        if kind == "stream" && index < self.segments {
            let start = index * 4;
            cmd.args(["-ss", &start.to_string(), "-i"])
                .arg(&self.path)
                .args([
                    "-t",
                    "4",
                    "-map",
                    &format!("0:{}", self.video),
                    "-map_metadata",
                    "-1",
                    "-map_chapters",
                    "-1",
                    "-vf",
                    &format!("scale=-2:{},format=yuv420p", self.height),
                    "-c:v",
                    "libx264",
                    "-preset",
                    "veryfast",
                    "-threads",
                    "2",
                    "-b:v",
                    &format!("{}k", self.kbps),
                    "-maxrate",
                    &format!("{}k", self.kbps),
                    "-bufsize",
                    &format!("{}k", self.kbps * 2),
                ]);
            if let Some(audio) = self.audio {
                cmd.args([
                    "-map",
                    &format!("0:{audio}"),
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
            cmd.args([
                "-output_ts_offset",
                &(10 + start).to_string(),
                "-muxdelay",
                "0",
                "-muxpreload",
                "0",
                "-mpegts_flags",
                "+resend_headers",
                "-f",
                "mpegts",
                "pipe:1",
            ]);
        } else if kind == "subtitle" {
            let track = self.subtitles.get(usize::try_from(index).ok()?)?;
            let format = if track.label["codec"] == "ass" {
                "ass"
            } else {
                "srt"
            };
            cmd.arg("-i").arg(&self.path).args([
                "-map",
                &format!("0:{}", track.stream),
                "-map_metadata",
                "-1",
                "-f",
                format,
                "pipe:1",
            ]);
        } else {
            return None;
        }
        let bytes = Arc::new(run(&mut cmd, 20, 16 * 1024 * 1024)?);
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
