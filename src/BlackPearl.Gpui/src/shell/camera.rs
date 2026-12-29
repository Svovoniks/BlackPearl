//! My Camera uses live directories, independent of the movie catalog.
mod options;
mod viewer;
use super::*;
use crate::library::camera::{Entry, Kind};
use crate::theme::keyboard_focus;
use std::collections::{HashMap, HashSet};
use viewer::Viewer;

const SECONDS: [u64; 7] = [2, 3, 5, 8, 10, 15, 30];
const TRANSITIONS: [&str; 3] = ["Fade", "Slide", "Cut"];
const ORDERS: [&str; 4] = ["Name", "Oldest first", "Newest first", "Shuffle"];

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Preferences {
    duration: usize,
    transition: usize,
    order: usize,
    repeat: bool,
    muted: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            duration: 2,
            transition: 0,
            order: 0,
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

fn retain_thumbnails(
    thumbnails: &mut HashMap<usize, Preview>,
    visible: std::ops::Range<usize>,
    cols: usize,
    mut release: impl FnMut(Arc<RenderImage>),
) {
    // GPUI also requests just the first row to measure the grid. Keep
    // that row and the real viewport, even when both exceed the usual cap.
    if visible.start == 0 && visible.end <= cols {
        return;
    }
    if thumbnails.len() > 128.max(visible.len() + cols) {
        thumbnails.retain(|i, image| {
            if *i < cols || visible.contains(i) {
                return true;
            }
            if let Some(old) = image.take() {
                release(old);
            }
            false
        });
    }
}

pub(super) struct Camera {
    pub enabled: bool,
    trail: Vec<(Entry, UniformListScrollHandle)>,
    grid: UniformListScrollHandle,
    entries: Arc<[Entry]>,
    selecting: bool,
    selected: Vec<Entry>,
    notice: &'static str,
    preparing: Option<Task<()>>,
    menu: Option<options::Menu>,
    thumbnails: HashMap<usize, Preview>,
    decoding: HashSet<(u64, usize)>,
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
        Self {
            enabled: false,
            trail: vec![],
            grid: UniformListScrollHandle::new(),
            entries: Arc::default(),
            selecting: false,
            selected: vec![],
            notice: "",
            preparing: None,
            menu: None,
            thumbnails: HashMap::new(),
            decoding: HashSet::new(),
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
    pub fn viewing(&self) -> bool {
        self.viewer.is_some()
    }
}

fn decode(entry: &Entry, full: bool) -> Preview {
    let pixels = entry.desktop_picture(full).ok()?;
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
        let c = &mut self.camera;
        c.revision += 1;
        let rev = c.revision;
        c.entries = Arc::default();
        c.preparing = None;
        c.menu = None;
        c.notice = "";
        c.summary.clear();
        for image in c.thumbnails.drain().filter_map(|(_, i)| i) {
            cx.drop_image(image, None);
        }
        c.loading = true;
        c.error = false;
        let db = self.library.clone();
        let folder = c.trail.last().map(|(e, _)| e.clone());
        let work = cx
            .background_executor()
            .spawn(async move { db.camera_entries(folder.as_ref()) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |s, cx| {
                let c = &mut s.camera;
                if rev != c.revision {
                    return;
                }
                c.loading = false;
                match result {
                    Ok(entries) => {
                        let mut counts = [0usize; 3];
                        for entry in &entries {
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
                        c.entries = entries.into();
                    }
                    Err(_) => c.error = true,
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn camera_up(&mut self, cx: &mut Context<Self>) {
        if let Some((_, scroll)) = self.camera.trail.pop() {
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
        } else if !self.camera.trail.is_empty() {
            self.camera_up(cx);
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
            self.load_camera(cx);
        } else {
            self.start_camera(self.camera.entries.clone(), Some(i), w, cx);
        }
    }
    fn camera_thumb(&mut self, i: usize, cx: &mut Context<Self>) {
        let c = &mut self.camera;
        let rev = c.revision;
        if c.decoding.len() >= 3
            || c.thumbnails.contains_key(&i)
            || c.entries[i].kind == Kind::Folder
            || !c.decoding.insert((rev, i))
        {
            return;
        }
        let entry = c.entries[i].clone();
        let work = cx
            .background_executor()
            .spawn(async move { decode(&entry, false) });
        cx.spawn(async move |this, cx| {
            let image = work.await;
            let _ = this.update(cx, |s, cx| {
                let c = &mut s.camera;
                c.decoding.remove(&(rev, i));
                if c.revision == rev {
                    c.thumbnails.insert(i, image);
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn camera_tile(&mut self, i: usize, cols: usize, cx: &mut Context<Self>) -> Div {
        self.camera_thumb(i, cx);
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
        if let Some(Some(image)) = self.camera.thumbnails.get(&i) {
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
                    .child(icon(0xe768, 13., white())),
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
        // The gallery starts at the selection, the open directory, or all
        // camera roots. Starting from a single photo stays in its own album.
        let folders = if !c.viewing() && !c.selected.is_empty() {
            c.selected.clone()
        } else if let Some((current, _)) = c.trail.last() {
            vec![current.clone()]
        } else {
            c.entries.to_vec()
        };
        c.notice = "";
        let job = cx
            .background_executor()
            .spawn(async move { db.camera_slides(&folders) });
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
                        view.begin_slideshow(files, &s.camera.prefs);
                        view.prepare_neighbors(&s.library, w, cx);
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
        let can_start = !c.selected.is_empty() || !c.entries.is_empty();
        let mut bar = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(8.))
            .mb(px(14.));
        if !c.trail.is_empty() {
            bar = bar.child(
                button("camera-up", t)
                    .child(icon(0xe72b, 15., t.ink))
                    .child("Back")
                    .on_click(cx.listener(|s, _, _, cx| s.camera_up(cx))),
            );
        }
        let path = c
            .trail
            .iter()
            .rev()
            .take(2)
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
                    .text_color(t.muted)
                    .child(if path.is_empty() {
                        "Camera folders".into()
                    } else {
                        path
                    }),
            )
            .child(
                button("camera-refresh", t)
                    .child(icon(0xe72c, 15., t.ink))
                    .on_click(cx.listener(|s, _, _, cx| s.load_camera(cx))),
            )
            .child(
                button("camera-select", t)
                    .child(if c.selecting {
                        "Done"
                    } else {
                        "Select folders"
                    })
                    .when(c.selecting, |d| d.bg(t.accent_soft))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.camera.selecting = !s.camera.selecting;
                        cx.notify();
                    })),
            )
            .child(
                button("camera-settings", t)
                    .child(icon(0xe713, 15., t.ink))
                    .child(
                        if f32::from(w.viewport_size().width) - self.rail.width(w) < 690. {
                            "Settings"
                        } else {
                            "Slideshow settings"
                        },
                    )
                    .when(c.settings, |d| d.bg(t.accent_soft))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.camera.settings = !s.camera.settings;
                        cx.notify();
                    })),
            )
            .when(can_start, |d| {
                d.child(
                    button("camera-start", t)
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
            .child(bar)
            .when(c.selecting || !c.selected.is_empty(), |d| {
                d.child(self.selection_bar(cx))
            })
            .when(!c.notice.is_empty(), |d| {
                d.child(div().mb(px(8.)).child(c.notice))
            })
            .when(c.settings, |d| d.child(self.camera_options(cx)));
        if c.entries.is_empty() {
            let message = if c.loading {
                "Opening folder…"
            } else if c.error {
                "Folder unavailable. Check the drive or try refreshing."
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
            let width = f32::from(w.viewport_size().width) - 56. - self.rail.width(w);
            let cols = ((width / 178.).floor() as usize).max(1);
            let grid = uniform_list(
                "camera-grid",
                c.entries.len().div_ceil(cols),
                cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                    let start = range.start * cols;
                    let end = (range.end * cols).min(s.camera.entries.len());
                    retain_thumbnails(&mut s.camera.thumbnails, start..end, cols, |old| {
                        cx.drop_image(old, None);
                    });
                    range
                        .map(|r| {
                            div().w_full().flex().h(px(174.)).children(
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
                    .child(grid)
                    .child(crate::scrollbar::slim("camera-scroll", &handle, t)),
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
    fn camera_grid_stops_decoding_after_a_large_viewport_is_filled() {
        let mut ready = super::HashMap::new();
        let mut decodes = 0;
        for _ in 0..100 {
            // UniformList measures the first row before rendering the viewport.
            for visible in [0..16, 32..192] {
                super::retain_thumbnails(&mut ready, visible.clone(), 16, |_| {});
                for i in visible {
                    if let std::collections::hash_map::Entry::Vacant(slot) = ready.entry(i) {
                        decodes += 1;
                        slot.insert(None);
                    }
                }
            }
        }
        assert_eq!(decodes, 176);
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
