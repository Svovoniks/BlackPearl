//! The installed desktop app keeps the directory chosen by the WPF version.
//! In particular, absolute artwork paths and credentials are tied to this path.
use anyhow::{Context, Result};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
};

pub(crate) const STABLE: bool = cfg!(all(feature = "stable-desktop", not(debug_assertions)));

// Preserve overrides in shortcuts and scheduled tasks created before the rename.
pub(crate) fn setting(name: &str) -> Option<OsString> {
    setting_from(name, |key| env::var_os(key))
}

fn setting_from(name: &str, get: impl Fn(&str) -> Option<OsString>) -> Option<OsString> {
    ["BLACKPEARL_", "WATCHROOM_"]
        .iter()
        .find_map(|prefix| get(&format!("{prefix}{name}")).filter(|value| !value.is_empty()))
}

pub(crate) fn development_tree() -> bool {
    let Ok(exe) = env::current_exe() else {
        return true;
    };
    exe.ancestors().any(|p| {
        p.file_name().is_some_and(|s| s == "target") || p.join(".rustc_info.json").is_file()
    })
}

pub(crate) fn production() -> bool {
    STABLE && !cfg!(test) && env::var_os("BLACKPEARL_DEV_LAUNCH").is_none() && !development_tree()
}

fn choose(base: &Path, stable: bool, windows: bool) -> Result<PathBuf> {
    if !stable {
        return Ok(base.join("BlackPearl-GPUI-preview"));
    }
    let current = base.join("BlackPearl");
    // Program.DefaultData in the old Windows app prefers BlackPearl when both
    // exist. Propagate access errors rather than creating an empty replacement.
    if windows && !current.join("library.db").try_exists()? {
        let former = base.join("Watchroom");
        if former.join("library.db").try_exists()? {
            return Ok(former);
        }
    }
    Ok(current)
}

pub(crate) fn default_directory() -> Result<PathBuf> {
    let base = if cfg!(windows) {
        env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        env::var_os("HOME").map(|p| PathBuf::from(p).join("Library/Application Support"))
    } else {
        env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share")))
    };
    let base = base
        .filter(|p| p.is_absolute())
        .context("No profile directory. Specify --data-dir")?;
    choose(&base, production(), cfg!(windows))
}

fn configured(stable: bool, get: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let keys: &[&str] = if stable {
        &["BLACKPEARL_GPUI_DATA", "BLACKPEARL_DATA", "WATCHROOM_DATA"]
    } else {
        &["BLACKPEARL_GPUI_DATA"]
    };
    keys.iter()
        .find_map(|key| get(key).filter(|v| !v.is_empty()).map(PathBuf::from))
}

pub(crate) fn override_directory() -> Option<PathBuf> {
    configured(production(), |key| env::var_os(key))
}

// WPF installed these commands before the update. A custom --data-dir must
// never acquire the default profile's background services, or vice versa.
fn legacy_command<'a>(args: &'a [OsString], default: &Path) -> Option<&'a OsStr> {
    let (dir, command) = match args {
        [command, flag, dir]
            if flag == "--data-dir"
                && (command == "--check-episodes" || command == "--phone-host") =>
        {
            (dir, command)
        }
        [flag, dir, link]
            if flag == "--data-dir"
                && crate::acquisition::background::is_link(&link.to_string_lossy()) =>
        {
            (dir, link)
        }
        _ => return None,
    };
    (Path::new(dir) == default).then_some(command.as_os_str())
}

pub(crate) fn legacy_background(args: &[OsString]) -> Option<&OsStr> {
    if args.len() != 3 || !cfg!(windows) || !production() || override_directory().is_some() {
        return None;
    }
    legacy_command(args, &default_directory().ok()?)
}

pub(crate) fn signal_update(root: &Path) -> Result<()> {
    let updates = root.join("updates");
    fs::create_dir_all(&updates)?;
    fs::write(updates.join("ready"), b"ready")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_settings_prefer_current_nonempty_values_then_legacy() {
        for (current, legacy, expected) in [
            (Some("on"), Some("off"), Some("on")),
            (Some(""), Some("off"), Some("off")),
            (None, Some("off"), Some("off")),
            (Some(""), None, None),
        ] {
            let actual = setting_from("PHONE_LAN", |key| match key {
                "BLACKPEARL_PHONE_LAN" => current.map(OsString::from),
                "WATCHROOM_PHONE_LAN" => legacy.map(OsString::from),
                _ => unreachable!(),
            });
            assert_eq!(actual, expected.map(OsString::from));
        }
    }

    #[test]
    fn only_stable_windows_adopts_the_old_watchroom_directory() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path();
        let former = base.join("Watchroom");
        let current = base.join("BlackPearl");
        fs::create_dir(&former)?;
        fs::create_dir(&current)?;
        assert_eq!(choose(base, true, true)?, current);
        fs::write(former.join("library.db"), "legacy")?;
        assert_eq!(choose(base, true, true)?, former);
        assert_eq!(choose(base, true, false)?, current);
        assert_eq!(
            choose(base, false, true)?,
            base.join("BlackPearl-GPUI-preview")
        );
        fs::write(current.join("library.db"), "current")?;
        assert_eq!(choose(base, true, true)?, current);
        Ok(())
    }

    #[test]
    fn configured_profiles_obey_wpf_precedence_only_in_production() {
        let read = |values: [&str; 3], stable| {
            configured(stable, |key| {
                Some(OsString::from(match key {
                    "BLACKPEARL_GPUI_DATA" => values[0],
                    "BLACKPEARL_DATA" => values[1],
                    "WATCHROOM_DATA" => values[2],
                    _ => unreachable!(),
                }))
            })
        };
        assert_eq!(read(["", "current", "old"], false), None);
        assert_eq!(read(["", "", "old"], true), Some("old".into()));
        assert_eq!(read(["", "current", "old"], true), Some("current".into()));
        for stable in [true, false] {
            assert_eq!(
                read(["test", "current", "old"], stable),
                Some("test".into())
            );
        }
    }

    #[test]
    fn old_background_tasks_are_scoped_to_the_default_directory() {
        let check = |args: &[&str]| {
            let args = args.iter().map(OsString::from).collect::<Vec<_>>();
            legacy_command(&args, Path::new("default")).map(OsStr::to_owned)
        };
        for command in ["--phone-host", "--check-episodes"] {
            assert_eq!(
                check(&[command, "--data-dir", "default"]),
                Some(command.into())
            );
            assert_eq!(check(&[command, "--data-dir", "scratch"]), None);
        }
        let link = if cfg!(feature = "stable-desktop") {
            "blackpearl-downloads:open"
        } else {
            "blackpearl-gpui-downloads:open"
        };
        assert_eq!(check(&["--data-dir", "default", link]), Some(link.into()));
        assert_eq!(check(&["--data-dir", "scratch", link]), None);
        assert_eq!(check(&["--data-dir", "default", "file.mp4"]), None);
        assert_eq!(check(&["--data-dir", "default", "--updated"]), None);
        assert_eq!(
            check(&["--check-episodes", "--data-dir", "default", "extra"]),
            None
        );
    }

    #[test]
    fn installer_ready_file_goes_in_the_selected_profile_only() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("Watchroom");
        signal_update(&dir)?;
        assert_eq!(fs::read(dir.join("updates/ready"))?, b"ready");
        assert!(!temp.path().join("BlackPearl").exists());
        Ok(())
    }
    #[test]
    fn diagnostics_respect_both_names_without_sending_anything() {
        use std::process::Command;
        if let Some(expected) = env::var_os("BLACKPEARL_TEST_DIAGNOSTICS") {
            assert_eq!(
                crate::diagnostics::directory(Path::new("profile")),
                PathBuf::from(expected)
            );
            return;
        }
        for (current, expected) in [("", "old logs"), ("new logs", "new logs")] {
            assert!(
                Command::new(env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "profile::tests::diagnostics_respect_both_names_without_sending_anything"
                    ])
                    .env("BLACKPEARL_TEST_DIAGNOSTICS", expected)
                    .env("BLACKPEARL_DIAGNOSTICS", current)
                    .env("WATCHROOM_DIAGNOSTICS", "old logs")
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }
}
