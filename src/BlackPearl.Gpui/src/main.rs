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
mod phone;
mod player;
mod queues;
mod rooms;
mod scrollbar;
mod settings;
mod shell;
mod theme;
mod turn;
mod updates;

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
    base.map(|p| p.join("BlackPearl-GPUI-preview"))
}

// Only normal launches of the portable preview may set up background services.
// A launcher, custom profile or build tree must never register on the user's desktop.
fn background_profile(root: &std::path::Path) -> bool {
    if cfg!(test)
        || !cfg!(any(windows, target_os = "linux"))
        || default_profile().as_deref() != Some(root)
        || env::args_os().any(|arg| arg == "--data-dir")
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
    env::current_exe().is_ok_and(|exe| {
        !exe.ancestors().any(|p| {
            p.file_name().is_some_and(|s| s == "target") || p.join(".rustc_info.json").is_file()
        })
    })
}

struct Options {
    downloads: Option<acquisition::background::Invocation>,
    background: Option<phone::background::Window>,
    play: Option<phone::PhoneEvent>,
    phone_host: bool,
    signed_in: bool,
    default_profile_selected: bool,
    data: PathBuf,
    file: Option<PathBuf>,
}

impl Options {
    fn parse() -> Result<Self> {
        let mut args = env::args_os().skip(1);
        let mut data = env::var_os("BLACKPEARL_GPUI_DATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let mut file = None;
        let mut downloads = None;
        let mut phone_host = false;
        let mut signed_in = false;
        let mut play = None;
        let mut position_ms = 0;
        let mut queue = None;
        while let Some(arg) = args.next() {
            if arg == "--episode-link" {
                let link = args.next().context("Missing notification action.")?;
                let link = link.to_string_lossy();
                anyhow::ensure!(
                    link.to_ascii_lowercase()
                        .starts_with("blackpearl-gpui-downloads:")
                        && env::args_os().count() == 3,
                    "Invalid notification action."
                );
                downloads = Some(
                    acquisition::background::parse(&link).context("Invalid notification link.")?,
                );
            } else if let Some(command) = acquisition::background::parse(&arg.to_string_lossy()) {
                anyhow::ensure!(
                    env::args_os().count() == 2,
                    "Use one episode action at a time."
                );
                downloads = Some(command);
            } else if arg == "--data-dir" {
                data = Some(PathBuf::from(
                    args.next().context("Missing directory after --data-dir")?,
                ));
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
                position_ms = args
                    .next()
                    .context("Missing playback position")?
                    .to_string_lossy()
                    .parse::<i64>()?
                    .max(0);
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
        // Keep the preview separate from the installed app, including on Windows.
        let default_profile_selected = data.is_none();
        let data = data
            .or_else(default_profile)
            .context("No profile directory. Specify --data-dir")?;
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
    let library = Library::open(&options.data)?;
    let startup = std::rc::Rc::new(std::cell::Cell::new(Ok(())));
    let outcome = startup.clone();
    gpui_platform::application().run(move |cx: &mut App| {
        theme::initialize_fonts(cx);
        input::bind_keys(cx);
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
            move |window, cx| cx.new(|cx| shell::Shell::new(library, options, handoff, window, cx)),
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
