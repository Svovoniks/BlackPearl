use super::*;
use crate::diagnostics::reports::{self, Policy, Preference};
use std::sync::Arc;

use crate::updates::{self, Installation, InstallerAction, Update};

pub(crate) struct UpdateCard {
    pub title: String,
    pub message: String,
    pub progress: Option<u8>,
    pub downloaded: bool,
}

#[derive(Default)]
pub(super) struct Updates {
    installation: Option<Installation>,
    downloaded_deb: Option<PathBuf>,
    busy: bool,
    available: Option<Update>,
    progress: Option<u8>,
    starting_installer: bool,
    error: Option<String>,
    result: Option<String>,
    timer: Option<Task<()>>,
    reporting: Policy,
}

impl Updates {
    fn check_target(&self, manual: bool) -> Option<Installation> {
        // A timer must not replace Show package with a fresh download
        // while the user is confirming installation or looking for the file.
        if self.busy || self.progress.is_some() || (!manual && self.downloaded_deb.is_some()) {
            return None;
        }
        self.installation
    }
}

impl Settings {
    pub(super) fn load_diagnostics(&mut self) {
        self.updates.reporting = self.root.as_deref().map(Policy::read).unwrap_or_default();
    }
    fn reporting(&mut self, preference: Preference, enabled: bool) -> Result<()> {
        let root = self
            .root
            .as_deref()
            .ok_or_else(|| anyhow!("No data directory."))?;
        self.updates.reporting = Policy::change(root, preference, enabled)?;
        Ok(())
    }
    fn check_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        let Some(installation) = self.updates.check_target(manual) else {
            return;
        };
        self.updates.busy = true;
        if manual {
            self.updates.result = Some("Checking GitHub releases…".into());
        }
        let request = cx
            .background_executor()
            .spawn(async move { updates::check(installation) });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |s, cx| {
                s.updates.busy = false;
                match result {
                    Ok(Some(update)) => {
                        s.updates.result =
                            Some(format!("Version {} is available.", update.version));
                        let dismissed = s.library.setting("dismissedUpdate").ok().flatten();
                        if manual || dismissed.as_ref() != Some(&update.version) {
                            s.updates.downloaded_deb = None;
                            s.updates.available = Some(update);
                            s.updates.error = None;
                        }
                    }
                    Ok(None) => {
                        s.updates.downloaded_deb = None;
                        s.updates.available = None;
                        s.updates.result = Some(format!(
                            "Version {} · No newer release available.",
                            crate::VERSION
                        ));
                    }
                    Err(e) if manual => {
                        s.updates.result = Some(format!("Could not check for updates. {e}"))
                    }
                    Err(_) => {}
                }
                cx.emit(SettingsEvent::UpdateChanged);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn update_offer(&self) -> Option<UpdateCard> {
        let update = self.updates.available.as_ref()?;
        if let Some(path) = &self.updates.downloaded_deb {
            return Some(UpdateCard {
                title: format!("BlackPearl {} downloaded", update.version),
                message: format!(
                    "Confirm the update in your system installer, then restart BlackPearl. If no installer opens, choose Show package and run this command in that folder.\n\nsudo apt install ./{}",
                    path.file_name()?.to_string_lossy()
                ),
                progress: None,
                downloaded: true,
            });
        }
        let message = if self.updates.progress.is_some() {
            "Downloading and verifying the installer…".to_owned()
        } else if let Some(error) = &self.updates.error {
            format!("Update failed. {error}")
        } else if update.installation == Installation::Debian {
            format!(
                "Download and verify the Debian package ({:.1} MB) from GitHub. Confirm the update in your system installer, then restart BlackPearl. Your library and settings are kept.",
                update.size as f64 / 1048576.
            )
        } else {
            format!(
                "Download and install the latest version from GitHub ({:.1} MB). The app will close and reopen. Your library and settings are kept.",
                update.size as f64 / 1048576.
            )
        };
        Some(UpdateCard {
            title: format!("BlackPearl {} is available", update.version),
            message,
            progress: self.updates.progress,
            downloaded: false,
        })
    }

    pub fn starting_installer(&self) -> bool {
        self.updates.starting_installer
    }

    pub fn answer_update(&mut self, install: bool, cx: &mut Context<Self>) {
        if self.updates.progress.is_some() || self.updates.busy {
            return;
        }
        if let Some(path) = &self.updates.downloaded_deb {
            if install {
                cx.reveal_path(path);
            } else {
                // Closing this notice is not a decision to skip the version.
                self.updates.downloaded_deb = None;
                self.updates.available = None;
                cx.emit(SettingsEvent::UpdateChanged);
                cx.notify();
            }
            return;
        }
        let Some(update) = self.updates.available.clone() else {
            return;
        };
        if !install {
            if let Err(e) = self.library.set_setting("dismissedUpdate", &update.version) {
                self.message(e, cx);
            }
            self.updates.available = None;
            cx.emit(SettingsEvent::UpdateChanged);
            cx.notify();
            return;
        }
        let Some(root) = self.root.clone() else {
            return;
        };
        let direct = update.installation == Installation::Direct;
        self.updates.progress = Some(0);
        let (tx, rx) = async_channel::unbounded();
        let download = cx
            .background_executor()
            .spawn(async move { update.download(&root, |percent| tx.try_send(percent).is_ok()) });
        cx.spawn(async move |view, cx| {
            while let Ok(percent) = rx.recv().await {
                if view
                    .update(cx, |s, cx| {
                        s.updates.progress = Some(percent);
                        cx.emit(SettingsEvent::UpdateChanged);
                    })
                    .is_err()
                {
                    return;
                }
            }
            let result = download.await;
            // Closing by any route during installer startup must leave the
            // executable free. A cancelled download is still a normal close.
            if view
                .update(cx, |s, _| {
                    s.updates.starting_installer = direct && result.is_ok()
                })
                .is_err()
            {
                return;
            }
            let install = cx
                .background_executor()
                .spawn(async move { result.and_then(|file| file.start()) })
                .await;
            let _ = view.update(cx, |s, cx| match install {
                Ok(InstallerAction::CloseForUpdate) => cx.emit(SettingsEvent::CloseForUpdate),
                Ok(InstallerAction::OpenDeb(path)) => {
                    // The desktop owns confirmation and authentication. Launching
                    // a handler does not mean the package has been installed.
                    cx.open_with_system(&path);
                    s.updates.progress = None;
                    s.updates.result =
                        Some("Package downloaded. Restart BlackPearl after installation.".into());
                    s.updates.downloaded_deb = Some(path);
                    cx.emit(SettingsEvent::UpdateChanged);
                    cx.notify();
                }
                Err(e) => {
                    s.updates.starting_installer = false;
                    s.updates.progress = None;
                    s.updates.error = Some(e.to_string());
                    cx.emit(SettingsEvent::UpdateChanged);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.emit(SettingsEvent::UpdateChanged);
        cx.notify();
    }
    pub(super) fn schedule_updates(&mut self, cx: &Context<Self>) {
        // A local development build doesn't check automatically or install release artifacts.
        self.updates.installation = updates::installation();
        let (Some(installation), Some(root)) = (self.updates.installation, self.root.clone())
        else {
            return;
        };
        self.updates.timer = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(15))
                .await;
            // Give the Windows installer time to exit after relaunch. Local
            // cleanup also runs when automatic release checks are turned off.
            cx.background_executor()
                .spawn(
                    async move { updates::cleanup_installers(&root, installation, crate::VERSION) },
                )
                .detach();
            loop {
                if view
                    .update(cx, |s, cx| {
                        if s.checked("autoUpdates") {
                            s.check_updates(false, cx);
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
        let status = self.updates.result.clone().unwrap_or_else(|| {
            if self.updates.installation == Some(Installation::Debian) {
                format!("Installed version {} · Debian package", crate::VERSION)
            } else if self.updates.installation.is_some() {
                format!("Installed version {}", crate::VERSION)
            } else {
                format!("Version {} · This copy runs outside the installed app, so it doesn't update itself.", crate::VERSION)
            }
        });
        let can_check = self.updates.check_target(true).is_some();
        let check = self
            .action("check-release", can_check, cx, |s, _, cx| {
                s.check_updates(true, cx);
                Ok(())
            })
            .flex()
            .items_center()
            .min_h(px(40.))
            .px(px(15.))
            .gap(px(9.))
            .map(t.pebble(false, can_check))
            .child(icon(0xe72c, 13., t.ink))
            .child("Check for updates");
        let update_hint = if self.updates.installation == Some(Installation::Debian) {
            "Checks at startup and every six hours. Click Update to download the .deb, then confirm in your system installer. Preferences save immediately."
        } else {
            "Checks at startup and every six hours. Updates install only when you click Update. Update preferences save immediately."
        };
        let update = self
            .card()
            .child(title("App updates").mb(px(6.)))
            .child(self.toggle(
                "autoUpdates",
                "Automatically check for updates",
                self.updates.installation.is_some(),
                cx,
            ))
            .child(self.hint(update_hint).mt(px(4.)))
            .child(row().mt(px(14.)).mb(px(8.)).child(check))
            .child(self.hint(status).text_size(px(14.)).line_height(px(21.)));
        let policy = self.updates.reporting;
        let can_report = reports::available();
        let enabled = can_report && policy.enabled;
        let crash_hint = if can_report {
            "Errors, crashes, startup times and metadata lookup counts go to BlackPearl's developer through Sentry, without your name, file paths or network addresses."
        } else {
            "This build doesn't send crash reports."
        };
        let logs = self
            .button("open-logs", "Open logs folder", true, cx, |s, _, cx| {
                let path = crate::diagnostics::directory(
                    s.root
                        .as_ref()
                        .ok_or_else(|| anyhow!("No data directory."))?,
                );
                std::fs::create_dir_all(&path)?;
                crate::diagnostics::flush();
                cx.open_with_system(&path);
                Ok(())
            })
            .min_h(px(40.))
            .px(px(15.));
        let crash = self.switch(
            "crash",
            "Send crash reports",
            enabled,
            can_report,
            cx,
            |s, value, _| s.reporting(Preference::Reports, value),
        );
        let trail = self.switch(
            "logs",
            "Send the app's log",
            enabled && policy.trail,
            enabled,
            cx,
            |s, value, _| s.reporting(Preference::Log, value),
        );
        let names = self.switch(
            "names",
            "Include names of files that weren't identified",
            policy.names,
            enabled,
            cx,
            |s, value, _| s.reporting(Preference::FileNames, value),
        );
        let diagnostics_hint = "For connection or playback issues, share logs from both devices. Invitations, credentials and videos are excluded.";
        let trail_hint = "Crash reports also say what the app did in the minutes before, such as joining a room, connecting a phone or changing a queue. Only the app's own notes, never titles, names, file paths or addresses.";
        let names_hint = "Adds the names of files BlackPearl couldn't identify so identification can be fixed for them. Folder paths are excluded. Off unless you turn it on.";
        let diagnostics = self
            .card()
            .child(title("Diagnostics"))
            .child(self.hint(diagnostics_hint))
            .child(row().mt(px(12.)).child(logs))
            .child(crash.mt(px(16.)).mb_0())
            .child(self.hint(crash_hint).mt(px(4.)))
            .child(trail.mt(px(16.)).mb_0())
            .child(self.hint(trail_hint).mt(px(4.)))
            .child(names.mt(px(16.)).mb_0())
            .child(self.hint(names_hint).mt(px(4.)));
        let logo = Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../../../BlackPearl.Desktop/Assets/Tmdb.png").to_vec(),
        ));
        let about=self.card().child(title("About"))
            .child(self.hint("Video playback by libmpv and FFmpeg. Peer connections by WebRTC. Voice chat by Opus and CPAL. Artwork by TVmaze (https://www.tvmaze.com, CC BY-SA), Wikipedia, and TMDB."))
            .child(img(logo).w(px(200.)).h(px(15.)).mt(px(16.)).mb(px(6.)))
            .child(row().child(self.link("The Movie Database","https://www.themoviedb.org",cx)))
            .child(self.hint("This application uses TMDB and the TMDB APIs but is not endorsed, certified, or otherwise approved by TMDB.").mt(px(10.)))
            .child(self.hint("Streaming-provider data supplied by JustWatch via TMDB.").mt(px(10.)))
            .child(row().child(self.link("JustWatch","https://www.justwatch.com/",cx)));
        col().child(update).child(diagnostics).child(about)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduled_checks_preserve_the_downloaded_package_notice() {
        let mut updates = Updates {
            installation: Some(Installation::Debian),
            ..Default::default()
        };
        assert_eq!(updates.check_target(false), Some(Installation::Debian));
        updates.progress = Some(100);
        assert_eq!(updates.check_target(false), None);
        assert_eq!(updates.check_target(true), None);

        // The handoff can finish before the 15-second startup timer fires.
        updates.progress = None;
        updates.downloaded_deb = Some("blackpearl_1.2.3_amd64.deb".into());
        assert_eq!(updates.check_target(false), None);
        assert_eq!(updates.check_target(true), Some(Installation::Debian));

        // Done closes the notice without dismissing future checks.
        updates.downloaded_deb = None;
        assert_eq!(updates.check_target(false), Some(Installation::Debian));
    }
}
