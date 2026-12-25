//! Acquisition and automatic downloads share one long-lived entity, so leaving
//! a dialog cancels searches without cutting off an approved plugin request.
use crate::{
    input::{InputEvent, TextInput},
    library::{Library, MediaItem},
    theme::{DISPLAY_FONT, Theme, icon},
};
use anyhow::{Context as _, Result};
use gpui::{prelude::*, *};
use std::{
    collections::HashSet,
    path::PathBuf,
    time::{Duration, Instant},
};

pub(crate) mod background;
mod configure;
mod downloads;
mod follow;
mod listing;
mod picker;
pub(crate) mod plugin;
pub(crate) mod rank;
pub(crate) mod request;
mod view;
pub use downloads::downloads;
use follow::{Action, Engine, EpisodeRef, Outcome, Show};
use picker::Picker;
use plugin::{Plugin, Stop};
use request::{Options, Request, content_type};

pub enum AcquisitionEvent {
    Opened,
    Close,
    Status(String),
    Rescan,
    OpenDownloads,
    Changed,
}
impl EventEmitter<AcquisitionEvent> for Acquisition {}

enum Dialog {
    Loading,
    Menu(String),
    Stop(String),
    Backlog,
    Ready(Vec<EpisodeRef>),
    Error(String),
}
pub struct Acquisition {
    lib: Library,
    root: PathBuf,
    theme: Theme,
    plugins: Vec<Plugin>,
    shows: Vec<Show>,
    settings: follow::Settings,
    registration: Option<bool>,
    background_issue: Option<String>,
    last_revision: Option<String>,
    checking: bool,
    acting: bool,
    active: HashSet<String>,
    lifetime: Stop,
    search: Stop,
    focus: FocusHandle,
    dialog: Option<Dialog>,
    picker: Option<Picker>,
    config: Option<configure::Config>,
    inputs: [Entity<TextInput>; 4],
    notice: Option<Vec<EpisodeRef>>,
}
impl Drop for Acquisition {
    fn drop(&mut self) {
        self.lifetime.cancel();
        self.search.cancel();
    }
}
fn status(cx: &mut Context<Acquisition>, message: impl Into<String>) {
    cx.emit(AcquisitionEvent::Status(message.into()));
}
fn automatic() -> bool {
    !["BLACKPEARL_FOLLOW_SYSTEM", "WATCHROOM_FOLLOW_SYSTEM"]
        .iter()
        .any(|key| std::env::var(key).is_ok_and(|s| s.eq_ignore_ascii_case("off")))
}
impl Acquisition {
    pub fn new(
        lib: Library,
        root: PathBuf,
        theme: Theme,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut i = 0;
        let inputs = ["Provider title", "Provider page", "Release filter", "0"].map(|label| {
            let input = cx.new(|cx| TextInput::new(label, theme, cx));
            let index = i;
            i += 1;
            cx.subscribe(&input, move |s, _, event: &InputEvent, cx| match event {
                InputEvent::Changed(_) => s.invalidate(index == 0, cx),
                InputEvent::Submit if index == 0 => s.browse(false, false, false, cx),
                InputEvent::Submit => s.browse(true, false, false, cx),
                InputEvent::Escape => {
                    s.back(cx);
                }
            })
            .detach();
            input
        });
        let mut s = Self {
            lib,
            root,
            theme,
            inputs,
            plugins: Vec::new(),
            shows: Vec::new(),
            settings: Default::default(),
            registration: None,
            background_issue: None,
            last_revision: None,
            checking: false,
            acting: false,
            active: HashSet::new(),
            lifetime: Stop::default(),
            search: Stop::default(),
            focus: cx.focus_handle(),
            dialog: None,
            picker: None,
            config: None,
            notice: None,
        };
        s.refresh(cx);
        if background::supported(&s.root) {
            if s.settings.enabled {
                let pending = s
                    .shows
                    .iter()
                    .flat_map(|show| {
                        show.episodes
                            .iter()
                            .filter(|e| e.status == "pending")
                            .map(move |e| e.reference(show))
                    })
                    .collect::<Vec<_>>();
                if !pending.is_empty() {
                    s.dialog = Some(Dialog::Ready(pending));
                }
            }
            cx.spawn(async move |this, cx| {
                let mut next = Instant::now() + Duration::from_secs(180);
                loop {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    if this
                        .update(cx, |s, cx| {
                            if s.settings.enabled
                                && !s.checking
                                && !s.acting
                                && background::revision(&s.lib) != s.last_revision
                            {
                                s.reload(cx);
                                if let Some(Dialog::Ready(refs)) = &s.dialog
                                    && s.pending(refs).is_empty()
                                {
                                    s.close(cx);
                                }
                                cx.emit(AcquisitionEvent::Changed);
                            }
                            if Instant::now() >= next {
                                next = Instant::now() + Duration::from_secs(3600);
                                if s.settings.enabled && !s.shows.is_empty() {
                                    s.check_now(cx)
                                }
                            }
                            if s.settings.enabled && s.settings.countdown && !s.acting {
                                let due = s
                                    .shows
                                    .iter()
                                    .flat_map(|show| {
                                        show.episodes
                                            .iter()
                                            .filter(|e| {
                                                e.status == "pending"
                                                    && e.start_at > 0
                                                    && e.start_at <= follow::now()
                                            })
                                            .map(move |e| e.reference(show))
                                    })
                                    .collect::<Vec<_>>();
                                if !due.is_empty() {
                                    s.act(Action::Countdown, due, cx)
                                }
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        s
    }
    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        for i in &self.inputs {
            i.update(cx, |i, cx| i.set_theme(theme, cx));
        }
        cx.notify();
    }
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.plugins = plugin::discover(&self.root);
        self.reload(cx);
    }
    fn reload(&mut self, cx: &mut Context<Self>) {
        let desktop = self.settings.desktop_icon;
        self.last_revision = background::revision(&self.lib);
        self.settings = follow::settings(&self.lib).unwrap_or_default();
        let enabled = self.settings.enabled;
        let schedule = self.registration != Some(enabled);
        if background::supported(&self.root)
            && ((schedule && (enabled || self.registration.is_some()))
                || desktop != self.settings.desktop_icon)
        {
            self.sync_background(schedule, cx);
        }
        self.registration = Some(enabled);
        match follow::shows(&self.lib) {
            Ok(shows) => self.shows = shows,
            Err(e) => status(cx, e.to_string()),
        }
        cx.notify();
    }
    fn sync_background(&mut self, schedule: bool, cx: &mut Context<Self>) {
        let root = self.root.clone();
        let lib = self.lib.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { background::synchronize(&root, &lib, schedule) })
                .await;
            let _ = this.update(cx, |s, cx| {
                if schedule || result.is_err() {
                    s.background_issue = result.err().map(|e| {
                        format!("Background checks or notifications may be unavailable. {e}")
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn review(&mut self, cx: &mut Context<Self>) {
        self.reload(cx);
        if matches!(self.dialog, Some(Dialog::Ready(_))) {
            self.close(cx);
        }
    }
    pub fn is_open(&self) -> bool {
        self.dialog.is_some() || self.picker.is_some()
    }
    pub fn back(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.is_open() {
            return false;
        }
        if self.config.take().is_some() {
            cx.notify();
            return true;
        }
        if let Some(p) = &mut self.picker
            && p.menu.take().is_some()
        {
            cx.notify();
            return true;
        }
        self.close(cx);
        true
    }
    fn close(&mut self, cx: &mut Context<Self>) {
        self.search.cancel();
        self.picker = None;
        self.config = None;
        self.dialog = None;
        if let Some(ready) = self.notice.take()
            && !self.pending(&ready).is_empty()
        {
            self.dialog = Some(Dialog::Ready(ready));
        } else {
            cx.emit(AcquisitionEvent::Close)
        }
        cx.notify();
    }
    fn open(&mut self, dialog: Dialog, window: &mut Window, cx: &mut Context<Self>) {
        self.search.cancel();
        self.picker = None;
        self.config = None;
        self.dialog = Some(dialog);
        window.focus(&self.focus, cx);
        cx.emit(AcquisitionEvent::Opened);
        cx.notify();
    }
    pub fn can_acquire(&self, item: &MediaItem) -> bool {
        !item.is_music()
            && self
                .plugins
                .iter()
                .any(|p| p.supports(content_type(&item.kind)))
    }
    pub fn follow_label(&self, member: &MediaItem) -> Option<&'static str> {
        if member.is_music() || member.series.is_none() {
            return None;
        }
        if self.shows.iter().any(|s| s.key == member.show_key()) {
            Some("Auto-downloading new episodes")
        } else {
            self.plugins
                .iter()
                .any(|p| p.interactive && p.supports(content_type(&member.kind)))
                .then_some("Auto-download new episodes")
        }
    }
    pub fn acquire(
        &mut self,
        item: MediaItem,
        season: Option<i32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prepare(Some(item), None, season, false, window, cx);
    }
    pub fn follow(&mut self, item: MediaItem, window: &mut Window, cx: &mut Context<Self>) {
        let key = item.show_key();
        if self.shows.iter().any(|s| s.key == key) {
            self.open(Dialog::Menu(key), window, cx)
        } else {
            self.prepare(Some(item), None, None, true, window, cx)
        }
    }
    fn change_source(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        self.prepare(None, Some(key), None, true, window, cx);
    }
    fn prepare(
        &mut self,
        item: Option<MediaItem>,
        key: Option<String>,
        season: Option<i32>,
        setup: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open(Dialog::Loading, window, cx);
        self.search = Stop::default();
        let stop = self.search.clone();
        let lib = self.lib.clone();
        let root = self.root.clone();
        let work=cx.background_spawn(async move{
            let items=lib.all()?;
            let folders=lib.folders()?;
            let item=item.or_else(||request::members(&items,key.as_deref()?).min_by_key(|m|m.is_virtual).cloned()).context("This show isn't in your library any more.")?;
            let request=if setup{
                Request::batch(&item,follow::setup_season(&item,&items),vec![],&items,&folders)?
            }else{Request::manual(&item,season,&items,&folders)?};
            let names=request.existing(&items);
            let plugins=plugin::discover(&root).into_iter().filter(|p|(!setup || p.interactive) && p.supports(request.content_type)).collect::<Vec<_>>();
            anyhow::ensure!(!plugins.is_empty(),if setup{"Auto-download needs a plugin that lists releases. Install one in Settings > Plugins."}else{"No acquisition plugin supports this video. Install one in Settings > Plugins."});
            let key=item.show_key();
            let existing=if setup{follow::shows(&lib)?.into_iter().find(|s|s.key==key)}else{None};
            let initial=existing.as_ref().map(|s|s.plugin_id.clone()).or(lib.setting(&request.provider())?);
            let index=plugins.iter().position(|p|Some(&p.id)==initial.as_ref()).or_else(||plugins.iter().position(|p|p.interactive)).unwrap_or_default();
            Ok::<_,anyhow::Error>((request,plugins,index,names,key,item.kind,existing.is_some()))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            if stop.cancelled() {
                return;
            }
            let _ = this.update_in(cx, |s, window, cx| {
                match result.map(|(r, plugins, index, names, key, kind, exists)| {
                    Picker::new(r, plugins, index, names, setup, key, kind, exists)
                }) {
                    Err(e) => s.dialog = Some(Dialog::Error(e.to_string())),
                    Ok(p) if p.plugins.len() == 1 && !p.plugin().interactive => {
                        let plugin = p.plugin().clone();
                        s.close(cx);
                        s.run(plugin, p.request, cx);
                    }
                    Ok(p) => {
                        let index = p.index;
                        s.dialog = None;
                        s.picker = Some(p);
                        s.select_provider(index, cx);
                        s.inputs[0].update(cx, |i, cx| i.focus(window, cx));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run(&mut self, plugin: Plugin, r: Request, cx: &mut Context<Self>) {
        let key = format!("{}\n{}\n{}", plugin.id, r.scope, r.name).to_lowercase();
        if !self.active.insert(key.clone()) {
            status(
                cx,
                format!("{} is already working on {}.", plugin.name, r.name),
            );
            return;
        }
        status(cx, format!("Asking {} for {}…", plugin.name, r.name));
        let stop = self.lifetime.clone();
        let job = cx.background_spawn(async move {
            match plugin.run(&r, &stop) {
                Ok(result) => (result.success, result.text(&r)),
                Err(e) => (false, format!("{} · not acquired · {e}", r.name)),
            }
        });
        cx.spawn(async move |this, cx| {
            let (ok, text) = job.await;
            let _ = this.update(cx, |s, cx| {
                s.active.remove(&key);
                status(cx, text);
                if ok {
                    cx.emit(AcquisitionEvent::Rescan)
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn engine(&self) -> Engine {
        Engine {
            lib: self.lib.clone(),
            root: self.root.clone(),
            plugins: self.plugins.clone(),
            stop: self.lifetime.clone(),
        }
    }
    pub(crate) fn check_state(&self) -> (bool, bool) {
        (self.checking, !self.shows.is_empty())
    }
    pub fn check_now(&mut self, cx: &mut Context<Self>) {
        if self.checking {
            return;
        }
        self.refresh(cx);
        if !self.settings.enabled {
            status(cx, "Auto-download is off.");
            return;
        }
        if self.shows.is_empty() {
            status(cx, "No shows are followed.");
            return;
        }
        self.checking = true;
        cx.notify();
        let engine = self.engine();
        let key = crate::settings::tmdb_key(&self.root, cx);
        cx.spawn(async move |this, cx| {
            let key = key.await.unwrap_or_default();
            let result = cx
                .background_spawn(async move { engine.run_check(&key) })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.checking = false;
                s.finished(result, cx);
            });
        })
        .detach();
    }
    fn act(&mut self, action: Action, refs: Vec<EpisodeRef>, cx: &mut Context<Self>) {
        if self.acting {
            return;
        }
        self.acting = true;
        cx.notify();
        let engine = self.engine();
        let job = cx.background_spawn(async move { engine.run_action(action, refs) });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |s, cx| {
                s.acting = false;
                s.finished(result, cx);
                if action == Action::Retry {
                    s.check_now(cx)
                }
            });
        })
        .detach();
    }
    fn finished(&mut self, result: Result<Outcome>, cx: &mut Context<Self>) {
        self.reload(cx);
        cx.emit(AcquisitionEvent::Changed);
        match result {
            Ok(outcome) => {
                if !outcome.message.is_empty() {
                    status(cx, outcome.message)
                }
                if outcome.rescan {
                    cx.emit(AcquisitionEvent::Rescan)
                }
                if !outcome.ready.is_empty() {
                    if self.is_open() {
                        self.notice = Some(outcome.ready)
                    } else {
                        self.dialog = Some(Dialog::Ready(outcome.ready));
                        cx.emit(AcquisitionEvent::Opened)
                    }
                }
                if let Some(Dialog::Ready(refs)) = &self.dialog
                    && self.pending(refs).is_empty()
                {
                    self.close(cx)
                }
            }
            Err(e) => status(cx, e.to_string()),
        }
    }
    fn pending<'a>(&'a self, refs: &[EpisodeRef]) -> Vec<(&'a Show, &'a follow::Tracked)> {
        self.shows
            .iter()
            .flat_map(|s| s.episodes.iter().map(move |e| (s, e)))
            .filter(|(s, e)| e.status == "pending" && refs.contains(&e.reference(s)))
            .collect()
    }
    fn stop_show(&mut self, key: &str, cx: &mut Context<Self>) {
        match follow::remove(&self.lib, key) {
            Err(e) => self.dialog = Some(Dialog::Error(e.to_string())),
            Ok(()) => {
                self.close(cx);
                self.sync_background(false, cx);
                self.reload(cx);
                cx.emit(AcquisitionEvent::Changed);
                status(cx, "Stopped auto-downloading.");
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests;
