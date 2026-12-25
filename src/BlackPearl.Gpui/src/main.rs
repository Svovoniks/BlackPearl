#![cfg_attr(windows, windows_subsystem = "windows")]

mod acquisition;
mod browse;
mod handoff;
mod input;
mod library;
mod lookup;
mod media_tools;
mod phone;
mod player;
mod queues;
mod rooms;
mod settings;
mod shell;
mod theme;

use std::{env, path::PathBuf};

use anyhow::{Context, Result};
use gpui::{
    App, Bounds, TitlebarOptions, WindowBounds, WindowDecorations, WindowOptions, prelude::*, px,
    size,
};
use library::Library;

struct Options {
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
        while let Some(arg) = args.next() {
            if arg == "--data-dir" {
                data = Some(PathBuf::from(
                    args.next().context("Missing directory after --data-dir")?,
                ));
            } else if file.is_some() || arg.to_string_lossy().starts_with('-') {
                anyhow::bail!("Usage: blackpearl [--data-dir DIRECTORY] [MEDIA_FILE]");
            } else {
                file = Some(PathBuf::from(arg));
            }
        }
        // Keep the preview separate from the installed app, including on Windows.
        let data = data
            .or_else(|| {
                let base = if cfg!(windows) {
                    env::var_os("LOCALAPPDATA").map(PathBuf::from)
                } else if cfg!(target_os = "macos") {
                    env::var_os("HOME")
                        .map(|p| PathBuf::from(p).join("Library/Application Support"))
                } else {
                    env::var_os("XDG_DATA_HOME")
                        .map(PathBuf::from)
                        .filter(|p| p.is_absolute())
                        .or_else(|| {
                            env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share"))
                        })
                };
                base.map(|p| p.join("BlackPearl-GPUI-preview"))
            })
            .context("No profile directory. Specify --data-dir")?;
        Ok(Self { data, file })
    }
}

fn main() -> Result<()> {
    let options = Options::parse()?;
    let handoff = match handoff::Handoff::open(&options.data, options.file.as_deref()) {
        Ok(None) => return Ok(()),
        Ok(Some(receiver)) => Some(receiver),
        Err(error) => {
            eprintln!("File handoff unavailable. Opening a separate window. {error}");
            None
        }
    };
    let library = Library::open(&options.data)?;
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
        cx.open_window(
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
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
    Ok(())
}
