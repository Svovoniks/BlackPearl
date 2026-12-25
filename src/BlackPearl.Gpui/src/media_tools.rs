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
