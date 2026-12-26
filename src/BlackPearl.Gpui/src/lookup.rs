//! Metadata picker, wanted titles, background refresh and online subtitles.
//! The shell owns one instance and subscribes to LookupEvent.
pub(crate) mod catalog;
pub(crate) mod http;
pub(crate) mod matching;
pub(crate) mod providers;
mod seasons;
mod snapshot;
mod subs;
mod view;

use crate::{
    input::{InputEvent, TextInput},
    library::{Library, MediaItem, Wanted},
    settings,
    theme::Theme,
};
use anyhow::Result;
use catalog::Add;
use gpui::{Context, Entity, EventEmitter, FocusHandle, ScrollHandle, Task, Window, prelude::*};
use http::Stop;
use matching::Choice;
use providers::Providers;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub enum LookupEvent {
    Close,
    LibraryChanged,
    Added(std::sync::Arc<providers::Title>),
    LoadSubtitles(PathBuf),
    Status(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Add,
    Find,
    Fix,
    Configure,
    EditSeasons,
    Subtitles,
}
#[derive(Clone, Copy, PartialEq)]
enum Pending {
    Idle,
    Search,
    Details,
    Save,
}

pub struct Lookup {
    library: Library,
    root: PathBuf,
    theme: Theme,
    input: Entity<TextInput>,
    focus: FocusHandle,
    focus_results: bool,
    scroll: ScrollHandle,
    page: Page,
    pending: Pending,
    stop: Stop,
    refresh_stop: Option<Stop>,
    refresh_pending: bool,
    open: Option<MediaItem>,
    item: Option<MediaItem>,
    snapshot: Option<std::sync::Arc<snapshot::Snapshot>>,
    filters: usize,
    choices: Vec<Choice>,
    add: Option<Add>,
    editing: Option<Wanted>,
    season_stop: Stop,
    subtitle: Option<subs::Search>,
    languages: Vec<(String, Vec<String>)>,
    language: usize,

    session: subs::Session,
    menu: Option<view::Menu>,
    rows: Vec<subs::Row>,
    selected: Option<usize>,
    status: String,
    warning: String,
    error: bool,
}
impl EventEmitter<LookupEvent> for Lookup {}
impl Drop for Lookup {
    fn drop(&mut self) {
        self.stop.cancel();
        self.season_stop.cancel();
        if let Some(s) = &self.refresh_stop {
            s.cancel();
        }
    }
}
impl Lookup {
    pub fn new(
        library: Library,
        root: PathBuf,
        theme: Theme,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| TextInput::new("Search by title", theme, cx));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Escape => this.escape(cx),
            InputEvent::Changed(_) if this.page == Page::Find => {
                this.stop.cancel();
                this.pending = Pending::Idle;
                this.clear();
                cx.notify();
            }
            InputEvent::Changed(_) if this.page == Page::Add && this.pending != Pending::Save => {
                this.search(true, cx)
            }
            InputEvent::Changed(_)
                if this.page == Page::Subtitles
                    && this.pending != Pending::Save
                    && this.subtitle.is_some() =>
            {
                this.stop.cancel();
                this.pending = Pending::Idle;
                this.clear();
                cx.notify();
            }
            InputEvent::Submit if this.pending != Pending::Save => {
                if this.menu.is_some() {
                    this.choose(cx)
                } else if this.page == Page::Subtitles
                    || this.page == Page::Find
                    || this.page == Page::Add && this.selected.is_none()
                {
                    this.search(false, cx)
                } else {
                    this.accept(cx)
                }
            }
            _ => {}
        })
        .detach();
        Self {
            library,
            root,
            theme,
            input,
            focus: cx.focus_handle(),
            focus_results: false,
            scroll: ScrollHandle::new(),
            page: Page::Add,
            pending: Pending::Idle,
            stop: Stop::default(),
            refresh_stop: None,
            refresh_pending: false,
            open: None,
            item: None,
            snapshot: None,
            filters: 0,
            choices: Vec::new(),
            add: None,
            editing: None,
            season_stop: Stop::default(),
            subtitle: None,
            languages: Vec::new(),
            language: 0,
            session: subs::Session::default(),
            menu: None,
            rows: Vec::new(),
            selected: None,
            status: String::new(),
            warning: String::new(),
            error: false,
        }
    }
    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.input.update(cx, |i, cx| i.set_theme(theme, cx));
        cx.notify();
    }
    pub fn take_open_item(&mut self) -> Option<MediaItem> {
        self.open.take()
    }
    fn reset(&mut self, page: Page, query: String, window: &mut Window, cx: &mut Context<Self>) {
        self.stop.cancel();
        self.stop = Stop::default();
        self.pending = Pending::Idle;
        self.page = page;
        self.open = None;
        self.item = None;
        self.focus_results = false;
        self.add = None;
        self.editing = None;
        self.filters = 0;
        self.subtitle = None;
        self.language = 0;
        self.menu = None;
        self.clear();
        self.input.update(cx, |input, cx| {
            input.set_value(query, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }
    fn clear(&mut self) {
        self.snapshot = None;
        self.choices.clear();
        self.rows.clear();
        self.status.clear();
        self.warning.clear();
        self.selected = None;
        self.error = false;
        self.scroll = ScrollHandle::new();
    }
    pub fn subtitle_video(&self) -> Option<&Path> {
        self.subtitle.as_ref().map(|s| s.path.as_path())
    }
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.close(cx);
    }
    fn close(&mut self, cx: &mut Context<Self>) {
        self.stop.cancel();
        self.pending = Pending::Idle;
        self.menu = None;
        cx.emit(LookupEvent::Close);
    }
    fn escape(&mut self, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            self.menu = None;
            cx.notify();
        } else {
            self.close(cx)
        }
    }
    pub fn add_title(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        self.reset(Page::Add, query, window, cx);
        self.search(true, cx);
    }
    pub fn fix_match(&mut self, item: MediaItem, window: &mut Window, cx: &mut Context<Self>) {
        self.reset(
            Page::Find,
            item.series.as_ref().unwrap_or(&item.title).clone(),
            window,
            cx,
        );
        if item.metadata_locked || item.is_virtual {
            cx.emit(LookupEvent::Status(
                if item.is_virtual {
                    "Remove the missing title and add the correct one."
                } else {
                    "Metadata is locked for this title. Unlock it before choosing a match."
                }
                .into(),
            ));
            self.close(cx);
            return;
        }
        self.item = Some(item);
    }
    pub fn subtitles(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.reset(Page::Subtitles, String::new(), window, cx);
        self.status = "Searching OpenSubtitles…".into();
        self.languages.clear();
        self.job(
            Pending::Search,
            Task::ready(Ok(())),
            false,
            move |library, _, _, _| {
                let items = library.all()?;
                let item = items.iter().find(|i| Path::new(&i.path) == path);
                let search = subs::Search::new(path, item);
                search.check()?;
                let preferences = library.setting("subtitleLanguages")?.unwrap_or_default();
                let rules: serde_json::Value = serde_json::from_str(
                    &library
                        .setting("subtitleLanguageRules")?
                        .unwrap_or_default(),
                )
                .unwrap_or_default();
                let codes = preferences.split([',', ';', ' ']).chain(
                    rules.as_array().into_iter().flatten().flat_map(|rule| {
                        rule["languages"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|v| v.as_str())
                    }),
                );
                let mut mine = Vec::new();
                for code in codes {
                    if let Some(code) = crate::library::language(code)
                        && code.len() == 2
                        && !mine.iter().any(|v| v == code)
                    {
                        mine.push(code.to_owned());
                    }
                }
                if mine.is_empty() {
                    let fallback = std::env::var("LANG").unwrap_or_default();
                    let code = fallback.split(['_', '-', '.']).next().unwrap_or("");
                    mine.push(
                        if subs::languages().any(|(c, _)| c == code) {
                            code
                        } else {
                            "en"
                        }
                        .into(),
                    );
                }
                let mut languages = vec![(
                    mine.iter()
                        .map(|s| subs::language_name(s))
                        .collect::<Vec<_>>()
                        .join(", "),
                    mine,
                )];
                languages.extend(
                    subs::languages()
                        .filter(|(code, _)| languages_first_differs(&languages[0].1, code))
                        .map(|(code, label)| (label.to_owned(), vec![code.to_owned()]))
                        .collect::<Vec<_>>(),
                );
                Ok((search, languages))
            },
            |this, (search, languages), cx| {
                this.input.update(cx, |input, cx| {
                    input.set_value(search.default_query.clone(), cx)
                });
                this.subtitle = Some(search);
                this.languages = languages;
                this.search(false, cx);
            },
            cx,
        );
    }

    // Each new search invalidates the previous request and its preview jobs.
    // Credentials are read through GPUI before leaving the application thread.
    fn job<K: Send + 'static, T: Send + 'static>(
        &mut self,
        pending: Pending,
        key: Task<Result<K>>,
        debounce: bool,
        work: impl FnOnce(Library, PathBuf, K, Stop) -> Result<T> + Send + 'static,
        apply: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.stop.cancel();
        self.stop = Stop::default();
        let stop = self.stop.clone();
        let library = self.library.clone();
        let root = self.root.clone();
        self.pending = pending;
        self.error = false;
        self.menu = None;
        cx.notify();
        cx.spawn(async move |view, cx| {
            if debounce {
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
            }
            if stop.stopped() {
                return;
            }
            let result = match key.await {
                Ok(k) => {
                    let cancel = stop.clone();
                    cx.background_spawn(async move {
                        cancel.check()?;
                        work(library, root, k, cancel)
                    })
                    .await
                }
                Err(_) => Err(anyhow::anyhow!(
                    "Could not read the saved account. Check the system keychain."
                )),
            };
            if stop.stopped() {
                return;
            }
            let _ = view.update(cx, |this, cx| {
                this.pending = Pending::Idle;
                match result {
                    Ok(value) => apply(this, value, cx),
                    Err(e) => {
                        this.status = e.to_string();
                        this.error = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn key(&self, cx: &Context<Self>) -> Task<Result<String>> {
        let library = self.library.clone();
        let root = self.root.clone();
        cx.spawn(async move |_, cx| {
            // Public providers don't need a keychain service. Keep errors
            // visible when TMDB is enabled so we never silently switch keys.
            let options = cx
                .background_spawn(async move { providers::Options::load(&library) })
                .await?;
            if !options.order().contains(&"tmdb") {
                return Ok(String::new());
            }
            cx.update(|cx| settings::tmdb_key(&root, cx)).await
        })
    }
    fn search(&mut self, debounce: bool, cx: &mut Context<Self>) {
        if self.pending == Pending::Save {
            return;
        }
        self.stop.cancel();
        self.pending = Pending::Idle;
        self.clear();
        self.menu = None;
        let query = self.input.read(cx).value().trim().to_owned();
        if self.page == Page::Subtitles {
            let Some(search) = self.subtitle.clone() else {
                return;
            };
            let Some((_, codes)) = self.languages.get(self.language).cloned() else {
                return;
            };
            self.status = "Searching OpenSubtitles…".into();
            let session = self.session.clone();
            self.job(
                Pending::Search,
                settings::subtitle_account(&self.root, cx),
                false,
                move |_, _, account, stop| {
                    subs::search(&session, account, &search, &query, &codes, stop)
                },
                |this, rows, cx| {
                    let matching = rows.iter().filter(|r| r.matches).count();
                    this.status = if rows.is_empty() {
                        "No subtitles found".into()
                    } else if matching > 0 {
                        format!("{} found · {matching} made for this file", rows.len())
                    } else {
                        format!("{} found", rows.len())
                    };
                    this.selected = (!rows.is_empty()).then_some(0);
                    this.rows = rows;
                    cx.notify();
                },
                cx,
            );
            return;
        }
        let add = self.page == Page::Add;
        if query.is_empty() || add && query.chars().count() < 2 {
            self.status = if add {
                "Type the name of a show, film or anime."
            } else {
                "Search by movie or series title"
            }
            .into();
            cx.notify();
            return;
        }
        self.status = "Searching…".into();
        let item = self.item.clone();
        self.job(
            Pending::Search,
            self.key(cx),
            debounce,
            move |library, _, key, stop| {
                let providers = Providers::new(&library, stop, key, false)?;
                matching::search(&providers, &library, &query, item.as_ref())
            },
            move |this, result, cx| {
                this.snapshot = result.snapshot.map(std::sync::Arc::new);
                this.choices = result.choices;
                this.warning = result.warnings;
                if !add && !this.choices.is_empty() {
                    this.page = Page::Fix;
                    this.focus_results = true;
                }
                this.filter(this.filters, cx);
            },
            cx,
        );
    }
    fn visible(&self) -> Vec<usize> {
        if self.page == Page::Subtitles {
            return (0..self.rows.len()).collect();
        }
        self.choices
            .iter()
            .enumerate()
            .filter(|(_, row)| match self.filters {
                1 => !row.title.tv,
                2 => row.title.tv && !row.title.anime,
                3 => row.title.anime,
                _ => true,
            })
            .map(|(n, _)| n)
            .collect()
    }
    fn filter(&mut self, index: usize, cx: &mut Context<Self>) {
        self.filters = index;
        self.selected = None;
        self.scroll = ScrollHandle::new();
        let visible = self.visible();
        if !self.choices.is_empty()
            || self.pending == Pending::Idle
                && !self.error
                && self.input.read(cx).value().trim().chars().count() >= 2
            || self.page == Page::Find
        {
            self.status = match visible.len() {
                0 => format!("No matches for “{}”.", self.input.read(cx).value().trim()),
                1 => "1 match".into(),
                n => format!("{n} matches"),
            };
            if !self.warning.is_empty() {
                self.status += &format!(" · {}", self.warning);
            }
        }
        if self.page == Page::Add {
            self.preview(visible.into_iter().take(10), cx);
        }
        cx.notify();
    }
    fn preview(&mut self, indices: impl Iterator<Item = usize>, cx: &mut Context<Self>) {
        let mut jobs = Vec::new();
        for n in indices {
            let row = &mut self.choices[n];
            if row.attempted || row.loading {
                continue;
            }
            if let Some(url) = row.title.poster.clone() {
                row.loading = true;
                jobs.push((n, url));
            }
        }
        if jobs.is_empty() {
            return;
        }
        let library = self.library.clone();
        let stop = self.stop.clone();
        cx.spawn(async move |view, cx| {
            for (n, url) in jobs {
                if stop.stopped() {
                    break;
                }
                let db = library.clone();
                let token = stop.clone();
                let path = cx
                    .background_spawn(async move {
                        http::Network::new(&db, token, String::new(), false, String::new())
                            .ok()?
                            .artwork(&url, false)
                            .ok()
                    })
                    .await;
                if stop.stopped() {
                    break;
                }
                if view
                    .update(cx, |this, cx| {
                        if let Some(c) = this.choices.get_mut(n) {
                            c.preview = path;
                            c.attempted = true;
                            c.loading = false;
                            cx.notify();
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
    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.pending != Pending::Idle {
            return;
        }
        self.selected = Some(index);
        if self.page == Page::Fix {
            self.preview(std::iter::once(index), cx);
        }
        cx.notify();
    }
    fn saved(&mut self, message: String, cx: &mut Context<Self>) {
        cx.emit(LookupEvent::LibraryChanged);
        cx.emit(LookupEvent::Status(message));
        self.close(cx);
    }
    fn accept(&mut self, cx: &mut Context<Self>) {
        if self.pending != Pending::Idle {
            return;
        }
        match self.page {
            Page::Find => self.search(false, cx),
            Page::EditSeasons => self.save_seasons(cx),
            Page::Subtitles => {
                let Some(row) = self.selected.and_then(|n| self.rows.get(n)).cloned() else {
                    return;
                };
                let Some(search) = self.subtitle.clone() else {
                    return;
                };
                self.status = "Downloading…".into();
                let session = self.session.clone();
                self.job(
                    Pending::Save,
                    settings::subtitle_account(&self.root, cx),
                    false,
                    move |library, root, account, stop| {
                        subs::download(&session, account, &row, &search, &library, &root, stop)
                    },
                    |this, (path, status), cx| {
                        cx.emit(LookupEvent::LoadSubtitles(path));
                        cx.emit(LookupEvent::LibraryChanged);
                        cx.emit(LookupEvent::Status(status));
                        this.close(cx);
                    },
                    cx,
                );
            }
            Page::Configure => {
                let Some(add) = self.add.clone() else { return };
                if add.details.tv && add.tracked.is_empty() {
                    return;
                }
                self.status = "Adding to library…".into();
                self.job(
                    Pending::Save,
                    Task::ready(Ok(())),
                    false,
                    move |library, root, _, stop| add.save(&library, &root, &stop),
                    |this, message, cx| {
                        if let Some(add) = this.add.take() {
                            cx.emit(LookupEvent::Added(std::sync::Arc::new(add.details)));
                        }
                        this.saved(message, cx);
                    },
                    cx,
                );
            }
            Page::Add | Page::Fix => {
                let Some(row) = self.selected.and_then(|n| self.choices.get(n)) else {
                    return;
                };
                if let Some(existing) = &row.existing {
                    self.open = Some(existing.clone());
                    self.close(cx);
                    return;
                }
                let title = row.title.clone();
                if self.item.is_some() {
                    let Some(snapshot) = self.snapshot.clone() else {
                        return;
                    };
                    self.status = "Matching title…".into();
                    self.job(
                        Pending::Save,
                        self.key(cx),
                        false,
                        move |library, _, key, stop| {
                            let p = Providers::new(&library, stop, key, false)?;
                            catalog::fix(&p, &library, &snapshot, &title)
                        },
                        Self::saved,
                        cx,
                    );
                } else {
                    self.status = if title.tv {
                        "Loading seasons…"
                    } else {
                        "Loading details…"
                    }
                    .into();
                    self.job(
                        Pending::Details,
                        self.key(cx),
                        false,
                        move |library, _, key, stop| {
                            let p = Providers::new(&library, stop, key, false)?;
                            let mut t = p.details(&title)?;
                            p.episodes(&mut t)?;
                            let poster = t
                                .poster
                                .as_deref()
                                .and_then(|u| p.net.artwork(u, false).ok());
                            Ok(Add::new(t, poster, p.options))
                        },
                        |this, add, _| {
                            this.page = Page::Configure;
                            this.focus_results = true;
                            this.add = Some(add);
                            this.selected = None;
                            this.status.clear();
                            this.scroll = ScrollHandle::new();
                        },
                        cx,
                    );
                }
            }
        }
    }
    pub fn cancel_refresh(&mut self, cx: &mut Context<Self>) {
        self.refresh_pending = false;
        if let Some(cancel) = self.refresh_stop.take() {
            cancel.cancel();
            cx.emit(LookupEvent::Status("Metadata refresh cancelled.".into()));
            cx.emit(LookupEvent::LibraryChanged);
        }
    }
    pub fn refresh_numbering(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        self.start_refresh(1, Some(ids), cx);
    }
    pub fn refresh(&mut self, mode: usize, cx: &mut Context<Self>) {
        // An incoming folder change must not cancel an explicit refresh.
        // Coalesce changes to one pass over the new catalog when it finishes.
        if mode == 4 && self.refresh_stop.is_some() {
            self.refresh_pending = true;
            return;
        }
        self.start_refresh(mode, None, cx);
    }
    fn start_refresh(&mut self, mode: usize, ids: Option<Vec<String>>, cx: &mut Context<Self>) {
        if let Some(active) = &self.refresh_stop {
            active.cancel();
        }
        let stop = Stop::default();
        self.refresh_stop = Some(stop.clone());
        let library = self.library.clone();
        let key = self.key(cx);
        let (tx, rx) = async_channel::bounded::<String>(1);
        let progress = stop.clone();
        cx.spawn(async move |view, cx| {
            while let Ok(message) = rx.recv().await {
                if progress.stopped() {
                    break;
                }
                if view
                    .update(cx, |_, cx| cx.emit(LookupEvent::Status(message)))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |view, cx| {
            let key = key.await;
            let cancel = stop.clone();
            let result = cx
                .background_spawn(async move {
                    cancel.check()?;
                    let key = key.map_err(|_| {
                        anyhow::anyhow!(
                            "Could not read the saved TMDB key. Check the system keychain."
                        )
                    })?;
                    let providers = Providers::new(&library, cancel, key, mode != 4)?;
                    let report = |s| {
                        let _ = tx.try_send(s);
                    };
                    match ids {
                        Some(ids) => catalog::refresh_numbering(&providers, &library, &ids, report),
                        None => catalog::refresh(&providers, &library, mode, report),
                    }
                })
                .await;
            if stop.stopped() {
                return;
            }
            stop.cancel();
            let _ = view.update(cx, |this, cx| {
                this.refresh_stop = None;
                let message = result.unwrap_or_else(|e| e.to_string());
                if !message.is_empty() {
                    cx.emit(LookupEvent::LibraryChanged);
                    cx.emit(LookupEvent::Status(message));
                }
                if std::mem::take(&mut this.refresh_pending) {
                    this.refresh(4, cx);
                }
            });
        })
        .detach();
    }
}
fn languages_first_differs(first: &[String], code: &str) -> bool {
    first.len() != 1 || first[0] != code
}
