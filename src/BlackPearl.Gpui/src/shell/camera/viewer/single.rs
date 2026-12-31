//! One layout for photos and videos opened from the grid. Slideshows use their own overlay.
use super::*;
use crate::theme::hint;
use std::{cell::Cell, rc::Rc};

const HEADER: f32 = 58.;
const FOOTER: f32 = 66.;
const DETAILS: f32 = 296.;
const STEP: f32 = 1.25;

#[derive(Default)]
pub(super) struct Single {
    zoom: Zoom,
    browse: BrowseScroll,
    drag: Option<Point<Pixels>>,
    info: bool,
    details: Option<info::Details>,
    map: Option<Entity<map::Map>>,
    scroll: ScrollHandle,
    info_offset: Pixels,
    track: Rc<Cell<Bounds<Pixels>>>,
    reading: Option<Task<()>>,
    copied: bool,
}

#[derive(Default)]
struct BrowseScroll {
    motion: f32,
    last: Option<Instant>,
}

fn scroll_steps(delta: ScrollDelta) -> f32 {
    match delta {
        ScrollDelta::Lines(lines) => lines.y,
        ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / 100.,
    }
    .clamp(-1., 1.)
}

impl BrowseScroll {
    // Wheel detents usually span several lines. Trackpads send many small
    // pixel movements instead, so wait for a full step in one direction.
    fn step(&mut self, amount: f32, now: Instant) -> Option<isize> {
        if amount == 0. {
            return None;
        }
        if self.motion * amount < 0.
            || self
                .last
                .is_some_and(|last| now.duration_since(last) > Duration::from_millis(250))
        {
            self.motion = 0.;
        }
        self.last = Some(now);
        self.motion += amount;
        if self.motion.abs() < 1. {
            return None;
        }
        self.motion = 0.;
        Some(if amount > 0. { -1 } else { 1 })
    }
}

#[derive(Default)]
struct Zoom {
    // None follows the available area while resizing. Otherwise 1.0 is one
    // display pixel per decoded pixel, independent of desktop scaling.
    scale: Option<f32>,
    pan: Point<Pixels>,
}

#[derive(Clone, Copy)]
enum Change {
    Fit,
    Actual,
    By(f32),
    Toggle,
}

struct View {
    area: Size<Pixels>,
    native: Size<Pixels>,
}

impl View {
    // Render video into a buffer fitted to the actual picture. Treat a
    // fitted video as 100% and leave letterboxing outside the zoomable image.
    fn video(area: Size<Pixels>, aspect: Option<f32>) -> Self {
        let native = match aspect {
            Some(ratio) if area.width / area.height > ratio => {
                size(area.height * ratio, area.height)
            }
            Some(ratio) => size(area.width, area.width / ratio),
            None => area,
        };
        Self { area, native }
    }

    fn fit(&self) -> f32 {
        (self.area.width / self.native.width).min(self.area.height / self.native.height)
    }

    fn extent(&self, scale: f32) -> Size<Pixels> {
        self.native.map(|n| n * scale)
    }

    fn limit(&self, pan: Point<Pixels>, scale: f32) -> Point<Pixels> {
        let extent = self.extent(scale);
        let x = ((extent.width - self.area.width) / 2.).max(px(0.));
        let y = ((extent.height - self.area.height) / 2.).max(px(0.));
        point(pan.x.clamp(-x, x), pan.y.clamp(-y, y))
    }
}

impl Zoom {
    fn scale(&self, view: &View) -> f32 {
        self.scale.unwrap_or_else(|| view.fit())
    }

    fn change(&mut self, view: &View, action: Change, at: Option<Point<Pixels>>) {
        let fit = view.fit();
        let old = self.scale(view);
        let new = match action {
            Change::Fit => None,
            Change::Actual => Some(1.),
            Change::Toggle if self.scale.is_some() => None,
            Change::Toggle => Some((fit * 2.).max(1.)),
            Change::By(factor) => {
                let next = (old * factor).clamp(fit.min(0.1), (fit * 4.).max(8.));
                // Land on Fit instead of jumping past it with the wheel.
                if (old < fit && next >= fit) || (old > fit && next <= fit) {
                    None
                } else {
                    Some(next)
                }
            }
        };
        let scale = new.unwrap_or(fit);
        // Keep the pixel under the pointer stationary until an edge meets
        // the viewport. Button and keyboard zoom use the center instead.
        let focus = at.map_or_else(Point::default, |p| {
            p - point(px(0.), px(HEADER)) - view.area.center()
        });
        // Over a black bar, anchor at the closest edge of the picture.
        let previous = view.limit(self.pan, old);
        let half = view.extent(old).center();
        let focus = point(
            focus.x.clamp(previous.x - half.x, previous.x + half.x),
            focus.y.clamp(previous.y - half.y, previous.y + half.y),
        );
        let pan = focus - (focus - previous) * (scale / old);
        self.pan = view.limit(pan, scale);
        self.scale = new;
    }
}

impl Viewer {
    pub(in crate::shell::camera) fn is_video(&self) -> bool {
        self.files[self.order[self.at]].kind == Kind::Video
    }

    fn scrub(&mut self, x: Pixels) {
        let track = self.single.track.get();
        if track.size.width > px(0.) {
            let ratio = ((x - track.origin.x) / track.size.width).clamp(0., 1.);
            self.seek((f64::from(ratio) * self.duration as f64) as i64);
        }
    }

    fn single_area(&self, w: &Window) -> Size<Pixels> {
        let window = w.viewport_size();
        let panel = if self.single.info { DETAILS } else { 0. };
        size(
            (window.width - px(panel)).max(px(1.)),
            (window.height - px(HEADER + FOOTER)).max(px(1.)),
        )
    }

    fn view(&self, w: &Window) -> Option<View> {
        // A pending manual step can still hold the previous file's pixels.
        self.ready?;
        let pixels = self.frame.as_ref()?.size(0);
        let area = self.single_area(w);
        if self.is_video() {
            return Some(View::video(area, self.aspect));
        }
        let native = pixels.map(|n| px(u32::from(n) as f32 / w.scale_factor()));
        Some(View { area, native })
    }

    pub(super) fn read_single_info(&mut self, db: &Library, cx: &mut Context<Shell>) {
        self.single.reading = None;
        self.single.map = None;
        // The loading row has no scroll range. Save the position only from
        // a populated panel, even when several files are skipped quickly.
        if self.single.details.take().is_some() {
            let scroll = &self.single.scroll;
            self.single.info_offset = info_offset(
                self.single.info_offset,
                scroll.offset().y,
                scroll.max_offset().y,
            );
        }
        self.single.copied = false;
        if self.show || !self.single.info {
            self.single.info_offset = px(0.);
            return;
        }
        let entry = self.files[self.order[self.at]].clone();
        let db = db.clone();
        let rev = self.revision;
        let work = cx
            .background_executor()
            .spawn(async move { info::read(&entry, &db) });
        self.single.reading = Some(cx.spawn(async move |this, cx| {
            let details = work.await;
            let _ = this.update(cx, |s, cx| {
                if let Some(v) = s
                    .camera
                    .viewer
                    .as_mut()
                    .filter(|v| v.revision == rev && v.single.info)
                {
                    v.single
                        .scroll
                        .set_offset(point(px(0.), v.single.info_offset));
                    v.single.map = details
                        .as_ref()
                        .and_then(|info| info.location)
                        .and_then(|location| map::Map::create(location, &s.library, cx));
                    v.single.details = details;
                    v.single.reading = None;
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn reset_single(&mut self, db: &Library, cx: &mut Context<Shell>) {
        self.single.drag = None;
        self.single.zoom = Zoom::default();
        self.read_single_info(db, cx);
    }
}

// GPUI clamps the position to the end of a shorter list. Keep the original
// offset for the next long list unless the user scrolled in the meantime.
fn info_offset(saved: Pixels, current: Pixels, max: Pixels) -> Pixels {
    if current == saved.max(-max) {
        saved
    } else {
        current
    }
}

impl Shell {
    fn toggle_single_info(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = self.camera.viewer.as_mut().filter(|v| !v.show) {
            v.single.info = !v.single.info;
            if !v.single.info {
                // The focused close button is about to leave the focus tree.
                w.focus(&self.focus, cx);
            }
            v.read_single_info(&self.library, cx);
            cx.notify();
        }
    }

    fn zoom_single(
        &mut self,
        by: Change,
        at: Option<Point<Pixels>>,
        w: &Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(v) = self.camera.viewer.as_mut().filter(|v| !v.show) {
            if let Some(view) = v.view(w) {
                v.single.zoom.change(&view, by, at);
            }
            cx.notify();
        }
    }

    pub(super) fn single_key(
        &mut self,
        key: &Keystroke,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(expanded) = self
            .camera
            .viewer
            .as_ref()
            .and_then(|v| v.single.map.as_ref())
            .and_then(|map| map.read(cx).expanded.clone())
        {
            return expanded.update(cx, |map, cx| map.key(key, w, cx));
        }
        if self.camera.viewer.as_ref().is_none_or(|v| v.show)
            || key.modifiers.alt
            || key.modifiers.platform
            || key.modifiers.function
        {
            return false;
        }
        let by = match key.key.as_str() {
            "+" | "=" => Change::By(STEP),
            "-" => Change::By(1. / STEP),
            "0" => Change::Fit,
            "1" => Change::Actual,
            "i" if !key.modifiers.modified() => {
                self.toggle_single_info(w, cx);
                return true;
            }
            _ => return false,
        };
        self.zoom_single(by, None, w, cx);
        true
    }

    fn single_scroll(&mut self, e: &ScrollEvent, w: &mut Window, cx: &mut Context<Self>) {
        let steps = scroll_steps(e.delta);
        if self.camera.prefs.scroll_to_browse {
            if let Some(v) = self
                .camera
                .viewer
                .as_mut()
                .filter(|v| !v.show && v.order.len() > 1)
                && let Some(dir) = v.single.browse.step(steps, Instant::now())
            {
                self.camera_step(dir, w, cx);
            }
        } else if steps != 0. {
            self.zoom_single(Change::By(STEP.powf(steps)), Some(e.position), w, cx);
        }
    }

    fn scroll_mode(&self, t: Theme, cx: &Context<Self>) -> Div {
        let choice = |id: &'static str, label: &'static str, browse: bool| {
            button(id, t)
                .h(px(28.))
                .px(px(10.))
                .rounded(px(7.))
                .when(self.camera.prefs.scroll_to_browse == browse, |b| {
                    b.bg(t.accent_soft).text_color(t.accent)
                })
                .child(label)
                .on_click(cx.listener(move |s, _, _, cx| {
                    if s.camera.prefs.scroll_to_browse != browse {
                        s.camera.prefs.scroll_to_browse = browse;
                        s.save_camera_options(cx);
                    }
                }))
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .text_size(px(13.))
            .child(div().text_color(t.muted).child("Scroll"))
            .child(
                div()
                    .flex()
                    .rounded(px(10.))
                    .bg(t.elevated)
                    .p(px(3.))
                    .child(choice("scroll-zoom", "Zoom", false))
                    .child(choice("scroll-browse", "Browse", true)),
            )
    }

    fn single_header(&self, v: &Viewer, w: &Window, t: Theme, cx: &Context<Self>) -> Div {
        let entry = &v.files[v.order[v.at]];
        let title = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .gap(px(14.))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(t.muted)
                    .flex_none()
                    .child(format!("{} / {}", v.at + 1, v.order.len())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(entry.name.clone()),
            );
        div()
            .flex()
            .items_center()
            .w_full()
            .h(px(HEADER))
            .flex_none()
            .bg(t.canvas)
            .border_b_1()
            .border_color(t.line)
            .pl(px(16.))
            .when(w.is_fullscreen(), |d| d.pr(px(16.)))
            .gap(px(10.))
            .child(
                button("viewer-back", t)
                    .child(icon(0xe72b, 15., t.ink))
                    .child("Back")
                    .tooltip(hint("Back to photos (Esc)", t))
                    .on_click(cx.listener(|s, _, w, cx| s.close_camera_viewer(w, cx))),
            )
            .child(if w.is_fullscreen() {
                title
            } else {
                crate::window_controls::titlebar(title)
            })
            .child(self.scroll_mode(t, cx))
            .child(
                button("viewer-mute", t)
                    .size(px(34.))
                    .px_0()
                    .child(icon(if v.muted { 0xe74f } else { 0xe767 }, 16., t.ink))
                    .tooltip(hint(
                        if v.muted {
                            "Unmute videos (M)"
                        } else {
                            "Mute videos (M)"
                        },
                        t,
                    ))
                    .on_click(cx.listener(|s, _, _, cx| s.camera_mute(cx))),
            )
            .child(
                button("viewer-toggle", t)
                    .child(icon(0xe768, 14., t.ink))
                    .child(if self.camera.preparing.is_some() {
                        "Loading…"
                    } else {
                        "Slideshow"
                    })
                    .tooltip(hint(
                        if v.is_video() {
                            "Start slideshow"
                        } else {
                            "Start slideshow (Space)"
                        },
                        t,
                    ))
                    .on_click(cx.listener(|s, _, w, cx| s.camera_slideshow(w, cx))),
            )
            .child(
                button("photo-info", t)
                    .when(v.single.info, |b| b.bg(t.accent_soft).text_color(t.accent))
                    .child(icon(
                        0xe946,
                        16.,
                        if v.single.info { t.accent } else { t.ink },
                    ))
                    .child("Info")
                    .tooltip(hint("File information (I)", t))
                    .on_click(cx.listener(|s, _, w, cx| s.toggle_single_info(w, cx))),
            )
            .child(
                button("viewer-full", t)
                    .size(px(34.))
                    .px_0()
                    .child(icon(
                        if w.is_fullscreen() { 0xe73f } else { 0xe740 },
                        15.,
                        t.ink,
                    ))
                    .tooltip(hint("Toggle fullscreen (F)", t))
                    .on_click(cx.listener(|_, _, w, _| w.toggle_fullscreen())),
            )
            .when(!w.is_fullscreen(), |d| {
                d.child(self.caption_buttons(w, t, cx))
            })
    }

    fn single_details(&self, v: &Viewer, t: Theme, cx: &Context<Self>) -> Div {
        let entry = &v.files[v.order[v.at]];
        let path = entry.path.display().to_string();
        let mut list = div()
            .id("viewer-details-list")
            .track_scroll(&v.single.scroll)
            .pr(px(10.))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                div()
                    .mb(px(14.))
                    .pb(px(10.))
                    .border_b_1()
                    .border_color(t.line)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(entry.name.clone()),
            );
        let row = |(label, text): &(&'static str, String)| {
            div()
                .mb(px(10.))
                .child(div().text_size(px(12.)).text_color(t.muted).child(*label))
                .child(div().mt(px(2.)).child(text.clone()))
        };
        if let Some(details) = &v.single.details {
            // Keep the metadata heading in view even in a short window.
            // Folder names and free-form tags can use the full column.
            for field @ (label, text) in &details.file {
                list = list.child(if *label == "Folder" || text.chars().count() > 19 {
                    row(field)
                } else {
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .mb(px(8.))
                        .child(div().text_size(px(12.)).text_color(t.muted).child(*label))
                        .child(div().text_right().child(text.clone()))
                });
            }
            list = list.child(
                div()
                    .mt(px(6.))
                    .pt(px(14.))
                    .mb(px(12.))
                    .border_t_1()
                    .border_color(t.line)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(16.))
                    .child("Metadata"),
            );
            if details.metadata.is_empty() {
                list = list.child(
                    div()
                        .text_color(t.muted)
                        .child("No embedded metadata found."),
                );
            } else {
                for field in &details.metadata {
                    list = list.child(row(field));
                    if matches!(field.0, "Longitude" | "Location")
                        && let Some(map) = &v.single.map
                    {
                        list = list.child(map.clone());
                    }
                }
            }
        } else {
            list = list.child(
                div()
                    .text_color(t.muted)
                    .child(if v.single.reading.is_some() {
                        "Reading file…"
                    } else {
                        "File details unavailable."
                    }),
            );
        }
        div()
            .flex()
            .flex_col()
            .h_full()
            .w(px(DETAILS))
            .flex_none()
            .bg(t.surface)
            .border_l_1()
            .border_color(t.line)
            .p(px(20.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .mb(px(14.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(17.))
                            .child("File info"),
                    )
                    .child(
                        button("photo-close-info", t)
                            .size(px(30.))
                            .px_0()
                            .child(icon(0xe711, 12., t.ink))
                            .tooltip(hint("Close file info", t))
                            .on_click(cx.listener(|s, _, w, cx| s.toggle_single_info(w, cx))),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .mr(px(-10.))
                    .child(list)
                    .child(crate::scrollbar::slim(
                        "viewer-details-scroll",
                        &v.single.scroll,
                        t,
                    )),
            )
            .child(
                button("viewer-reveal", t)
                    .mt(px(12.))
                    .w_full()
                    .child(icon(0xe8b7, 16., t.ink))
                    .child("Show in file manager")
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some(v) = &s.camera.viewer {
                            cx.reveal_path(&v.files[v.order[v.at]].path);
                        }
                    })),
            )
            .child(
                button("photo-copy", t)
                    .mt(px(6.))
                    .w_full()
                    .child(icon(
                        if v.single.copied { 0xe73e } else { 0xe8c8 },
                        15.,
                        t.ink,
                    ))
                    .child(if v.single.copied {
                        "Path copied"
                    } else {
                        "Copy file path"
                    })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                        if let Some(v) = &mut s.camera.viewer {
                            v.single.copied = true;
                            cx.notify();
                        }
                    })),
            )
    }

    fn video_transport(&self, v: &Viewer, t: Theme, cx: &Context<Self>) -> Div {
        let bounds = v.single.track.clone();
        let ratio = (v.position as f32 / v.duration.max(1) as f32).clamp(0., 1.);
        let time = |ms| {
            div()
                .flex_none()
                .text_size(px(12.))
                .text_center()
                .min_w(px(if v.duration >= 3_600_000 { 56. } else { 40. }))
                .child(crate::player::playback_time(ms))
        };
        let tip = if v.ended {
            "Replay (Space)"
        } else if v.paused {
            "Play (Space)"
        } else {
            "Pause (Space)"
        };
        let track = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(30.))
            .mx(px(5.))
            .flex()
            .items_center()
            .cursor_pointer()
            // Measure the actual track each frame. Its position depends on
            // the panel, window size, and whether the time includes hours.
            .child(
                canvas(|_, _, _| (), move |rect, _, _, _| bounds.set(rect))
                    .absolute()
                    .inset_0()
                    .size_full(),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(5.))
                    .rounded_full()
                    .bg(t.line)
                    .child(
                        div()
                            .w(relative(ratio))
                            .h_full()
                            .bg(t.accent)
                            .rounded_full(),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(relative(ratio))
                            .ml(px(-5.))
                            .top(px(-2.5))
                            .size(px(10.))
                            .rounded_full()
                            .bg(t.accent),
                    ),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, e: &MouseDownEvent, _, cx| {
                    if let Some(v) = &mut s.camera.viewer
                        && v.duration > 0
                    {
                        v.seeking = true;
                        v.scrub(e.position.x);
                        cx.notify();
                    }
                }),
            );
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.))
            .child(
                button("video-play", t)
                    .size(px(34.))
                    .px_0()
                    .bg(t.accent_soft)
                    .child(icon(if v.paused { 0xe768 } else { 0xe769 }, 15., t.accent))
                    .tooltip(hint(tip, t))
                    .on_click(cx.listener(|s, _, w, cx| s.camera_toggle(w, cx))),
            )
            .child(time(v.position))
            .child(track)
            .child(time(v.duration))
            .child(div().h(px(18.)).w(px(1.)).bg(t.line))
    }

    fn single_footer(&self, v: &Viewer, view: &View, t: Theme, cx: &Context<Self>) -> Div {
        let zoom = &v.single.zoom;
        let scale = zoom.scale(view);
        let control = |id: &'static str, tip: &'static str, action| {
            button(id, t)
                .bg(transparent_black())
                .tooltip(hint(tip, t))
                .on_click(cx.listener(move |s, _, w, cx| s.zoom_single(action, None, w, cx)))
        };
        div()
            .h(px(FOOTER))
            .px(px(16.))
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .bg(t.surface)
                    .border_1()
                    .border_color(t.line)
                    .rounded(px(14.))
                    .p(px(4.))
                    .gap(px(3.))
                    .when(v.is_video(), |bar| {
                        bar.w_full()
                            .max_w(px(840.))
                            .child(self.video_transport(v, t, cx))
                    })
                    .child(
                        control("photo-minus", "Zoom out (−)", Change::By(1. / STEP))
                            .size(px(34.))
                            .px_0()
                            .child(icon(0xe921, 14., t.ink)),
                    )
                    .child(
                        div()
                            .w(px(62.))
                            .text_center()
                            .child(format!("{:.0}%", scale * 100.)),
                    )
                    .child(
                        control("photo-plus", "Zoom in (+)", Change::By(STEP))
                            .size(px(34.))
                            .px_0()
                            .child(icon(0xe710, 14., t.ink)),
                    )
                    .child(div().h(px(18.)).mx(px(5.)).w(px(1.)).bg(t.line))
                    .child(
                        control("photo-fit", "Fit to window (0)", Change::Fit)
                            .when(zoom.scale.is_none(), |d| {
                                d.bg(t.accent_soft).text_color(t.accent)
                            })
                            .child("Fit"),
                    )
                    .when(!v.is_video(), |bar| {
                        bar.child(
                            control(
                                "photo-native",
                                "One display pixel per preview pixel (1)",
                                Change::Actual,
                            )
                            .when(zoom.scale == Some(1.), |d| {
                                d.bg(t.accent_soft).text_color(t.accent)
                            })
                            .child("1:1"),
                        )
                    }),
            )
    }

    pub(super) fn single_viewer(&self, v: &Viewer, w: &Window, cx: &Context<Self>) -> Div {
        let t = Theme::new("", false);
        let area = v.single_area(w);
        if let Some(video) = &v.video {
            let picture = View::video(area, v.aspect);
            let (width, height) = crate::player::output_size_for(w, picture.native);
            video.resize(width, height);
        }
        let mut stage = div()
            .relative()
            .flex_none()
            .overflow_hidden()
            .w(area.width)
            .h(area.height)
            .on_scroll(cx.listener(Self::single_scroll))
            .flex()
            .items_center()
            .justify_center();
        let mut column = div().flex().flex_col().flex_1().min_w_0().h_full();
        if let (Some(frame), Some(view)) = (&v.frame, v.view(w)) {
            let scale = v.single.zoom.scale(&view);
            let extent = view.extent(scale);
            let origin = area.center() - extent.center() + view.limit(v.single.zoom.pan, scale);
            let movable = scale > view.fit();
            stage = stage.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .when(movable, |d| {
                        d.cursor(if v.single.drag.is_some() {
                            CursorStyle::ClosedHand
                        } else {
                            CursorStyle::OpenHand
                        })
                    })
                    .on_pinch(cx.listener(|s, e: &PinchEvent, w, cx| {
                        s.zoom_single(Change::By(1. + e.delta), Some(e.position), w, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, e: &MouseDownEvent, w, cx| {
                            if e.click_count == 2 {
                                s.zoom_single(Change::Toggle, Some(e.position), w, cx);
                            } else if movable && let Some(v) = s.camera.viewer.as_mut() {
                                v.single.drag = Some(e.position);
                                cx.notify();
                            }
                        }),
                    )
                    .child(
                        img(frame.clone())
                            .absolute()
                            .top(origin.y)
                            .left(origin.x)
                            .w(extent.width)
                            .h(extent.height)
                            .object_fit(ObjectFit::Fill),
                    ),
            );
            column = column
                .child(stage)
                .child(self.single_footer(v, &view, t, cx));
        } else {
            column = column.child(stage.child(if v.error {
                "Could not open this file."
            } else {
                "Opening…"
            }));
        }
        if v.order.len() > 1 {
            for (id, dir, glyph, tip) in [
                ("viewer-prev", -1, 0xe76b, "Previous (←)"),
                ("viewer-next", 1, 0xe76c, "Next (→)"),
            ] {
                column = column.child(
                    button(id, t)
                        .absolute()
                        .top(area.height / 2. - px(21.))
                        .when(dir < 0, |b| b.left(px(16.)))
                        .when(dir > 0, |b| b.right(px(16.)))
                        .size(px(42.))
                        .px_0()
                        .rounded_full()
                        .bg(black().opacity(0.66))
                        .border_1()
                        .border_color(white().opacity(0.22))
                        .child(icon(glyph, 18., white()))
                        .tooltip(hint(tip, t))
                        .on_click(cx.listener(move |s, _, w, cx| s.camera_step(dir, w, cx))),
                );
            }
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .relative()
            .bg(rgb(0x090b0a))
            .text_color(t.ink)
            .child(self.single_header(v, w, t, cx))
            .child(
                div()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(column.relative())
                    .when(v.single.info, |d| d.child(self.single_details(v, t, cx))),
            )
            .children(
                v.single
                    .map
                    .as_ref()
                    .and_then(|map| map.read(cx).expanded.clone()),
            )
            .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, w, cx| {
                let Some(v) = s.camera.viewer.as_mut() else {
                    return;
                };
                if v.seeking {
                    v.seeking = e.dragging();
                    if v.seeking {
                        v.scrub(e.position.x);
                    }
                    cx.notify();
                } else if let Some(previous) = v.single.drag.take()
                    && let Some(view) = v.view(w)
                {
                    if e.dragging() {
                        v.single.drag = Some(e.position);
                        let zoom = &mut v.single.zoom;
                        let scale = zoom.scale(&view);
                        zoom.pan = view
                            .limit(view.limit(zoom.pan, scale) + (e.position - previous), scale);
                    }
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::end_single_drag))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::end_single_drag))
    }

    fn end_single_drag(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = &mut self.camera.viewer
            && (v.single.drag.take().is_some() || v.seeking)
        {
            v.seeking = false;
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Change, HEADER, Point, View, Zoom, point, px, size};

    #[test]
    fn info_scroll_survives_a_shorter_file_until_the_user_scrolls() {
        let saved = super::info_offset(px(0.), px(-190.), px(330.));
        assert_eq!(saved, px(-190.));
        assert_eq!(super::info_offset(saved, px(0.), px(0.)), saved);
        assert_eq!(super::info_offset(saved, px(-80.), px(80.)), saved);
        assert_eq!(super::info_offset(saved, px(-40.), px(80.)), px(-40.));
        assert_eq!(super::info_offset(saved, px(0.), px(330.)), px(0.));
    }

    #[test]
    fn browse_wheel_steps_once_and_trackpad_motion_expires() {
        use super::{BrowseScroll, Duration, Instant, ScrollDelta, scroll_steps};
        let mut scroll = BrowseScroll::default();
        let now = Instant::now();
        let lines = |y| scroll_steps(ScrollDelta::Lines(point(0., y)));
        let pixels = |y| scroll_steps(ScrollDelta::Pixels(point(px(0.), px(y))));
        assert_eq!(scroll.step(lines(-3.), now), Some(1));
        assert_eq!(scroll.step(lines(3.), now), Some(-1));
        assert_eq!(scroll.step(lines(0.), now), None);
        assert_eq!(scroll.step(pixels(60.), now), None);
        assert_eq!(scroll.step(pixels(-60.), now), None);
        let later = now + Duration::from_secs(1);
        assert_eq!(scroll.step(pixels(-60.), later), None);
        assert_eq!(scroll.step(pixels(-50.), later), Some(1));
        assert_eq!(scroll.step(pixels(220.), later), Some(-1));
    }

    #[test]
    fn zoom_anchors_the_pointer_and_stops_panning_at_the_edges() {
        let view = View {
            area: size(px(800.), px(600.)),
            native: size(px(1600.), px(1200.)),
        };
        let mut zoom = Zoom::default();
        assert_eq!(zoom.scale(&view), 0.5);
        zoom.change(
            &view,
            Change::By(2.),
            Some(point(px(600.), px(HEADER + 250.))),
        );
        assert_eq!(zoom.pan, point(px(-200.), px(50.)));
        assert_eq!(
            view.limit(point(px(900.), px(-600.)), 1.),
            point(px(400.), px(-300.))
        );
        zoom.change(&view, Change::Fit, None);
        assert_eq!(zoom.pan, Point::default());
        assert_eq!(zoom.scale(&view), 0.5);
    }

    #[test]
    fn portrait_video_pan_and_edge_zoom_stay_on_the_picture() {
        let view = View::video(size(px(1280.), px(726.)), Some(270. / 480.));
        assert_eq!(view.native, size(px(408.375), px(726.)));
        let mut zoom = Zoom::default();
        for _ in 0..7 {
            zoom.change(
                &view,
                Change::By(super::STEP),
                Some(point(px(1190.), px(320.))),
            );
        }
        let scale = zoom.scale(&view);
        let max_x = (view.native.width * scale - view.area.width) / 2.;
        assert!(max_x > px(0.));
        // After five steps the video is still narrower than the viewport.
        // Only the last two zooms move the picture around the pointer.
        let anchor = px(1190.) - view.area.width / 2.;
        assert_eq!(zoom.pan.x, anchor - anchor * super::STEP.powi(2));
        assert!(zoom.pan.x.abs() <= max_x);
        assert_eq!(view.limit(point(px(2100.), px(0.)), scale).x, max_x);
        let wide = View::video(size(px(800.), px(900.)), Some(2.));
        assert_eq!(wide.limit(point(px(0.), px(2000.)), 3.).y, px(150.));
    }

    #[test]
    fn portrait_fit_and_one_to_one_survive_resizing() {
        let mut view = View {
            area: size(px(900.), px(600.)),
            native: size(px(600.), px(1200.)),
        };
        let mut zoom = Zoom::default();
        zoom.change(&view, Change::Actual, None);
        assert_eq!(
            view.limit(point(px(300.), px(400.)), 1.),
            point(px(0.), px(300.))
        );
        view.area.height = px(720.);
        assert_eq!(zoom.scale(&view), 1.);
        zoom.change(&view, Change::By(0.5), None);
        assert!(zoom.scale.is_none());
        assert_eq!(zoom.scale(&view), 0.6);
    }
}
