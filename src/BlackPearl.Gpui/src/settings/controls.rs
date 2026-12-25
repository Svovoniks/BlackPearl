use super::*;
use std::{cell::Cell, rc::Rc};

// Keyboard confirmation chooses the exact name before any substring match.
// In particular, "Russian" also matches "Prussian".
fn matching_entries(entries: &[String], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    let mut ranked: Vec<_> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, name)| {
            let text = name.to_lowercase();
            let pos = text.find(&query)?;
            Some((text != query, pos != 0, i))
        })
        .collect();
    ranked.sort_unstable();
    ranked.into_iter().map(|(_, _, i)| i).collect()
}

pub(super) fn row() -> Div {
    div().flex().flex_row().items_center().min_w_0()
}
pub(super) fn col() -> Div {
    div().flex().flex_col().min_w_0().flex_shrink_0()
}
pub(super) fn label_text(text: impl Into<SharedString>) -> Div {
    div()
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(13.))
        .line_height(px(19.))
        .child(text.into())
}
pub(super) fn title(text: impl Into<SharedString>) -> Div {
    label_text(text)
        .text_size(px(15.))
        .line_height(px(21.))
        .mb(px(4.))
}
type Choose = dyn Fn(&mut Settings, usize, &mut Context<Settings>) -> Result<()>;
pub(super) struct Menu {
    trigger: Option<gpui::FocusHandle>,
    target: Bounds<Pixels>,
    entries: Vec<String>,
    visible: Vec<usize>,
    choose: Rc<Choose>,
    highlight: usize,
    search: Entity<TextInput>,
    scroll: ScrollHandle,
}
impl Settings {
    pub(super) fn card(&self) -> Div {
        col()
            .mb(px(20.))
            .rounded(px(20.))
            .px(px(22.))
            .py(px(20.))
            .bg(self.theme.surface)
            .shadow(self.theme.slab())
    }
    pub(super) fn hint(&self, text: impl Into<SharedString>) -> Div {
        div()
            .text_size(px(13.))
            .line_height(px(20.))
            .text_color(self.theme.muted)
            .child(text.into())
    }
    pub(super) fn badge(&self, code: u32, size: f32) -> Div {
        let image = match code {
            0xe790 if !cfg!(windows) => Some(
                "M12 2C6 2 2 6 2 12s4 10 10 10a2 2 0 0 0 2-2c0-1-2-2-2-4s2-2 4-2h3c2 0 3-1 3-3 0-5-4-9-10-9zM7 10a1 1 0 1 0 0-2 1 1 0 0 0 0 2M12 7a1 1 0 1 0 0-2 1 1 0 0 0 0 2M17 10a1 1 0 1 0 0-2 1 1 0 0 0 0 2",
            ),
            0xe896 if !cfg!(windows) => Some("M12 2v13m-5-5 5 5 5-5M4 14v6h16v-6"),
            _ => None,
        };
        let glyph = if let Some(path) = image {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><path d="{path}" stroke="white" fill="none" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/></svg>"#
            );
            div().size(px(size * 0.44)).child(
                gpui::svg()
                    .data(svg.as_bytes())
                    .size_full()
                    .text_color(self.theme.accent),
            )
        } else {
            icon(code, size * 0.44, self.theme.accent)
        };
        row()
            .size(px(size))
            .flex_none()
            .justify_center()
            .rounded(px(size / 4.))
            .bg(self.theme.accent_soft)
            .child(glyph)
    }
    pub(super) fn action(
        &self,
        id: impl Into<ElementId>,
        enabled: bool,
        cx: &Context<Self>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) -> Result<()> + 'static,
    ) -> Stateful<Div> {
        let t = self.theme;
        let base = div().id(id).border_1().border_color(transparent_black());
        if !enabled {
            return base.opacity(0.45);
        }
        base.tab_index(0)
            .cursor_pointer()
            .focus_visible(|d| d.border_color(t.accent))
            .active(|d| d.opacity(0.72))
            .on_click(cx.listener(move |s, _, window, cx| {
                cx.stop_propagation();
                s.menu = None;
                s.error = None;
                if let Err(error) = run(s, window, cx) {
                    s.message(error, cx);
                }
                cx.notify();
            }))
    }
    pub(super) fn button(
        &self,
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        enabled: bool,
        cx: &Context<Self>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) -> Result<()> + 'static,
    ) -> Stateful<Div> {
        let t = self.theme;
        self.action(id, enabled, cx, run)
            .flex()
            .items_center()
            .justify_center()
            .min_h(px(36.))
            .rounded(px(14.))
            .px(px(14.))
            .py(px(6.))
            .map(t.pebble(false, enabled))
            .child(text.into())
    }
    pub(super) fn glyph(
        &self,
        id: impl Into<ElementId>,
        code: u32,
        enabled: bool,
        cx: &Context<Self>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) -> Result<()> + 'static,
    ) -> Stateful<Div> {
        let t = self.theme;
        self.action(id, enabled, cx, run)
            .flex()
            .items_center()
            .justify_center()
            .size(px(32.))
            .rounded_full()
            .when(enabled, |d| d.hover(|d| d.bg(t.hover)))
            .child(icon(code, 11., t.ink))
    }
    pub(super) fn link(
        &self,
        name: &'static str,
        url: &'static str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        self.action(url, true, cx, move |_, _, cx| {
            cx.open_url(url);
            Ok(())
        })
        .text_color(self.theme.accent)
        .child(name)
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn word(
        &self,
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        active: bool,
        big: bool,
        enabled: bool,
        cx: &Context<Self>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) -> Result<()> + 'static,
    ) -> Stateful<Div> {
        let t = self.theme;
        let id = id.into();
        let thread = if big { &self.navigation } else { &self.options };
        let label = col()
            .relative()
            .h(px(if big { 34. } else { 28. }))
            .justify_center()
            .text_size(px(if big { 19. } else { 13. }))
            .line_height(px(if big { 26. } else { 20. }))
            .when(big, |d| d.font_family(DISPLAY_FONT).pb(px(4.)))
            .when(active, |d| {
                d.child(thread.light(id.clone(), big, t.accent, &self.lights))
            })
            .child(text.into());
        self.action(id, enabled, cx, run)
            .flex_none()
            .rounded(px(4.))
            .mr(px(if big { 24. } else { 16. }))
            .mb(px(if big { 10. } else { 6. }))
            .text_color(if active { t.ink } else { t.muted })
            .hover(|d| d.text_color(t.ink))
            .child(label)
    }
    pub(super) fn switch(
        &self,
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        on: bool,
        enabled: bool,
        cx: &Context<Self>,
        change: impl Fn(&mut Self, bool, &mut Context<Self>) -> Result<()> + 'static,
    ) -> Stateful<Div> {
        self.switch_content(
            id,
            div().min_w_0().child(text.into()),
            on,
            enabled,
            cx,
            change,
        )
    }
    pub(super) fn switch_content(
        &self,
        id: impl Into<ElementId>,
        content: Div,
        on: bool,
        enabled: bool,
        cx: &Context<Self>,
        change: impl Fn(&mut Self, bool, &mut Context<Self>) -> Result<()> + 'static,
    ) -> Stateful<Div> {
        let t = self.theme;
        self.action(id, enabled, cx, move |s, _, cx| change(s, !on, cx))
            .flex()
            .items_center()
            .gap(px(12.))
            .min_w_0()
            .min_h(px(32.))
            .rounded(px(8.))
            .my(px(2.))
            .py(px(3.))
            .when(enabled, |d| d.active(|d| d.bg(t.elevated)))
            .child(
                row()
                    .w(px(44.))
                    .h(px(24.))
                    .flex_none()
                    .rounded_full()
                    .px(px(3.))
                    .bg(if on { t.accent } else { t.well })
                    .when(on, |d| d.justify_end())
                    .child(
                        div()
                            .size(px(18.))
                            .rounded_full()
                            .bg(if on { t.accent_ink } else { t.muted })
                            .shadow_sm(),
                    ),
            )
            .child(content)
    }
    pub(super) fn toggle(
        &self,
        key: &'static str,
        text: &'static str,
        enabled: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        self.switch(
            key,
            text,
            self.checked(key),
            enabled,
            cx,
            move |s, v, cx| {
                if key.starts_with("phoneRemote") {
                    s.save(key, if v { "on" } else { "off" }, cx)
                } else {
                    s.save(key, v, cx)
                }
            },
        )
    }
    pub(super) fn input(&self, key: &str, width: f32) -> Div {
        div()
            .w_full()
            .min_w_0()
            .max_w(px(width))
            .child(self.fields[key].clone())
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn picker(
        &self,
        id: impl Into<ElementId>,
        width: f32,
        label: impl Into<SharedString>,
        enabled: bool,
        cx: &Context<Self>,
        entries: impl Fn(&Self) -> Vec<String> + 'static,
        choose: impl Fn(&mut Self, usize, &mut Context<Self>) -> Result<()> + 'static,
    ) -> Div {
        self.picker_button(
            id,
            width,
            Some(label.into()),
            enabled,
            None,
            cx,
            entries,
            choose,
        )
    }
    // An add-language prompt is a compact action, not a selected value.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn picker_button(
        &self,
        id: impl Into<ElementId>,
        width: f32,
        selection: Option<SharedString>,
        enabled: bool,
        focus: Option<&gpui::FocusHandle>,
        cx: &Context<Self>,
        entries: impl Fn(&Self) -> Vec<String> + 'static,
        choose: impl Fn(&mut Self, usize, &mut Context<Self>) -> Result<()> + 'static,
    ) -> Div {
        let t = self.theme;
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let prev = bounds.clone();
        let choose = Rc::new(choose);
        let add_language = selection.is_none();
        let label = selection.unwrap_or_else(|| "Add language".into());
        let initial = label.clone();
        let button = self
            .action(id, enabled, cx, move |s, w, cx| {
                let entries = entries(s);
                let search = cx.new(|cx| TextInput::new("Search", s.theme, cx));
                let trigger = w.focused(cx);
                cx.subscribe_in(&search, w, |s, source, event: &InputEvent, w, cx| {
                    let Some(menu) = s.menu.as_mut().filter(|m| &m.search == source) else {
                        return;
                    };
                    match event {
                        InputEvent::Changed(query) => {
                            menu.visible = matching_entries(&menu.entries, query);
                            menu.highlight = 0;
                            menu.scroll.scroll_to_item(0);
                            cx.notify();
                        }
                        InputEvent::Escape => s.dismiss_picker(w, cx),
                        InputEvent::Submit => {
                            let index = menu.visible.get(menu.highlight).copied();
                            let choose = menu.choose.clone();
                            s.dismiss_picker(w, cx);
                            if let Some(index) = index
                                && let Err(e) = choose(s, index, cx)
                            {
                                s.message(e, cx);
                            }
                        }
                    }
                })
                .detach();
                search.update(cx, |input, cx| input.focus(w, cx));
                let highlight = entries
                    .iter()
                    .position(|v| v == initial.as_ref())
                    .unwrap_or(0);
                let scroll = ScrollHandle::new();
                scroll.scroll_to_item(highlight);
                s.menu = Some(Menu {
                    trigger,
                    target: prev.get(),
                    visible: (0..entries.len()).collect(),
                    entries,
                    highlight,
                    search,
                    scroll,
                    choose: choose.clone(),
                });
                Ok(())
            })
            .when_some(focus, |button, handle| button.track_focus(handle))
            .flex()
            .w_full()
            .min_w_0()
            .h(px(36.))
            .px(px(12.))
            .gap(px(8.))
            .items_center()
            .rounded(px(13.))
            .bg(t.canvas)
            .when(enabled, |d| d.hover(|d| d.bg(t.hover)))
            .when(add_language, |d| {
                d.h(px(32.))
                    .text_color(t.muted)
                    .bg(t.well)
                    .child(icon(0xe710, 11., t.muted))
            })
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(icon(0xe70d, 11., t.muted));
        div()
            .w(px(width))
            .max_w_full()
            .min_w_0()
            .on_children_prepainted(move |children, _, _| {
                if let Some(b) = children.first() {
                    bounds.set(*b);
                }
            })
            .child(button)
    }
    pub fn dismiss_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.take() {
            if let Some(trigger) = menu.trigger {
                trigger.focus(window, cx);
            }
            cx.notify();
        }
    }
    pub(super) fn popup(
        &self,
        menu: &Menu,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let t = self.theme;
        let mut options = col()
            .id("settings-picker-options")
            .track_scroll(&menu.scroll)
            .overflow_y_scroll()
            .max_h((window.viewport_size().height - px(95.)).clamp(px(48.), px(280.)));
        for (pos, &index) in menu.visible.iter().enumerate() {
            options = options.child(
                self.action(("option", index), true, cx, {
                    let choose = menu.choose.clone();
                    let trigger = menu.trigger.clone();
                    move |s, window, cx| {
                        if let Some(trigger) = &trigger {
                            trigger.focus(window, cx);
                        }
                        choose(s, index, cx)
                    }
                })
                .flex_none()
                .rounded(px(8.))
                .px(px(10.))
                .py(px(6.))
                .when(pos == menu.highlight, |d| d.bg(t.accent_soft))
                .hover(|d| d.bg(t.hover))
                .child(menu.entries[index].clone()),
            );
        }
        if menu.visible.is_empty() {
            options = options.child(self.hint("No choices found.").p(px(8.)));
        }
        let popup = col()
            .id("settings-picker")
            .occlude()
            .p(px(6.))
            .gap(px(4.))
            .rounded(px(15.))
            .bg(t.elevated)
            .shadow_lg()
            .border_1()
            .border_color(t.line)
            .w(menu
                .target
                .size
                .width
                .max(px(235.))
                .min(window.viewport_size().width - px(20.)))
            .on_mouse_down_out(cx.listener(|s, _, _, cx| {
                s.menu = None;
                cx.notify();
            }))
            .on_key_down(cx.listener(|s, ev: &KeyDownEvent, _, cx| {
                if let Some(menu) = &mut s.menu {
                    match ev.keystroke.key.as_str() {
                        "up" => menu.highlight = menu.highlight.saturating_sub(1),
                        "down" => {
                            menu.highlight =
                                (menu.highlight + 1).min(menu.visible.len().saturating_sub(1))
                        }
                        _ => return,
                    }
                    menu.scroll.scroll_to_item(menu.highlight);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(menu.search.clone())
            .child(options);
        deferred(
            anchored()
                .attach(menu.target, Anchor::BottomLeft)
                .offset(point(px(0.), px(4.)))
                .child(popup),
        )
        .with_priority(2)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn search_prefers_the_typed_language() {
        let names = ["Prussian", "Russian (Russia)", "Russian"].map(str::to_string);
        assert_eq!(super::matching_entries(&names, "russian"), [2, 1, 0]);
    }
}
