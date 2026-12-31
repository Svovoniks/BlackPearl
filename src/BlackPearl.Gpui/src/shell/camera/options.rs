use super::*;
use crate::library::{
    camera::search::{BROAD_CONFIDENCE, DEFAULT_CONFIDENCE},
    store,
};
use std::{cell::Cell, rc::Rc};

pub(super) struct Menu {
    field: usize,
    highlight: usize,
    bounds: Bounds<Pixels>,
}

const LABELS: [&str; 5] = ["Photos", "Transition", "Order", "Repeat", "Video sound"];

const SORT: usize = LABELS.len();
const RESULTS: usize = SORT + 1;
const CONFIDENCE: usize = RESULTS + 1;
pub(super) const CONFIDENCES: [u8; 9] = [
    BROAD_CONFIDENCE,
    DEFAULT_CONFIDENCE,
    30,
    40,
    50,
    60,
    70,
    80,
    90,
];

fn values(field: usize) -> Vec<String> {
    match field {
        0 => return SECONDS.iter().map(|s| format!("{s} s")).collect(),
        1 => TRANSITIONS.as_slice(),
        2 => ORDERS.as_slice(),
        SORT => GRID_SORTS.as_slice(),
        CONFIDENCE => {
            return CONFIDENCES
                .into_iter()
                .map(|value| match value {
                    BROAD_CONFIDENCE => format!("{value}% · Broader search"),
                    DEFAULT_CONFIDENCE => format!("{value}% · Default"),
                    _ => format!("{value}%"),
                })
                .collect();
        }
        RESULTS => {
            return GRID_SORTS
                .into_iter()
                .chain(["Best match"])
                .map(String::from)
                .collect();
        }
        _ => &["Off", "On"],
    }
    .iter()
    .map(|v| v.to_string())
    .collect()
}

impl Preferences {
    fn save(&self, library: &Library, closing: bool) -> anyhow::Result<()> {
        let db = library.connect()?;
        if !closing {
            db.busy_timeout(Duration::ZERO)?;
        }
        store::put(&db, "camera-slideshow", &serde_json::to_string(self)?)
    }

    fn index(&self, field: usize) -> usize {
        [
            self.duration,
            self.transition,
            self.order,
            self.repeat as usize,
            (!self.muted) as usize,
            self.grid_sort,
        ][field]
    }
}

impl Shell {
    fn choose_camera_option(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.camera.menu.take() else {
            return;
        };
        if menu.field == RESULTS {
            let c = &mut self.camera;
            if c.search.ranked.is_some() {
                c.search.sort = (index < GRID_SORTS.len()).then_some(index);
                c.order_results();
                c.tiles = TileQueue::default();
                c.grid = UniformListScrollHandle::new();
            }
            cx.notify();
            return;
        }
        let p = &mut self.camera.prefs;
        match menu.field {
            0 => p.duration = index,
            1 => p.transition = index,
            2 => p.order = index,
            3 => p.repeat = index == 1,
            CONFIDENCE => {
                self.camera_input.read(cx).focus_handle(cx).focus(w, cx);
                let next = CONFIDENCES[index];
                if p.minimum_confidence != next {
                    p.minimum_confidence = next;
                    if !self.camera.search.query.is_empty() {
                        self.camera.grid = UniformListScrollHandle::new();
                        self.request_camera(false, cx);
                    }
                }
            }
            SORT => {
                if p.grid_sort != index {
                    self.camera.tiles = TileQueue::default();
                    let entries = Arc::make_mut(&mut self.camera.entries);
                    if p.grid_sort != 0 {
                        crate::library::camera::sort_by_name(entries);
                    }
                    p.grid_sort = index;
                    order_grid(entries, index);
                    self.camera.grid = UniformListScrollHandle::new();
                }
            }
            _ => p.muted = index == 0,
        }
        self.save_camera_options(cx);
    }

    pub(super) fn save_camera_options(&mut self, cx: &mut Context<Self>) {
        // A scan can own the SQLite writer for seconds. Keep one retry
        // loop per shell. Each attempt reads the latest choice on the UI
        // thread without waiting for the writer or replaying stale values.
        if !self.camera.options_pending {
            self.camera.options_pending = true;
            cx.spawn(async move |this, cx| {
                let mut delay = Duration::from_millis(100);
                loop {
                    cx.background_executor().timer(delay).await;
                    let retry = this.update(cx, |s, cx| {
                        if !s.camera.options_pending {
                            return false;
                        }
                        if let Err(err) = s.camera.prefs.save(&s.library, false) {
                            if store::busy(&err) {
                                return true;
                            }
                            s.status = err.to_string();
                            cx.notify();
                        }
                        s.camera.options_pending = false;
                        false
                    });
                    if !matches!(retry, Ok(true)) {
                        break;
                    }
                    delay = (delay * 2).min(Duration::from_secs(1));
                }
            })
            .detach();
        }
        cx.notify();
    }

    pub(in crate::shell) fn flush_camera_options(&mut self) {
        if std::mem::take(&mut self.camera.options_pending)
            && let Err(err) = self.camera.prefs.save(&self.library, true)
        {
            eprintln!("Could not save camera settings: {err}");
        }
    }

    pub(super) fn camera_menu_key(
        &mut self,
        key: &Keystroke,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = &mut self.camera.menu else {
            return false;
        };
        let last = values(menu.field).len() - 1;
        match key.key.as_str() {
            "up" => menu.highlight = menu.highlight.saturating_sub(1),
            "down" => menu.highlight = (menu.highlight + 1).min(last),
            "home" => menu.highlight = 0,
            "end" => menu.highlight = last,
            "enter" | "space" => {
                let i = menu.highlight;
                self.choose_camera_option(i, w, cx);
            }
            "escape" => {
                if menu.field == CONFIDENCE {
                    self.camera_input.read(cx).focus_handle(cx).focus(w, cx);
                }
                self.camera.menu = None;
            }
            _ => {
                self.camera.menu = None;
                cx.notify();
                return false;
            }
        }
        cx.notify();
        true
    }

    pub(super) fn camera_options(&self, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .mb(px(12.))
            .text_size(px(13.))
            .children(
                LABELS
                    .iter()
                    .enumerate()
                    .map(|(field, label)| self.camera_picker(field, label, cx)),
            )
    }

    pub(super) fn camera_sort(&self, cx: &Context<Self>) -> Div {
        let field = if self.camera.search.ranked.is_some() {
            RESULTS
        } else {
            SORT
        };
        self.camera_picker(field, "Sort", cx)
    }

    pub(super) fn confidence_picker(&self, cx: &Context<Self>) -> Div {
        self.camera_picker(CONFIDENCE, "Min. confidence", cx)
    }

    fn camera_choice(&self, field: usize) -> usize {
        if field == RESULTS {
            self.camera.search.sort.unwrap_or(GRID_SORTS.len())
        } else if field == CONFIDENCE {
            CONFIDENCES
                .iter()
                .position(|&n| n == self.camera.prefs.minimum_confidence)
                .unwrap_or_default()
        } else {
            self.camera.prefs.index(field)
        }
    }

    fn camera_picker(&self, field: usize, label: &str, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let target = bounds.clone();
        let highlight = self.camera_choice(field);
        let value = if field == CONFIDENCE {
            format!("{}%", self.camera.prefs.minimum_confidence)
        } else {
            values(field)[highlight].clone()
        };
        let open = self.camera.menu.as_ref().is_some_and(|m| m.field == field);
        div()
            .flex_none()
            .text_size(px(13.))
            .on_children_prepainted(move |children, _, _| {
                if let Some(b) = children.first() {
                    bounds.set(*b);
                }
            })
            .child(
                button(("camera-option", field), t)
                    .px(px(8.))
                    .gap(px(5.))
                    .when(open, |d| d.bg(t.accent_soft))
                    .when(field == CONFIDENCE, |d| d.h(px(30.)).text_color(t.accent))
                    .child(format!("{label} · {value}"))
                    .child(icon(0xe70d, 10., t.muted))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        // GPUI dispatches TextInput actions before raw key listeners.
                        // Let the menu handle Home, End, Enter and Escape while open.
                        if !open && s.camera_input.read(cx).focus_handle(cx).is_focused(w) {
                            w.focus(&s.focus, cx);
                        }
                        s.camera.menu = (!open).then(|| Menu {
                            field,
                            highlight,
                            bounds: target.get(),
                        });
                        cx.notify();
                    })),
            )
    }

    pub(super) fn camera_dropdown(
        &self,
        menu: &Menu,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let t = self.theme;
        let bounds = menu.bounds;
        let selected = self.camera_choice(menu.field);
        let list = div()
            .id("camera-choices")
            .occlude()
            .flex()
            .flex_col()
            .gap(px(2.))
            .p(px(5.))
            .w(bounds
                .size
                .width
                .max(px(if menu.field == CONFIDENCE { 204. } else { 155. })))
            .bg(t.elevated)
            .rounded(px(12.))
            .shadow_lg()
            .border_1()
            .border_color(t.line)
            .text_size(px(13.))
            .on_mouse_down_out(cx.listener(move |s, e: &MouseDownEvent, _, cx| {
                if !bounds.contains(&e.position) {
                    s.camera.menu = None;
                    cx.notify();
                }
            }))
            .children(values(menu.field).into_iter().enumerate().map(|(i, text)| {
                button(("camera-choice", i), t)
                    .justify_between()
                    .when(menu.highlight == i, |d| d.bg(t.accent_soft))
                    .child(text)
                    .when(i == selected, |d| d.child(icon(0xe73e, 12., t.accent)))
                    .on_click(cx.listener(move |s, _, w, cx| s.choose_camera_option(i, w, cx)))
            }));
        deferred(
            anchored()
                .attach(bounds, Anchor::BottomLeft)
                .offset(point(px(0.), px(4.)))
                .snap_to_window_with_margin(px(6.))
                .child(list),
        )
        .with_priority(2)
    }
}

#[cfg(test)]
mod tests {
    use super::{Camera, Library, Preferences, store};

    #[test]
    fn confidence_is_saved_as_a_percentage_and_old_profiles_get_the_default() -> anyhow::Result<()>
    {
        let dir = tempfile::tempdir()?;
        let library = Library::open(dir.path())?;
        for old in [
            r#"{"grid_sort":4}"#,
            r#"{"grid_sort":4,"minimum_confidence":255}"#,
        ] {
            library.set_setting("camera-slideshow", old)?;
            let prefs = Camera::new(&library).prefs;
            assert_eq!(prefs.minimum_confidence, super::DEFAULT_CONFIDENCE);
            assert_eq!(prefs.grid_sort, 4);
            assert!(!prefs.scroll_to_browse);
        }
        for minimum_confidence in super::CONFIDENCES {
            Preferences {
                minimum_confidence,
                ..Default::default()
            }
            .save(&library, true)?;
            assert_eq!(
                Camera::new(&library).prefs.minimum_confidence,
                minimum_confidence
            );
        }
        Ok(())
    }

    #[test]
    fn camera_options_retry_a_busy_writer_using_the_latest_choice() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let library = Library::open(dir.path())?;
        let mut db = library.connect()?;
        let writer = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut prefs = Preferences::default();
        for duration in [1, 3, 5] {
            prefs.duration = duration;
            assert!(store::busy(&prefs.save(&library, false).unwrap_err()));
        }
        writer.commit()?;
        prefs.save(&library, false)?;
        assert_eq!(Camera::new(&library).prefs.duration, 5);
        prefs.grid_sort = 5;
        prefs.duration = 2;
        prefs.save(&library, true)?;
        let restored = Camera::new(&library).prefs;
        assert_eq!(restored.duration, 2);
        assert_eq!(restored.grid_sort, 5);
        assert_eq!(restored.order, 0);
        Ok(())
    }
}
