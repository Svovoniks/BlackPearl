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
