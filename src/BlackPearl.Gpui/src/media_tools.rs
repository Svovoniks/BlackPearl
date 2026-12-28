//! Shared lookup for scanning, file details, subtitle detection and streaming.
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

fn bundled(dir: &Path, file: &str) -> Option<PathBuf> {
    [dir.join(file), dir.join("ffmpeg").join(file)]
        .into_iter()
        .find(|p| p.is_file())
}

pub(crate) fn location(tool: &str) -> Option<PathBuf> {
    let file = format!("{tool}{}", env::consts::EXE_SUFFIX);
    if tool == "ffmpeg"
        && let Some(path) = crate::profile::setting("FFMPEG")
    {
        return std::path::absolute(path).ok().filter(|p| p.is_file());
    }
    env::current_exe()
        .ok()
        .and_then(|path| bundled(path.parent()?, &file))
        .or_else(|| {
            env::split_paths(&env::var_os("PATH")?)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(&file))
                .find(|p| p.is_file())
        })
}

pub(crate) fn command(name: &str) -> Command {
    let path = location(name).unwrap_or_else(|| PathBuf::from(name));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new(path);
        cmd.creation_flags(0x08000000);
        cmd
    }
    #[cfg(not(windows))]
    Command::new(path)
}

/// Drawing a selected subtitle on a converted picture uses the same geometry
/// for a room, a phone and a TV. Only fixed paths relative to the conversion's
/// private directory occur in the filter graph.
pub(crate) enum DrawSubtitle {
    Image(usize),
    Text { fonts: bool },
}

pub(crate) fn video_filter(
    video: Option<u64>,
    input_height: u32,
    height: u32,
    hdr: bool,
    subtitle: Option<DrawSubtitle>,
) -> String {
    let input = video.map_or_else(|| "V:0".to_string(), |n| n.to_string());
    let mut graph = format!("[0:{input}]scale=-2:{height}:flags=bicubic");
    if hdr {
        graph.push_str(",zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv");
    }
    match subtitle {
        Some(DrawSubtitle::Image(index)) => {
            let factor = height as f64 / input_height as f64;
            graph.push_str(&format!("[v];[0:s:{index}]scale=iw*{factor}:ih*{factor}[s];[v][s]overlay=(W-w)/2:(H-h)/2:eof_action=pass"));
        }
        Some(DrawSubtitle::Text { fonts }) => {
            graph.push_str(",subtitles=filename=subtitle.ass");
            if fonts {
                graph.push_str(":fontsdir=fonts");
            }
        }
        None => {}
    }
    graph.push_str(",scale=trunc(ih*dar/2+0.5)*2:ih:flags=bicubic,setsar=1,format=yuv420p[out]");
    graph
}

/// Indexed files seek directly or include a short AAC lead-in. MPEG streams can seek
/// *past* the preceding keyframe, and a bitmap cue can start in a previous
/// piece. Decode a bounded lead-in in those cases and trim on the original
/// timeline. A seek late in a movie must not reread it from the beginning.
#[derive(Clone, Copy, Default)]
pub(crate) struct SegmentInput {
    origin: f64,
    preroll: bool,
    pub(crate) pad_audio_until: Option<u64>,
}

impl SegmentInput {
    // If a TV piece starts entirely after the picture ended, the usual
    // audio lead-in can have no frame for tpad to clone. Retry from the
    // same bounded preroll we use for non-indexed inputs.
    pub fn earlier_tv_input(&self) -> Option<Self> {
        (!self.preroll && self.pad_audio_until.is_some()).then_some(Self {
            preroll: true,
            ..*self
        })
    }

    pub fn new(format: &str, origin: f64, bitmap: bool) -> Self {
        Self {
            origin: if origin.is_finite() { origin } else { 0.0 },
            preroll: bitmap || matches!(format, "mpegts" | "mpeg"),
            pad_audio_until: None,
        }
    }

    pub fn append(
        &self,
        cmd: &mut Command,
        path: &Path,
        graph: &str,
        start_ms: u64,
        audio: Option<String>,
    ) {
        let lead = if self.preroll {
            12_000
        } else if audio.is_some() {
            AAC_LEAD_MS
        } else {
            0
        };
        let lead = start_ms.min(lead);
        let seek = start_ms - lead;
        if seek > 0 {
            cmd.args(["-ss", &format!("{:.3}", seek as f64 / 1000.)]);
        }
        // Read beyond the end of a piece to let the AAC encoder finish
        // with real samples. The extra video never reaches the scaler.
        let tail = if audio.is_some() { AAC_TAIL_MS } else { 0 };
        cmd.args([
            "-t",
            &format!("{:.3}", (lead + 4000 + tail) as f64 / 1000.),
            "-copyts",
            "-i",
        ])
        .arg(path);
        // A tail shorter than half an AAC frame can lie wholly between
        // packet boundaries. Preserve the existing empty-segment behavior.
        let pad_until = self
            .pad_audio_until
            .filter(|&end| audio.is_some() && end >= start_ms + 11);
        // FFmpeg 6 can exit successfully with only AAC when the seek lands
        // beyond the last picture. Trigger the TV's earlier-input retry.
        // Keep the retry itself and intentionally empty sub-frame tails valid.
        if pad_until.is_some() && start_ms > 0 && !self.preroll {
            cmd.args(["-abort_on", "empty_output_stream"]);
        }
        let filtered;
        let graph = if lead > 0 || tail > 0 {
            // The first decoded frame after a TS seek may be later than
            // the demuxer's audio start. Bound both ends on the same clock.
            let start = self.origin + start_ms as f64 / 1000.;
            // The final audio samples may outlast the picture. Hold its last
            // frame only as far as the end of this advertised TV segment.
            let (pad, end) = if let Some(duration) = pad_until {
                (
                    // Cover up to 12 seconds of preroll plus this piece. The
                    // following trim still limits the output to the time window.
                    "tpad=stop_mode=clone:stop_duration=16,",
                    self.origin + duration.min(start_ms + 4000) as f64 / 1000.,
                )
            } else {
                ("", start + 4.)
            };
            let window = format!("start={start:.6}:end={end:.6}");
            // A long audio outro can outlast even the full preroll. Once
            // we've tried cloning a real picture, fill any remaining time
            // with black. An empty video window can report EOF at the old
            // picture's timestamp. Anchor those frames to this segment
            // without shifting any real frames inside the window.
            let outro = if self.preroll && pad_until.is_some() && start_ms > 0 {
                format!(
                    "tpad=stop_mode=add:stop_duration=4,setpts='PTS+max(0,ceil({start:.6}/TB)-STARTPTS)',trim=end={end:.6},"
                )
            } else {
                String::new()
            };
            // Discard the lead-in before scaling. The subtitle decoder
            // still receives earlier packets and holds the active picture.
            filtered = graph.replacen("]scale=", &format!("]{pad}trim={window},{outro}scale="), 1);
            &filtered
        } else {
            graph
        };
        if let Some(map) = audio {
            aac(
                cmd,
                &map,
                self.origin,
                start_ms,
                4000,
                pad_until,
                Some(graph),
            );
        } else {
            cmd.args(["-filter_complex", graph]);
            cmd.args(["-map", "[out]"]);
        }
    }
}

const AAC_LEAD_MS: u64 = 350;
const AAC_TAIL_MS: u64 = 125;

/// The phone's audio-only stream uses the PC player's zero-based position.
/// Normalizing the file origin keeps its timing independent of the container.
pub(crate) fn sound_piece(
    cmd: &mut Command,
    path: &Path,
    track: usize,
    start_ms: u64,
    length_ms: u64,
    pad_until: Option<u64>,
) {
    let lead = start_ms.min(AAC_LEAD_MS);
    let seek = start_ms - lead;
    if seek > 0 {
        cmd.args(["-ss", &format!("{:.3}", seek as f64 / 1000.)]);
    }
    cmd.args([
        "-t",
        &format!("{:.3}", (lead + length_ms + AAC_TAIL_MS) as f64 / 1000.),
        "-copyts",
        "-start_at_zero",
        "-i",
    ])
    .arg(path);
    aac(
        cmd,
        &format!("0:a:{track}"),
        0.,
        start_ms,
        length_ms,
        // Four-second ADTS pieces start on whole or half AAC frames. Even
        // the shortest advertised tail needs to cross the half-frame boundary.
        pad_until.map(|end| end.max(start_ms + 11)),
        None,
    );
}

/// Four seconds is 187.5 AAC frames. Assign whole frames to each piece on
/// a common 48 kHz clock, independent of request order. Decode extra input
/// for the resampler, warm the encoder with eight frames, and keep only
/// packets belonging to this piece. Otherwise each fresh AAC encoder adds
/// priming and trailing silence, overlapping the next piece by ~32 ms.
fn aac(
    cmd: &mut Command,
    map: &str,
    origin: f64,
    start_ms: u64,
    length_ms: u64,
    pad_until: Option<u64>,
    video: Option<&str>,
) {
    const FRAME: i128 = 1024;
    let base = (origin * 48_000.).round() as i64;
    let boundary = |ms: u64| i128::from(base) + (i128::from(ms) * 48 + FRAME - 1) / FRAME * FRAME;
    let first = boundary(start_ms);
    let end = boundary((start_ms + length_ms).min(pad_until.unwrap_or(u64::MAX)));
    let warm = if start_ms == 0 {
        first
    } else {
        first - 8 * FRAME
    };
    // first_pts uses the input sample rate, so normalize it before aligning.
    // A TV buffers audio and video separately. Keep the advertised audio
    // timeline even after the last sample. An entirely silent piece has no
    // input timestamps, so anchor the padded samples to the same AAC clock.
    let pad = if pad_until.is_some() {
        format!(
            ",apad=whole_len={},asetpts=N/SR/TB+({warm})",
            end + 3 * FRAME - warm
        )
    } else {
        String::new()
    };
    let filter = format!(
        "aresample=48000,aresample=48000:first_pts={warm}{pad},atrim=end_pts={}",
        end + 3 * FRAME
    );
    // FFmpeg's noise bitstream filter with only a drop expression discards
    // whole encoded packets without modifying the retained samples.
    // Keep the very first priming packet so the decoder has its overlap
    // before playback begins. Later pieces already have that from the
    // preceding piece and must never send the same timestamp twice.
    let packets = if start_ms == 0 {
        format!("noise=drop='gte(pts,{end})'")
    } else {
        format!("noise=drop='lt(pts,{first})+gte(pts,{end})'")
    };
    if let Some(graph) = video
        && pad_until.is_some()
    {
        // With delayed audio, a separate apad graph can wait for the video
        // graph indefinitely. Schedule both outputs in one bounded graph.
        let combined = format!("{graph};[{map}]{filter}[aud]");
        cmd.args([
            "-filter_complex",
            &combined,
            "-map",
            "[out]",
            "-map",
            "[aud]",
        ]);
    } else {
        if let Some(graph) = video {
            cmd.args(["-filter_complex", graph, "-map", "[out]"]);
        }
        cmd.args(["-map", map, "-af", &filter]);
    }
    cmd.args([
        "-c:a", "aac", "-b:a", "160k", "-ac", "2", "-ar", "48000", "-bsf:a", &packets,
    ]);
}

/// The advertised duration can extend past the last frame of a track.
/// Like Core's TransportSegmenter.Empty, return two MPEG-TS null packets
/// for an in-range piece only when FFmpeg succeeded with no payload.
pub(crate) fn empty_segment() -> [u8; 376] {
    let mut bytes = [0xff; 376];
    for packet in bytes.as_chunks_mut::<188>().0 {
        packet[..4].copy_from_slice(&[0x47, 0x1f, 0xff, 0x10]);
    }
    bytes
}

pub(crate) fn image_subtitle(codec: &str) -> bool {
    matches!(
        codec,
        "hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle" | "xsub"
    )
}

// Decode a continuous test tone across piece boundaries. Checking duration
// alone misses overlapping AAC encoder delay and silence at each restart.
#[cfg(test)]
pub(crate) fn check_tone(pieces: &[Vec<u8>]) -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("joined.ts");
    std::fs::write(&path, pieces.concat())?;
    let probe = command("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "packet=pts",
            "-of",
            "json",
        ])
        .arg(&path)
        .output()?;
    anyhow::ensure!(
        probe.status.success(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let info: serde_json::Value = serde_json::from_slice(&probe.stdout)?;
    let packets = info["packets"].as_array().unwrap();
    // One 1024-sample frame at 48 kHz equals 1920 ticks at 90 kHz.
    assert!(packets.len() >= (pieces.len() - 1) * 187);
    for pair in packets.windows(2) {
        assert_eq!(
            pair[1]["pts"].as_i64().unwrap() - pair[0]["pts"].as_i64().unwrap(),
            1920,
            "{pair:?}"
        );
    }
    let decoded = command("ffmpeg")
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(path)
        .args([
            "-map", "0:a:0", "-ac", "1", "-ar", "48000", "-f", "s16le", "pipe:1",
        ])
        .output()?;
    anyhow::ensure!(
        decoded.status.success(),
        "{}",
        String::from_utf8_lossy(&decoded.stderr)
    );
    let pcm = &decoded.stdout;
    let margin = 4800 * 2;
    assert!(pcm.len() > (pieces.len() - 1) * 48000 * 4 * 2);
    for (i, window) in pcm[margin..pcm.len() - margin]
        .as_chunks::<{ 240 * 2 }>()
        .0
        .iter()
        .enumerate()
    {
        assert!(
            window
                .as_chunks::<2>()
                .0
                .iter()
                .any(|v| i16::from_le_bytes(*v).unsigned_abs() > 512),
            "Silent 5 ms window at {} ms",
            100 + i * 5
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tools_can_be_flat_or_in_the_desktop_ffmpeg_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let name = "ffprobe.exe";
        let nested = root.join("ffmpeg").join(name);
        assert!(bundled(root, name).is_none());
        std::fs::create_dir(root.join("ffmpeg")).unwrap();
        std::fs::write(&nested, []).unwrap();
        assert_eq!(bundled(root, name), Some(nested));
        std::fs::write(root.join(name), []).unwrap();
        assert_eq!(bundled(root, name), Some(root.join(name)));
    }
}
