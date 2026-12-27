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
        && let Some(path) = env::var_os("BLACKPEARL_FFMPEG").filter(|p| !p.is_empty())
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

/// Indexed files can seek directly to a piece. MPEG streams can seek
/// *past* the preceding keyframe, and a bitmap cue can start in a previous
/// piece. Decode a bounded lead-in in those cases and trim on the original
/// timeline. A seek late in a movie must not reread it from the beginning.
#[derive(Default)]
pub(crate) struct SegmentInput {
    origin: f64,
    preroll: bool,
}

impl SegmentInput {
    pub fn new(format: &str, origin: f64, bitmap: bool) -> Self {
        Self {
            origin: if origin.is_finite() { origin } else { 0.0 },
            preroll: bitmap || matches!(format, "mpegts" | "mpeg"),
        }
    }

    pub fn append(&self, cmd: &mut Command, path: &Path, graph: &str, start_ms: u64, audio: bool) {
        let lead = if self.preroll {
            start_ms.min(12_000)
        } else {
            0
        };
        let seek = start_ms - lead;
        if seek > 0 {
            cmd.args(["-ss", &format!("{:.3}", seek as f64 / 1000.)]);
        }
        cmd.args([
            "-t",
            &format!("{:.3}", (lead + 4000) as f64 / 1000.),
            "-copyts",
            "-i",
        ])
        .arg(path);
        if lead > 0 {
            // The first decoded frame after a TS seek may be later than
            // the demuxer's audio start. Bound both ends on the same clock.
            let start = self.origin + start_ms as f64 / 1000.;
            let window = format!("start={start:.6}:end={:.6}", start + 4.);
            // Discard the lead-in before scaling. The subtitle decoder
            // still receives earlier packets and holds the active picture.
            let filtered = graph.replacen("]scale=", &format!("]trim={window},scale="), 1);
            cmd.args(["-filter_complex", &filtered]);
            if audio {
                cmd.args(["-af", &format!("atrim={window}")]);
            }
        } else {
            cmd.args(["-filter_complex", graph]);
        }
        cmd.args(["-map", "[out]"]);
    }
}

pub(crate) fn image_subtitle(codec: &str) -> bool {
    matches!(
        codec,
        "hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle" | "xsub"
    )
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
