use super::*;
use crate::theme::{display_baseline, keyboard_focus};

struct Motion {
    from: f32,
    to: f32,
    since: Instant,
    millis: f32,
}
impl Motion {
    fn new(value: f32, millis: f32) -> Self {
        Self {
            from: value,
            to: value,
            since: Instant::now(),
            millis,
        }
    }
    fn at(&self) -> f32 {
        let t = (self.since.elapsed().as_secs_f32() * 1000. / self.millis).min(1.);
        let eased = if t < 0.5 {
            4. * t * t * t
        } else {
            1. - 4. * (1. - t).powi(3)
        };
        self.from + (self.to - self.from) * eased
    }
    fn aim(&mut self, value: f32) {
        if self.to != value {
            self.from = self.at();
            self.to = value;
            self.since = Instant::now();
        }
    }
    fn value(&self, window: &Window) -> f32 {
        let now = self.at();
        if now != self.to {
            window.request_animation_frame();
        }
        now
    }
}

fn pearl(theme: Theme) -> Arc<Image> {
    let color = u32::from(theme.accent.to_rgb()) >> 8;
    let doc = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="66" height="66" viewBox="0 0 33 33">
    <defs>
    <radialGradient id="halo"><stop stop-color="#{color:06x}" offset=".3"/><stop stop-color="#{color:06x}" stop-opacity="0" offset="1"/></radialGradient>
    <radialGradient id="pearl" cx=".64" cy=".7" fx=".74" fy=".82" r=".8"><stop stop-color="#{color:06x}" offset="0"/><stop stop-color="#262a36" offset=".55"/><stop stop-color="#09090d" offset="1"/></radialGradient>
    <radialGradient id="sheen" cx=".25" cy=".5" fx=".2" fy=".5" r=".55"><stop stop-color="#7a55d0" stop-opacity=".69" offset="0"/><stop stop-color="#7a55d0" stop-opacity="0" offset="1"/></radialGradient>
    </defs><circle cx="16.5" cy="16.5" r="16.5" fill="url(#halo)" opacity=".5"/>
    <circle cx="16.5" cy="16.5" r="7.5" fill="url(#pearl)"/><circle cx="16.5" cy="16.5" r="7.5" fill="url(#sheen)"/>
    <ellipse cx="14.75" cy="13.75" rx="2.25" ry="1.75" fill="white" opacity=".95"/></svg>"##
    );
    Arc::new(Image::from_bytes(ImageFormat::Svg, doc.into_bytes()))
}

pub(super) struct Rail {
    folding: Motion,
    rolling: Option<Motion>,
    drag: Option<f32>,
    scroll: ScrollHandle,
    pearl: Arc<Image>,
}
impl Rail {
    pub fn new(collapsed: bool, theme: Theme) -> Self {
        Self {
            folding: Motion::new(if collapsed { 1. } else { 0. }, 300.),
            rolling: None,
            drag: None,
            scroll: ScrollHandle::new(),
            pearl: pearl(theme),
        }
    }
    pub(super) fn width(&self, window: &Window) -> f32 {
        212. - 148. * self.folding.value(window)
    }
    pub fn set_theme(&mut self, t: Theme) {
        self.pearl = pearl(t);
    }
}

impl Shell {
    fn fold(&mut self, cx: &mut Context<Self>) {
        let collapsed = self.rail.folding.to == 0.;
        self.rail.folding.aim(if collapsed { 1. } else { 0. });
        if let Err(e) = self
            .library
            .set_setting("railCollapsed", if collapsed { "true" } else { "false" })
        {
            self.status = e.to_string();
        }
        cx.notify();
    }

    fn entries(&self) -> Vec<(Page, u32)> {
        let mut entries = vec![
            (Page::Browse(BrowsePage::Home), 0xe80f),
            (Page::Browse(BrowsePage::Search), 0xe721),
            (Page::Browse(BrowsePage::Library), 0xe8f1),
        ];
        if self.music {
            entries.push((Page::Browse(BrowsePage::Music), 0xe8d6));
        }
        if self.camera.enabled {
            entries.push((Page::Camera, 0xe722));
        }
        entries.extend([(Page::Queues, 0xe8fd), (Page::Rooms, 0xe716)]);
        entries
    }

    fn centers(&self, window: &Window) -> Vec<(Page, f32)> {
        let first = 92. + 44. * self.rail.folding.at();
        let offset = f32::from(self.rail.scroll.offset().y);
        let settings = f32::from(window.viewport_size().height) - 30. - 12. - 22.;
        let bottom = settings
            - 30.
            - if self.playback.title.is_some() {
                65.
            } else {
                0.
            };
        let mut entries = vec![];
        for (index, (page, _)) in self.entries().into_iter().enumerate() {
            let y = first
                + offset
                + index as f32 * 42.
                + if matches!(page, Page::Queues | Page::Rooms) {
                    14.
                } else {
                    0.
                };
            if y >= first - 20. && y < bottom {
                entries.push((page, y));
            }
        }
        entries.push((Page::Settings, settings));
        entries
    }

    fn aimed(&self, window: &Window) -> Option<Page> {
        let drag = self.rail.drag?;
        self.centers(window)
            .into_iter()
            .min_by(|a, b| (a.1 - drag).abs().total_cmp(&(b.1 - drag).abs()))
            .map(|p| p.0)
    }

    fn marker(
        &mut self,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let (_, target) = self
            .centers(window)
            .into_iter()
            .find(|p| p.0 == self.page)?;
        let motion = self
            .rail
            .rolling
            .get_or_insert_with(|| Motion::new(target, 260.));
        if self.rail.folding.at() != self.rail.folding.to {
            *motion = Motion::new(target, 260.);
        }
        motion.aim(target);
        let y = self.rail.drag.unwrap_or_else(|| motion.value(window));
        let size = if self.rail.drag.is_some() { 39. } else { 33. };
        Some(
            div()
                .id("rail-pearl")
                .absolute()
                .left(px(width - 11.5))
                .top(px(y - 11.5))
                .size(px(23.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |s, e: &MouseDownEvent, _, cx| {
                        s.rail.drag = Some(e.position.y.into());
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .child(img(self.rail.pearl.clone()).size(px(size)).flex_none()),
        )
    }

    fn nav_button(
        &self,
        page: Page,
        glyph: u32,
        fold: f32,
        aimed: Option<Page>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let selected = self.page == page;
        let color = if selected || aimed == Some(page) {
            t.ink
        } else {
            t.muted
        };
        div()
            .id(page.name())
            .tab_index(0)
            .focus_visible(keyboard_focus(t.accent))
            .w_full()
            .h(px(40.))
            .flex_none()
            .flex()
            .items_center()
            .when(page == Page::Queues, |d| d.mt(px(14.)))
            .mb(px(2.))
            .pl(px(12.))
            .rounded(px(8.))
            .cursor_pointer()
            .when(aimed == Some(page), |d| d.bg(t.ink.opacity(0.05)))
            .text_color(color)
            .hover(move |h| h.bg(t.ink.opacity(0.05)).text_color(t.ink))
            .active(move |h| h.bg(t.ink.opacity(0.10)))
            .child(div().w(px(28.)).flex_none().child(icon(
                glyph,
                16.,
                if selected { t.accent } else { color },
            )))
            .when(fold < 0.34, |d| {
                d.child(
                    div()
                        .h(px(20.))
                        .line_height(px(19.))
                        .whitespace_nowrap()
                        .opacity((1. - 3. * fold).max(0.))
                        .when(selected, |d| d.font_weight(FontWeight::SEMIBOLD))
                        .child(page.name()),
                )
            })
            .on_click(cx.listener(move |s, _, w, cx| s.navigate(page, w, cx)))
    }

    fn sidebar(
        &self,
        width: f32,
        fold: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let aimed = self.aimed(window);
        let mut navigation = div()
            .id("nav-scroll")
            .size_full()
            // The stacked WPF buttons have separate margins. A block
            // layout collapses the gap above Queues by the previous 2 DIPs.
            .flex()
            .flex_col()
            .pr(px(12.))
            .overflow_y_scroll()
            .track_scroll(&self.rail.scroll);
        for (page, code) in self.entries() {
            navigation = navigation.child(self.nav_button(page, code, fold, aimed, cx));
        }
        // The Noto Serif fallback is wider than Sitka. Size the actual
        // shaped word to leave the divider a 16 DIP gutter, even on Linux.
        let brand = "BlackPearl";
        let brand_width = window
            .text_system()
            .layout_line(
                brand,
                px(21.),
                &[crate::theme::display_style().to_run(brand.len())],
                None,
            )
            .width;
        let available = 212. - 1. - 16. - (12. + 42. + 28. + 9.);
        let brand_size = 21. * (available / f32::from(brand_width)).min(1.);
        let header = div()
            .relative()
            .h(px(40. + 44. * fold))
            .w_full()
            .flex_none()
            .mb(px(20.))
            .child(
                div()
                    .id("rail-toggle")
                    .tab_index(0)
                    .focus_visible(keyboard_focus(t.accent))
                    .flex()
                    .size(px(40.))
                    .justify_center()
                    .items_center()
                    .rounded(px(8.))
                    .hover(move |d| d.bg(t.hover))
                    .cursor_pointer()
                    .child(icon(0xe90c, 16., t.ink))
                    .on_click(cx.listener(|s, _, _, cx| s.fold(cx))),
            )
            .child(
                div()
                    .absolute()
                    .left(px(42. - 36. * fold))
                    .top(px(44. * fold))
                    .h(px(40.))
                    .flex()
                    .items_center()
                    .child(img(self.logo.clone()).size(px(28.)).flex_none())
                    .when(fold < 0.34, |el| {
                        el.child(
                            div()
                                .ml(px(9.))
                                .relative()
                                .top(
                                    px(36. - 12. - (40. - 28.) / 2.)
                                        - display_baseline(window, brand_size, 28.),
                                )
                                .font_family(DISPLAY_FONT)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(brand_size))
                                .line_height(px(28.))
                                .whitespace_nowrap()
                                .opacity((1. - 3. * fold).max(0.))
                                .child(brand),
                        )
                    }),
            );
        div()
            .flex()
            .flex_col()
            .flex_none()
            .h_full()
            .w(px(width))
            .overflow_hidden()
            .p(px(12.))
            .border_r_1()
            .border_color(t.line)
            .bg(t.surface)
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .mr(px(-12.))
                    .child(navigation)
                    .child(crate::scrollbar::rail(
                        "sidebar-scrollbar",
                        &self.rail.scroll,
                        t,
                    )),
            )
            .child(div().h(px(8.)).flex_none())
            .when_some(self.playback.title.clone(), |el, title| {
                el.child(
                    div()
                        .id("now-playing")
                        .tab_index(0)
                        .focus_visible(keyboard_focus(t.accent))
                        .w_full()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(10.))
                        .p(px(if fold > 0.5 { 4. } else { 10. }))
                        .mb(px(8.))
                        .rounded(px(12.))
                        .bg(t.accent_soft)
                        .cursor_pointer()
                        .child(
                            div()
                                .size(px(30.))
                                .rounded_full()
                                .bg(t.accent)
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_none()
                                .child(icon(0xf5b0, 11., t.accent_ink)),
                        )
                        .when(fold < 0.34, |d| {
                            d.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child("Return to player"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .line_height(px(15.))
                                            .text_color(t.muted)
                                            .truncate()
                                            .child(title),
                                    ),
                            )
                        })
                        .on_click(cx.listener(|s, _, w, cx| s.navigate(Page::Player, w, cx))),
                )
            })
            .child(self.nav_button(Page::Settings, 0xe713, fold, aimed, cx))
    }

    fn caption(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        div()
            .h(px(40.))
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_end()
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .map(crate::window_controls::titlebar),
            )
            .child(self.caption_buttons(window, self.theme, cx))
    }

    pub(super) fn caption_buttons(&self, window: &Window, t: Theme, cx: &Context<Self>) -> Div {
        let mut bar = div().flex().flex_none().h_full();
        for (id, glyph) in [
            ("minimize", 0xe921),
            (
                "maximize",
                if window.is_maximized() {
                    0xe923
                } else {
                    0xe922
                },
            ),
            ("close", 0xe8bb),
        ] {
            let hover = if id == "close" {
                rgb(0xc42b1c).into()
            } else {
                t.hover
            };
            bar = bar.child(
                div()
                    .id(id)
                    .tab_index(0)
                    // These buttons are transparent. A focus shadow would
                    // fill the entire button behind the small caption glyph.
                    .border_2()
                    .border_color(transparent_black())
                    .focus_visible(move |d| d.border_color(t.accent))
                    .h_full()
                    .w(px(46.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(move |d| d.bg(hover))
                    .child(icon(glyph, 10., t.ink))
                    .on_click(cx.listener(move |s, _, w, cx| match id {
                        "minimize" => w.minimize_window(),
                        "maximize" => crate::window_controls::toggle_maximize(w),
                        _ => {
                            s.shutdown(cx);
                            w.remove_window();
                        }
                    })),
            );
        }
        bar
    }

    fn welcome(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let mut actions = div()
            .flex()
            .flex_wrap()
            .justify_center()
            .gap(px(8.))
            .mt(px(28.))
            .mb(px(8.));
        for (id, glyph) in [
            ("Add folder", 0xe710),
            ("Join a friend", 0xe716),
            ("Add a title", 0xe710),
        ] {
            let primary = id == "Add folder";
            let color = if primary { t.accent } else { t.ink };
            actions = actions.child(
                div()
                    .id(id)
                    .tab_index(0)
                    .focus_visible(keyboard_focus(t.accent))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(9.))
                    .px(px(20.))
                    .py(px(8.))
                    .min_h(px(40.))
                    .map(t.pebble(primary, true))
                    .child(icon(glyph, if glyph == 0xe710 { 12. } else { 14. }, color))
                    .child(id)
                    .on_click(cx.listener(move |s, _, w, cx| match id {
                        "Add folder" => s.folders(w, cx),
                        "Join a friend" => s.join_from_welcome(w, cx),
                        _ => s.add_title(String::new(), w, cx),
                    })),
            );
        }
        let stack = div()
            .w_full()
            .min_h_full()
            .py(px(24.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(img(self.logo.clone()).size(px(72.)).mb(px(24.)))
            .child(
                div()
                    .relative()
                    .top(px(32.) - display_baseline(window, 36., 46.))
                    .font_family(DISPLAY_FONT)
                    .text_size(px(36.))
                    .line_height(px(46.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Welcome to BlackPearl"),
            )
            .child(actions);
        div()
            .size_full()
            .relative()
            .child(
                div()
                    .id("welcome-scroll")
                    .size_full()
                    .track_scroll(&self.welcome_scroll)
                    .overflow_y_scroll()
                    .child(stack),
            )
            .child(crate::scrollbar::vertical(
                "welcome-scrollbar",
                &self.welcome_scroll,
                t,
            ))
    }

    fn content(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        match self.page {
            Page::Camera => self.camera_content(window, cx),
            Page::Welcome => self.welcome(window, cx).into_any_element(),
            Page::Browse(_) => self.browse.clone().into_any_element(),
            Page::Rooms => self.rooms.clone().into_any_element(),
            Page::Settings => self.settings.clone().into_any_element(),
            Page::Queues => self.queues.clone().into_any_element(),
            Page::Player => self.player.clone().into_any_element(),
        }
    }

    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &e.keystroke;
        if self.confirmation.is_some() {
            return;
        }
        if key.key == "escape" && self.page != Page::Player {
            self.back(true, window, cx);
        } else if self.dialog || self.queues.read(cx).is_offering() {
            return;
        } else if key.key == "tab" && self.page != Page::Player {
            if key.modifiers.shift {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
        } else if key.modifiers.control {
            match key.key.as_str() {
                "b" => self.fold(cx),
                "f" if self.page == Page::Rooms && self.rooms.read(cx).guest_title().is_some() => {
                    self.rooms.update(cx, |r, cx| r.guest_search(window, cx));
                }
                "f" if self.page == Page::Camera && !self.camera.viewing() => self
                    .camera_input
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window, cx),
                "f" => self.navigate(Page::Browse(BrowsePage::Search), window, cx),
                "o" => self.prompt_file(window, cx),
                _ => return,
            }
        } else if key.modifiers.alt && key.key == "left" {
            self.back(false, window, cx);
        } else {
            return;
        }
        cx.stop_propagation();
    }

    fn layout(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        if self.page == Page::Player || (self.page == Page::Camera && self.camera.viewing()) {
            return div().size_full().child(self.content(window, cx));
        }
        let fold = self.rail.folding.value(window);
        let width = 212. - 148. * fold;
        let content = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .overflow_hidden()
            .when(matches!(self.page, Page::Browse(_)), |d| {
                d.children(self.browse.read(cx).backdrop(window.scale_factor()))
            })
            .child(self.caption(window, cx))
            .child(
                div()
                    // ApplyPlayerLayout replaces the XAML inset on navigation.
                    .mt(px(14.))
                    .mx(px(28.))
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(self.content(window, cx)),
            )
            .when(self.page != Page::Welcome, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(px(28.))
                        .top(px(36.) - display_baseline(window, 32., 40.))
                        .right(px(160.))
                        .truncate()
                        .font_family(DISPLAY_FONT)
                        .text_size(px(32.))
                        .line_height(px(40.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(if matches!(self.page, Page::Browse(_)) {
                            self.browse
                                .read(cx)
                                .title()
                                .unwrap_or_else(|| self.page.name().into())
                        } else if self.page == Page::Rooms {
                            self.rooms
                                .read(cx)
                                .guest_title()
                                .unwrap_or_else(|| self.page.name().into())
                        } else {
                            if let Some(owner) = self
                                .sharing
                                .owner
                                .as_ref()
                                .filter(|_| self.page == Page::Queues)
                            {
                                format!("{owner}'s queues")
                            } else {
                                self.page.name().to_owned()
                            }
                        })
                        .map(crate::window_controls::titlebar),
                )
            });
        let body = div()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .relative()
            .child(self.sidebar(width, fold, window, cx))
            .child(content)
            .children(self.marker(width, window, cx));
        let status = match self.language_progress {
            Some((done, total))
                if self.scan.is_none() && self.page == Page::Browse(BrowsePage::Search) =>
            {
                format!("Reading audio and subtitle languages · {done} of {total} videos")
            }
            _ if self.page == Page::Camera
                && self.scan.is_none()
                && self.status == self.library_status =>
            {
                self.camera.summary()
            }
            _ => self.status.clone(),
        };
        let footer = div()
            .flex()
            .items_center()
            .h(px(30.))
            .w_full()
            .flex_none()
            .px(px(16.))
            .bg(t.surface)
            .border_t_1()
            .border_color(t.line)
            .text_size(px(12.))
            .text_color(t.muted)
            .child(div().flex_1().truncate().child(status))
            .when(self.scan.is_some(), |d| {
                d.child(div().w(px(96.)).h(px(3.)).bg(t.accent_soft).child(
                    div().w(px(32.)).h_full().bg(t.accent).with_animation(
                        "scan",
                        Animation::new(Duration::from_secs(1)).repeat(),
                        |el, delta| el.ml(px(64. * delta)),
                    ),
                ))
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(body)
            .child(footer)
    }
}

fn resize_handles(el: Div) -> Div {
    use CursorStyle::{
        ResizeLeftRight, ResizeUpDown, ResizeUpLeftDownRight, ResizeUpRightDownLeft,
    };
    use ResizeEdge::*;
    let mut root = el;
    for (edge, cursor) in [
        (Top, ResizeUpDown),
        (Bottom, ResizeUpDown),
        (Left, ResizeLeftRight),
        (Right, ResizeLeftRight),
        (TopLeft, ResizeUpLeftDownRight),
        (BottomRight, ResizeUpLeftDownRight),
        (TopRight, ResizeUpRightDownLeft),
        (BottomLeft, ResizeUpRightDownLeft),
    ] {
        let d =
            div()
                .absolute()
                .cursor(cursor)
                .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                    crate::window_controls::resize_window(w, edge);
                    cx.stop_propagation();
                });
        let d = match edge {
            Top => d.top_0().w_full().h(px(5.)),
            Bottom => d.bottom_0().w_full().h(px(5.)),
            Left => d.left_0().h_full().w(px(5.)),
            Right => d.right_0().h_full().w(px(5.)),
            TopLeft => d.top_0().left_0().size(px(7.)),
            TopRight => d.top_0().right_0().size(px(7.)),
            BottomLeft => d.bottom_0().left_0().size(px(7.)),
            BottomRight => d.bottom_0().right_0().size(px(7.)),
        };
        root = root.child(d);
    }
    root
}

impl Shell {
    fn update_card(&self, cx: &Context<Self>) -> Option<Div> {
        let card = self.settings.read(cx).update_offer()?;
        let t = self.theme;
        let busy = card.progress.is_some();
        let (dismiss, accept) = if card.downloaded {
            ("Done", "Show package")
        } else {
            ("Later", "Update")
        };
        let button = |id: &'static str, label: &'static str, install| {
            div()
                .id(id)
                .h(px(40.))
                .px(px(16.))
                .flex()
                .items_center()
                .when(!busy, |s| {
                    s.cursor_pointer()
                        .tab_stop(true)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            cx.stop_propagation();
                            s.settings
                                .update(cx, |settings, cx| settings.answer_update(install, cx));
                        }))
                })
                .map(t.pebble(install, !busy))
                .when(busy, |s| s.opacity(0.45))
                .child(label)
        };
        Some(
            div()
                .absolute()
                .right(px(24.))
                .bottom(px(if self.page == Page::Player { 24. } else { 54. }))
                .w(px(420.))
                .max_w_full()
                .rounded(px(20.))
                .p(px(22.))
                .bg(t.elevated)
                .text_color(t.ink)
                .shadow_lg()
                .flex()
                .flex_col()
                .occlude()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .mb(px(10.))
                        .child(
                            div()
                                .size(px(32.))
                                .flex_none()
                                .bg(t.accent_soft)
                                .rounded(px(8.))
                                .flex()
                                .justify_center()
                                .items_center()
                                .child(icon(0xe896, 14., t.accent)),
                        )
                        .child(
                            div()
                                .text_size(px(18.))
                                .line_height(px(24.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(card.title),
                        ),
                )
                .child(div().mb(px(16.)).text_color(t.muted).child(card.message))
                .when_some(card.progress, |s, percent| {
                    s.child(
                        div().h(px(6.)).mb(px(14.)).rounded_full().bg(t.well).child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(t.accent)
                                .w(relative(percent as f32 / 100.)),
                        ),
                    )
                })
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(button("update-later", dismiss, false))
                        .child(button("install-update", accept, true)),
                ),
        )
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let root = crate::window_controls::fill_surface(div(), window)
            .relative()
            .bg(t.canvas)
            .text_color(t.ink)
            .font_family(BODY_FONT)
            .text_size(px(14.))
            .line_height(px(20.))
            .track_focus(&self.focus)
            .tab_group()
            .tab_stop(false)
            .capture_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                if s.confirmation.is_some() {
                    s.confirmation_key(e, w, cx);
                    return;
                }
                // Consume dropdown Enter/Space before GPUI arms the focused
                // trigger for another click on key release.
                if s.page == Page::Camera && s.camera_key(&e.keystroke, w, cx) {
                    w.prevent_default();
                    cx.stop_propagation();
                    return;
                }
                if e.keystroke.key == "v"
                    && !e.keystroke.modifiers.modified()
                    && s.rooms.read(cx).in_voice()
                    && !w
                        .context_stack()
                        .iter()
                        .any(|context| context.contains("TextInput"))
                    && s.rooms.update(cx, |r, cx| r.voice_key(true, e.is_held, cx))
                {
                    cx.stop_propagation();
                }
            }))
            .capture_key_up(cx.listener(|s, e: &KeyUpEvent, _, cx| {
                if e.keystroke.key == "v"
                    && s.rooms.update(cx, |r, cx| r.voice_key(false, false, cx))
                {
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(Self::key))
            .on_drop(cx.listener(|s, paths: &ExternalPaths, w, cx| {
                if let Some(path) = paths.paths().first() {
                    s.open_path(path.clone(), w, cx);
                }
            }))
            .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, w, cx| {
                if s.rail.drag.is_some() {
                    s.rail.drag = Some(
                        f32::from(e.position.y)
                            .clamp(12., f32::from(w.viewport_size().height) - 42.),
                    );
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|s, _, w, cx| {
                    if let Some(aimed) = s.aimed(w) {
                        s.rail.rolling = s.rail.drag.take().map(|y| Motion::new(y, 260.));
                        s.navigate(aimed, w, cx);
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|s, _, _, cx| {
                    if s.rail.drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(self.layout(window, cx))
            .children(self.update_card(cx))
            .when(self.queues.read(cx).is_offering(), |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .child(self.queues.clone()),
                )
            })
            .when(self.acquisition.read(cx).is_open(), |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .child(self.acquisition.clone()),
                )
            })
            .when(self.dialog, |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .child(self.lookup.clone()),
                )
            });
        let root = root.children(self.confirmation_view(cx));
        root.when(
            !window.is_maximized() && !window.is_fullscreen(),
            resize_handles,
        )
    }
}
