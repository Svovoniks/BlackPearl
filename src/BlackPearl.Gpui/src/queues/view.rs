use super::*;
use artwork::Shape;
use menus::Target;

pub(super) fn row() -> Div {
    div().flex().items_center().min_w_0()
}
pub(super) fn column() -> Div {
    div().flex().flex_col().min_w_0().min_h_0()
}

struct Hint(String, Theme);
impl Render for Hint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .bg(self.1.elevated)
            .text_color(self.1.ink)
            .px(px(10.))
            .py(px(6.))
            .rounded(px(8.))
            .shadow_md()
            .max_w(px(340.))
            .text_size(px(12.))
            .child(self.0.clone())
    }
}
pub(super) fn hint(
    text: impl Into<String>,
    t: Theme,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_, cx| cx.new(|_| Hint(text.clone(), t)).into()
}

const ROW_HEIGHT: f32 = 77.;
const GALLERY_ROW_HEIGHT: f32 = 233.;

fn gallery_columns(viewport: Size<Pixels>, count: usize, row_height: Pixels) -> usize {
    // Try the full width first. Keeping the previous scrollbar's gutter after
    // a resize could force an extra row and leave the scrollbar stuck on.
    let fit = |width: Pixels| ((width / px(228.)).floor() as usize).max(1);
    let columns = fit(viewport.width);
    if row_height * count.div_ceil(columns) > viewport.height {
        fit(viewport.width - px(scrollbar::WIDTH))
    } else {
        columns
    }
}

#[derive(Clone)]
struct Drag {
    id: String,
    index: usize,
    epoch: u64,
    title: String,
    theme: Theme,
}
impl Render for Drag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(12.))
            .py(px(8.))
            .rounded(px(10.))
            .shadow_md()
            .max_w(px(320.))
            .truncate()
            .bg(self.theme.elevated.opacity(0.92))
            .text_color(self.theme.ink)
            .child(self.title.clone())
    }
}

// ArtworkZoom and the gallery hover fill have independent easing and durations.
pub(super) struct CardHover {
    entered: bool,
    start: std::time::Instant,
    from: (f32, f32),
}
impl CardHover {
    fn value(&self, window: &Window, cx: &App) -> (f32, f32) {
        let (zoom_ms, fade_ms, target) = if self.entered {
            (260., 150., 1.)
        } else {
            (320., 250., 0.)
        };
        if cx.reduce_motion() {
            return (target, target);
        }
        let ms = self.start.elapsed().as_secs_f32() * 1000.;
        if ms < zoom_ms {
            window.request_animation_frame();
        }
        let zoom = 1. - (1. - (ms / zoom_ms).min(1.)).powi(3);
        let fade = (ms / fade_ms).min(1.);
        (
            self.from.0 + (target - self.from.0) * zoom,
            self.from.1 + (target - self.from.1) * fade,
        )
    }
}

impl Queues {
    // Drop GPUI's existing tooltip when a popup opens under the pointer.
    pub(super) fn show_hints(&self) -> bool {
        self.menu.is_none() && self.prompt.is_none()
    }

    pub(super) fn control(
        &self,
        id: impl Into<ElementId>,
        enabled: bool,
        cx: &Context<Self>,
        action: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let t = self.theme;
        self.base_control(id, enabled, cx, action)
            .when(enabled, |d| {
                d.hover(|h| h.bg(t.hover)).active(|h| h.opacity(0.75))
            })
    }

    fn base_control(
        &self,
        id: impl Into<ElementId>,
        enabled: bool,
        cx: &Context<Self>,
        action: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let t = self.theme;
        let base = div().id(id).border_1().border_color(transparent_black());
        if !enabled {
            return base.opacity(0.4);
        }
        base.tab_index(0)
            .cursor_pointer()
            .focus_visible(|d| d.border_color(t.accent))
            .on_click(cx.listener(move |s, e, w, cx| {
                cx.stop_propagation();
                action(s, e, w, cx);
            }))
    }

    pub(super) fn menu_button(
        &self,
        id: &'static str,
        target: Target,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let origin = Rc::new(Cell::new(Point::default()));
        let anchor = origin.clone();
        self.control(id, true, cx, move |s, _, w, cx| {
            s.show_menu(target, origin.get(), w, cx)
        })
        .relative()
        .child(
            canvas(
                move |bounds, _, _| anchor.set(bounds.bottom_left()),
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
    }

    pub(super) fn button(
        &self,
        id: &'static str,
        text: impl Into<SharedString>,
        primary: bool,
        enabled: bool,
        cx: &Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let t = self.theme;
        let glyph = match id {
            "queue-play" => Some(0xf5b0),
            "queue-add-videos" => Some(0xe710),
            _ => None,
        };
        self.base_control(id, enabled, cx, move |s, _, w, cx| action(s, w, cx))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(9.))
            .px(px(15.))
            .min_w_0()
            .h(px(40.))
            .map(t.pebble(primary, enabled))
            .when(id == "queue-play", |d| d.max_w(px(340.)))
            .when_some(glyph, |d, code| {
                d.child(icon(code, 12., if primary { t.accent } else { t.ink }))
            })
            .child(div().min_w_0().truncate().child(text.into()))
    }

    pub(super) fn queue_gallery(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let header = row()
            .flex_none()
            .justify_between()
            .mb(px(20.))
            .gap(px(12.))
            .child(
                div()
                    .line_height(px(21.))
                    .text_color(t.muted)
                    .child(match &self.host {
                        Some(h) => format!(
                            "You're in {}'s room, so changes here go to their queues.",
                            h.name
                        ),
                        None => "Line up movies and episodes to play back to back.".into(),
                    }),
            )
            .child(
                self.control("queue-create", true, cx, |s, _, w, cx| {
                    s.prompt(Prompt::Create, w, cx)
                })
                .flex()
                .flex_none()
                .h(px(34.))
                .items_center()
                .rounded(px(8.))
                .px(px(12.))
                .gap(px(9.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.accent)
                .child(icon(0xe710, 12., t.accent))
                .child("New queue"),
            );
        let count = self.source().len() + 1;
        let handle = self.gallery_scroll.0.borrow().base_handle.clone();
        let row_height = window.pixel_snap(px(GALLERY_ROW_HEIGHT));
        let mut viewport = handle.bounds().size;
        if viewport.width == px(0.) {
            viewport = size(self.width.get() + px(6.), window.viewport_size().height);
        }
        let columns = gallery_columns(viewport, count, row_height);
        let cards = uniform_list(
            "queue-gallery",
            count.div_ceil(columns),
            cx.processor(move |s, range: std::ops::Range<usize>, w, cx| {
                range
                    .map(|line| {
                        let start = line * columns;
                        div()
                            .flex()
                            .gap(px(14.))
                            .h(px(GALLERY_ROW_HEIGHT))
                            .items_start()
                            .children(
                                (start..(start + columns).min(count)).map(|i| s.card(i, w, cx)),
                            )
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.gallery_scroll)
        .size_full();
        column().size_full().child(header).child(
            div()
                .on_children_prepainted(move |children, w, _| {
                    if let Some(list) = children.first()
                        && gallery_columns(list.size, count, row_height) != columns
                    {
                        w.request_animation_frame();
                    }
                })
                .id("queue-gallery-container")
                .relative()
                .aria_label("Saved queues")
                .ml(px(-6.))
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(cards)
                .child(scrollbar::vertical("queue-gallery-scrollbar", &handle, t)),
        )
    }

    fn card(&self, i: usize, w: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let t = self.theme;
        let queue = self.source().get(i);
        let (zoom, fill) = self
            .hovers
            .get(&i)
            .map(|h| h.value(w, cx))
            .unwrap_or_default();
        let scale = 1. + zoom * 0.06;
        let name = queue
            .map(|q| q.name.clone())
            .unwrap_or_else(|| "New queue".into());
        let (caption, watched) = queue
            .map(|q| self.media().summary(q, false))
            .unwrap_or_else(|| ("Start an empty queue".into(), 0));
        let count = queue.map_or(0, |q| q.media_ids.len());
        let playing = queue.is_some_and(|q| self.current_entry(q).is_some());
        let mut frame = row()
            .relative()
            .justify_center()
            .w_full()
            .h(px(150.))
            .rounded(px(12.))
            .shadow(t.poster())
            .overflow_hidden()
            .bg(t.surface);
        let covers = queue.map(|q| self.media().covers(q, 3)).unwrap_or_default();
        let mut any = false;
        for (slot, shape, x, y) in [
            (1, Shape::Left, 5., 22.),
            (2, Shape::Right, 97., 22.),
            (0, Shape::Cover, 67., 18.),
        ] {
            if let Some(m) = covers.get(slot)
                && let Some(image) = self.artwork.load(m, shape, w, cx)
            {
                let (width, height) = if slot == 0 { (68., 100.) } else { (100., 112.) };
                frame = frame.child(
                    div()
                        .absolute()
                        .top(px(y))
                        .left(px(x))
                        .w(px(width))
                        .h(px(height))
                        .when(slot == 0, |d| d.rounded(px(8.)).shadow_md())
                        .overflow_hidden()
                        .child(
                            img(image)
                                .absolute()
                                .top(px(height * (1. - scale) / 2.))
                                .left(px(width * (1. - scale) / 2.))
                                .w(px(width * scale))
                                .h(px(height * scale))
                                // GPUI clips an overflowing image to its rectangular
                                // parent. Keep the rounded corners inside that clip.
                                .rounded(px(8. + zoom * 7.)),
                        ),
                );
                any = true;
            }
        }
        if !any {
            frame = frame.child(icon(
                if queue.is_some() { 0xe8fd } else { 0xe710 },
                28.,
                t.muted,
            ));
        }
        if playing {
            frame = frame.child(
                div()
                    .absolute()
                    .top(px(8.))
                    .left(px(8.))
                    .rounded(px(10.))
                    .px(px(8.))
                    .py(px(2.))
                    .bg(t.accent_soft)
                    .text_color(t.accent)
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Playing"),
            );
        }
        if count > 0 {
            let ring = format!(
                r#"<svg width="30" height="30" xmlns="http://www.w3.org/2000/svg"><circle cx="15" cy="15" r="10.5" fill="none" stroke="white" stroke-width="3" transform="rotate(-90 15 15)" stroke-dasharray="{} 100"/></svg>"#,
                std::f32::consts::TAU * 10.5 * watched as f32 / count as f32
            );
            frame = frame.child(
                row()
                    .id(("queue-watch", i))
                    .absolute()
                    .bottom(px(8.))
                    .right(px(8.))
                    .size(px(30.))
                    .justify_center()
                    .rounded_full()
                    .bg(t.canvas.opacity(0.85))
                    .when(self.show_hints(), |d| {
                        d.tooltip(hint(format!("{watched} of {count} watched"), t))
                    })
                    .child(
                        div()
                            .size(px(24.))
                            .rounded_full()
                            .border(px(3.))
                            .border_color(t.line),
                    )
                    .when(watched > 0, |d| {
                        d.child(
                            svg()
                                .absolute()
                                .inset_0()
                                .size_full()
                                .data(ring.as_bytes())
                                .text_color(t.accent),
                        )
                    }),
            );
        }
        div()
            .id(("queue-card", i))
            .tab_index(0)
            .cursor_pointer()
            .border_1()
            .border_color(transparent_black())
            .focus_visible(|d| d.border_color(t.accent))
            .bg(t.surface.opacity(fill))
            .active(|d| d.bg(t.elevated))
            .on_hover(cx.listener(move |s, entered: &bool, w, cx| {
                let from = s.hovers.get(&i).map(|h| h.value(w, cx)).unwrap_or_default();
                s.hovers.insert(
                    i,
                    CardHover {
                        entered: *entered,
                        start: std::time::Instant::now(),
                        from,
                    },
                );
                cx.notify();
            }))
            .on_click(cx.listener(move |s, _, w, cx| {
                cx.stop_propagation();
                if let Some(q) = s.source().get(i) {
                    s.open_queue(q.id.clone(), w, cx);
                } else {
                    s.prompt(Prompt::Create, w, cx);
                }
            }))
            .when(queue.is_some(), |d| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |s, e: &MouseDownEvent, w, cx| {
                        cx.stop_propagation();
                        s.show_menu(Target::Card(i), e.position, w, cx);
                    }),
                )
            })
            .w(px(214.))
            .p(px(5.))
            .rounded(px(12.))
            .flex_none()
            .when(self.show_hints(), |d| d.tooltip(hint(name.clone(), t)))
            .aria_label(format!("{name}, {}", video_count(count)))
            .child(frame)
            .child(
                div()
                    .mt(px(10.))
                    .mx(px(2.))
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .child(name),
            )
            .child(
                div()
                    .mt(px(3.))
                    .mb(px(4.))
                    .mx(px(2.))
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(t.muted)
                    .truncate()
                    .child(caption),
            )
    }

    pub(super) fn detail(&self, q: &SavedQueue, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let breadcrumb = self
            .control("queue-back", true, cx, |s, _, w, cx| s.gallery(w, cx))
            .flex()
            .h(px(32.))
            .items_center()
            .rounded(px(8.))
            .px(px(8.))
            .gap(px(8.))
            .text_size(px(15.))
            .text_color(t.muted)
            .aria_label("Back to all queues")
            .child(icon(0xe72b, 12., t.muted))
            .child("All queues");
        let mut body = row().items_stretch().flex_1().min_h_0().child(
            column()
                .flex_1()
                .child(self.hero(q, w, cx))
                .child(self.list(q, cx)),
        );
        if self.picker {
            body = body.child(self.picker_view(cx));
        }
        column()
            .size_full()
            .child(row().flex_none().ml(px(-8.)).mb(px(10.)).child(breadcrumb))
            .child(body)
    }

    fn hero(&self, q: &SavedQueue, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let compact = self.picker && self.width.get() < px(930.);
        let covers = self.media().covers(q, 4);
        let mut panel = row()
            .relative()
            .flex_none()
            .p(px(if compact { 14. } else { 20. }))
            .mb(px(20.))
            .rounded(px(20.))
            .bg(t.surface)
            .shadow_sm()
            .overflow_hidden();
        if let Some(m) = covers.first()
            && let Some(image) = self.artwork.load(m, Shape::Backdrop, w, cx)
        {
            panel = panel.child(
                img(image)
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .opacity(0.18)
                    .rounded(px(20.)),
            );
        }
        if !compact {
            let mut collage = div()
                .flex()
                .flex_none()
                .flex_wrap()
                .size(px(132.))
                .mr(px(22.));
            for i in 0..4 {
                let mut slot = div()
                    .relative()
                    .flex_none()
                    .size(px(62.))
                    .m(px(2.))
                    .bg(t.elevated)
                    .rounded(px(6.))
                    .overflow_hidden();
                if let Some(m) = covers.get(i)
                    && let Some(image) = self.artwork.load(m, Shape::Cover, w, cx)
                {
                    slot = slot.child(
                        img(image)
                            .absolute()
                            .inset_0()
                            .rounded(px(6.))
                            .size(px(62.))
                            .object_fit(ObjectFit::Cover),
                    );
                }
                collage = collage.child(slot);
            }
            panel = panel.child(collage);
        }
        let cursor = self
            .position
            .filter(|_| Some(&q.id) == self.active.as_ref());
        let local = self.host.is_none();
        let playable = local
            && q.media_ids
                .iter()
                .any(|id| self.media().get(id).is_some_and(|m| self.playable(m)));
        let next = playable.then(|| self.media().up_next(q, cursor)).flatten();
        let mut actions = row().flex_wrap().gap(px(8.)).pb(px(8.));
        if local && !q.media_ids.is_empty() {
            let mut action = String::from("Play");
            let mut from_start = false;
            if let Some(i) = next
                && let Some(item) = self.media().get(&q.media_ids[i])
            {
                let resume = item.position_ms >= 10_000;
                if i > 0 || resume {
                    let name = if let Some(e) = item.episode {
                        format!(
                            "{} · S{}E{e}",
                            item.shown_title(),
                            item.season.unwrap_or_default()
                        )
                    } else {
                        item.title.clone()
                    };
                    action = format!("{} · {name}", if resume { "Resume" } else { "Continue" });
                    from_start = true;
                }
            }
            actions = actions.child(
                self.button(
                    "queue-play",
                    action.clone(),
                    playable,
                    playable,
                    cx,
                    move |s, _, cx| s.play_open(next, cx),
                )
                .when(self.show_hints(), |d| d.tooltip(hint(action, t))),
            );
            if from_start {
                actions = actions.child(self.button(
                    "queue-start",
                    "Play from start",
                    false,
                    true,
                    cx,
                    |s, _, cx| s.play_open(None, cx),
                ));
            }
            if let Some(i) = self.selected
                && Some(i) != next
            {
                let ready = q
                    .media_ids
                    .get(i)
                    .and_then(|id| self.media().get(id))
                    .is_some_and(|m| self.playable(m));
                actions = actions.child(self.button(
                    "queue-selected",
                    "Play selected",
                    false,
                    ready,
                    cx,
                    move |s, _, cx| s.play_open(Some(i), cx),
                ));
            }
        }
        if local {
            actions = actions
                .child(self.button(
                    "queue-add-videos",
                    "Add videos",
                    !playable,
                    true,
                    cx,
                    Self::add_videos,
                ))
                .child(
                    self.menu_button("queue-more", Target::More, cx)
                        .size(px(40.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(8.))
                        .bg(t.elevated)
                        .when(self.show_hints(), |d| {
                            d.tooltip(hint("More queue actions", t))
                        })
                        .aria_label("More queue actions")
                        .child(icon(0xe712, 14., t.ink)),
                );
        }
        let subtitle = self.media().summary(q, true).0;
        let mut info = column()
            .relative()
            .flex_1()
            .child(
                div()
                    .text_color(t.muted)
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(11.))
                    .line_height(px(15.))
                    .child("Queue"),
            )
            .child(
                div()
                    .id("queue-title")
                    .mt(px(2.))
                    .truncate()
                    .text_size(px(30.))
                    .line_height(px(38.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .font_family(DISPLAY_FONT)
                    .when(self.show_hints(), |d| d.tooltip(hint(q.name.clone(), t)))
                    .child(q.name.clone()),
            )
            .child(
                div()
                    .id("queue-summary")
                    .mt(px(4.))
                    .mb(px(14.))
                    .truncate()
                    .text_color(t.muted)
                    .when(self.show_hints(), |d| d.tooltip(hint(subtitle.clone(), t)))
                    .child(subtitle),
            )
            .when(local, |d| d.child(actions));
        if let Some(h) = &self.host {
            info = info.child(div().text_color(t.muted).child(h.notice.clone().unwrap_or_else(||
                format!("Changes are saved to {0}'s queue. To add videos, open a title in {0}'s library and choose Add to queue.", h.name)
            )));
        } else if !playable && !q.media_ids.is_empty() {
            info = info.child(div().mt(px(6.)).text_color(t.muted).child(
                "No available videos. Reconnect their drive or add videos from your library.",
            ));
        }
        panel.child(info)
    }

    fn list(&self, q: &SavedQueue, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let body = column().flex_1().mb(px(16.)).overflow_hidden();
        if q.media_ids.is_empty() {
            return body.justify_center().items_center().child(column().max_w(px(360.)).mx(px(16.)).items_center()
                .child(icon(0xe8fd,40.,t.accent).mb(px(20.)))
                .child(div().text_size(px(21.)).line_height(px(28.)).font_weight(FontWeight::SEMIBOLD).child("Nothing queued yet"))
                .child(div().mt(px(10.)).text_color(t.muted).text_center()
                    .child(if self.host.is_some() {
                        "Open a title in the host’s library and choose Add to queue."
                    } else {
                        "Choose Add videos to search your library, or right-click any title in the library and add it to this queue."
                    })));
        }
        let list = uniform_list(
            "queue-entries",
            q.media_ids.len(),
            cx.processor(|s, range: std::ops::Range<usize>, w, cx| {
                let Some(q) = s.opened() else {
                    return Vec::new();
                };
                let current = s.current_entry(q);
                range
                    .map(|i| s.entry(q, i, current == Some(i), w, cx))
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        let container = div().id("queue-list")
            .track_focus(&self.list_focus)
            .size_full()
            .aria_label("Queue videos")
            .aria_description(if self.host.is_some() {
                "Ctrl+Up and Ctrl+Down move a video, Delete removes it."
            } else {
                "Press Enter or double-click to play from a video. Ctrl+Up and Ctrl+Down move it, Delete removes it."
            })
            .on_drag_move(cx.listener(Self::drag_over))
            .on_drop(cx.listener(|s,drag:&Drag,w,cx| {
                s.insertion=None;
                if s.drag_epoch == drag.epoch && s.open.as_ref()==Some(&drag.id) && let Some(i)=s.drop_index(w.mouse_position().y) {
                    let to=i-usize::from(i>drag.index);
                    s.reorder(drag.index,Some(to),cx);
                    s.list_focus.focus(w,cx);
                }
                cx.notify();
            }));
        body.relative()
            .child(container.child(list))
            .child(scrollbar::vertical(
                "queue-entries-scrollbar",
                &self.scroll.0.borrow().base_handle,
                t,
            ))
    }

    fn drag_over(&mut self, e: &DragMoveEvent<Drag>, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag_epoch != e.drag(cx).epoch || self.open.as_ref() != Some(&e.drag(cx).id) {
            return;
        }
        let handle = self.scroll.0.borrow().base_handle.clone();
        let pos = e.event.position;
        let insertion = if e.bounds.contains(&pos) {
            let mut offset = handle.offset();
            let previous = offset.y;
            if pos.y < e.bounds.top() + px(32.) {
                offset.y = (offset.y + px(12.)).min(px(0.));
            }
            if pos.y > e.bounds.bottom() - px(32.) {
                offset.y = (offset.y - px(12.)).max(-handle.max_offset().y);
            }
            if previous != offset.y {
                handle.set_offset(offset);
                cx.notify();
            }
            self.drop_index(pos.y)
        } else {
            None
        };
        if self.insertion != insertion {
            self.insertion = insertion;
            cx.notify();
        }
    }

    fn drop_index(&self, y: Pixels) -> Option<usize> {
        let n = self.opened()?.media_ids.len();
        let state = self.scroll.0.borrow();
        let offset = y - state.base_handle.bounds().top() - state.base_handle.offset().y;
        // UniformList's item field is the padded viewport. The contents
        // height is the measured row height times the number of entries.
        if n == 0 {
            return None;
        }
        let height = state.last_item_size?.contents.height / n as f32;
        Some(((offset / height).round() as usize).min(n))
    }

    fn entry(
        &self,
        q: &SavedQueue,
        i: usize,
        current: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = self.theme;
        let compact = self.picker && self.width.get() < px(900.);
        let m = self.media().get(&q.media_ids[i]);
        let title = match m {
            None => "Video no longer in library".into(),
            Some(m) if m.episode.is_none() => m.shown_name().to_owned(),
            Some(m) => m.episode_display_title(),
        };
        let mut caption = m
            .map(MediaItem::caption)
            .unwrap_or_else(|| "Remove this entry or add the video again.".into());
        if compact && let Some(n) = m.and_then(|m| m.runtime_minutes).filter(|n| *n > 0) {
            caption.push_str(&format!(" · {n} min"));
        }
        let problem = match m {
            None => "Removed",
            Some(m) if m.is_virtual => "Missing",
            Some(m) if !m.available => "Unavailable",
            _ => "",
        };
        let selected = self.selected == Some(i);
        let drag = Drag {
            id: q.id.clone(),
            index: i,
            epoch: self.drag_epoch,
            title: title.clone(),
            theme: t,
        };
        let handle = row()
            .id(("queue-handle", i))
            .w(px(24.))
            .h_full()
            .flex_none()
            .cursor_move()
            .aria_label("Drag to reorder")
            .when(self.show_hints(), |d| d.tooltip(hint("Drag to reorder", t)))
            .on_click(|_, _, cx| cx.stop_propagation())
            .on_drag(drag, |d, _, _, cx| cx.new(|_| d.clone()))
            .child(icon(
                if cfg!(windows) { 0xe700 } else { 0xe90c },
                14.,
                t.muted,
            ));
        let number = div()
            .w(px(34.))
            .flex_none()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.muted);
        let number = if current {
            number.child(icon(0xe768, 13., t.accent))
        } else {
            number.child(format!("{:02}", i + 1))
        };
        let mut entry = row()
            .id(("queue-entry", i))
            .h(px(ROW_HEIGHT - 2.))
            .w_full()
            .p(px(5.))
            .rounded(px(10.))
            .aria_label(format!("{title}, {caption} {problem}"))
            .when(self.show_hints(), |d| {
                d.tooltip(hint(format!("{title} · {caption}"), t))
            })
            .aria_selected(selected)
            .border_1()
            .border_color(transparent_black())
            .hover(|d| d.bg(t.hover))
            .when(selected, |d| d.bg(t.accent_soft))
            .when(selected && self.list_focus.is_focused(w), |d| {
                d.border_color(t.accent)
            })
            .on_click(cx.listener(move |s, e: &ClickEvent, w, cx| {
                s.selected = Some(i);
                s.list_focus.focus(w, cx);
                if e.click_count() == 2 && s.host.is_none() {
                    s.play_open(Some(i), cx);
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |s, e: &MouseDownEvent, w, cx| {
                    cx.stop_propagation();
                    s.show_menu(Target::Entry(i), e.position, w, cx);
                }),
            )
            .child(handle)
            .child(number)
            .child(
                self.still(m, compact, false, w, cx)
                    .mr(px(if compact { 8. } else { 14. })),
            )
            .child(
                column()
                    .flex_1()
                    .mr(px(12.))
                    .gap(px(3.))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(!problem.is_empty(), |d| d.text_color(t.danger))
                            .child(title),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(t.muted)
                            .child(caption),
                    ),
            );
        if !problem.is_empty() || m.is_some_and(|m| m.watched) {
            let badge = div()
                .rounded(px(10.))
                .flex_none()
                .px(px(8.))
                .py(px(2.))
                .mr(px(12.))
                .text_size(px(11.))
                .line_height(px(15.))
                .font_weight(FontWeight::SEMIBOLD);
            entry = entry.child(if problem.is_empty() {
                badge.bg(t.well).text_color(t.muted).child("Watched")
            } else {
                badge
                    .border_1()
                    .border_color(t.danger)
                    .text_color(t.danger)
                    .child(problem)
            });
        }
        if !compact {
            let runtime = m
                .and_then(|m| m.runtime_minutes)
                .filter(|&n| n > 0)
                .map(|n| format!("{n} min"))
                .unwrap_or_default();
            entry = entry.child(
                div()
                    .flex_none()
                    .w(px(56.))
                    .mr(px(8.))
                    .text_size(px(12.))
                    .text_color(t.muted)
                    .text_right()
                    .child(runtime),
            );
        }
        entry = entry.child(
            self.control(("queue-remove", i), true, cx, move |s, _, w, cx| {
                s.reorder(i, None, cx);
                s.list_focus.focus(w, cx);
            })
            .flex_none()
            .size(px(36.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .aria_label("Remove video from queue")
            .when(self.show_hints(), |d| {
                d.tooltip(hint("Remove from queue", t))
            })
            .child(icon(0xe711, 12., t.muted)),
        );
        let mut wrapper = div()
            .relative()
            .w_full()
            .h(px(ROW_HEIGHT))
            .when(self.scroll.is_scrollable(), |d| d.pr(px(scrollbar::WIDTH)))
            .child(entry);
        let top = self.insertion == Some(i);
        if top || (i + 1 == q.media_ids.len() && self.insertion == Some(i + 1)) {
            wrapper = wrapper.child(
                div()
                    .absolute()
                    .h(px(3.))
                    .left(px(8.))
                    .right(px(28.))
                    .rounded_full()
                    .bg(t.accent)
                    .when(top, |d| d.top_0())
                    .when(!top, |d| d.bottom_0()),
            );
        }
        wrapper
    }
}

#[cfg(test)]
mod tests {
    use super::{GALLERY_ROW_HEIGHT, gallery_columns, scrollbar};
    use gpui::{px, size};

    #[test]
    fn gallery_reserves_the_scrollbar_only_when_cards_overflow() {
        let width = px(3. * 228.);
        let row = px(GALLERY_ROW_HEIGHT);
        let height = row * 2.;
        assert_eq!(gallery_columns(size(width, height), 6, row), 3);
        assert_eq!(gallery_columns(size(width, height), 7, row), 2);
        assert_eq!(
            gallery_columns(size(width + px(scrollbar::WIDTH), height), 7, row),
            3
        );
        assert_eq!(gallery_columns(size(px(180.), height), 7, row), 1);
    }
}
