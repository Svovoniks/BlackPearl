use super::*;
use std::sync::Arc;

const RELEASES: &str = "https://github.com/Svovoniks/BlackPearl/releases/latest";
#[derive(Default)]
pub(super) struct Updates {
    busy: bool,
    result: Option<String>,
    timer: Option<Task<()>>,
    include_names: bool,
}

fn released_version() -> Result<String> {
    let reply = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(25))
        .user_agent(concat!("BlackPearl/", env!("CARGO_PKG_VERSION")))
        .build()?
        .get("https://api.github.com/repos/Svovoniks/BlackPearl/releases/latest")
        .send()?
        .error_for_status()?
        .json::<Value>()?;
    let version = reply["tag_name"]
        .as_str()
        .ok_or_else(|| anyhow!("No published version found."))?;
    Ok(format!("Latest published desktop release · {version}"))
}
impl Settings {
    pub(super) fn load_diagnostics(&mut self) {
        self.updates.include_names = self
            .root
            .as_ref()
            .is_some_and(|path| path.join("crash-reports-file-names").exists());
    }
    fn check_updates(&mut self, cx: &mut Context<Self>) {
        if self.updates.busy {
            return;
        }
        self.updates.busy = true;
        let request = cx.background_executor().spawn(async { released_version() });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |s, cx| {
                s.updates.busy = false;
                s.updates.result =
                    Some(result.unwrap_or_else(|e| format!("Couldn't check for updates. {e}")));
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn schedule_updates(&mut self, cx: &Context<Self>) {
        // A local development build doesn't check automatically or install release artifacts.
        if cfg!(debug_assertions)
            || std::env::var_os("BLACKPEARL_DISABLE_UPDATES").as_deref() == Some("1".as_ref())
        {
            return;
        }
        self.updates.timer = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(15))
                .await;
            loop {
                if view
                    .update(cx, |s, cx| {
                        if s.checked("autoUpdates") {
                            s.check_updates(cx);
                        }
                    })
                    .is_err()
                {
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_secs(6 * 60 * 60))
                    .await;
            }
        }));
    }
    pub(super) fn updates_page(&self, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let status = format!(
            "Version {} · This preview doesn't install desktop updates.",
            env!("CARGO_PKG_VERSION")
        );
        let mut update = self
            .card()
            .child(title("App updates"))
            .child(self.toggle(
                "autoUpdates",
                "Automatically check for updates",
                self.updates.timer.is_some(),
                cx,
            ))
            .child(self.hint(if self.updates.timer.is_some() {
                "Checks at startup and every six hours. Update preferences save immediately."
            } else {
                "Automatic checks are disabled in this build."
            }))
            .child(
                row()
                    .mt(px(14.))
                    .mb(px(8.))
                    .gap(px(16.))
                    .flex_wrap()
                    .child(self.button(
                        "check-release",
                        if self.updates.busy {
                            "Checking…"
                        } else {
                            "Check for updates"
                        },
                        !self.updates.busy,
                        cx,
                        |s, _, cx| {
                            s.check_updates(cx);
                            Ok(())
                        },
                    ))
                    .child(self.link("Release notes", RELEASES, cx)),
            )
            .child(self.hint(status));
        if let Some(result) = &self.updates.result {
            update = update.child(self.hint(result.clone()).text_color(t.accent));
        }
        let diagnostics=self.card().child(title("Diagnostics"))
            .child(self.hint("For connection or playback issues, share logs from both devices."))
            .child(row().mt(px(12.)).child(self.button("open-logs","Open logs folder",true,cx,|s,_,cx|{
                let path=s.root.as_ref().ok_or_else(||anyhow!("No data directory."))?.join("logs");
                std::fs::create_dir_all(&path)?;
                cx.open_with_system(&path);Ok(())
            })))
            .child(self.switch("crash","Send crash reports",false,false,cx,|_,_,_|Ok(())).mt(px(16.)))
            .child(self.hint("This build doesn't send crash reports."))
            .child(self.switch("logs","Send the app's log",false,false,cx,|_,_,_|Ok(())).mt(px(16.)))
            .child(self.hint("Crash reports also say what the app did in the minutes before, such as joining a room, connecting a phone or changing a queue. Only the app's own notes, never titles, names, file paths or addresses."))
            .child(self.switch("names","Include names of files that weren't identified",self.updates.include_names,false,cx,|_,_,_|Ok(())).mt(px(16.)))
            .child(self.hint("Adds the names of files BlackPearl couldn't identify or look up, from your library folder down (Shows/Some Show/S01E01.mkv), so identification can be fixed for them. Off unless you turn it on."));
        let logo = Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../../../BlackPearl.Desktop/Assets/Tmdb.png").to_vec(),
        ));
        let about=self.card().child(title("About"))
            .child(self.hint("BlackPearl for Windows and Linux, built with Rust and GPUI. Peer connections by WebRTC. Voice chat by Opus and CPAL. Artwork by TVmaze (https://www.tvmaze.com, CC BY-SA), Wikipedia, and TMDB."))
            .child(img(logo).w(px(200.)).h(px(15.)).mt(px(16.)).mb(px(6.)))
            .child(row().child(self.link("The Movie Database","https://www.themoviedb.org",cx)))
            .child(self.hint("This application uses TMDB and the TMDB APIs but is not endorsed, certified, or otherwise approved by TMDB.").mt(px(10.)))
            .child(self.hint("Streaming-provider data supplied by JustWatch via TMDB.").mt(px(10.)))
            .child(row().child(self.link("JustWatch","https://www.justwatch.com/",cx)));
        col().child(update).child(diagnostics).child(about)
    }
}
