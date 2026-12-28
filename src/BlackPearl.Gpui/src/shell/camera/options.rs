use super::*;
use std::{cell::Cell, rc::Rc};

pub(super) struct Menu {
    field: usize,
    highlight: usize,
    bounds: Bounds<Pixels>,
}

const LABELS: [&str; 5] = ["Photos", "Transition", "Order", "Repeat", "Video sound"];

fn values(field: usize) -> Vec<String> {
    match field {
        0 => return SECONDS.iter().map(|s| format!("{s} s")).collect(),
        1 => TRANSITIONS.as_slice(),
        2 => ORDERS.as_slice(),
        _ => &["Off", "On"],
    }
    .iter()
    .map(|v| v.to_string())
    .collect()
}

impl Preferences {
    fn index(&self, field: usize) -> usize {
        [
            self.duration,
            self.transition,
            self.order,
            self.repeat as usize,
            (!self.muted) as usize,
        ][field]
    }
}

impl Shell {
    fn choose_camera_option(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(menu) = self.camera.menu.take() else {
            return;
        };
        let p = &mut self.camera.prefs;
        match menu.field {
            0 => p.duration = index,
            1 => p.transition = index,
            2 => p.order = index,
            3 => p.repeat = index == 1,
            _ => p.muted = index == 0,
        }
        if let Err(err) = self
            .library
            .set_setting("camera-slideshow", &serde_json::to_string(p).unwrap())
        {
            self.status = err.to_string();
        }
        cx.notify();
    }
    pub(super) fn camera_menu_key(&mut self, key: &Keystroke, cx: &mut Context<Self>) -> bool {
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
                self.choose_camera_option(i, cx);
            }
            "escape" => self.camera.menu = None,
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
        let t = self.theme;
        div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .mb(px(12.))
            .text_size(px(13.))
            .children(LABELS.iter().enumerate().map(|(field, label)| {
                let bounds = Rc::new(Cell::new(Bounds::default()));
                let target = bounds.clone();
                let highlight = self.camera.prefs.index(field);
                let open = self.camera.menu.as_ref().is_some_and(|m| m.field == field);
                div()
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
                            .child(format!("{label} · {}", values(field)[highlight]))
                            .child(icon(0xe70d, 10., t.muted))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.camera.menu = (!open).then(|| Menu {
                                    field,
                                    highlight,
                                    bounds: target.get(),
                                });
                                cx.notify();
                            })),
                    )
            }))
    }

    pub(super) fn camera_dropdown(
        &self,
        menu: &Menu,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let t = self.theme;
        let bounds = menu.bounds;
        let selected = self.camera.prefs.index(menu.field);
        let list = div()
            .id("camera-choices")
            .occlude()
            .flex()
            .flex_col()
            .gap(px(2.))
            .p(px(5.))
            .w(bounds.size.width.max(px(155.)))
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
                    .on_click(cx.listener(move |s, _, _, cx| s.choose_camera_option(i, cx)))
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
