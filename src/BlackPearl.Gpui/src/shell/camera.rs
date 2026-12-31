//! My Camera uses live directories, independent of the movie catalog.
mod options;
mod search;
mod viewer;
use super::*;
use crate::library::camera::{Entry, Kind, Warm};
use crate::theme::keyboard_focus;
use hashlink::LinkedHashMap;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::sync::atomic::AtomicUsize;
use viewer::Viewer;

const SECONDS: [u64; 7] = [2, 3, 5, 8, 10, 15, 30];
const TRANSITIONS: [&str; 3] = ["Fade", "Slide", "Cut"];
const ORDERS: [&str; 4] = ["Name", "Oldest first", "Newest first", "Shuffle"];

const GRID_SORTS: [&str; 6] = [
    "Name A–Z",
    "Name Z–A",
    "Newest first",
    "Oldest first",
    "Photos first",
    "Videos first",
];

// The library supplies folders and then files, each already in name order.
// Stable sorts keep that order for equal timestamps and within each type.
fn order_grid(entries: &mut [Entry], sort: usize) {
    let split = entries.partition_point(|e| e.kind == Kind::Folder);
    let (folders, files) = entries.split_at_mut(split);
    match sort {
        1 => {
            folders.reverse();
            files.reverse();
        }
        2 => files.sort_by_key(|e| std::cmp::Reverse(e.modified)),
        3 => files.sort_by_key(|e| e.modified),
        4 => files.sort_by_key(|e| e.kind == Kind::Video),
        5 => files.sort_by_key(|e| e.kind == Kind::Photo),
        _ => {}
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Preferences {
    duration: usize,
    transition: usize,
    order: usize,
    grid_sort: usize,
    minimum_confidence: u8,
    scroll_to_browse: bool,
    repeat: bool,
    muted: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            duration: 2,
            transition: 0,
            order: 0,
            grid_sort: 0,
            minimum_confidence: crate::library::camera::search::DEFAULT_CONFIDENCE,
            scroll_to_browse: false,
            repeat: false,
            muted: false,
        }
    }
}
impl Preferences {
    fn sequence(&self, entries: &[Entry]) -> Vec<usize> {
        use rand::seq::SliceRandom;
        let mut indices: Vec<_> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.kind != Kind::Folder)
            .map(|(i, _)| i)
            .collect();
        match self.order {
            1 => indices.sort_by_key(|&i| entries[i].modified),
            2 => indices.sort_by_key(|&i| std::cmp::Reverse(entries[i].modified)),
            3 => indices.shuffle(&mut rand::rng()),
            _ => {}
        }
        indices
    }
}
type Preview = Option<Arc<RenderImage>>;

// Keys include the path, size and modification time. Touching a visible tile
// moves it to the back so a scroll or a return visit only replaces cold tiles.
type Thumbnails = LinkedHashMap<String, Preview>;

const ROW_HEIGHT: f32 = 174.;
const TILE_WORKERS: usize = 6;
const PREFETCH_WORKERS: usize = 3;

#[derive(Default)]
struct TileQueue {
    visible: Range<usize>,
    working_set: Range<usize>,
    up: bool,
    pending: VecDeque<usize>,
    offset: Pixels,
    idle: Option<Task<()>>,
    next_file: Arc<AtomicUsize>,
}

impl TileQueue {
    // Cover two more screens in the direction of travel and one on the
    // other side. Cap speculative work even on a very large monitor.
    fn plan(&mut self, visible: Range<usize>, count: usize) {
        if visible.start != self.visible.start {
            self.up = visible.start < self.visible.start;
        }
        self.idle = None;
        self.visible = visible.clone();
        let screen = visible.len().min(30);
        let (before, after) = if self.up { (2, 1) } else { (1, 2) };
        let start = visible.start.saturating_sub(before * screen);
        let end = (visible.end + after * screen).min(count);
        let above = (start..visible.start).rev();
        let below = visible.end..end;
        self.pending.clear();
        self.pending.extend(visible);
        if self.up {
            self.pending.extend(above.chain(below));
        } else {
            self.pending.extend(below.chain(above));
        }
        self.working_set = start..end;
    }

    // Dropping the task cancels the timer or stops at the next yield. Only
    // the current decode can finish after a scroll. Resume at the same file.
    fn warm_album(&mut self, entries: &Arc<[Entry]>, db: &Library, cx: &Context<Shell>) {
        if self.idle.is_some()
            || self.working_set.len() == entries.len()
            || self.next_file.load(Ordering::Relaxed) >= entries.len()
        {
            return;
        }
        let cursor = self.next_file.clone();
        let files = entries.clone();
        let near = self.working_set.clone();
        let db = db.clone();
        let executor = cx.background_executor().clone();
        self.idle = Some(
            cx.background_executor()
                .spawn_with_priority(Priority::Low, async move {
                    executor.timer(Duration::from_millis(1200)).await;
                    let first = files.partition_point(|e| e.kind == Kind::Folder);
                    cursor.fetch_max(first, Ordering::Relaxed);
                    loop {
                        let i = cursor.load(Ordering::Relaxed);
                        let Some(file) = files.get(i) else { break };
                        if near.contains(&i) {
                            cursor.fetch_max(near.end, Ordering::Relaxed);
                            continue;
                        }
                        let delay = match file.warm_thumbnail(&db) {
                            Warm::Stop => {
                                cursor.store(files.len(), Ordering::Relaxed);
                                break;
                            }
                            Warm::Retry => 100,
                            Warm::Next => {
                                cursor.fetch_max(i + 1, Ordering::Relaxed);
                                15
                            }
                        };
                        executor.timer(Duration::from_millis(delay)).await;
                    }
                }),
        );
    }

    fn next(&mut self, busy: usize) -> Option<usize> {
        // Reserve half the workers for a scroll or jump to a new position.
        if busy >= TILE_WORKERS
            || (busy >= PREFETCH_WORKERS && !self.visible.contains(self.pending.front()?))
        {
            return None;
        }
        self.pending.pop_front()
    }
}

fn trim_thumbnails(
    thumbnails: &mut Thumbnails,
    working_set: usize,
    mut release: impl FnMut(Arc<RenderImage>),
) {
    // A few decodes from the previous viewport may still complete.
    while thumbnails.len() > 128.max(working_set + TILE_WORKERS) {
        if let Some((_, Some(old))) = thumbnails.pop_front() {
            release(old);
        }
    }
}

pub(super) struct Camera {
    pub enabled: bool,
    search: search::Search,
    trail: Vec<(Entry, UniformListScrollHandle)>,
    grid: UniformListScrollHandle,
    entries: Arc<[Entry]>,
    selecting: bool,
    selected: Vec<Entry>,
    notice: &'static str,
    preparing: Option<Task<()>>,
    menu: Option<options::Menu>,
    thumbnails: Thumbnails,
    decoding: HashSet<String>,
    tiles: TileQueue,
    loading: bool,
    error: bool,
    revision: u64,
    slide: u64,
    summary: String,
    settings: bool,
    prefs: Preferences,
    options_pending: bool,
    viewer: Option<Viewer>,
}
impl Camera {
    pub fn new(db: &Library) -> Self {
        let mut prefs: Preferences =
            serde_json::from_str(&setting(db, "camera-slideshow")).unwrap_or_default();
        prefs.duration %= SECONDS.len();
        prefs.transition %= TRANSITIONS.len();
        prefs.order %= ORDERS.len();
        prefs.grid_sort %= GRID_SORTS.len();
        if !options::CONFIDENCES.contains(&prefs.minimum_confidence) {
            prefs.minimum_confidence = crate::library::camera::search::DEFAULT_CONFIDENCE;
        }
        Self {
            enabled: false,
            search: Default::default(),
            trail: vec![],
            grid: UniformListScrollHandle::new(),
            entries: Arc::default(),
            selecting: false,
            selected: vec![],
            notice: "",
            preparing: None,
            menu: None,
            thumbnails: Thumbnails::new(),
            decoding: HashSet::new(),
            tiles: TileQueue::default(),
            loading: false,
            error: false,
            revision: 0,
            slide: 0,
            summary: String::new(),
            settings: false,
            prefs,
            options_pending: false,
            viewer: None,
        }
    }
    pub fn summary(&self) -> String {
        self.summary.clone()
    }
    fn order_results(&mut self) {
        if let Some(ranked) = &self.search.ranked {
            self.entries = ranked.clone();
            if let Some(sort) = self.search.sort {
                let entries = Arc::make_mut(&mut self.entries);
                crate::library::camera::sort_by_name(entries);
                order_grid(entries, sort);
            }
        }
    }
    fn checked(&self, folder: &Entry) -> bool {
        self.selected.iter().any(|f| f.id == folder.id)
    }
    fn toggle(&mut self, folder: Entry) {
        self.preparing = None;
        self.notice = "";
        if let Some(i) = self.selected.iter().position(|f| f.id == folder.id) {
            self.selected.remove(i);
        } else {
            self.selected.push(folder);
        }
    }
    fn plan_tiles(&mut self, visible: Range<usize>) {
        self.tiles.plan(visible, self.entries.len());
        self.tiles.pending.retain(|&i| {
            let entry = &self.entries[i];
            let key = entry.preview_key();
            entry.kind != Kind::Folder
                && self.thumbnails.to_back(key.as_ref()).is_none()
                && !self.decoding.contains(key.as_ref())
        });
    }
    fn finish_tile(
        &mut self,
        rev: u64,
        i: usize,
        id: String,
        image: Preview,
        release: impl FnMut(Arc<RenderImage>),
    ) -> bool {
        self.decoding.remove(&id);
        // Repaint only tiles that can be seen. A sort may have
        // moved an in-flight tile, or a refresh may need a retry.
        let repaint = self.revision != rev
            || self.tiles.visible.contains(&i)
            || self
                .entries
                .get(i)
                .is_none_or(|entry| entry.preview_key() != id);
        if self.revision != rev {
            // A refresh may have skipped the same ID while it was decoding.
            self.tiles = TileQueue::default();
        } else {
            // Keep failures in the same bounded cache until refresh or eviction.
            // Otherwise every scroll step can start FFmpeg again for a bad file.
            self.thumbnails.insert(id, image);
            trim_thumbnails(&mut self.thumbnails, self.tiles.working_set.len(), release);
        }
        repaint
    }
    pub(super) fn pause_warming(&mut self) {
        self.tiles.idle = None;
    }
    pub fn viewing(&self) -> bool {
        self.viewer.is_some()
    }
}

fn decode(entry: &Entry, db: &Library, full: bool) -> Preview {
    let pixels = entry.desktop_picture(db, full).ok()?;
    Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
}

fn button(id: impl Into<ElementId>, t: Theme) -> Stateful<Div> {
    div()
        .id(id)
        .tab_index(0)
        .focus_visible(keyboard_focus(t.accent))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(7.))
        .px(px(12.))
        .h(px(34.))
        .rounded(px(10.))
        .bg(t.elevated)
        .cursor_pointer()
        .hover(|d| d.opacity(0.85))
        .active(|d| d.opacity(0.75))
}

impl Shell {
    pub(super) fn load_camera(&mut self, cx: &mut Context<Self>) {
        self.camera.search.listing = None;
        self.request_camera(false, cx);
    }
    fn request_camera(&mut self, typing: bool, cx: &mut Context<Self>) {
        let c = &mut self.camera;
        c.revision += 1;
        let rev = c.revision;
        c.entries = Arc::default();
        c.tiles = TileQueue::default();
        c.search.ranked = None;
        c.search.suggestions = Default::default();
        c.preparing = None;
        c.menu = None;
        c.notice = "";
        c.summary.clear();
        // Retry failed reads on refresh, but reuse any unchanged previews.
        c.thumbnails.retain(|_, image| image.is_some());
        trim_thumbnails(&mut c.thumbnails, 0, |old| cx.drop_image(old, None));
        c.loading = true;
        c.error = false;
        let db = self.library.clone();
        let folder = c.trail.last().map(|(e, _)| e.clone());
        let listing = (!c.search.query.is_empty()).then(|| {
            let executor = cx.background_executor().clone();
            let db = db.clone();
            let folder = folder.clone();
            c.search.list_once(async move {
                if typing {
                    executor.timer(Duration::from_millis(55)).await;
                }
                executor
                    .spawn(async move { search::catalog(db, folder).ok() })
                    .await
            })
        });
        let model = self.settings.read(cx).camera_model();
        let query = c.search.query.clone();
        let minimum = c.prefs.minimum_confidence;
        c.search.task = Some(cx.spawn(async move |this, cx| {
            let start = Instant::now();
            let files = match listing {
                Some(walk) => walk.await,
                None => None,
            };
            let term = query.clone();
            let mut result = cx
                .background_executor()
                .spawn(async move { search::lookup(db, folder, &term, files) })
                .await;
            if let Some(model) = model
                && crate::library::camera::search::description(&query)
                && let Ok(names) = result.as_ref()
                && names
                    .catalog
                    .as_ref()
                    .is_some_and(|files| !files.is_empty())
            {
                // The first encoder load can take much longer than typing.
                // Publish literal hits first, even on a cold model.
                let current = this.update(cx, |s, cx| {
                    let c = &mut s.camera;
                    if rev != c.revision {
                        return false;
                    }
                    if !names.suggestions.choices().is_empty() {
                        c.search.suggestions = names.suggestions.clone();
                        cx.notify();
                    }
                    if !names.entries.is_empty() {
                        let mut entries = names.entries.clone();
                        order_grid(&mut entries, c.prefs.grid_sort);
                        c.entries = entries.into();
                        cx.notify();
                    }
                    true
                });
                if !matches!(current, Ok(true)) {
                    return;
                }
                if typing {
                    let delay = Duration::from_millis(140).saturating_sub(start.elapsed());
                    cx.background_executor().timer(delay).await;
                }
                result = cx
                    .background_executor()
                    .spawn(
                        async move { result.map(|r| r.with_descriptions(&query, &model, minimum)) },
                    )
                    .await;
            }
            let _ = this.update(cx, |s, cx| {
                let c = &mut s.camera;
                if rev != c.revision {
                    return;
                }
                c.loading = false;
                // The ranked order and matching video timestamps can change
                // even if the new results fill the same rows.
                c.tiles = TileQueue::default();
                match result {
                    Ok(search::Results {
                        mut entries,
                        catalog: _,
                        note,
                        ranked,
                        suggestions,
                    }) => {
                        c.search.suggestions = suggestions;
                        c.notice = note;
                        if ranked {
                            c.search.ranked = Some(entries.into());
                            c.order_results();
                        } else {
                            order_grid(&mut entries, c.prefs.grid_sort);
                            c.entries = entries.into();
                        }
                        let mut counts = [0usize; 3];
                        for entry in c.entries.iter() {
                            counts[match entry.kind {
                                Kind::Folder => 0,
                                Kind::Photo => 1,
                                Kind::Video => 2,
                            }] += 1;
                        }
                        c.summary = counts
                            .into_iter()
                            .zip(["folder", "photo", "video"])
                            .filter(|(n, _)| *n > 0)
                            .map(|(n, name)| format!("{n} {name}{}", if n == 1 { "" } else { "s" }))
                            .collect::<Vec<_>>()
                            .join(" · ");
                    }
                    Err(_) => {
                        c.search.listing = None;
                        c.error = true;
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
    fn camera_up(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        // The Back button can disappear along with the current folder.
        w.focus(&self.focus, cx);
        if !self.camera.search.query.is_empty() {
            self.clear_camera_search(cx);
        } else if let Some((_, scroll)) = self.camera.trail.pop() {
            self.camera.grid = scroll;
            self.load_camera(cx);
        }
    }
    pub(super) fn camera_back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.camera.viewing() {
            self.close_camera_viewer(w, cx);
        } else if self.camera.menu.take().is_some() {
            cx.notify();
        } else if self.camera.settings {
            self.camera.settings = false;
            cx.notify();
        } else if self.camera.selecting {
            self.camera.selecting = false;
            cx.notify();
        } else if !self.camera.trail.is_empty() || !self.camera.search.query.is_empty() {
            self.camera_up(w, cx);
        } else {
            self.navigate(Page::Browse(BrowsePage::Home), w, cx);
        }
    }
    pub(super) fn open_camera_file(
        &mut self,
        entry: Entry,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_camera_viewer(w, cx);
        self.clear_camera_search(cx);
        self.camera.trail.clear();
        self.camera.selected.clear();
        self.camera.selecting = false;
        self.camera.grid = UniformListScrollHandle::new();
        if let Some(parent) = entry.parent() {
            self.camera
                .trail
                .push((parent, UniformListScrollHandle::new()));
        }
        self.navigate(Page::Camera, w, cx);
        self.start_camera(Arc::from([entry]), Some(0), w, cx);
    }

    fn camera_open(&mut self, i: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.camera.entries.get(i) else {
            return;
        };
        if entry.kind == Kind::Folder {
            if self.camera.selecting {
                self.camera.toggle(entry.clone());
                cx.notify();
                return;
            }
            let previous = std::mem::replace(&mut self.camera.grid, UniformListScrollHandle::new());
            self.camera.trail.push((entry.clone(), previous));
            // The focused folder tile leaves the tree while the contents
            // load. Keep Ctrl+F routed to My Camera through the change.
            w.focus(&self.focus, cx);
            self.load_camera(cx);
        } else {
            self.start_camera(self.camera.entries.clone(), Some(i), w, cx);
        }
    }
    // Disk hits can complete much faster than a frame. Refill a free slot
    // immediately, always from the latest viewport, without waiting for paint.
    fn load_camera_tiles(&mut self, cx: &mut Context<Self>) {
        let c = &mut self.camera;
        while let Some(i) = c.tiles.next(c.decoding.len()) {
            let entry = c.entries[i].clone();
            c.decoding.insert(entry.preview_key().into_owned());
            let rev = c.revision;
            let db = self.library.clone();
            let work = cx.background_executor().spawn(async move {
                let image = decode(&entry, &db, false);
                (entry.preview_key().into_owned(), image)
            });
            cx.spawn(async move |this, cx| {
                let (id, image) = work.await;
                let _ = this.update(cx, |s, cx| {
                    let c = &mut s.camera;
                    let repaint = c.finish_tile(rev, i, id, image, |old| cx.drop_image(old, None));
                    if s.page == Page::Camera && !c.viewing() {
                        s.load_camera_tiles(cx);
                        if repaint {
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        }
        if c.decoding.is_empty() && c.preparing.is_none() && !c.tiles.visible.is_empty() {
            c.tiles.warm_album(&c.entries, &self.library, cx);
        }
    }
    fn camera_tile(&mut self, i: usize, cols: usize, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let entry = &self.camera.entries[i];
        let folder = entry.kind == Kind::Folder;
        let video = entry.kind == Kind::Video;
        let mut cover = div()
            .w_full()
            .h(px(124.))
            .flex_none()
            .relative()
            .overflow_hidden()
            .rounded(px(10.))
            .flex()
            .justify_center()
            .items_center()
            .bg(if folder { t.accent_soft } else { t.well });
        if let Some(Some(image)) = self.camera.thumbnails.get(entry.preview_key().as_ref()) {
            cover = cover.child(
                img(image.clone())
                    .size_full()
                    .rounded(px(10.))
                    .object_fit(ObjectFit::Cover),
            );
        } else {
            cover = cover.child(icon(
                if folder {
                    0xe8b7
                } else if video {
                    0xe714
                } else {
                    0xe722
                },
                if folder { 42. } else { 26. },
                if folder { t.accent } else { t.muted },
            ));
        }
        let checked = folder && self.camera.checked(entry);
        if folder && (self.camera.selecting || checked) {
            cover = cover.child(
                div()
                    .absolute()
                    .top(px(10.))
                    .right(px(10.))
                    .size(px(22.))
                    .rounded(px(7.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_1()
                    .border_color(t.accent)
                    .when(checked, |d| {
                        d.bg(t.accent).child(icon(0xe73e, 13., t.accent_ink))
                    }),
            );
        }
        if video {
            cover = cover.child(
                div()
                    .absolute()
                    .left(px(8.))
                    .bottom(px(8.))
                    .rounded_full()
                    .bg(black().opacity(0.75))
                    .p(px(6.))
                    .flex()
                    .items_center()
                    .child(icon(0xe768, 13., white()))
                    .when_some(entry.match_ms, |d, ms| {
                        d.gap(px(5.))
                            .pr(px(9.))
                            .text_size(px(12.))
                            .text_color(white())
                            .child(crate::player::playback_time(ms))
                    }),
            );
        }
        div().w(relative(1. / cols as f32)).min_w_0().child(
            div()
                .id(("camera-tile", i))
                .w_full()
                .tab_index(0)
                .focus_visible(keyboard_focus(t.accent))
                .cursor_pointer()
                .p(px(6.))
                .rounded(px(14.))
                .hover(|d| d.opacity(0.85))
                .active(|d| d.opacity(0.8))
                .on_click(cx.listener(move |s, _, w, cx| s.camera_open(i, w, cx)))
                .child(cover)
                .child(
                    div()
                        .mt(px(6.))
                        .truncate()
                        .text_size(px(13.))
                        .child(entry.name.clone()),
                ),
        )
    }
    fn camera_slideshow(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let c = &mut self.camera;
        if c.preparing.is_some() {
            return;
        }
        let db = self.library.clone();
        let job = if !c.search.query.is_empty() {
            // Indexing can change the grid while the viewer is open. Use
            // the exact results the user opened for this slideshow.
            let files = c
                .viewer
                .as_ref()
                .map_or(&c.entries, |view| &view.files)
                .clone();
            cx.background_executor().spawn(async move {
                let mut entries = files.to_vec();
                for file in &mut entries {
                    file.match_ms = None;
                }
                crate::library::camera::sort_by_name(&mut entries);
                Ok(entries)
            })
        } else {
            // The gallery starts at the selection, the open directory, or all
            // camera roots. Starting from a single photo stays in its own album.
            let folders = if !c.viewing() && !c.selected.is_empty() {
                c.selected.clone()
            } else if let Some((current, _)) = c.trail.last() {
                vec![current.clone()]
            } else {
                c.entries.to_vec()
            };
            cx.background_executor()
                .spawn(async move { db.camera_slides(&folders) })
        };
        c.notice = "";
        c.pause_warming();
        c.preparing = Some(cx.spawn_in(w, async move |this, cx| {
            let result = job.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.camera.preparing = None;
                if s.page != Page::Camera {
                    return;
                }
                match result {
                    Ok(files) if files.is_empty() => {
                        s.camera.notice =
                            "No photos or videos found in these folders or their subfolders."
                    }
                    Ok(files) if let Some(view) = &mut s.camera.viewer => {
                        w.focus(&s.focus, cx);
                        view.begin_slideshow(files, &s.camera.prefs);
                        if view.is_video() {
                            // A manual video can be paused, at EOF, or at a search hit.
                            // Play the full clip from the beginning in the slideshow.
                            s.camera_show(w, cx);
                        } else {
                            view.prepare_neighbors(&s.library, w, cx);
                        }
                    }
                    Ok(files) => s.start_camera(files.into(), None, w, cx),
                    Err(_) => {
                        s.camera.notice =
                            "Folder unavailable. Check the drive or refresh the gallery."
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn selection_bar(&self, cx: &Context<Self>) -> Div {
        let c = &self.camera;
        let t = self.theme;
        let count = c.selected.len();
        let text = if count == 0 {
            "Subfolders are included. Press Done to keep browsing.".to_owned()
        } else {
            let names = c
                .selected
                .iter()
                .map(|f| f.name.as_str())
                .collect::<Vec<_>>()
                .join(" · ");
            format!("{count} selected   ·   {names}")
        };
        let mut row = div()
            .flex()
            .items_center()
            .mb(px(10.))
            .gap(px(8.))
            .text_size(px(13.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(t.muted)
                    .child(text),
            );
        if c.selecting
            && let Some((folder, _)) = c.trail.last()
        {
            let chosen = c.checked(folder);
            row = row.child(
                button("camera-here", t)
                    .when(chosen, |d| {
                        d.bg(t.accent_soft).child(icon(0xe73e, 13., t.accent))
                    })
                    .child(if chosen {
                        "This folder"
                    } else {
                        "Add this folder"
                    })
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some((f, _)) = s.camera.trail.last() {
                            s.camera.toggle(f.clone());
                        }
                        cx.notify();
                    })),
            );
        }
        row.when(count > 0, |r| {
            r.child(
                button("camera-clear", t)
                    .child("Clear all")
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.camera.selected.clear();
                        s.camera.preparing = None;
                        s.camera.notice = "";
                        cx.notify();
                    })),
            )
        })
    }

    pub(super) fn camera_content(&self, w: &Window, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = &self.camera;
        if let Some(view) = &c.viewer {
            return self.camera_viewer(view, w, cx).into_any_element();
        }
        let searching = !c.search.query.is_empty();
        let can_start = (!searching && !c.selected.is_empty()) || !c.entries.is_empty();
        let width = f32::from(w.viewport_size().width) - 56. - self.rail.width(w);
        let compact = width < 800.;
        let toolbar_button =
            |id: &'static str| button(id, t).when(compact, |b| b.px(px(8.)).gap(px(5.)));
        let mut bar = div()
            .flex()
            .items_center()
            .flex_wrap()
            .when(compact, |b| b.text_size(px(13.)))
            .gap(px(if compact { 5. } else { 8. }))
            .mb(px(14.));
        if !c.trail.is_empty() || searching {
            bar = bar.child(
                toolbar_button("camera-up")
                    .child(icon(0xe72b, 15., t.ink))
                    .child("Back")
                    .on_click(cx.listener(|s, _, w, cx| s.camera_up(w, cx))),
            );
        }
        let path = c
            .trail
            .iter()
            .rev()
            .take(if compact { 1 } else { 2 })
            .rev()
            .map(|(e, _)| e.name.as_str())
            .collect::<Vec<_>>()
            .join("   /   ");
        bar = bar
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(!compact, |d| d.text_ellipsis_start())
                    .text_color(t.muted)
                    .child(if path.is_empty() {
                        "Camera folders".into()
                    } else {
                        path
                    }),
            )
            .child(self.camera_sort(cx))
            .child(
                toolbar_button("camera-refresh")
                    .child(icon(0xe72c, 15., t.ink))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.settings
                            .update(cx, |settings, cx| settings.refresh_camera_search(true, cx));
                        s.load_camera(cx);
                    })),
            )
            .child(
                toolbar_button("camera-select")
                    .child(if c.selecting {
                        "Done"
                    } else {
                        "Select folders"
                    })
                    .when(c.selecting, |d| d.bg(t.accent_soft))
                    .on_click(cx.listener(|s, _, _, cx| {
                        if !s.camera.search.query.is_empty() {
                            s.clear_camera_search(cx);
                        }
                        s.camera.selecting = !s.camera.selecting;
                        cx.notify();
                    })),
            )
            .child(
                toolbar_button("camera-settings")
                    .child(icon(0xe713, 15., t.ink))
                    .child(if compact {
                        "Settings"
                    } else {
                        "Slideshow settings"
                    })
                    .when(c.settings, |d| d.bg(t.accent_soft))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.camera.settings = !s.camera.settings;
                        cx.notify();
                    })),
            )
            .when(can_start, |d| {
                d.child(
                    toolbar_button("camera-start")
                        .bg(t.accent)
                        .text_color(t.accent_ink)
                        .child(icon(0xe768, 14., t.accent_ink))
                        .child(if c.preparing.is_some() {
                            "Loading…"
                        } else {
                            "Slideshow"
                        })
                        .on_click(cx.listener(|s, _, w, cx| s.camera_slideshow(w, cx))),
                )
            });
        let mut page = div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .min_w_0()
            .child(self.camera_search_box(w, cx))
            .when(!c.search.suggestions.choices().is_empty(), |d| {
                d.child(self.camera_suggestions(cx))
            })
            .child(bar)
            .when(!searching && (c.selecting || !c.selected.is_empty()), |d| {
                d.child(self.selection_bar(cx))
            })
            .when(!c.notice.is_empty(), |d| {
                d.child(
                    div()
                        .mb(px(8.))
                        .text_color(t.muted)
                        .text_size(px(13.))
                        .child(c.notice),
                )
            })
            .when(c.settings, |d| d.child(self.camera_options(cx)));
        if c.entries.is_empty() {
            let message = if c.loading {
                if searching {
                    "Searching…"
                } else {
                    "Opening folder…"
                }
            } else if c.error {
                "Folder unavailable. Check the drive or try refreshing."
            } else if searching {
                "No matching photos or videos."
            } else if c.trail.is_empty() {
                "Add a camera folder in Settings › Folders."
            } else {
                "No photos, videos or folders here."
            };
            page = page.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(t.muted)
                    .child(message),
            );
        } else {
            let cols = ((width / 178.).floor() as usize).max(1);
            let grid = uniform_list(
                "camera-grid",
                c.entries.len().div_ceil(cols),
                cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                    let start = range.start * cols;
                    let end = (range.end * cols).min(s.camera.entries.len());
                    // UniformList measures row zero separately before laying
                    // out the real viewport. Never let that probe reset a queue.
                    let c = &mut s.camera;
                    let measuring = range == (0..1) && c.entries.len() > cols && {
                        let grid = c.grid.0.borrow();
                        grid.last_item_size
                            .is_none_or(|size| size.item.height > px(ROW_HEIGHT))
                            || grid.base_handle.offset().y <= px(-ROW_HEIGHT)
                    };
                    if !measuring {
                        let offset = c.grid.0.borrow().base_handle.offset().y;
                        if c.tiles.offset != offset {
                            c.tiles.offset = offset;
                            c.pause_warming();
                        }
                        if c.tiles.visible != (start..end) {
                            c.plan_tiles(start..end);
                            trim_thumbnails(&mut c.thumbnails, c.tiles.working_set.len(), |old| {
                                cx.drop_image(old, None)
                            });
                        }
                        s.load_camera_tiles(cx);
                    }
                    range
                        .map(|r| {
                            div().w_full().flex().h(px(ROW_HEIGHT)).children(
                                (r * cols..((r + 1) * cols).min(end))
                                    .map(|i| s.camera_tile(i, cols, cx)),
                            )
                        })
                        .collect()
                }),
            )
            .track_scroll(&c.grid)
            .size_full();
            let handle = c.grid.0.borrow().base_handle.clone();
            page = page.child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    // Put the track in the shell margin, clear of the last column.
                    .mr(px(-24.))
                    .child(div().h_full().mr(px(24.)).child(grid))
                    .child(crate::scrollbar::gallery("camera-scroll", &handle, t)),
            );
        }
        if let Some(menu) = &c.menu {
            page = page.child(self.camera_dropdown(menu, cx));
        }
        page.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, Kind, PathBuf, Preferences};
    #[test]
    fn camera_prefetch_follows_scrolling_and_replaces_stale_work() {
        let mut queue = super::TileQueue::default();
        queue.plan(0..20, 300);
        assert_eq!(queue.working_set, 0..60);
        assert_eq!(queue.next(5), Some(0));
        assert_eq!(queue.next(6), None);
        queue.plan(100..120, 300);
        assert_eq!(
            queue.pending.drain(..20).collect::<Vec<_>>(),
            (100..120).collect::<Vec<_>>()
        );
        assert_eq!(queue.next(3), None);
        assert_eq!(queue.next(2), Some(120));
        queue.plan(80..100, 300);
        assert_eq!(queue.working_set, 40..120);
        assert_eq!(queue.pending[20], 79);
        queue.plan(80..100, 300);
        assert_eq!(queue.working_set, 40..120);
        queue.plan(280..300, 300);
        assert_eq!(queue.working_set, 260..300);
        assert_eq!(queue.pending[20], 279);
        queue.plan(300..460, 100000);
        assert_eq!(queue.working_set, 270..520);
        queue.plan(0..3, 3);
        assert_eq!(queue.working_set, 0..3);
    }

    #[test]
    fn camera_prefetch_remembers_failed_tiles_across_overlapping_views() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = super::Library::open(dir.path())?;
        let mut c = super::Camera::new(&db);
        c.entries = (0..130)
            .map(|i| Entry {
                match_ms: None,
                name: i.to_string(),
                id: i.to_string(),
                path: PathBuf::new(),
                kind: Kind::Video,
                modified: 1,
            })
            .collect();
        c.plan_tiles(0..20);
        assert!(c.tiles.pending.contains(&33));
        assert!(!c.finish_tile(c.revision, 33, "33".into(), None, |_| {}));
        for row in 1..=6 {
            let top = row * 5;
            c.plan_tiles(top..top + 20);
            assert!(!c.tiles.pending.contains(&33), "retried on row {row}");
        }
        // Refresh removes failed entries so newly available files can load.
        c.thumbnails.retain(|_, image| image.is_some());
        c.plan_tiles(30..50);
        assert!(c.tiles.pending.contains(&33));
        Ok(())
    }

    #[test]
    fn camera_grid_stops_decoding_after_a_large_viewport_is_filled() {
        let mut ready = super::Thumbnails::new();
        let mut decodes = 0;
        for _ in 0..100 {
            for i in 0..176 {
                let id = format!("file-{i}");
                if ready.to_back(&id).is_none() {
                    decodes += 1;
                    ready.insert(id, None);
                }
            }
            super::trim_thumbnails(&mut ready, 176, |_| {});
        }
        assert_eq!(decodes, 176);
        ready.to_back("file-0");
        super::trim_thumbnails(&mut ready, 42, |_| {});
        assert_eq!(ready.len(), 128);
        assert!(ready.contains_key("file-0"));
        assert!(!ready.contains_key("file-1"));
    }

    #[test]
    fn grid_orders_keep_folders_first_and_break_ties_by_name() {
        use Kind::*;
        let mut entries = [
            ("A", Folder, 0),
            ("B", Folder, 0),
            ("C", Video, 1),
            ("D", Photo, 2),
            ("E", Photo, 1),
            ("F", Video, 3),
        ]
        .map(|(name, kind, modified)| Entry {
            match_ms: None,
            name: name.into(),
            id: name.into(),
            path: PathBuf::new(),
            kind,
            modified,
        });
        for (sort, expected) in [
            (1, "BAFEDC"),
            (2, "ABFDCE"),
            (3, "ABCEDF"),
            (4, "ABDECF"),
            (5, "ABCFDE"),
            (0, "ABCDEF"),
        ] {
            crate::library::camera::sort_by_name(&mut entries);
            super::order_grid(&mut entries, sort);
            assert_eq!(
                entries.iter().map(|e| e.name.as_str()).collect::<String>(),
                expected
            );
            assert_eq!(Preferences::default().sequence(&entries), [2, 3, 4, 5]);
        }
    }

    #[test]
    fn slideshow_includes_videos_and_excludes_directories() {
        let entries = [
            (Kind::Folder, 0),
            (Kind::Photo, 3),
            (Kind::Video, 1),
            (Kind::Photo, 2),
        ]
        .map(|(kind, modified)| Entry {
            match_ms: None,
            path: PathBuf::new(),
            kind,
            modified,
            id: String::new(),
            name: String::new(),
        });
        let mut p = Preferences::default();
        assert_eq!(p.sequence(&entries), [1, 2, 3]);
        p.order = 1;
        assert_eq!(p.sequence(&entries), [2, 3, 1]);
        p.order = 2;
        assert_eq!(p.sequence(&entries), [1, 3, 2]);
        p.order = 3;
        let mut shuffled = p.sequence(&entries);
        shuffled.sort();
        assert_eq!(shuffled, [1, 2, 3]);
    }
}
