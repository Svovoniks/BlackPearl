//! The pages that share BlackPearl's media catalog. A route retains its scroll
//! handles while a nested season or details page is open.
mod artwork;
pub(crate) mod catalog;
mod details;
mod grid;
pub(crate) mod guest;
mod home;
mod inspector;
mod metadata;
mod search;
mod tracking;
mod watch;
pub(crate) use metadata::MetadataEdit;
pub(crate) use tracking::{Removal, TrackingAction};

use crate::{
    input::{InputEvent, TextInput},
    library::MediaItem,
    settings::thread::{Lights, ThreadBar},
    theme::{DISPLAY_FONT, Theme, icon},
};
use catalog::*;
use gpui::{
    AnyElement, ClickEvent, ClipboardItem, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, Hsla, KeyDownEvent, MouseButton, ObjectFit, Pixels, Point, ScrollHandle,
    ScrollStrategy, SharedString, Stateful, TextAlign, UniformListScrollHandle, Window, anchored,
    deferred, div, img, linear_color_stop, linear_gradient, point, prelude::*, px, relative, rgba,
    uniform_list,
};
use home::Home;
use std::{cell::RefCell, collections::BTreeSet, path::PathBuf, rc::Rc};
type ControlBounds = Rc<RefCell<Vec<gpui::Bounds<Pixels>>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowsePage {
    Home,
    Search,
    Library,
    Music,
}

impl BrowsePage {
    fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Library => "Library",
            Self::Search => "Search",
            Self::Music => "Music",
        }
    }
}

#[derive(Clone, Debug)]
pub enum BrowseEvent {
    Play(String),
    AddToQueue(String),
    OpenFolders,
    Rescan,
    PageChanged(BrowsePage),
    OpenFolder(String),
    JoinRoom,
    AddTitle(String),
    WatchTogether(String),
    Restart(String),
    HideContinue {
        id: String,
        title: String,
    },
    PlayAll(Vec<String>),
    SetWatched(Vec<String>, bool),
    MarkSelectedWatched {
        files: Vec<String>,
        grouped: Vec<String>,
    },
    QueueMany(Vec<String>),
    FixMatch(String),
    FindSubtitles(String),
    ExportNfo(String),
    EditMetadata(Vec<String>, MetadataEdit),
    Acquire(String, Option<i32>),
    Follow(String),
    Version(String, String),
    SaveItems(Vec<MediaItem>),
    BackdropChanged,
    Remove(Removal),
    Tracking(TrackingAction),
}

impl EventEmitter<BrowseEvent> for Browse {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    Filter(usize),
    Mystery(usize),
    Continue { slot: usize, keyboard: bool },
    Card(usize),
    AddQueue(usize),
    AddSelected,
    Versions(usize),
    Numbering(usize),
    Selection,
}

#[derive(Clone)]
struct Route {
    location: Location,
    grid: UniformListScrollHandle,
    page: ScrollHandle,
}
impl Route {
    fn new(location: Location) -> Self {
        Self {
            location,
            grid: UniformListScrollHandle::new(),
            page: ScrollHandle::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CatalogState {
    Loading,
    Ready,
    Failed,
}

pub struct Browse {
    state: CatalogState,
    theme: Theme,
    library: crate::library::Library,
    db: Catalog,
    tracking: tracking::Tracking,
    tracking_summary: Option<tracking::Summary>,
    display_specials: bool,
    queues: Entity<crate::queues::Queues>,
    acquisition: Option<Entity<crate::acquisition::Acquisition>>,
    cards: Vec<Card>,
    route: Route,
    history: Vec<Route>,
    input: Entity<TextInput>,
    focus: FocusHandle,
    home: Home,
    home_dirty: bool,
    owner: guest::Owner,
    width: f32,
    category_thread: ThreadBar,
    search_thread: ThreadBar,
    lights: Lights,
    pill_bounds: ControlBounds,
    menu: Option<(Menu, Point<Pixels>)>,
    open_filter: Vec<String>,
    menu_index: usize,
    menu_highlight: bool,
    menu_scroll: ScrollHandle,
    selection: BTreeSet<usize>,
    anchor: Option<usize>,
    cursor: Option<usize>,
    file_details: bool,
    inspector: inspector::Inspector,
    artwork: artwork::Artwork,
}

fn row() -> Div {
    div().flex().flex_row().items_center()
}
fn col() -> Div {
    div().flex().flex_col()
}
fn center() -> Div {
    row().justify_center()
}
fn space() -> Div {
    div().flex_1()
}
fn text(s: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    div()
        .text_size(px(size))
        .line_height(px((size * 1.4).round()))
        .text_color(color)
        .child(s.into())
}
fn serif(s: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    text(s, size, color).font_family(DISPLAY_FONT)
}
fn semibold(s: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    text(s, size, color).font_weight(FontWeight::SEMIBOLD)
}
fn fade(color: Hsla, angle: f32) -> gpui::Background {
    linear_gradient(
        angle,
        linear_color_stop(color, 0.),
        linear_color_stop(color.opacity(0.), 1.),
    )
}
fn control_base(id: impl Into<gpui::ElementId>, t: Theme) -> Stateful<Div> {
    center()
        .id(id)
        .tab_stop(true)
        .tab_index(0)
        .flex_none()
        .cursor_pointer()
        .h(px(40.))
        .px(px(16.))
        .gap(px(8.))
        .rounded(px(11.))
        .text_size(px(14.))
        .text_color(t.ink)
        .bg(t.elevated)
        .focus_visible(crate::theme::keyboard_focus(t.accent))
}
fn control(id: impl Into<gpui::ElementId>, t: Theme) -> Stateful<Div> {
    control_base(id, t).map(t.pebble(false, true))
}
fn primary(id: impl Into<gpui::ElementId>, t: Theme) -> Stateful<Div> {
    control_base(id, t).map(t.pebble(true, true))
}
fn quiet(id: impl Into<gpui::ElementId>, t: Theme) -> Stateful<Div> {
    control_base(id, t)
        .bg(gpui::transparent_black())
        .h(px(34.))
        .px(px(10.))
        .rounded(px(8.))
        .text_color(t.muted)
        .hover(move |s| s.bg(t.hover).text_color(t.ink))
        .active(move |s| s.bg(t.accent_soft))
}

// The Expander template in App.xaml stretches its ToggleButton across
// the column. Empty space to the right of the label is clickable too.
fn disclosure(id: &'static str, label: &'static str, open: bool, t: Theme) -> Stateful<Div> {
    row()
        .id(id)
        .tab_stop(true)
        .tab_index(0)
        .flex_none()
        .cursor_pointer()
        .ml(px(-6.))
        .border_1()
        .border_color(gpui::transparent_black())
        .rounded(px(8.))
        .px(px(6.))
        .py(px(8.))
        .text_size(px(14.))
        .line_height(px(19.))
        .text_color(t.muted)
        .hover(move |s| s.bg(t.elevated))
        .focus_visible(move |s| s.border_color(t.accent))
        .child(div().w(px(22.)).flex_none().child(icon(
            if open { 0xe70d } else { 0xe76c },
            10.,
            t.muted,
        )))
        .child(label)
}

impl Browse {
    pub fn new(
        theme: Theme,
        library: crate::library::Library,
        queues: Entity<crate::queues::Queues>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            let mut input = TextInput::new("Search your library", theme, cx);
            input.set_borderless(true, cx);
            input
        });
        cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Changed(value) => {
                this.route.location.search.query = value.clone();
                this.filter_changed(cx);
            }
            InputEvent::Submit => {
                if !this.cards.is_empty() {
                    this.focus.focus(window, cx);
                    this.cursor = Some(0);
                    cx.notify();
                }
            }
            InputEvent::Escape => {
                if !this.route.location.search.query.is_empty() {
                    this.set_query(String::new(), cx);
                } else {
                    this.focus.focus(window, cx);
                }
            }
        })
        .detach();
        Self {
            theme,
            library,
            db: Catalog::default(),
            state: CatalogState::Loading,
            tracking: Default::default(),
            tracking_summary: None,
            display_specials: false,
            queues,
            acquisition: None,
            cards: vec![],
            route: Route::new(Location::new(BrowsePage::Home)),
            history: vec![],
            input,
            focus: cx.focus_handle(),
            home: Home::default(),
            home_dirty: false,
            owner: guest::Owner::default(),
            width: 900.,
            category_thread: Default::default(),
            search_thread: Default::default(),
            lights: Default::default(),
            pill_bounds: Default::default(),
            menu: None,
            open_filter: Vec::new(),
            menu_index: 0,
            menu_highlight: false,
            menu_scroll: ScrollHandle::new(),
            selection: BTreeSet::new(),
            anchor: None,
            cursor: None,
            file_details: false,
            inspector: Default::default(),
            artwork: Default::default(),
        }
    }

    pub fn set_acquisition(
        &mut self,
        entity: Entity<crate::acquisition::Acquisition>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(&entity, |_, _, cx| cx.notify()).detach();
        self.acquisition = Some(entity);
        cx.notify();
    }
    fn can_acquire(&self, m: &MediaItem, cx: &gpui::App) -> bool {
        m.is_virtual
            && self
                .acquisition
                .as_ref()
                .is_some_and(|a| a.read(cx).can_acquire(m))
    }
    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.lights = Default::default();
        self.input.update(cx, |i, cx| i.set_theme(theme, cx));
        cx.notify();
    }
    pub fn set_display_specials(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.display_specials != enabled {
            self.display_specials = enabled;
            if self.route.location.season.is_some() {
                self.refresh(cx);
            }
        }
    }

    pub(crate) fn withdraw_camera_items(
        &mut self,
        folders: &crate::library::camera::Folders,
        cx: &mut Context<Self>,
    ) {
        if self.db.items.iter().any(|m| folders.contains(m)) {
            // set_items uses the old catalog to repair detail and season routes.
            let items = self
                .db
                .items
                .iter()
                .filter(|m| !folders.contains(m))
                .cloned()
                .collect();
            self.set_items(items, self.tracking.clone(), cx);
        }
    }

    pub fn set_items(
        &mut self,
        items: Vec<MediaItem>,
        tracking: tracking::Tracking,
        cx: &mut Context<Self>,
    ) {
        self.set_catalog(Catalog::new(items), tracking, cx);
    }

    pub(crate) fn load_failed(&mut self, cx: &mut Context<Self>) {
        // A failed refresh leaves a previously loaded catalog usable.
        if self.state == CatalogState::Loading {
            self.state = CatalogState::Failed;
            cx.notify();
        }
    }

    pub(crate) fn set_catalog(
        &mut self,
        catalog: Catalog,
        tracking: tracking::Tracking,
        cx: &mut Context<Self>,
    ) {
        self.restore_tracking_routes(&catalog);
        self.tracking = tracking;
        self.inspector.invalidate();
        self.db = catalog;
        self.state = CatalogState::Ready;
        self.home_dirty = false;
        self.home.rebuild(&self.db, cx);
        let filter = self.menu.filter(|(m, _)| matches!(m, Menu::Filter(_)));
        self.refresh(cx);
        self.menu = filter;
    }

    // Apply just the new track fields. Keep the active library, query,
    // scroll position and any open language menu intact during indexing.
    pub(crate) fn update_languages(
        &mut self,
        updates: &[crate::library::LanguageUpdate],
        items: &mut [MediaItem],
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        for update in updates {
            if let Some(&i) = self.db.by_id.get(&update.id) {
                changed |= update.apply_to(&mut self.db.items[i]);
                if let Some(item) = items.get_mut(i) {
                    update.apply_to(item);
                }
            }
        }
        if !changed {
            return;
        }
        self.db.refresh_language_choices();
        let loc = &self.route.location;
        if loc.page == BrowsePage::Search
            && loc.series.is_none()
            && loc.detail.is_none()
            && !self.mirroring()
            && loc.search.filters[..2].iter().any(|v| !v.is_empty())
        {
            let cards = self.db.browse_with_specials(loc, self.display_specials);
            if !self
                .cards
                .iter()
                .map(|c| c.main)
                .eq(cards.iter().map(|c| c.main))
            {
                self.menu = self.menu.filter(|(m, _)| matches!(m, Menu::Filter(_)));
                self.cursor = None;
                self.clear_selection(cx);
            }
            self.cards = cards;
        }
        cx.notify();
    }

    pub fn update_progress(
        &mut self,
        progress: &crate::phone::PhoneProgress,
        cx: &mut Context<Self>,
    ) {
        let Some((index, old)) = self.db.update_progress(progress) else {
            return;
        };
        let title_index = self.db.title_for[&index];
        let title = &self.db.titles[title_index];
        self.home_dirty |= old.started != title.started
            || old.watched != title.watched
            || old.hidden != title.hidden
            || old.home_unwatched != title.home_unwatched
            || old.next.is_some() != title.next.is_some();
        if !self.home_dirty && title.last_played > old.last_played {
            self.home.promote(&self.db, title_index);
        }
        let loc = &self.route.location;
        let mirrored = self.mirroring();
        if !mirrored
            && loc.page == BrowsePage::Search
            && loc.series.is_none()
            && loc.detail.is_none()
        {
            let query = loc.search.query.trim().to_lowercase();
            let updated = self.db.search(title, &loc.search, &query);
            let row = self
                .cards
                .iter_mut()
                .find(|card| self.db.title_for.get(&card.main) == Some(&title_index));
            match (row, updated) {
                (Some(row), Some(updated)) => *row = updated,
                (None, None) => (),
                // The active watch-state filter gained or lost a result.
                // Invalidate selection and menu indices only in this case.
                _ => self.refresh(cx),
            }
        } else {
            let filter = (!mirrored).then_some(loc.library_filter().unwrap_or(Category::All));
            for row in self.cards.iter_mut().filter(|c| {
                c.members.contains(&index)
                    || (filter.is_some()
                        && self.db.title_for.get(&c.main) == Some(&title_index)
                        && match c.level {
                            Level::Title => true,
                            Level::Season(s) => self.db.items[index].season.unwrap_or(-1) == s,
                            Level::File => false,
                        })
                    || (c.level == Level::File
                        && watch::episode_overlap(&self.db.items[c.main], &self.db.items[index]))
            }) {
                // A mirrored guest card can target a specific version.
                let main = row.main;
                *row = if row.level == Level::Title {
                    filter
                        .and_then(|category| self.db.visible_title(title, category))
                        .map_or_else(|| title.clone(), |card| card.into_owned())
                } else {
                    self.db.listed_card(row.members.clone(), row.level, filter)
                };
                if mirrored {
                    row.main = main;
                }
            }
        }
        if self.tracking_summary.is_some() {
            self.update_tracking_summary();
        }
        cx.notify();
    }
    pub fn navigate(&mut self, page: BrowsePage, window: &mut Window, cx: &mut Context<Self>) {
        self.artwork.editor = None;
        self.artwork.message.clear();
        if page == BrowsePage::Library && self.resume_mirror(cx) {
            self.focus.focus(window, cx);
            return;
        }
        self.leave_mirror(page, cx);
        let mut loc = Location::new(page);
        loc.search = self.route.location.search.clone();
        loc.category = self.route.location.category;
        self.history.clear();
        self.route = Route::new(loc);
        self.refresh(cx);
        if page == BrowsePage::Search {
            self.input.read(cx).focus_handle(cx).focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }
    pub fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.artwork.editor.is_some() {
            self.close_editor(window, cx);
            return true;
        }
        if self.menu.take().is_some() {
            cx.notify();
            return true;
        }
        if !self.selection.is_empty() {
            self.clear_selection(cx);
            return true;
        }
        self.detach_guest(true, cx);
        let Some(route) = self.history.pop() else {
            return false;
        };
        self.route = route;
        self.focus.focus(window, cx);
        self.refresh(cx);
        cx.emit(BrowseEvent::PageChanged(self.route.location.page));
        true
    }
    pub fn open_title(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(mut location) = self.db.title_location(id) {
            location.search = self.route.location.search.clone();
            self.push(location, cx);
        }
    }
    pub fn open_details(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.db.by_id.contains_key(&id) {
            return;
        }
        let mut loc = self.route.location.clone();
        loc.detail = Some(id);
        self.push(loc, cx);
    }
    fn push(&mut self, location: Location, cx: &mut Context<Self>) {
        self.detach_guest(false, cx);
        let page = if let Some(i) = location
            .detail
            .as_ref()
            .and_then(|id| self.db.by_id.get(id))
        {
            if self.db.items[*i].is_music() {
                BrowsePage::Music
            } else {
                BrowsePage::Library
            }
        } else {
            location.page
        };
        let old = std::mem::replace(&mut self.route, Route::new(location));
        self.history.push(old);
        self.refresh(cx);
        cx.emit(BrowseEvent::PageChanged(page));
    }
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let loc = &mut self.route.location;
        if loc
            .series
            .as_ref()
            .is_some_and(|s| self.db.title(s).is_none())
        {
            loc.series = None;
            loc.season = None;
        }
        if loc
            .detail
            .as_ref()
            .is_some_and(|s| !self.db.by_id.contains_key(s))
        {
            loc.detail = None;
        }
        if self.input.read(cx).value() != loc.search.query {
            self.input
                .update(cx, |i, cx| i.set_value(loc.search.query.clone(), cx));
        }
        self.cards = if loc.detail.is_some() || loc.page == BrowsePage::Home && loc.series.is_none()
        {
            vec![]
        } else {
            self.mirror_cards().unwrap_or_else(|| {
                self.db
                    .browse_with_specials(&self.route.location, self.display_specials)
            })
        };
        self.menu = None;
        self.cursor = None;
        self.file_details = false;
        self.update_tracking_summary();
        self.load_inspector(cx);
        self.load_backdrop(cx);
        self.clear_selection(cx);
    }
    fn filter_changed(&mut self, cx: &mut Context<Self>) {
        self.detach_guest(false, cx);
        self.route.grid = UniformListScrollHandle::new();
        self.refresh(cx);
    }
    fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.route.location.search.query = query;
        self.filter_changed(cx);
    }
    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selection.clear();
        self.anchor = None;
        cx.notify();
    }
    fn activate(&mut self, main: usize, level: Level, cx: &mut Context<Self>) {
        self.push(self.route.location.open(&self.db.items[main], level), cx);
    }
    fn emit(
        &self,
        event: BrowseEvent,
        cx: &Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static {
        cx.listener(move |this, _, _, cx| {
            this.menu = None;
            cx.stop_propagation();
            cx.emit(event.clone());
            cx.notify();
        })
    }
    fn show_menu(
        &mut self,
        menu: Menu,
        p: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Menu::Filter(i) = menu {
            // A background result must not move a choice under the pointer.
            self.open_filter = self.db.filters[i].clone();
            let current = &self.route.location.search.filters[i];
            if !current.is_empty() && !self.open_filter.contains(current) {
                self.open_filter.push(current.clone());
            }
        }
        self.menu = Some((menu, p));
        self.menu_index = 0;
        self.menu_highlight = !matches!(menu, Menu::Card(_) | Menu::AddSelected | Menu::Selection);
        self.menu_scroll = ScrollHandle::new();
        self.focus.focus(window, cx);
        cx.notify();
    }
    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.artwork.editor.is_some() {
            return;
        }
        let key = e.keystroke.key.as_str();
        if self.menu.is_some() {
            self.menu_key(key, window, cx);
            cx.stop_propagation();
            return;
        }
        if self.input.read(cx).focus_handle(cx).is_focused(window) {
            return;
        }
        if key == "escape" {
            if self.back(window, cx) {
                cx.stop_propagation();
            }
            return;
        }
        if self.cards.is_empty() {
            return;
        }
        let columns = self.columns();
        let i = self.cursor.unwrap_or(0);
        let target = match key {
            "left" => i.saturating_sub(1),
            "right" => i + 1,
            "up" => i.saturating_sub(columns),
            "down" => i + columns,
            "home" => 0,
            "end" => self.cards.len() - 1,
            "a" if e.keystroke.modifiers.control => {
                self.selection = (0..self.cards.len()).collect();
                self.anchor = Some(0);
                i
            }
            "enter" if self.cursor.is_some() => {
                let card = &self.cards[i];
                self.activate(card.main, card.level, cx);
                cx.stop_propagation();
                return;
            }
            "space" if self.cursor.is_some() => {
                self.select(i, false, cx);
                i
            }
            _ => return,
        }
        .min(self.cards.len() - 1);
        self.cursor = Some(target);
        if e.keystroke.modifiers.shift {
            self.select(target, true, cx);
        }
        self.route
            .grid
            .scroll_to_item(target / columns, ScrollStrategy::Top);
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for Browse {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = if let Some(i) = self
            .route
            .location
            .detail
            .as_ref()
            .and_then(|id| self.db.by_id.get(id))
            .copied()
        {
            self.details(i, window, cx)
        } else if self.route.location.page == BrowsePage::Home
            && self.route.location.series.is_none()
        {
            if std::mem::take(&mut self.home_dirty) {
                self.home.rebuild(&self.db, cx);
            }
            self.home_view(window, cx)
        } else {
            self.grid(window, cx)
        };
        let weak = cx.weak_entity();
        let width = self.width;
        col()
            .relative()
            .track_focus(&self.focus)
            .size_full()
            .min_w_0()
            .min_h_0()
            .text_color(self.theme.ink)
            .text_size(px(14.))
            .on_key_down(cx.listener(Self::key))
            .child(
                if matches!(
                    self.route.location.page,
                    BrowsePage::Library | BrowsePage::Search
                ) && let Some(bar) = self.activity_bar(cx)
                {
                    col()
                        .size_full()
                        .min_h_0()
                        .min_w_0()
                        .child(bar)
                        .child(div().flex_1().min_h_0().min_w_0().child(page))
                        .into_any_element()
                } else {
                    page
                },
            )
            .when_some(self.artwork.editor.clone(), |el, input| {
                el.child(self.edit_dialog(input, cx))
            })
            .when_some(self.menu, |el, (menu, p)| {
                el.child(self.popup(menu, p, window, cx))
            })
            .on_children_prepainted(move |bounds, _, cx| {
                if let Some(b) = bounds.first() {
                    let next = f32::from(b.size.width);
                    if next > 0. && (width - next).abs() > 0.5 {
                        let weak = weak.clone();
                        cx.defer(move |cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.width = next;
                                cx.notify();
                            });
                        });
                    }
                }
            })
    }
}
