//! Passwords and provider keys stay in the desktop keychain, never in library.db.
use super::*;
use sha2::{Digest, Sha256};

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "PascalCase")]
pub struct SubtitleAccount {
    pub user: String,
    pub password: String,
    pub key: String,
}
#[derive(Default)]
pub(super) struct Accounts {
    pub tmdb: String,
    subtitle: SubtitleAccount,
    tmdb_state: String,
    subtitle_state: String,
    loading_tmdb: bool,
    loading_sub: bool,
    loaded_tmdb: bool,
    loaded_sub: bool,
    saving_tmdb: bool,
    saving_sub: bool,
    key_visible: bool,
}

fn target(root: &Path, service: &str) -> String {
    let root = std::path::absolute(root).unwrap_or_else(|_| root.to_owned());
    let path = root.to_string_lossy();
    let path = if cfg!(windows) {
        path.trim_end_matches(['\\', '/']).to_uppercase()
    } else {
        path.to_string()
    };
    format!(
        "BlackPearl/{service}/{}",
        Sha256::digest(path.as_bytes())
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<String>()
    )
}
pub fn tmdb_key(root: &Path, cx: &App) -> Task<Result<String>> {
    let read = cx.read_credentials(&target(root, "TMDB"));
    cx.spawn(async move |_| match read.await? {
        Some((_, bytes)) => Ok(String::from_utf8(bytes)?),
        None => Ok(String::new()),
    })
}
pub fn subtitle_account(root: &Path, cx: &App) -> Task<Result<SubtitleAccount>> {
    let read = cx.read_credentials(&target(root, "OpenSubtitles"));
    cx.spawn(async move |_| match read.await? {
        Some((_, bytes)) => Ok(serde_json::from_slice(&bytes)?),
        None => Ok(SubtitleAccount::default()),
    })
}
fn normalize(value: &str) -> Result<&str> {
    let value = value.trim().trim_matches('\u{feff}').trim();
    if value.is_empty() {
        return Ok("");
    }
    let value = match value.split_once(char::is_whitespace) {
        Some((prefix, key)) if prefix.eq_ignore_ascii_case("bearer") => key.trim(),
        _ => value,
    };
    ensure!(
        !value.is_empty()
            && value.len() <= 8192
            && !value.eq_ignore_ascii_case("bearer")
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "Paste only a TMDB key or read access token."
    );
    Ok(value)
}
fn tmdb_status(value: &str) -> String {
    if !value.is_empty() {
        "Personal key saved securely."
    } else if option_env!("BLACKPEARL_TMDB_API_KEY").is_some() {
        "Using the bundled BlackPearl key."
    } else {
        "This build needs a TMDB key."
    }
    .to_string()
}
fn subtitle_status(value: &SubtitleAccount) -> String {
    if !value.user.is_empty() {
        format!("Signed in as {}.", value.user)
    } else if value.key.is_empty() && option_env!("BLACKPEARL_OPENSUBTITLES_API_KEY").is_none() {
        "This build has no OpenSubtitles key. Add your own API key below to search and download."
            .into()
    } else {
        "Not signed in. Without an account, OpenSubtitles allows a few downloads a day.".into()
    }
}
fn sign_in(account: &SubtitleAccount) -> Result<()> {
    if account.user.is_empty() {
        return Ok(());
    }
    let key = if account.key.is_empty() {
        option_env!("BLACKPEARL_OPENSUBTITLES_API_KEY").unwrap_or_default()
    } else {
        &account.key
    };
    ensure!(!key.is_empty(), "Add your OpenSubtitles API key below.");
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("BlackPearl v", env!("CARGO_PKG_VERSION")))
        .build()?
        .post("https://api.opensubtitles.com/api/v1/login")
        .header("Api-Key", key)
        .json(&json!({"username":account.user,"password":account.password}))
        .send()?;
    ensure!(
        response.status().is_success(),
        "OpenSubtitles couldn't sign in ({}). Check your account and API key.",
        response.status()
    );
    let body: Value = response.json()?;
    ensure!(
        body["token"].as_str().is_some_and(|v| !v.is_empty()),
        "OpenSubtitles didn't confirm the sign-in."
    );
    Ok(())
}

impl Settings {
    pub(super) fn load_account(&mut self, cx: &mut Context<Self>) {
        let Some(root) = &self.root else { return };
        if self.section == Section::Metadata
            && !self.accounts.loaded_tmdb
            && !self.accounts.loading_tmdb
        {
            self.accounts.loading_tmdb = true;
            let task = tmdb_key(root, cx);
            cx.spawn(async move |view, cx| {
                let result = task.await;
                let _ = view.update(cx, |s, cx| {
                    s.accounts.loading_tmdb = false;
                    match result {
                        Ok(value) => {
                            s.set_field("tmdb", value.clone(), cx);
                            s.accounts.tmdb_state = tmdb_status(&value);
                            s.accounts.tmdb = value;
                            s.accounts.loaded_tmdb = true;
                        }
                        Err(_) => s.accounts.tmdb_state =
                            "Couldn't access the system keychain. Unlock it and reopen Metadata."
                                .into(),
                    }
                    cx.notify();
                });
            })
            .detach();
        } else if self.section == Section::Playback
            && !self.accounts.loaded_sub
            && !self.accounts.loading_sub
        {
            self.accounts.loading_sub = true;
            let task = subtitle_account(root, cx);
            cx.spawn(async move |view, cx| {
                let result = task.await;
                let _ = view.update(cx, |s, cx| {
                    s.accounts.loading_sub = false;
                    match result {
                        Ok(value) => {
                            s.show_subtitle_account(value, cx);
                            s.accounts.loaded_sub = true;
                        }
                        Err(_) => s.accounts.subtitle_state =
                            "Couldn't access the system keychain. Unlock it and reopen Playback."
                                .into(),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }
    fn show_subtitle_account(&mut self, value: SubtitleAccount, cx: &mut Context<Self>) {
        for (key, text) in [
            ("user", &value.user),
            ("password", &value.password),
            ("key", &value.key),
        ] {
            self.set_field(key, text.clone(), cx);
        }
        self.accounts.subtitle_state = subtitle_status(&value);
        self.accounts.subtitle = value;
    }
    pub(super) fn save_tmdb(&mut self, cx: &mut Context<Self>) -> Result<()> {
        if !self.accounts.loaded_tmdb || self.accounts.saving_tmdb {
            return Ok(());
        }
        let text = self.field("tmdb", cx);
        let value = normalize(&text)?.to_owned();
        if value == self.accounts.tmdb {
            return Ok(());
        }
        let root = self
            .root
            .as_deref()
            .ok_or_else(|| anyhow!("No data directory."))?;
        let id = target(root, "TMDB");
        self.accounts.saving_tmdb = true;
        self.accounts.tmdb_state = "Saving…".into();
        let task = if value.is_empty() {
            cx.delete_credentials(&id)
        } else {
            cx.write_credentials(&id, "BlackPearl", value.as_bytes())
        };
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |s, cx| {
                s.accounts.saving_tmdb = false;
                if result.is_ok() {
                    s.accounts.tmdb_state = tmdb_status(&value);
                    s.accounts.tmdb = value;
                    if s.field("tmdb", cx) == text {
                        s.set_field("tmdb", s.accounts.tmdb.clone(), cx);
                    } else if s.pending.is_none()
                        && let Err(e) = s.save_tmdb(cx)
                    {
                        s.message(e, cx);
                    }
                    cx.emit(SettingsEvent::Changed("tmdb"));
                } else {
                    s.accounts.tmdb_state =
                        "Couldn't save the TMDB key to the system keychain.".into();
                    s.message(s.accounts.tmdb_state.clone(), cx);
                }
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }
    fn save_subtitles(&mut self, sign_out: bool, cx: &mut Context<Self>) -> Result<()> {
        if !self.accounts.loaded_sub || self.accounts.saving_sub {
            return Ok(());
        }
        let account = if sign_out {
            SubtitleAccount {
                key: self.accounts.subtitle.key.clone(),
                ..Default::default()
            }
        } else {
            let user = self.field("user", cx).trim().to_owned();
            let password = if user.is_empty() {
                String::new()
            } else {
                self.field("password", cx)
            };
            ensure!(
                user.is_empty() || !password.is_empty(),
                "Enter the password for {user}."
            );
            let key = self
                .field("key", cx)
                .trim()
                .trim_matches('\u{feff}')
                .trim()
                .to_owned();
            ensure!(
                key.len() <= 128
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
                "Paste only the key from opensubtitles.com/consumers."
            );
            SubtitleAccount {
                user,
                password,
                key,
            }
        };
        let root = self
            .root
            .as_deref()
            .ok_or_else(|| anyhow!("No data directory."))?;
        let id = target(root, "OpenSubtitles");
        let remove = account == SubtitleAccount::default();
        if remove && self.accounts.subtitle == account {
            self.show_subtitle_account(account, cx);
            return Ok(());
        }
        let payload = serde_json::to_vec(&account)?;
        self.accounts.saving_sub = true;
        self.accounts.subtitle_state = if account.user.is_empty() {
            "Saving…"
        } else {
            "Signing in…"
        }
        .into();
        let check = account.clone();
        let login = cx
            .background_executor()
            .spawn(async move { sign_in(&check) });
        cx.spawn(async move |view, cx| {
            let result = match login.await {
                Err(e) => Err(e),
                Ok(()) => cx
                    .update(|cx| {
                        if remove {
                            cx.delete_credentials(&id)
                        } else {
                            cx.write_credentials(&id, "BlackPearl", &payload)
                        }
                    })
                    .await
                    .map_err(|_| {
                        anyhow!("Couldn't save the OpenSubtitles account to the system keychain.")
                    }),
            };
            let _ = view.update(cx, |s, cx| {
                s.accounts.saving_sub = false;
                match result {
                    Ok(()) => {
                        s.show_subtitle_account(account, cx);
                        cx.emit(SettingsEvent::Changed("OpenSubtitles"));
                    }
                    Err(e) => s.accounts.subtitle_state = e.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }
    pub(super) fn tmdb_card(&self) -> Div {
        self.card().child(title("TMDB key override")).child(self.hint("Optional personal key. Leave blank to use the bundled BlackPearl key."))
            .child(self.account_input("tmdb",self.accounts.loaded_tmdb).mt(px(10.)))
            .child(self.hint(self.accounts.tmdb_state.clone()).mt(px(6.)).text_color(self.theme.accent))
            .child(self.hint("The key is stored in the system keychain once you paste or type it. Clear the field to remove it."))
    }
    fn account_input(&self, key: &str, enabled: bool) -> Div {
        if enabled {
            self.input(key, 460.)
        } else {
            div()
                .h(px(38.))
                .max_w(px(460.))
                .w_full()
                .bg(self.theme.well)
                .rounded(px(10.))
                .opacity(0.5)
        }
    }
    pub(super) fn subtitle_card(&self, cx: &Context<Self>) -> Div {
        let a = &self.accounts;
        let enabled = a.loaded_sub && !a.saving_sub;
        let mut panel=self.card().child(title("Online subtitles"))
            .child(self.hint("Search online finds subtitles in your subtitle languages. The one you pick is saved beside the video, so it plays next time too. Without an account OpenSubtitles allows a few downloads a day. A free account allows more."))
            .child(row().gap(px(14.)).flex_wrap().mb(px(14.)).child(self.link("OpenSubtitles.com","https://www.opensubtitles.com/",cx))
                .child(self.link("Create an account","https://www.opensubtitles.com/en/users/sign_up",cx)));
        for (key, label) in [("user", "Username"), ("password", "Password")] {
            panel = panel.child(
                row()
                    .mb(px(8.))
                    .child(label_text(label).w(px(100.)).flex_none())
                    .child(self.account_input(key, enabled).max_w(px(360.))),
            );
        }
        panel = panel
            .child(
                row()
                    .gap(px(8.))
                    .child(self.button(
                        "save-account",
                        if self.field("user", cx).trim().is_empty() {
                            "Save"
                        } else {
                            "Sign in"
                        },
                        enabled,
                        cx,
                        |s, _, cx| s.save_subtitles(false, cx),
                    ))
                    .when(!a.subtitle.user.is_empty(), |d| {
                        d.child(self.button("signout", "Sign out", enabled, cx, |s, _, cx| {
                            s.save_subtitles(true, cx)
                        }))
                    }),
            )
            .child(self.hint(a.subtitle_state.clone()).mt(px(8.)))
            .child(
                self.action("show-api-key", true, cx, |s, _, _| {
                    s.accounts.key_visible = !s.accounts.key_visible;
                    Ok(())
                })
                .flex()
                .items_center()
                .gap(px(8.))
                .my(px(12.))
                .text_color(self.theme.muted)
                .child(icon(
                    if a.key_visible { 0xe70e } else { 0xe70d },
                    11.,
                    self.theme.muted,
                ))
                .child("Your own API key"),
            );
        if a.key_visible {
            panel=panel.child(self.hint("Optional. Leave blank to use BlackPearl's key. Create a key below, then choose Save above."))
                .child(row().child(self.link("opensubtitles.com/consumers","https://www.opensubtitles.com/en/consumers",cx)))
                .child(self.account_input("key",enabled).my(px(8.)));
        }
        panel.child(self.hint("The account and key are stored in the system keychain."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_malformed_provider_keys() {
        assert!(normalize("Bearer").is_err());
        assert!(normalize("foo/bar").is_err());
        assert_eq!(
            normalize(" \u{feff}Bearer example.value-1_ ").unwrap(),
            "example.value-1_"
        );
        assert_eq!(normalize("  ").unwrap(), "");
    }
}
