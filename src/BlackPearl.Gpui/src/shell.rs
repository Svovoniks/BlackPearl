//! Main-window navigation. Keep each page alive across navigation so its
//! scroll position, in-flight requests and room connections survive playback.
mod camera;
mod chrome;
mod collection;
mod dev;
mod playback;
mod services;
mod sharing;
mod tracking;
use crate::acquisition::{Acquisition, AcquisitionEvent};
use crate::phone::{Phone, PhoneEvent};
pub(crate) use collection::Startup;

use crate::{
    Options,
    browse::{Browse, BrowseEvent, BrowsePage},
    library::{FolderWatch, Library, MediaItem, ScanMode},
    lookup::{Lookup, LookupEvent},
    player::{Player, PlayerEvent, Repeat},
    queues::{QueueEvent, Queues, ShuffleOrder},
    rooms::{RoomEvent, Rooms},
    settings::{Settings, SettingsEvent},
    theme::{BODY_FONT, DISPLAY_FONT, Theme, icon},
};
use gpui::{prelude::*, *};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Welcome,
    Browse(BrowsePage),
    Camera,
    Queues,
    Rooms,
    Settings,
    Player,
}

impl Page {
    fn name(self) -> &'static str {
        match self {
            Self::Welcome | Self::Player => "",
            Self::Browse(BrowsePage::Home) => "Home",
            Self::Browse(BrowsePage::Search) => "Search",
            Self::Browse(BrowsePage::Library) => "Library",
            Self::Browse(BrowsePage::Music) => "Music",
            Self::Camera => "My Camera",
            Self::Queues => "Queues",
            Self::Rooms => "Watch rooms",
            Self::Settings => "Settings",
        }
    }
}

const LOADING_LIBRARY: &str = "Loading library…";

pub struct Shell {
    library: Library,
    items: Vec<MediaItem>,
    theme: Theme,
    logo: Arc<Image>,
    focus: FocusHandle,
    page: Page,
    return_page: Page,
    status: String,
    rail: chrome::Rail,
    welcome_scroll: ScrollHandle,
    music: bool,
    camera: camera::Camera,
    camera_input: Entity<crate::input::TextInput>,
    library_status: String,
    browse: Entity<Browse>,
    queues: Entity<Queues>,
    rooms: Entity<Rooms>,
    settings: Entity<Settings>,
    player: Entity<Player>,
    lookup: Entity<Lookup>,
    acquisition: Entity<Acquisition>,
    phone: Phone,
    phone_play: Option<PhoneEvent>,
    dialog: bool,
    confirmation: Option<tracking::Confirmation>,
    playback: playback::Playback,
    sharing: sharing::Sharing,
    scan: Option<Arc<AtomicBool>>,
    folder_watch: FolderWatch,
    scan_pending: bool,
    load_revision: u64,
    loading_collection: bool,
    search_languages_pending: bool,
    language_progress: Option<(usize, usize)>,
    added_title: Option<Arc<crate::lookup::providers::Title>>,
    pending_progress: crate::phone::PendingProgress,
}

fn setting(db: &Library, key: &str) -> String {
    db.setting(key)
        .unwrap_or_else(|err| {
            eprintln!("Reading {key}: {err}");
            None
        })
        .unwrap_or_default()
}

fn palette(db: &Library) -> Theme {
    Theme::new(&setting(db, "colorTheme"), setting(db, "theme") == "light")
}

impl Shell {
    pub fn new(
        startup: Startup,
        options: Options,
        handoff: Option<crate::handoff::Handoff>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let Startup {
            library,
            queues,
            mut phone,
            load,
        } = startup;
        let theme = palette(&library);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // A caption, map retry or indexing action can disappear while it
        // owns keyboard focus. Restore the closest surviving ancestor (the
        // map when expanded, otherwise the shell) only if focus was lost.
        cx.on_focus_lost(window, |s, window, cx| {
            if matches!(s.page, Page::Camera | Page::Settings)
                && let Some(target) = window.focus_lost_restore_target(cx)
            {
                window.focus(&target, cx);
            }
        })
        .detach();
        let queues = cx.new(|cx| Queues::new(library.clone(), queues, theme, window, cx));
        let browse = cx.new(|cx| Browse::new(theme, library.clone(), queues.clone(), window, cx));
        browse.update(cx, |b, _| b.set_root(options.data.clone()));
        let rooms = cx.new(|cx| Rooms::new(library.clone(), theme, window, cx));
        let settings = cx.new(|cx| Settings::new(library.clone(), theme, window, cx));
        let specials = settings.read(cx).display_specials_within_seasons();
        browse.update(cx, |b, cx| b.set_display_specials(specials, cx));
        settings.update(cx, |s, cx| s.set_data_directory(options.data.clone(), cx));
        let acquisition =
            cx.new(|cx| Acquisition::new(library.clone(), options.data.clone(), theme, window, cx));
        settings.update(cx, |s, cx| s.set_acquisition(acquisition.clone(), cx));
        browse.update(cx, |b, cx| b.set_acquisition(acquisition.clone(), cx));
        phone.window = options.background;
        phone.sync_startup();
        cx.subscribe_in(&acquisition, window, Self::acquisition_event)
            .detach();
        cx.observe(&rooms, |s, _, cx| s.room_update(cx)).detach();
        cx.subscribe_in(
            &rooms,
            window,
            |s, _, action: &crate::browse::guest::LibraryAction, window, cx| {
                s.library_action(*action, window, cx)
            },
        )
        .detach();
        cx.subscribe_in(
            &browse,
            window,
            |s, _, action: &crate::browse::guest::LibraryAction, window, cx| {
                s.library_action(*action, window, cx)
            },
        )
        .detach();
        cx.observe(&queues, |s, _, cx| s.publish_queues(cx))
            .detach();
        let lookup = cx.new(|cx| Lookup::new(library.clone(), options.data, theme, window, cx));
        let player = cx.new(|cx| Player::new(window, cx));
        player.update(cx, |p, cx| {
            p.set_library(library.clone());
            p.set_theme(theme, cx);
        });
        cx.observe_window_activation(window, |s, w, cx| {
            #[cfg(windows)]
            if w.is_window_active() {
                crate::theme::initialize_motion(cx);
            }
            if !w.is_window_active() {
                s.rooms.update(cx, |r, cx| r.voice_key(false, false, cx));
            }
        })
        .detach();
        cx.subscribe_in(&browse, window, Self::browse_event)
            .detach();
        cx.subscribe_in(&queues, window, Self::queue_event).detach();
        cx.subscribe_in(&rooms, window, Self::room_event).detach();
        cx.subscribe_in(&player, window, Self::player_event)
            .detach();
        cx.subscribe(&player, |_, _, event: &PlayerEvent, _| {
            use crate::diagnostics::record;
            match event {
                PlayerEvent::Ready(true) => record("player.ready", &[]),
                PlayerEvent::Error(_) => record("player.error", &[]),
                PlayerEvent::Stopped => record("player.stopped", &[]),
                PlayerEvent::Ended => record("player.ended", &[]),
                PlayerEvent::UserPlayback { playing, seek, .. } => record(
                    "player.control",
                    &[("playing", *playing as i64), ("seek", *seek as i64)],
                ),
                _ => {}
            }
        })
        .detach();
        cx.subscribe(&rooms, |_, _, event: &RoomEvent, _| {
            use crate::diagnostics::record;
            match event {
                RoomEvent::Play { .. } => record("room.play", &[]),
                RoomEvent::Stop => record("room.stop", &[]),
                RoomEvent::BrowseLibrary => record("room.browse", &[]),
                RoomEvent::QueueRefused(_) => record("room.queue.refused", &[]),
                _ => {}
            }
        })
        .detach();
        cx.subscribe(&queues, |_, _, event: &QueueEvent, _| {
            if let QueueEvent::Changed(items, _) = event {
                crate::diagnostics::record("queue.changed", &[("count", items.len() as i64)]);
            }
        })
        .detach();
        window.on_next_frame(|_, _| crate::diagnostics::ready());
        cx.subscribe_in(&settings, window, Self::settings_event)
            .detach();
        cx.subscribe_in(&lookup, window, Self::lookup_event)
            .detach();

        let rail = chrome::Rail::new(setting(&library, "railCollapsed") == "true", theme);
        let logo = Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../../BlackPearl.Desktop/Assets/BlackPearl.png").to_vec(),
        ));
        let (folder_watch, changes) = FolderWatch::start(library.clone());
        cx.spawn_in(window, async move |this, cx| {
            while changes.recv().await.is_ok() {
                if this
                    .update_in(cx, |s, window, cx| {
                        s.start_scan(ScanMode::Automatic, window, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let mut shell = Self {
            camera: camera::Camera::new(&library),
            camera_input: Self::camera_input(theme, window, cx),
            library,
            theme,
            focus,
            logo,
            page: Page::Browse(BrowsePage::Home),
            return_page: Page::Browse(BrowsePage::Home),
            rail,
            welcome_scroll: ScrollHandle::new(),
            browse,
            queues,
            rooms,
            settings,
            lookup,
            acquisition,
            phone,
            phone_play: options.play,
            player,
            dialog: false,
            confirmation: None,
            items: vec![],
            music: false,
            library_status: String::new(),
            status: LOADING_LIBRARY.into(),
            playback: Default::default(),
            sharing: Default::default(),
            scan: None,
            folder_watch,
            scan_pending: false,
            load_revision: 0,
            loading_collection: false,
            search_languages_pending: false,
            language_progress: None,
            added_title: None,
            pending_progress: Default::default(),
        };
        dev::listen(window, cx);
        if let Some(receiver) = handoff {
            shell.listen_for_files(receiver, window, cx);
        }
        shell.start_phone(window, cx);
        shell.start_collection(load, options.file, window, cx);
        if options.downloads.is_some() {
            shell.show_downloads(window, cx);
        }
        let handle = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            let _ = handle.update(cx, |s, cx| s.shutdown(cx));
            true
        });
        shell
    }

    fn shutdown(&mut self, cx: &mut Context<Self>) {
        // The background phone host reads the last saved level as it starts.
        self.player.update(cx, |player, _| player.flush_volume());
        self.phone
            .close_window(self.settings.read(cx).starting_installer());
        self.cancel_scan();
        self.flush_camera_options();
        self.save_playback(false, cx);
        self.playback = Default::default();
        self.settings.update(cx, |s, cx| s.on_leave(cx));
        self.rooms.update(cx, |r, cx| r.leave(cx));
        self.player.update(cx, |p, cx| p.stop(cx));
    }

    fn navigate(&mut self, to: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.added_title = None;
        if self.page != to {
            if self.scan.is_none() && !self.library_status.is_empty() {
                self.status = self.library_status.clone();
            }
            match self.page {
                Page::Player => {
                    if window.is_fullscreen() {
                        window.toggle_fullscreen();
                    }
                    self.save_playback(false, cx);
                }
                Page::Camera => {
                    self.camera.pause_warming();
                    self.close_camera_viewer(window, cx);
                }
                Page::Settings => self.settings.update(cx, |s, cx| s.on_leave(cx)),
                Page::Rooms if to == Page::Queues => {
                    self.rooms.update(cx, |r, cx| r.on_open_queues(cx))
                }
                Page::Queues if to != Page::Rooms => self.rooms.update(cx, |r, cx| r.on_leave(cx)),
                Page::Rooms => self.rooms.update(cx, |r, cx| r.on_leave(cx)),
                _ => {}
            }
            if to == Page::Player {
                self.return_page = self.page;
            }
        }
        self.page = to;
        if to == Page::Browse(BrowsePage::Search) {
            self.refresh_search_languages(window, cx);
        }
        window.focus(&self.focus, cx);
        match to {
            Page::Camera => {
                self.settings
                    .update(cx, |s, cx| s.refresh_camera_search(false, cx));
                self.load_camera(cx);
            }
            Page::Browse(page) => self.browse.update(cx, |b, cx| b.navigate(page, window, cx)),
            Page::Queues => self.queues.update(cx, |q, cx| q.refresh(cx)),
            Page::Player => self.player.update(cx, |p, cx| p.focus(window, cx)),
            _ => {}
        }
        cx.notify();
    }

    fn return_from_player(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != Page::Player {
            return;
        }
        if let Page::Browse(_) = self.return_page {
            if window.is_fullscreen() {
                window.toggle_fullscreen()
            }
            self.save_playback(false, cx);
            self.page = self.return_page;
            if self.page == Page::Browse(BrowsePage::Search) {
                self.refresh_search_languages(window, cx);
            }
            window.focus(&self.focus, cx);
            cx.notify();
        } else {
            self.navigate(self.return_page, window, cx);
        }
    }

    fn back(&mut self, escape: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.acquisition.update(cx, |a, cx| a.back(cx)) {
            return;
        }
        if self.dialog {
            self.lookup.update(cx, |l, cx| l.dismiss(cx));
            return;
        }
        if (self.queues.read(cx).is_offering() || self.page == Page::Queues)
            && self.queues.update(cx, |q, cx| q.back(window, cx))
        {
            return;
        }
        match self.page {
            Page::Camera => self.camera_back(window, cx),
            Page::Player => self.return_from_player(window, cx),
            Page::Rooms if self.rooms.read(cx).guest_title().is_some() => {
                self.rooms.update(cx, |r, cx| r.guest_back(cx));
            }
            Page::Browse(_) => {
                self.browse.update(cx, |b, cx| b.back(window, cx));
            }
            Page::Settings if escape => {
                // Tab can move focus from the search field into the list of choices.
                self.settings
                    .update(cx, |s, cx| s.dismiss_picker(window, cx));
            }
            Page::Welcome => {}
            _ => self.navigate(Page::Browse(BrowsePage::Home), window, cx),
        }
    }

    fn join_from_welcome(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(Page::Rooms, window, cx);
        self.rooms.update(cx, |r, cx| r.prompt_join(window, cx));
    }

    fn folders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(Page::Settings, window, cx);
        self.settings.update(cx, |s, cx| s.open_folders(cx));
    }

    fn add_title(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = true;
        self.lookup
            .update(cx, |l, cx| l.add_title(query, window, cx));
        cx.notify();
    }

    fn settings_event(
        &mut self,
        _: &Entity<Settings>,
        event: &SettingsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SettingsEvent::UpdateChanged => cx.notify(),
            SettingsEvent::CloseForUpdate => {
                self.shutdown(cx);
                window.remove_window();
            }
            SettingsEvent::ThemeChanged => {
                let t = palette(&self.library);
                self.theme = t;
                self.rail.set_theme(t);
                self.camera_input.update(cx, |i, cx| i.set_theme(t, cx));
                self.acquisition.update(cx, |a, cx| a.set_theme(t, cx));
                self.browse.update(cx, |b, cx| b.set_theme(t, cx));
                self.queues.update(cx, |q, cx| q.set_theme(t, cx));
                self.rooms.update(cx, |r, cx| r.set_theme(t, cx));
                self.settings.update(cx, |s, cx| s.set_theme(t, cx));
                self.player.update(cx, |p, cx| p.set_theme(t, cx));
                self.lookup.update(cx, |l, cx| l.set_theme(t, cx));
            }
            SettingsEvent::Status(s) => self.status = s.clone(),
            SettingsEvent::CameraSearchChanged => self.camera_model_changed(cx),
            SettingsEvent::CameraFoldersChanged => {
                self.settings
                    .update(cx, |s, cx| s.refresh_camera_search(true, cx));
                self.camera_folders_changed(window, cx);
            }
            SettingsEvent::Rescan => {
                self.folder_watch.settings_changed();
                self.rescan(window, cx);
            }
            SettingsEvent::CancelScan => {
                self.cancel_scan();
                self.lookup.update(cx, |l, cx| l.cancel_refresh(cx));
            }
            SettingsEvent::RefreshMetadata(mode) => {
                self.lookup.update(cx, |l, cx| l.refresh(*mode, cx))
            }
            SettingsEvent::PairPhone => match self.phone.pair() {
                Ok(link) => self.settings.update(cx, |s, cx| s.show_pairing(link, cx)),
                Err(e) => self.status = e.to_string(),
            },
            SettingsEvent::CancelPairing => self.phone.cancel_pair(),
            SettingsEvent::EnrollTv(code) => {
                let result = if self.phone.enroll_tv(code) {
                    "Waiting for the TV for up to two minutes."
                } else {
                    "Enter all 32 characters shown on the TV."
                };
                self.settings.update(cx, |s, cx| s.tv_message(result, cx));
            }
            SettingsEvent::CheckTvUpdate(id) => {
                self.phone.check_tv_update(id);
                self.phone_status(cx);
            }
            SettingsEvent::AllowTvControl(id, _) | SettingsEvent::ForgetDevice(id) => {
                let result = if let SettingsEvent::AllowTvControl(_, allowed) = event {
                    self.phone.allow_tv_control(id, *allowed)
                } else {
                    self.phone.forget(id)
                };
                if let Err(error) = result {
                    self.status = error.to_string();
                }
                self.phone_status(cx);
            }
            SettingsEvent::Changed(key) => {
                if key.starts_with("voice") {
                    self.rooms
                        .update(cx, |r, cx| r.voice_settings_changed(key, cx));
                }
                if matches!(
                    *key,
                    "phoneRemote" | "phoneRemoteCanStart" | "phoneRemotePhones" | "server"
                ) {
                    self.phone.sync();
                    self.phone_status(cx);
                }
                if matches!(
                    *key,
                    "phoneRemote" | "phoneRemoteWhileClosed" | "phoneRemoteAtSignIn"
                ) {
                    self.phone.sync_startup();
                }
                if matches!(*key, "plugins" | "follow-settings") {
                    self.acquisition.update(cx, |a, cx| a.refresh(cx));
                }
                if *key == "metadata-options" {
                    let specials = self.settings.read(cx).display_specials_within_seasons();
                    self.browse
                        .update(cx, |b, cx| b.set_display_specials(specials, cx));
                }
                if matches!(*key, "metadata-options" | "mixedMusic") {
                    self.reload(window, cx);
                }
                if matches!(
                    *key,
                    "audioLanguages" | "subtitleLanguages" | "subtitleLanguageRules"
                ) {
                    self.languages(cx);
                }
            }
        }
        cx.notify();
    }

    fn lookup_event(
        &mut self,
        _: &Entity<Lookup>,
        event: &LookupEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            LookupEvent::Close => {
                self.dialog = false;
                window.focus(&self.focus, cx);
                if let Some(item) = self.lookup.update(cx, |l, _| l.take_open_item()) {
                    self.navigate(Page::Browse(BrowsePage::Library), window, cx);
                    self.browse.update(cx, |b, cx| b.open_title(&item.id, cx));
                } else if self.page == Page::Player {
                    self.player.update(cx, |p, cx| p.focus(window, cx));
                }
            }
            LookupEvent::Added(title) => {
                // The new placeholders may have been replaced by local files.
                // Resolve the title against the next committed snapshot.
                self.navigate(Page::Browse(BrowsePage::Library), window, cx);
                self.added_title = Some(title.clone());
            }
            LookupEvent::LibraryChanged => self.reload(window, cx),
            LookupEvent::Status(s) => self.status = s.clone(),
            LookupEvent::LoadSubtitles(path) => {
                let current = self.playback.current.as_ref().map(|m| Path::new(&m.path));
                if current.is_some()
                    && self.lookup.read(cx).subtitle_video() == current
                    && (!self.playback.room || self.rooms.read(cx).streaming())
                {
                    self.player
                        .update(cx, |p, cx| p.load_subtitles(path.clone(), cx));
                }
            }
        }
        cx.notify();
    }
}
