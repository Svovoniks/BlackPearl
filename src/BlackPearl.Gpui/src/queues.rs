//! Saved queues and the library's Add to queue picker. The shell owns playback.
use crate::{
    input::{InputEvent, TextInput},
    library::{Library, MediaItem, SavedQueue, store},
    scrollbar,
    theme::{DISPLAY_FONT, Theme, icon},
};
use gpui::{prelude::*, *};
use std::{
    cell::Cell,
    collections::{BTreeSet, HashMap, HashSet},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

mod artwork;
mod catalog;
mod menus;
mod picker;
mod player;
pub(crate) use player::{QueueChange, QueueSelection};
mod playback;
mod room;
mod view;

use catalog::{Catalog, FILTERS, PickRow, available, video_count};
use menus::{Menu, Prompt};
pub use playback::{ShuffleOrder, step};
use view::*;

pub enum QueueEvent {
    Play(String, Vec<String>, usize),
    Edit(serde_json::Value),
    Changed(Vec<String>, Option<usize>),
    Status(String),
    OpenFolders,
    Dismissed,
}

impl EventEmitter<QueueEvent> for Queues {}

pub struct Queues {
    library: Library,
    theme: Theme,
    catalog: Arc<Catalog>,
    saved: Vec<SavedQueue>,
    revision: u64,
    drag_epoch: u64,
    host: Option<room::GuestView>,
    error: Option<String>,
    open: Option<String>,
    active: Option<String>,
    position: Option<usize>,
    playing: Option<String>,
    selected: Option<usize>,
    insertion: Option<usize>,
    focus: FocusHandle,
    list_focus: FocusHandle,
    gallery_scroll: UniformListScrollHandle,
    scroll: UniformListScrollHandle,
    menu: Option<Menu>,
    prompt: Option<Prompt>,
    name: Entity<TextInput>,
    offer: Option<Vec<String>>,
    picker: bool,
    query: Entity<TextInput>,
    filter: usize,
    results: Vec<PickRow>,
    checking_library: bool,
    results_status: String,
    picks: BTreeSet<usize>,
    anchor: Option<usize>,
    highlighted: Option<usize>,
    queued: HashSet<usize>,
    results_focus: FocusHandle,
    results_scroll: UniformListScrollHandle,
    search_task: Option<Task<()>>,
    refresh_task: Option<Task<()>>,
    pending_progress: crate::phone::PendingProgress,
    check_task: Option<Task<()>>,
    on_disk: Option<HashSet<usize>>,
    artwork: artwork::Artwork,
    width: Rc<Cell<Pixels>>,
    hovers: HashMap<usize, CardHover>,
}

fn status(cx: &mut Context<Queues>, message: impl Into<String>) {
    cx.emit(QueueEvent::Status(message.into()));
}

fn saved_queue(name: String, media_ids: Vec<String>) -> SavedQueue {
    SavedQueue {
        id: uuid::Uuid::new_v4().simple().to_string(),
        name,
        media_ids,
    }
}

pub(crate) type SavedState = (Vec<SavedQueue>, Option<String>, Option<usize>);

pub(crate) fn load(library: &Library) -> anyhow::Result<SavedState> {
    let mut db = library.connect()?;
    let tx = db.transaction()?;
    let mut queues: Vec<SavedQueue> = store::get_json(&tx, "queues")?;
    if queues.is_empty()
        && store::setting(&tx, "queues")?.is_none()
        && let Some(old) = store::setting(&tx, "queue")?
        && let Ok(ids) = serde_json::from_str::<Vec<String>>(&old)
        && !ids.is_empty()
    {
        queues.push(saved_queue("Default queue".into(), ids));
        store::put(&tx, "queues", &serde_json::to_string(&queues)?)?;
    }
    let id = store::setting(&tx, "activeQueue")?;
    let active = match id.as_deref() {
        Some("") => None,
        _ => queues
            .iter()
            .find(|q| Some(&q.id) == id.as_ref())
            .or_else(|| queues.first())
            .map(|q| q.id.clone()),
    };
    let position = store::setting(&tx, "queuePosition")?.and_then(|s| s.parse().ok());
    tx.commit()?;
    Ok((queues, active, position))
}

// Make the edited list and its resolved playback cursor visible together.
// An empty activeQueue explicitly selects no queue in the desktop format.
fn persist(
    library: &Library,
    expected: &[SavedQueue],
    updated: Option<&[SavedQueue]>,
    active: Option<&str>,
    playback: Option<(&[String], Option<usize>)>,
) -> anyhow::Result<()> {
    let mut db = library.connect()?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    anyhow::ensure!(
        store::get_json::<Vec<SavedQueue>>(&tx, "queues")? == expected,
        "The queues changed. Reopen Queues and try again."
    );
    if let Some(saved) = updated {
        store::put(&tx, "queues", &serde_json::to_string(saved)?)?;
    }
    // Turning the queue off must preserve the last choice for the player's
    // two-way switch. Creating and switching to a season is a single write.
    if let (Some(id), Some(_)) = (active, playback) {
        store::put(&tx, "lastQueue", id)?;
    }
    store::put(&tx, "activeQueue", active.unwrap_or_default())?;
    if let Some((ids, position)) = playback {
        store::put(&tx, "queue", &serde_json::to_string(ids)?)?;
        let cursor = position
            .map(|i| i.to_string())
            .unwrap_or_else(|| "-1".into());
        store::put(&tx, "queuePosition", &cursor)?;
    }
    tx.commit()?;
    Ok(())
}

impl Queues {
    pub fn new(
        library: Library,
        initial: anyhow::Result<SavedState>,
        theme: Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| TextInput::new("Queue name", theme, cx));
        let query = cx.new(|cx| TextInput::new("Search movies and episodes", theme, cx));
        cx.subscribe_in(&name, window, |s, _, event: &InputEvent, w, cx| {
            if s.prompt.is_none() {
                return;
            }
            match event {
                InputEvent::Submit => s.submit(w, cx),
                InputEvent::Escape => s.dismiss(w, cx),
                InputEvent::Changed(_) => cx.notify(),
            }
        })
        .detach();
        cx.subscribe_in(&query, window, |s, _, event: &InputEvent, w, cx| {
            if !s.picker {
                return;
            }
            match event {
                InputEvent::Changed(text) => s.search(text.clone(), true, cx),
                InputEvent::Submit => s.search(s.query.read(cx).value().to_owned(), false, cx),
                InputEvent::Escape => s.close_picker(w, cx),
            }
        })
        .detach();
        let mut error = None;
        let (saved, active, position) = initial.unwrap_or_else(|e| {
            error = Some(format!("Could not read queues. {e}"));
            Default::default()
        });
        Self {
            library,
            theme,
            catalog: Arc::default(),
            saved,
            revision: 0,
            drag_epoch: 0,
            host: None,
            error,
            open: None,
            active,
            position,
            playing: None,
            selected: None,
            insertion: None,
            focus: cx.focus_handle(),
            list_focus: cx.focus_handle().tab_stop(true),
            gallery_scroll: UniformListScrollHandle::new(),
            scroll: UniformListScrollHandle::new(),
            menu: None,
            prompt: None,
            name,
            offer: None,
            picker: false,
            query,
            filter: 0,
            results: Vec::new(),
            checking_library: false,
            results_status: String::new(),
            picks: BTreeSet::new(),
            anchor: None,
            highlighted: None,
            queued: HashSet::new(),
            results_focus: cx.focus_handle().tab_stop(true),
            results_scroll: UniformListScrollHandle::new(),
            search_task: None,
            refresh_task: None,
            pending_progress: Default::default(),
            check_task: None,
            on_disk: None,
            artwork: Default::default(),
            width: Rc::new(Cell::new(window.viewport_size().width)),
            hovers: HashMap::new(),
        }
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        for input in [&self.name, &self.query] {
            input.update(cx, |input, cx| input.set_theme(theme, cx));
        }
        cx.notify();
    }

    pub fn update_progress(
        &mut self,
        progress: &crate::phone::PhoneProgress,
        cx: &mut Context<Self>,
    ) {
        self.pending_progress.record(progress);
        if let Some(index) = self.catalog.index(&progress.id)
            && progress.apply(&mut Arc::make_mut(&mut self.catalog).items[index])
        {
            cx.notify();
        }
    }

    pub fn set_items(&mut self, mut items: Vec<MediaItem>, cx: &mut Context<Self>) {
        self.refresh_task = None;
        self.pending_progress.finish(&mut items);
        self.catalog = Arc::new(Catalog::new(items));
        self.revision += 1;
        self.recheck(cx);
        if self.picker {
            self.results.clear();
            self.search(self.query.read(cx).value().to_owned(), false, cx);
        }
        cx.notify();
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        match load(&self.library) {
            Ok((saved, active, position)) => {
                self.error = None;
                if self.saved != saved || self.active != active || self.position != position {
                    self.revision += 1;
                }
                if self.saved != saved && self.host.is_none() {
                    self.reset_controls(cx);
                }
                self.saved = saved;
                self.position = position;
                self.active = active;
                if self.opened().is_none() {
                    self.open = None;
                    self.clear_picker(cx);
                }
                self.clamp_selection();
                self.recheck(cx);
            }
            Err(e) => self.error = Some(format!("Could not read queues. {e}")),
        }
        // Playback progress, watched marks, and the catalog come from one snapshot.
        let library = self.library.clone();
        self.pending_progress.start();
        self.refresh_task = Some(cx.spawn(async move |view, cx| {
            let loaded = cx.background_spawn(async move { library.all() }).await;
            let _ = view.update(cx, |s, cx| match loaded {
                Ok(items) => s.set_items(items, cx),
                Err(e) => {
                    s.pending_progress.finish(&mut []);
                    status(cx, format!("Could not refresh the library. {e}"));
                }
            });
        }));
        cx.notify();
    }

    pub fn set_playing(
        &mut self,
        id: Option<String>,
        index: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.playing = id.filter(|_| index.is_some());
        if let Some(index) = index
            && let Some(q) = self.active_queue()
            && self
                .catalog
                .entry(q, index)
                .is_some_and(|i| Some(&q.media_ids[i]) == self.playing.as_ref())
            && self.position != Some(index)
        {
            self.position = Some(index);
            self.revision += 1;
            if let Err(e) = self
                .library
                .set_setting("queuePosition", &index.to_string())
            {
                status(cx, format!("Could not save the queue position. {e}"));
            }
        }
        cx.notify();
    }

    // The host may have left or sent an unreadable snapshot. A guest ID
    // must never fall back to a video with the same ID in our own library.
    pub fn offer_host_add(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.host.is_some() {
            self.open_offer(vec![id], window, cx);
        } else {
            status(cx, "The host’s queues are no longer available.");
        }
    }

    pub fn offer_add(&mut self, ids: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.host.is_none() {
            self.open_offer(ids, window, cx);
        } else {
            status(cx, "Close the shared library to add local videos.");
        }
    }

    pub fn local_choices(&self) -> Option<&[SavedQueue]> {
        (self.host.is_none() && self.error.is_none()).then_some(self.saved.as_slice())
    }

    pub fn add_from_catalog(
        &mut self,
        destination: Option<String>,
        ids: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The available queues may have changed while the submenu was open.
        if self.local_choices().is_none() || ids.is_empty() {
            self.offer_add(ids, window, cx);
        } else if let Some(id) = destination {
            if !self.saved.iter().any(|queue| queue.id == id) {
                status(cx, "That queue is no longer available.");
                return;
            }
            self.append(Some(id), String::new(), ids, cx);
        } else {
            self.offer = Some(ids);
            self.prompt(Prompt::WithVideos, window, cx);
            cx.notify();
        }
    }

    fn open_offer(&mut self, ids: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if ids.is_empty() {
            status(cx, "No available videos to add.");
            return;
        }
        if self.host.is_none()
            && let Some(error) = self.error.clone()
        {
            status(cx, error);
            return;
        }
        self.offer = Some(ids);
        if self.source().is_empty() {
            self.prompt(Prompt::WithVideos, window, cx);
        } else {
            self.show_menu(menus::Target::Offer, window.mouse_position(), window, cx);
        }
        cx.notify();
    }

    pub fn is_offering(&self) -> bool {
        self.offer.is_some()
    }

    pub fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.menu.is_some() || self.prompt.is_some() || self.is_offering() {
            self.dismiss(window, cx);
        } else if self.picker {
            self.close_picker(window, cx);
        } else if self.open.is_some() {
            self.gallery(window, cx);
        } else {
            return false;
        }
        true
    }

    // A menu or drag refers to indices in a particular queue snapshot.
    fn reset_controls(&mut self, cx: &mut Context<Self>) {
        self.drag_epoch += 1;
        self.insertion = None;
        self.selected = None;
        self.menu = None;
        self.prompt = None;
        self.hovers.clear();
        if self.offer.take().is_some() {
            cx.emit(QueueEvent::Dismissed);
        }
    }

    fn source(&self) -> &[SavedQueue] {
        self.host.as_ref().map_or(&self.saved, |h| &h.queues)
    }

    fn media(&self) -> &Catalog {
        self.host.as_ref().map_or(&self.catalog, |h| &h.media)
    }

    fn current_entry(&self, q: &SavedQueue) -> Option<usize> {
        if let Some(host) = &self.host {
            return host
                .playing
                .as_ref()
                .filter(|(id, _)| id == &q.id)
                .map(|(_, i)| *i);
        }
        self.position
            .filter(|_| self.active.as_ref() == Some(&q.id))
            .and_then(|i| self.catalog.entry(q, i))
            .filter(|&i| Some(&q.media_ids[i]) == self.playing.as_ref())
    }

    fn opened(&self) -> Option<&SavedQueue> {
        self.source()
            .iter()
            .find(|q| Some(&q.id) == self.open.as_ref())
    }

    fn active_queue(&self) -> Option<&SavedQueue> {
        self.saved
            .iter()
            .find(|q| Some(&q.id) == self.active.as_ref())
    }

    fn open_queue(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_picker(cx);
        self.hovers.clear();
        self.open = Some(id);
        self.selected = None;
        self.scroll = UniformListScrollHandle::new();
        self.list_focus.focus(window, cx);
        self.recheck(cx);
        cx.notify();
    }

    fn gallery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = None;
        self.selected = None;
        self.clear_picker(cx);
        self.check_task = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn clamp_selection(&mut self) {
        let last = self.opened().and_then(|q| q.media_ids.len().checked_sub(1));
        self.selected = self.selected.zip(last).map(|(i, last)| i.min(last));
    }

    fn recheck(&mut self, cx: &mut Context<Self>) {
        self.check_task = None;
        self.on_disk = None;
        if self.host.is_some() {
            self.queued.clear();
            return;
        }
        self.queued = self
            .opened()
            .map(|q| self.catalog.queued(q))
            .unwrap_or_default();
        if self.queued.is_empty() {
            return;
        }
        let catalog = self.catalog.clone();
        let mut ids = self.queued.clone();
        self.check_task = Some(cx.spawn(async move |view, cx| {
            let ready = cx
                .background_spawn(async move {
                    ids.retain(|&i| available(&catalog.items[i]));
                    ids
                })
                .await;
            let _ = view.update(cx, |s, cx| {
                s.on_disk = Some(ready);
                cx.notify();
            });
        }));
    }

    fn playable(&self, item: &MediaItem) -> bool {
        item.available
            && !item.is_virtual
            && self.on_disk.as_ref().is_none_or(|ids| {
                self.catalog
                    .index(&item.id)
                    .is_some_and(|i| ids.contains(&i))
            })
    }

    fn save(
        &mut self,
        saved: Vec<SavedQueue>,
        position: Option<usize>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.host.is_some() {
            return false;
        }
        let active = saved.iter().find(|q| self.active.as_ref() == Some(&q.id));
        let position = active.and(position);
        let changed = self.active_queue().is_some_and(|old| {
            active.is_none_or(|q| q.media_ids != old.media_ids) || position != self.position
        });
        let resolved =
            changed.then(|| active.map(|q| self.catalog.resolved(q)).unwrap_or_default());
        if let Err(e) = persist(
            &self.library,
            &self.saved,
            Some(&saved),
            active.map(|q| q.id.as_str()),
            resolved.as_deref().map(|ids| (ids, position)),
        ) {
            status(cx, format!("Could not save queues. {e}"));
            return false;
        }
        self.active = active.map(|q| q.id.clone());
        self.position = position;
        self.saved = saved;
        self.revision += 1;
        self.drag_epoch += 1;
        self.clamp_selection();
        if let Some(ids) = resolved {
            cx.emit(QueueEvent::Changed(ids, position));
        }
        cx.notify();
        true
    }

    fn delete(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.host.is_some() || index >= self.saved.len() {
            return;
        }
        let mut saved = self.saved.clone();
        let q = saved.remove(index);
        if !self.save(saved, self.position, cx) {
            return;
        }
        if self.open.as_ref() == Some(&q.id) {
            self.gallery(window, cx);
        }
        status(cx, format!("Deleted {}.", q.name));
    }

    fn reorder(&mut self, source: usize, destination: Option<usize>, cx: &mut Context<Self>) {
        let Some(q) = self.opened() else { return };
        let n = q.media_ids.len();
        if source >= n || destination.is_some_and(|i| i == source || i >= n) {
            return;
        }
        let mut order: Vec<_> = (0..n).collect();
        order.remove(source);
        if let Some(i) = destination {
            order.insert(i, source);
        }
        let id = q.id.clone();
        if self.host.is_some() {
            if !self.send_order(&id, &order, cx) {
                return;
            }
        } else if !self.apply_order(&id, &order, cx) {
            return;
        }
        if let Some(i) = destination.or(self.selected) {
            self.selected = Some(i);
            self.clamp_selection();
            if let Some(index) = self.selected {
                self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
            }
        }
        if destination.is_none() {
            self.recheck(cx);
        }
        cx.notify();
    }

    fn apply_order(&mut self, id: &str, order: &[usize], cx: &mut Context<Self>) -> bool {
        let Some(index) = self.saved.iter().position(|q| q.id == id) else {
            return false;
        };
        let q = &self.saved[index];
        let cursor = if self.active.as_ref() == Some(&q.id) {
            self.position
                .and_then(|p| self.catalog.edited_position(q, order, p))
        } else {
            self.position
        };
        let mut saved = self.saved.clone();
        saved[index].media_ids = order.iter().map(|&i| q.media_ids[i].clone()).collect();
        self.save(saved, cursor, cx)
    }

    fn play(&mut self, index: usize, entry: Option<usize>, cx: &mut Context<Self>) {
        if self.host.is_some() {
            return;
        }
        let Some(q) = self.saved.get(index) else {
            return;
        };
        let Some(position) = entry.map_or_else(
            || {
                q.media_ids
                    .iter()
                    .filter_map(|id| self.catalog.get(id))
                    .position(available)
            },
            |row| {
                self.catalog
                    .position(q, row)
                    .filter(|_| self.catalog.get(&q.media_ids[row]).is_some_and(available))
            },
        ) else {
            status(
                cx,
                if entry.is_some() {
                    "This queue video is unavailable."
                } else {
                    "This queue has no available videos."
                },
            );
            self.recheck(cx);
            return;
        };
        cx.emit(QueueEvent::Play(
            q.id.clone(),
            self.catalog.resolved(q),
            position,
        ));
    }

    // A room takeover prompt may be cancelled or outlive an edit to the queue.
    pub fn activate_selection(
        &mut self,
        queue: &str,
        ids: &[String],
        position: usize,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let Some(index) = self
            .saved
            .iter()
            .position(|q| q.id == queue && self.catalog.resolved(q) == ids)
        else {
            anyhow::bail!("The selected queue changed. Choose the file again.")
        };
        self.activate(index, position, cx)?;
        Ok(())
    }

    fn activate(
        &mut self,
        index: usize,
        position: usize,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<Vec<String>> {
        let q = &self.saved[index];
        let ids = self.catalog.resolved(q);
        persist(
            &self.library,
            &self.saved,
            None,
            Some(&q.id),
            Some((&ids, Some(position))),
        )?;
        self.active = Some(q.id.clone());
        self.position = Some(position);
        self.revision += 1;
        cx.notify();
        Ok(ids)
    }

    // Phone requests can arrive after a local edit. Check the original row
    // and ID again before persisting the cursor used by the desktop player.
    pub fn activate_from_phone(
        &mut self,
        queue: &str,
        row: usize,
        id: &str,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<(Vec<String>, usize)> {
        let Some((index, q)) = self.saved.iter().enumerate().find(|(_, q)| q.id == queue) else {
            anyhow::bail!("The selected queue no longer exists.")
        };
        let Some(position) = self
            .catalog
            .position(q, row)
            .filter(|_| q.media_ids[row] == id)
        else {
            anyhow::bail!("The selected queue changed. Choose the video again.")
        };
        Ok((self.activate(index, position, cx)?, position))
    }

    pub fn phone_queue(&self) -> Option<serde_json::Value> {
        let queue = self.active_queue()?;
        let row = self.current_entry(queue)?;
        Some(
            serde_json::json!({"id":queue.id,"name":queue.name.chars().take(120).collect::<String>(),"index":row}),
        )
    }

    fn play_open(&mut self, entry: Option<usize>, cx: &mut Context<Self>) {
        if let Some(index) = self
            .saved
            .iter()
            .position(|q| Some(&q.id) == self.open.as_ref())
        {
            self.play(index, entry, cx);
        }
    }

    fn append(
        &mut self,
        existing: Option<String>,
        name: String,
        ids: Vec<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.host.is_some() {
            return self.send_add(existing, name, ids, cx);
        }
        let ids: Vec<_> = ids
            .into_iter()
            .filter(|id| self.catalog.get(id).is_some_and(available))
            .collect();
        let count = ids.len();
        if count == 0 {
            status(cx, "No available videos to add.");
            return false;
        }
        let mut saved = self.saved.clone();
        let q = if let Some(id) = existing {
            let Some(q) = saved.iter_mut().find(|q| q.id == id) else {
                return false;
            };
            q.media_ids.extend(ids);
            q
        } else {
            saved.push(saved_queue(name, ids));
            saved.last_mut().unwrap()
        };
        let message = format!("Added {} to {}.", video_count(count), q.name);
        if !self.save(saved, self.position, cx) {
            return false;
        }
        self.recheck(cx);
        status(cx, message);
        true
    }
}

impl Render for Queues {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !cx.has_active_drag() {
            self.insertion = None;
        }
        let width = self.width.clone();
        let mut page = div()
            .on_children_prepainted(move |children, w, _| {
                if let Some(first) = children.first()
                    && width.replace(first.size.width) != first.size.width
                {
                    w.request_animation_frame();
                }
            })
            .relative()
            .size_full()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .text_color(self.theme.ink)
            .text_size(px(14.))
            .line_height(px(20.))
            .on_key_down(cx.listener(Self::key_down))
            .when(self.is_offering(), |d| d.occlude());
        if !self.is_offering() {
            if self.host.is_none()
                && let Some(e) = self.error.clone()
            {
                page = page.child(div().text_color(self.theme.danger).child(e));
            } else if let Some(q) = self.opened() {
                page = page.child(self.detail(q, window, cx));
            } else {
                page = page.child(self.queue_gallery(window, cx));
            }
        }
        if let Some(prompt) = &self.prompt {
            page = page.child(self.dialog(prompt, cx));
        }
        if let Some(menu) = &self.menu {
            page = page.child(self.context_menu(menu, window, cx));
        }
        page
    }
}

#[cfg(test)]
mod tests {
    use super::{Library, load, persist, saved_queue};

    #[test]
    fn legacy_queue_becomes_one_saved_queue_with_a_stable_id() {
        let directory = tempfile::tempdir().unwrap();
        let db = Library::open(directory.path()).unwrap();
        db.set_setting("queue", r#"["episode","episode","missing"]"#)
            .unwrap();
        db.set_setting("queuePosition", "1").unwrap();
        let (saved, active, position) = load(&db).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].name, "Default queue");
        assert_eq!(saved[0].media_ids, ["episode", "episode", "missing"]);
        assert_eq!(active.as_ref(), Some(&saved[0].id));
        assert_eq!(position, Some(1));
        assert_eq!(load(&db).unwrap().0, saved);
        db.set_setting("activeQueue", "").unwrap();
        assert_eq!(load(&db).unwrap().1, None);
        db.set_queues(&[]).unwrap();
        assert!(load(&db).unwrap().0.is_empty());
    }

    #[test]
    fn malformed_settings_are_not_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let db = Library::open(directory.path()).unwrap();
        db.set_setting("queues", "invalid").unwrap();
        db.set_setting("queue", r#"["old"]"#).unwrap();
        assert!(load(&db).is_err());
        assert_eq!(db.setting("queues").unwrap().as_deref(), Some("invalid"));
    }

    #[test]
    fn concurrent_edits_cannot_replace_the_active_queue_or_cursor() {
        let directory = tempfile::tempdir().unwrap();
        let db = Library::open(directory.path()).unwrap();
        let q = saved_queue(
            "Real".into(),
            vec!["a".into(), "missing".into(), "b".into()],
        );
        let saved = vec![q.clone()];
        let ids = ["a".to_owned(), "b".to_owned()];
        persist(&db, &[], Some(&saved), None, None).unwrap();
        persist(&db, &saved, None, Some(&q.id), Some((&ids, Some(1)))).unwrap();
        let mut renamed = saved.clone();
        renamed[0].name = "Edited elsewhere".into();
        db.set_queues(&renamed).unwrap();
        assert!(persist(&db, &saved, Some(&[]), None, Some((&[], None))).is_err());
        assert_eq!(load(&db).unwrap(), (renamed, Some(q.id.clone()), Some(1)));
        assert_eq!(db.setting("lastQueue").unwrap(), Some(q.id));
        assert_eq!(
            db.setting("queue").unwrap().as_deref(),
            Some(r#"["a","b"]"#)
        );
    }
}
