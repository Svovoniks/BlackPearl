#![cfg_attr(windows, windows_subsystem = "windows")]

mod acquisition;
mod browse;
mod diagnostics;
mod handoff;
mod input;
#[cfg(all(test, feature = "desktop-interop"))]
mod interop;
mod library;
mod lookup;
mod media_tools;
mod onnx;
mod phone;
mod player;
mod profile;
mod queues;
mod rooms;
mod scrollbar;
mod settings;
mod shell;
mod theme;
mod turn;
mod updates;
mod window_controls;

use std::{env, path::PathBuf};

use anyhow::{Context, Result};
use gpui::{
    App, Bounds, TitlebarOptions, WindowBounds, WindowDecorations, WindowOptions, prelude::*, px,
    size,
};
use library::Library;
const VERSION: &str = env!("BLACKPEARL_VERSION");

fn bundled_tmdb() -> Option<&'static str> {
    #[cfg(bundled_tmdb_file)]
    let key = Some(include_str!(env!("BLACKPEARL_TMDB_PATH")));
    #[cfg(not(bundled_tmdb_file))]
    let key = option_env!("BLACKPEARL_TMDB_API_KEY");
    provider_key(key)
}

fn bundled_subtitles() -> Option<&'static str> {
    #[cfg(bundled_opensubtitles_file)]
    let key = Some(include_str!(env!("BLACKPEARL_OPENSUBTITLES_PATH")));
    #[cfg(not(bundled_opensubtitles_file))]
    let key = option_env!("BLACKPEARL_OPENSUBTITLES_API_KEY");
    provider_key(key)
}

fn provider_key(value: Option<&str>) -> Option<&str> {
    value
        .map(|v| v.trim().trim_start_matches('\u{feff}').trim())
        .filter(|v| !v.is_empty())
}

fn default_profile() -> Option<PathBuf> {
    profile::default_directory().ok()
}

// A launcher, custom profile or build tree must never register on the user's desktop.
fn background_profile(root: &std::path::Path) -> bool {
    if cfg!(test)
        || (cfg!(feature = "stable-desktop") && !profile::production())
        || !cfg!(any(windows, target_os = "linux"))
        || default_profile().as_deref() != Some(root)
        || (env::args_os().any(|arg| arg == "--data-dir")
            && profile::legacy_background(&env::args_os().skip(1).collect::<Vec<_>>()).is_none())
        || [
            "BLACKPEARL_DEV_LAUNCH",
            "BLACKPEARL_GPUI_DATA",
            "BLACKPEARL_DATA",
            "WATCHROOM_DATA",
        ]
        .iter()
        .any(|key| env::var_os(key).is_some())
    {
        return false;
    }
    !profile::development_tree()
}

struct Options {
    downloads: Option<acquisition::background::Invocation>,
    background: Option<phone::background::Window>,
    play: Option<phone::PhoneEvent>,
    phone_host: bool,
    signed_in: bool,
    default_profile_selected: bool,
    updated: bool,
    data: PathBuf,
    file: Option<PathBuf>,
}

impl Options {
    fn parse() -> Result<Self> {
        Self::parse_args(env::args_os().skip(1).collect())
    }

    fn parse_args(mut args: Vec<std::ffi::OsString>) -> Result<Self> {
        if let Some(command) = profile::legacy_background(&args) {
            args = vec![command.to_owned()];
        }
        let count = args.len();
        let mut args = args.into_iter();
        let mut data = profile::override_directory();
        let mut updated = false;
        let mut file = None;
        let mut downloads = None;
        let mut phone_host = false;
        let mut signed_in = false;
        let mut play = None;
        let mut position_ms = None;
        let mut queue = None;
        while let Some(arg) = args.next() {
            if arg == "--updated" && cfg!(feature = "stable-desktop") {
                updated = true;
            } else if arg == "--episode-link" {
                let link = args.next().context("Missing notification action.")?;
                let link = link.to_string_lossy();
                anyhow::ensure!(
                    acquisition::background::is_link(&link) && count == 2,
                    "Invalid notification action."
                );
                downloads = Some(
                    acquisition::background::parse(&link).context("Invalid notification link.")?,
                );
            } else if let Some(command) = acquisition::background::parse(&arg.to_string_lossy()) {
                anyhow::ensure!(count == 1, "Use one episode action at a time.");
                downloads = Some(command);
            } else if arg == "--data-dir" {
                let path = args
                    .next()
                    .filter(|s| !s.is_empty() && !s.to_string_lossy().starts_with("--"))
                    .context("Missing directory after --data-dir")?;
                data = Some(PathBuf::from(path));
            } else if arg == "--phone-host" {
                phone_host = true;
            } else if arg == "--signed-in" {
                signed_in = true;
            } else if arg == "--play-id" {
                let id = args
                    .next()
                    .context("Missing media ID")?
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("Invalid media ID"))?;
                anyhow::ensure!(!id.is_empty() && id.len() <= 256, "Invalid media ID");
                play = Some(id);
            } else if arg == "--play-position" {
                let ms = args
                    .next()
                    .context("Missing playback position")?
                    .to_string_lossy()
                    .parse::<i64>()?;
                position_ms = Some(ms.max(0));
            } else if arg == "--play-queue" {
                queue = Some(serde_json::from_str::<(String, usize)>(
                    &args.next().context("Missing queue")?.to_string_lossy(),
                )?);
            } else if file.is_some() || arg.to_string_lossy().starts_with('-') {
                anyhow::bail!("Usage: blackpearl [--data-dir DIRECTORY] [MEDIA_FILE]");
            } else {
                file = Some(PathBuf::from(arg));
            }
        }
        let default_profile_selected = data.is_none();
        let data = match data {
            Some(path) => path,
            None => profile::default_directory()?,
        };
        anyhow::ensure!(
            !signed_in || phone_host,
            "--signed-in requires --phone-host"
        );
        anyhow::ensure!(
            !phone_host || (file.is_none() && play.is_none()),
            "The phone host cannot open media"
        );
        anyhow::ensure!(play.is_none() || file.is_none(), "Specify one video");
        let play = play.map(|id| phone::PhoneEvent::Play {
            id,
            position_ms,
            queue,
        });
        Ok(Self {
            data,
            file,
            background: None,
            downloads,
            play,
            phone_host,
            signed_in,
            default_profile_selected,
            updated,
        })
    }
}

struct Import {
    source: PathBuf,
    destination: PathBuf,
    mappings: Vec<(PathBuf, PathBuf)>,
}

impl Import {
    fn parse(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<Self> {
        let path = |value: Option<std::ffi::OsString>| {
            value
                .filter(|p| !p.is_empty() && !p.to_string_lossy().starts_with("--"))
                .map(PathBuf::from)
                .context("Expected a folder path.")
        };
        let source = path(args.next())?;
        anyhow::ensure!(
            args.next().as_deref() == Some(std::ffi::OsStr::new("--data-dir")),
            "Choose a new library folder with --data-dir DESTINATION."
        );
        let destination = path(args.next())?;
        let mut mappings = Vec::new();
        while let Some(option) = args.next() {
            anyhow::ensure!(option == "--map-folder", "Expected --map-folder OLD NEW.");
            mappings.push((path(args.next())?, path(args.next())?));
        }
        Ok(Self {
            source,
            destination,
            mappings,
        })
    }
}

fn main() -> Result<()> {
    if env::args_os()
        .skip(1)
        .eq([std::ffi::OsStr::new("--version")])
    {
        let label = if profile::STABLE {
            "BlackPearl"
        } else {
            "BlackPearl GPUI preview"
        };
        println!("{label} {VERSION}");
        return Ok(());
    }
    if updates::check_install_requested() {
        return updates::check_install();
    }
    // Do this before opening the destination profile or starting any services.
    let mut args = env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--import-library")) {
        let import = Import::parse(args)?;
        let count = library::import_profile(&import.source, &import.destination, &import.mappings)?;
        println!(
            "Imported {count} items into {}",
            import.destination.display()
        );
        return Ok(());
    }
    let mut log = None;
    let result = Options::parse().and_then(|options| {
        if cfg!(feature = "stable-desktop") {
            Library::backup_for_upgrade(&options.data)
                .context("Could not prepare the library for the BlackPearl update")?;
        }
        log = diagnostics::start(&options.data);
        run(options)
    });
    player::finish_shutdown();
    if let Some(log) = log {
        if result.is_err() {
            diagnostics::record("app.start.failed", &[]);
        }
        log.finish();
    }
    if env::var_os("BLACKPEARL_DEV_LAUNCH").as_deref() == Some(std::ffi::OsStr::new("1"))
        && let Ok(exe) = env::current_exe()
    {
        // Keep the launch marker through native decoder/driver teardown.
        let ready = exe.with_file_name(format!(".blackpearl-{}.ready", std::process::id()));
        let _ = std::fs::remove_file(ready);
        if let Err(error) = &result {
            let file = exe.with_file_name(format!(".blackpearl-{}.failed", std::process::id()));
            let _ = std::fs::write(file, format!("{error:#}"));
        }
    }
    #[cfg(windows)]
    if let Err(error) = &result
        && profile::production()
        && !env::args_os().any(|arg| arg == "--phone-host" || arg == "--check-episodes")
    {
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        use windows::core::{HSTRING, w};
        let message = HSTRING::from(format!("BlackPearl could not start.\n\n{error:#}"));
        // The installed Windows app has no console to display startup errors.
        unsafe {
            let _ = MessageBoxW(None, &message, w!("BlackPearl"), MB_OK | MB_ICONERROR);
        }
    }
    result
}

fn run(mut options: Options) -> Result<()> {
    if let Some(command) = options.downloads.clone()
        && acquisition::background::dispatch(&options.data, command)?
    {
        return Ok(());
    }
    if options.phone_host {
        if options.default_profile_selected {
            phone::background::run(&options.data, options.signed_in)?;
        }
        return Ok(());
    }
    let handoff = match handoff::Handoff::open(
        &options.data,
        options.file.as_deref(),
        options.downloads.is_some(),
    ) {
        Ok(None) => return Ok(()),
        Ok(Some(receiver)) => Some(receiver),
        Err(error) => {
            eprintln!("File handoff unavailable. Opening a separate window. {error}");
            None
        }
    };
    if options.default_profile_selected {
        options.background = phone::background::Window::claim(&options.data);
    }
    let collection = shell::Startup::open(&options.data)?;
    let startup = std::rc::Rc::new(std::cell::Cell::new(Ok(())));
    let outcome = startup.clone();
    let platform = gpui_platform::current_platform(false);
    gpui::Application::with_platform(platform.clone()).run(move |cx: &mut App| {
        cx.set_global(player::CursorPlatform(platform));
        theme::initialize_fonts(cx);
        #[cfg(any(windows, target_os = "linux"))]
        theme::initialize_motion(cx);
        input::bind_keys(&options.data, cx);
        let bounds = Bounds::centered(None, size(px(1280.), px(850.)), cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(900.), px(640.))),
                window_decorations: Some(WindowDecorations::Client),
                // Video stays visible while another window has keyboard focus.
                inactive_frame_interval: None,
                titlebar: Some(TitlebarOptions {
                    title: Some("BlackPearl".into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                app_owns_titlebar_drag: true,
                icon: image::load_from_memory(include_bytes!(
                    "../../BlackPearl.Desktop/Assets/BlackPearl.png"
                ))
                .ok()
                .map(|img| std::sync::Arc::new(img.to_rgba8())),
                app_id: Some("BlackPearl".into()),
                ..Default::default()
            },
            move |window, cx| {
                // The Windows installer waits until the new window has drawn.
                if options.updated {
                    let root = options.data.clone();
                    window.on_next_frame(move |_, _| {
                        if let Err(error) = profile::signal_update(&root) {
                            eprintln!("Could not signal update startup: {error}");
                        }
                    });
                }
                cx.new(|cx| shell::Shell::new(collection, options, handoff, window, cx))
            },
        );
        // A failed renderer never fires on_window_closed. End the event loop
        // and return the error to the launcher instead of idling without UI.
        cx.spawn(async move |cx| {
            if let Err(error) = opening.await {
                outcome.set(Err(error.context("Could not open the BlackPearl window")));
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
    startup.replace(Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_require_explicit_paths_and_complete_pairs() {
        let parse = |args: &[&str]| Import::parse(args.iter().map(std::ffi::OsString::from));
        let options = parse(&[
            "Old profile",
            "--data-dir",
            "New profile",
            "--map-folder",
            "D:",
            "/films",
            "--map-folder",
            "E:",
            "/tv",
        ])
        .unwrap();
        assert_eq!(options.mappings.len(), 2);
        assert_eq!(options.mappings[1].1, PathBuf::from("/tv"));
        for bad in [
            &["", "--data-dir", "dest"][..],
            &["src"],
            &["src", "--data-dir", "--map-folder", "D:", "/films"],
            &["src", "--data-dir", "dest", "--map-folder", "D:"],
            &["src", "--data-dir", "dest", "--phone-host"],
        ] {
            assert!(parse(bad).is_err());
        }
    }
}
