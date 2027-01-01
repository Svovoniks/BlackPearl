//! Desktop preferences. Keys and wire formats are shared with BlackPearl.Desktop.
use crate::{
    input::{InputEvent, TextInput},
    library::{Library, LibraryFolder},
    theme::{DISPLAY_FONT, Theme, icon},
};
use anyhow::{Result, anyhow, ensure};
use gpui::{
    Anchor, App, Bounds, Context, Div, ElementId, Entity, EventEmitter, FontWeight, Image,
    ImageFormat, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, PathPromptOptions,
    Pixels, PromptLevel, ScrollHandle, SharedString, Stateful, Task, Window, anchored, deferred,
    div, img, point, prelude::*, px, relative, rgb, size, transparent_black,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

mod accounts;
mod camera;
mod controls;
mod folders;
mod home_network;
mod playback;
mod plugins;
mod preferences;
mod remote;
mod system;
pub(crate) mod thread;
mod voice;
pub use accounts::{SubtitleAccount, subtitle_account, tmdb_key};
#[cfg(windows)]
pub(crate) use accounts::{host_subtitle_account, host_tmdb_key};
use controls::*;
use playback::Rule;
use preferences::{FollowSettings, Metadata};

pub fn track_languages() -> impl Iterator<Item = (&'static str, &'static str)> {
    preferences::locales(2)
}

pub enum SettingsEvent {
    UpdateChanged,
    CloseForUpdate,
    PairPhone,
    CancelPairing,
    EnrollTv(String),
    AllowTvControl(String, bool),
    CheckTvUpdate(String),
    ForgetDevice(String),
    ThemeChanged,
    CameraFoldersChanged,
    CameraSearchChanged,
    Rescan,
    CancelScan,
    RefreshMetadata(usize),
    Changed(&'static str),
    Status(String),
}

impl EventEmitter<SettingsEvent> for Settings {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    Folders,
    Plugins,
    Downloads,
    Profile,
    Metadata,
    Playback,
    Voice,
    Appearance,
    Updates,
}
const SECTIONS: [(Section, &str); 9] = [
    (Section::Folders, "Folders"),
    (Section::Plugins, "Plugins"),
    (Section::Downloads, "Downloads"),
    (Section::Profile, "Profile"),
    (Section::Metadata, "Metadata"),
    (Section::Playback, "Playback"),
    (Section::Voice, "Voice chat"),
    (Section::Appearance, "Appearance"),
    (Section::Updates, "Updates & about"),
];

pub(crate) const DEFAULT_SERVER: &str = "https://backrooms.svovolabs.com";
fn saved_server(value: &str) -> &str {
    match value.trim() {
        "" | "https://watchroom-rooms.svovoniks.chatgpt.site" | "https://31-76-63-229.sslip.io" => {
            DEFAULT_SERVER
        }
        server => server,
    }
}

pub(crate) fn relay_server(value: &str) -> Option<String> {
    let server = preferences::server_url(saved_server(value))?;
    (server.scheme() == "https").then(|| server.as_str().trim_end_matches('/').to_owned())
}

const KEYS: &[(&str, &str)] = &[
    ("theme", "dark"),
    ("colorTheme", "sage"),
    ("mixedMusic", "false"),
    ("exclusions", "[]"),
    ("name", ""),
    ("server", DEFAULT_SERVER),
    ("phoneRemote", "off"),
    ("phoneRemoteCanStart", "on"),
    ("phoneRemoteWhileClosed", "on"),
    ("phoneRemoteAtSignIn", "off"),
    ("artwork", "true"),
    ("tmdb-relay", "true"),
    ("metadata-options", "{}"),
    ("audioLanguages", ""),
    ("subtitleLanguages", ""),
    ("subtitleLanguageRules", "[]"),
    ("voiceInput", ""),
    ("voiceOutput", ""),
    ("voiceProcessing", "blackpearl"),
    ("voiceVolume", "100"),
    ("voiceDucking", "true"),
    ("voicePushToTalk", "false"),
    ("voiceAlwaysOn", "false"),
    ("voiceAutoJoin", "false"),
    ("follow-settings", "{}"),
    ("follow-checked", "0"),
    ("autoUpdates", "true"),
];

pub struct Settings {
    library: Library,
    root: Option<PathBuf>,
    theme: Theme,
    section: Section,
    scroll: [ScrollHandle; SECTIONS.len()],
    navigation: thread::ThreadBar,
    lights: thread::Lights,
    options: thread::ThreadBar,
    values: HashMap<&'static str, String>,
    fields: HashMap<&'static str, Entity<TextInput>>,
    error: Option<String>,
    pending: Option<Task<()>>,
    menu: Option<controls::Menu>,
    folders: folders::Folders,
    camera_search: camera::CameraSearch,
    metadata: Metadata,
    providers: Vec<String>,
    mode: usize,
    locale_refresh: Option<Task<()>>,
    rules: Vec<Rule>,
    last_rule_audio: gpui::FocusHandle,
    reveal_new_rule: bool,
    explain: bool,
    accounts: accounts::Accounts,
    voice: voice::Voice,
    follow: FollowSettings,
    plugins: plugins::Plugins,
    updates: system::Updates,
    remote: remote::Panel,
    pairing: Option<std::sync::Arc<Image>>,
    acquisition: Option<Entity<crate::acquisition::Acquisition>>,
}

impl Settings {
    pub fn new(
        library: Library,
        theme: Theme,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // A single SQLite connection for the complete settings panel at startup.
        let mut values: HashMap<_, _> = KEYS
            .iter()
            .map(|&(key, default)| (key, default.to_owned()))
            .collect();
        let load = library.connect().and_then(|db| {
            for &(key, _) in KEYS {
                if let Some(value) = crate::library::store::setting(&db, key)? {
                    values.insert(key, value);
                }
            }
            Ok(())
        });
        let error = load.err().map(|e| e.to_string());
        if values["name"].trim().is_empty() {
            let name = std::env::var("USERNAME")
                .or_else(|_| std::env::var("USER"))
                .unwrap_or_default();
            values.insert("name", name);
        }
        values.insert("server", saved_server(&values["server"]).to_owned());
        let mut relay = library.tmdb_relay.subscribe();
        cx.spawn(async move |view, cx| {
            while relay.changed().await.is_ok() {
                if view.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        let metadata: Metadata =
            serde_json::from_str(&values["metadata-options"]).unwrap_or_default();
        let providers = metadata.order();
        let follow = serde_json::from_str(&values["follow-settings"]).unwrap_or_default();
        let rules = serde_json::from_str(&values["subtitleLanguageRules"]).unwrap_or_default();
        let mut fields = HashMap::new();
        for (key, value) in [
            ("name", values["name"].clone()),
            ("server", values["server"].clone()),
            ("tvCode", String::new()),
            ("days", metadata.refresh_days.max(1).to_string()),
            ("tmdb", String::new()),
            ("user", String::new()),
            ("password", String::new()),
            ("key", String::new()),
        ] {
            let input = cx.new(|cx| {
                let hint = if key == "tvCode" {
                    "TV pairing code"
                } else {
                    ""
                };
                let mut input = TextInput::new(hint, theme, cx);
                if matches!(key, "tmdb" | "key" | "password") {
                    input.set_masked(true, cx);
                }
                if matches!(key, "user" | "password" | "key") {
                    input.set_borderless(true, cx);
                }
                input.set_value(value, cx);
                input
            });
            cx.subscribe(&input, move |s, _, ev: &InputEvent, cx| match ev {
                InputEvent::Changed(value) if key == "tvCode" => s.edit_tv_code(value, cx),
                InputEvent::Submit if key == "tvCode" => s.submit_tv_code(cx),
                InputEvent::Changed(_) if matches!(key, "name" | "server" | "days" | "tmdb") => {
                    s.pending = Some(cx.spawn(async move |view, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(700))
                            .await;
                        let _ = view.update(cx, |s, cx| {
                            s.apply_fields(cx);
                        });
                    }));
                }
                InputEvent::Submit if matches!(key, "name" | "server" | "days" | "tmdb") => {
                    s.pending = None;
                    s.apply_fields(cx);
                }
                _ => cx.notify(),
            })
            .detach();
            fields.insert(key, input);
        }
        Self {
            camera_search: camera::CameraSearch::new(&library),
            library,
            theme,
            section: Section::Folders,
            scroll: Default::default(),
            navigation: Default::default(),
            lights: Default::default(),
            options: Default::default(),
            values,
            fields,
            root: None,
            error,
            pending: None,
            menu: None,
            folders: Default::default(),
            metadata,
            providers,
            mode: 0,
            locale_refresh: None,
            rules,
            last_rule_audio: cx.focus_handle().tab_stop(true),
            reveal_new_rule: false,
            explain: false,
            accounts: Default::default(),
            voice: Default::default(),
            follow,
            plugins: Default::default(),
            updates: Default::default(),
            remote: Default::default(),
            pairing: None,
            acquisition: None,
        }
    }

    pub fn show_pairing(&mut self, link: String, cx: &mut Context<Self>) {
        match crate::phone::qr_png(&link) {
            Ok(bytes) => {
                self.pairing = Some(std::sync::Arc::new(Image::from_bytes(
                    ImageFormat::Png,
                    bytes,
                )));
                cx.notify();
            }
            Err(_) => {
                cx.emit(SettingsEvent::CancelPairing);
                self.message("Couldn't create the phone pairing code.", cx);
            }
        }
    }
    fn close_pairing(&mut self, cx: &mut Context<Self>) {
        if self.pairing.take().is_some() {
            cx.emit(SettingsEvent::CancelPairing);
            cx.notify();
        }
    }
    pub fn set_acquisition(
        &mut self,
        acquisition: Entity<crate::acquisition::Acquisition>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(&acquisition, |s, _, cx| {
            if s.section == Section::Downloads {
                cx.notify();
            }
        })
        .detach();
        self.acquisition = Some(acquisition);
        self.refresh_downloads(cx);
    }
    // The room volume slider has already saved this change. Mirror the
    // value without issuing a second SettingsEvent back to the room.
    pub(crate) fn sync_voice_volume(&mut self, value: u16, cx: &mut Context<Self>) {
        self.values.insert("voiceVolume", value.to_string());
        if self.section == Section::Voice {
            cx.notify();
        }
    }
    pub fn refresh_downloads(&mut self, cx: &mut Context<Self>) {
        for key in ["follow-settings", "follow-checked"] {
            if let Ok(Some(value)) = self.library.setting(key) {
                self.values.insert(key, value);
            }
        }
        if let Ok(next) = serde_json::from_str(&self.values["follow-settings"]) {
            self.follow = next;
        }
        if self.section == Section::Downloads {
            cx.notify();
        }
    }
    pub fn set_data_directory(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.root = Some(path);
        self.load_diagnostics();
        self.schedule_updates(cx);
        cx.notify();
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.lights = Default::default();
        for key in ["theme", "colorTheme"] {
            if let Ok(Some(value)) = self.library.setting(key) {
                self.values.insert(key, value);
            }
        }
        for field in self.fields.values() {
            field.update(cx, |field, cx| field.set_theme(theme, cx));
        }
        cx.notify();
    }
    pub fn open_camera_search(&mut self, cx: &mut Context<Self>) {
        self.open_folders(cx);
        self.scroll[Section::Folders as usize].scroll_to_bottom();
    }
    pub fn open_folders(&mut self, cx: &mut Context<Self>) {
        self.show(Section::Folders, cx);
    }
    pub fn open_downloads(&mut self, cx: &mut Context<Self>) {
        self.show(Section::Downloads, cx);
    }
    pub fn set_scanning(&mut self, scanning: bool, cx: &mut Context<Self>) {
        self.folders.scanning = scanning;
        if !scanning {
            self.folders.loaded = false;
        }
        cx.notify();
    }
    pub fn on_leave(&mut self, cx: &mut Context<Self>) {
        if self.pending.take().is_some() {
            self.apply_fields(cx);
        }
        self.menu = None;
        self.reveal_new_rule = false;
        self.folders.manual = None;
        self.voice.stop();
        self.close_pairing(cx);
        self.remote.wizard = None;
        self.clear_tv_code(cx);
        cx.notify();
    }
    fn navigate(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        if self.section == section {
            return;
        }
        self.pending = None;
        if self.apply_fields(cx) {
            self.show(section, cx);
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Some changes couldn't be applied.",
            self.error.as_deref(),
            &["Keep editing", "Discard changes"],
            cx,
        );
        cx.spawn(async move |view, cx| {
            if answer.await == Ok(1) {
                let _ = view.update(cx, |s, cx| {
                    for key in ["name", "server", "days", "tmdb"] {
                        let value = match key {
                            "days" => s.metadata.refresh_days.max(1).to_string(),
                            "tmdb" => s.accounts.tmdb.clone(),
                            _ => s.values[key].clone(),
                        };
                        s.set_field(key, value, cx);
                    }
                    s.rules = serde_json::from_str(&s.values["subtitleLanguageRules"])
                        .unwrap_or_default();
                    s.show(section, cx);
                });
            }
        })
        .detach();
    }
    fn show(&mut self, section: Section, cx: &mut Context<Self>) {
        self.on_leave(cx);
        self.section = section;
        self.options = Default::default();
        self.error = None;
        match section {
            Section::Folders => self.load_folders(cx),
            Section::Downloads => self.refresh_downloads(cx),
            Section::Voice => self.show_voice(cx),
            Section::Metadata | Section::Playback => self.load_account(cx),
            Section::Plugins => self.load_plugins(false, cx),
            Section::Updates => self.load_diagnostics(),
            _ => {}
        }
        cx.notify();
    }

    fn field(&self, key: &str, cx: &App) -> String {
        self.fields[key].read(cx).value().to_owned()
    }
    fn set_field(&self, key: &str, value: String, cx: &mut Context<Self>) {
        self.fields[key].update(cx, |input, cx| input.set_value(value, cx));
    }
    fn apply_fields(&mut self, cx: &mut Context<Self>) -> bool {
        let result = match self.section {
            Section::Profile => self.save_profile(cx),
            Section::Metadata => self.save_metadata_fields(cx),
            Section::Playback => self.save_rules(cx),
            _ => Ok(()),
        };
        self.error = result.err().map(|e| e.to_string());
        cx.notify();
        self.error.is_none()
    }
    fn checked(&self, key: &str) -> bool {
        matches!(self.values[key].as_str(), "true" | "on")
    }
    fn save(
        &mut self,
        key: &'static str,
        value: impl ToString,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let value = value.to_string();
        if self.values.get(key) == Some(&value) {
            return Ok(());
        }
        self.library.set_setting(key, &value)?;
        self.values.insert(key, value);
        cx.emit(match key {
            "theme" | "colorTheme" => SettingsEvent::ThemeChanged,
            "exclusions" | "mixedMusic" => SettingsEvent::Rescan,
            _ => SettingsEvent::Changed(key),
        });
        cx.notify();
        Ok(())
    }
    fn message(&mut self, message: impl ToString, cx: &mut Context<Self>) {
        let message = message.to_string();
        self.error = Some(message.clone());
        cx.emit(SettingsEvent::Status(message));
        cx.notify();
    }

    fn appearance(&self, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let light = self.values["theme"] == "light";
        let mut tiles = row().flex_wrap().gap(px(10.)).mt(px(14.));
        for (id, label) in [
            ("sage", "Sage"),
            ("dusk", "Dusk"),
            ("olive-copper", "Olive & Copper"),
            ("ember", "Ember"),
            ("lagoon", "Lagoon"),
            ("projector", "Projector"),
        ] {
            let p = Theme::new(id, light);
            let selected = self.values["colorTheme"] == id;
            let preview = row()
                .h(px(62.))
                .bg(p.canvas)
                .border_1()
                .border_color(p.line)
                .rounded(px(6.))
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(px(26.))
                        .bg(p.surface)
                        .border_r_1()
                        .border_color(p.line),
                )
                .child(
                    col()
                        .ml(px(10.))
                        .child(
                            div()
                                .rounded_full()
                                .bg(p.ink)
                                .w(px(64.))
                                .h(px(7.))
                                .mb(px(6.)),
                        )
                        .child(
                            div()
                                .rounded_full()
                                .bg(p.muted.opacity(0.6))
                                .w(px(44.))
                                .h(px(6.))
                                .mb(px(7.)),
                        )
                        .child(div().rounded_full().bg(p.accent).w(px(34.)).h(px(12.))),
                );
            tiles = tiles.child(
                self.action(id, true, cx, move |s, _, cx| s.save("colorTheme", id, cx))
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(px(156.))
                    .rounded(px(14.))
                    .p(px(8.))
                    .bg(if selected { t.accent_soft } else { t.elevated })
                    .when(!selected, |d| d.hover(|d| d.bg(t.hover)))
                    .child(preview)
                    .child(label_text(label).mt(px(8.)).ml(px(2.))),
            );
        }
        col()
            .child(
                self.card().child(
                    row()
                        .gap(px(14.))
                        .flex_wrap()
                        .child(self.badge(0xe790, 40.))
                        .child(
                            col()
                                .flex_1()
                                .min_w(px(118.))
                                .child(label_text("Mode"))
                                .child(self.hint(if light {
                                    "Current mode: Light"
                                } else {
                                    "Current mode: Dark"
                                })),
                        )
                        .child(self.button(
                            "mode",
                            "Switch light / dark",
                            true,
                            cx,
                            move |s, _, cx| {
                                s.save("theme", if light { "dark" } else { "light" }, cx)
                            },
                        )),
                ),
            )
            .child(
                self.card()
                    .child(title("Color theme"))
                    .child(self.hint("The player stays dark and uses the theme's accent."))
                    .child(tiles),
            )
    }
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        if self.section == Section::Folders && !self.folders.loaded {
            self.load_folders(cx);
        }
        let mut nav = row().w_full().flex_none().flex_wrap().mb(px(8.));
        for (section, text) in SECTIONS {
            nav = nav.child(self.word(
                text,
                text,
                self.section == section,
                true,
                true,
                cx,
                move |s, w, cx| {
                    s.navigate(section, w, cx);
                    Ok(())
                },
            ));
        }
        let content = match self.section {
            Section::Folders => self.folder_page(cx),
            Section::Plugins => self.plugin_page(cx),
            Section::Downloads => self.downloads(cx),
            Section::Profile => self.profile(cx),
            Section::Metadata => self.metadata_page(cx),
            Section::Playback => self.playback(window, cx),
            Section::Voice => self.voice_page(cx),
            Section::Appearance => self.appearance(cx),
            Section::Updates => self.updates_page(cx),
        };
        let mut page = col()
            .size_full()
            .min_h_0()
            .min_w_0()
            .text_size(px(14.))
            .line_height(px(20.))
            .text_color(t.ink)
            .child(nav);
        if let Some(error) = &self.error {
            page = page.child(self.hint(error.clone()).text_color(t.accent).mb(px(8.)));
        }
        let section = self.section as usize;
        let scroll = &self.scroll[section];
        page = page.child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .id(("settings", section))
                        .size_full()
                        .pr(px(16.))
                        .overflow_y_scroll()
                        .track_scroll(scroll)
                        .child(content.w_full().max_w(px(844.)).pb(px(12.))),
                )
                .child(crate::scrollbar::vertical(
                    ("settings-scroll", section),
                    scroll,
                    t,
                )),
        );
        if let Some(menu) = &self.menu {
            page = page.child(self.popup(menu, window, cx));
        }
        if let Some(wizard) = &self.remote.wizard {
            page = page.relative().child(wizard.overlay(self, window, cx));
        }
        page
    }
}
