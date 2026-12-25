use super::*;

#[derive(Clone, Copy)]
pub(super) enum Target {
    Offer,
    Card(usize),
    More,
    Entry(usize),
    Filter,
}

#[derive(Clone, Copy)]
pub(super) enum Prompt {
    Create,
    Rename(usize),
    WithVideos,
}

#[derive(Clone, Copy)]
enum Action {
    Open(usize),
    Play(usize, Option<usize>),
    Rename(usize),
    Delete(usize),
    Reorder(usize, Option<usize>),
    Append(usize),
    New,
    Filter(usize),
}

struct Choice {
    name: String,
    shortcut: &'static str,
    action: Action,
    enabled: bool,
    divider: bool,
}

pub(super) struct Menu {
    origin: Point<Pixels>,
    rows: Vec<Choice>,
    selected: usize,
    scroll: ScrollHandle,
}

impl Queues {
    pub(super) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.prompt = None;
        if self.offer.take().is_some() {
            cx.emit(QueueEvent::Dismissed);
        } else if self.open.is_some() {
            self.list_focus.focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn prompt(&mut self, prompt: Prompt, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let initial = match prompt {
            Prompt::Rename(i) => self.saved[i].name.clone(),
            _ => String::new(),
        };
        self.prompt = Some(prompt);
        self.name.update(cx, |field, cx| {
            field.set_value(initial, cx);
            field.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        match self.prompt {
            Some(Prompt::Create) if self.host.is_some() => {
                if self.send_add(None, name, Vec::new(), cx) {
                    self.dismiss(window, cx);
                }
            }
            Some(Prompt::Create) => {
                let mut saved = self.saved.clone();
                let q = saved_queue(name, Vec::new());
                let id = q.id.clone();
                saved.push(q);
                if self.save(saved, self.position, cx) {
                    self.dismiss(window, cx);
                    self.open_queue(id, window, cx);
                    self.add_videos(window, cx);
                }
            }
            Some(Prompt::Rename(i)) => {
                let mut saved = self.saved.clone();
                if let Some(q) = saved.get_mut(i) {
                    q.name = name;
                    if self.save(saved, self.position, cx) {
                        self.dismiss(window, cx);
                    }
                }
            }
            Some(Prompt::WithVideos) => {
                if self.append(None, name, self.offer.clone().unwrap_or_default(), cx) {
                    self.dismiss(window, cx);
                }
            }
            None => {}
        }
    }

    pub(super) fn dialog(&self, prompt: &Prompt, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let (title, action) = match prompt {
            Prompt::Create => ("Create queue", "Create queue"),
            Prompt::Rename(_) => ("Rename queue", "Save name"),
            Prompt::WithVideos => ("New queue", "Create and add"),
        };
        let enabled = !self.name.read(cx).value().trim().is_empty();
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(black().opacity(0.45))
            .child(
                column()
                    .w(px(430.))
                    .max_w_full()
                    .rounded(px(20.))
                    .p(px(24.))
                    .shadow_lg()
                    .bg(t.surface)
                    .child(
                        div()
                            .font_family(DISPLAY_FONT)
                            .text_size(px(23.))
                            .line_height(px(30.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .mt(px(18.))
                            .mb(px(6.))
                            .text_color(t.muted)
                            .child("Queue name"),
                    )
                    .child(self.name.clone())
                    .child(
                        row()
                            .mt(px(20.))
                            .justify_end()
                            .gap(px(8.))
                            .child(self.button(
                                "queue-cancel",
                                "Cancel",
                                false,
                                true,
                                cx,
                                Self::dismiss,
                            ))
                            .child(self.button(
                                "queue-submit",
                                action,
                                true,
                                enabled,
                                cx,
                                Self::submit,
                            )),
                    ),
            )
    }

    pub(super) fn show_menu(
        &mut self,
        target: Target,
        origin: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use self::Action::*;
        let mut rows = Vec::new();
        let mut add = |name: &str, action, enabled, shortcut, divider| {
            rows.push(Choice {
                name: name.into(),
                action,
                enabled,
                shortcut,
                divider,
            });
        };
        match target {
            Target::Offer => {
                for (i, q) in self.source().iter().enumerate() {
                    add(&q.name, Append(i), true, "", false);
                }
                add("New queue…", New, true, "", !self.source().is_empty());
            }
            Target::Filter => {
                for (i, name) in FILTERS.iter().enumerate() {
                    add(name, Filter(i), true, "", false);
                }
            }
            Target::More | Target::Card(_) => {
                let (i, card) = match target {
                    Target::Card(i) => (i, true),
                    _ => {
                        let Some(i) = self
                            .saved
                            .iter()
                            .position(|q| Some(&q.id) == self.open.as_ref())
                        else {
                            return;
                        };
                        (i, false)
                    }
                };
                if card {
                    add("Open", Open(i), true, "", false);
                }
                if card && self.host.is_none() {
                    add(
                        "Play",
                        Play(i, None),
                        !self.saved[i].media_ids.is_empty(),
                        "",
                        false,
                    );
                }
                if self.host.is_none() {
                    add("Rename…", Rename(i), true, "", card);
                    add("Delete queue", Delete(i), true, "", false);
                }
            }
            Target::Entry(i) => {
                let Some(index) = self
                    .source()
                    .iter()
                    .position(|q| Some(&q.id) == self.open.as_ref())
                else {
                    return;
                };
                let ids = &self.source()[index].media_ids;
                let Some(id) = ids.get(i) else { return };
                let last = ids.len() - 1;
                if self.host.is_none() {
                    add(
                        "Play from here",
                        Play(index, Some(i)),
                        self.catalog.get(id).is_some_and(|m| self.playable(m)),
                        "",
                        false,
                    );
                }
                self.selected = Some(i);
                add(
                    "Move to top",
                    Reorder(i, Some(0)),
                    i > 0,
                    "",
                    self.host.is_none(),
                );
                add(
                    "Move up",
                    Reorder(i, i.checked_sub(1)),
                    i > 0,
                    "Ctrl+Up",
                    false,
                );
                add(
                    "Move down",
                    Reorder(i, Some(i + 1)),
                    i < last,
                    "Ctrl+Down",
                    false,
                );
                add(
                    "Move to bottom",
                    Reorder(i, Some(last)),
                    i < last,
                    "",
                    false,
                );
                add("Remove from queue", Reorder(i, None), true, "Delete", true);
            }
        }
        if rows.is_empty() {
            return;
        }
        let selected = if matches!(target, Target::Filter) {
            self.filter
        } else {
            rows.iter().position(|row| row.enabled).unwrap_or(0)
        };
        self.menu = Some(Menu {
            origin,
            rows,
            selected,
            scroll: ScrollHandle::new(),
        });
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn execute(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(choice) = self
            .menu
            .as_ref()
            .and_then(|menu| menu.rows.get(i))
            .filter(|c| c.enabled)
        else {
            return;
        };
        let action = choice.action;
        if let Action::Rename(i) = action {
            self.prompt(Prompt::Rename(i), window, cx);
            return;
        }
        if let Action::New = action {
            self.prompt(Prompt::WithVideos, window, cx);
            return;
        }
        let offer = self.offer.clone();
        self.dismiss(window, cx);
        match action {
            Action::Open(i) => self.open_queue(self.source()[i].id.clone(), window, cx),
            Action::Play(i, entry) => self.play(i, entry, cx),
            Action::Delete(i) => self.delete(i, window, cx),
            Action::Reorder(i, dest) => self.reorder(i, dest, cx),
            Action::Append(i) => {
                self.append(
                    Some(self.source()[i].id.clone()),
                    String::new(),
                    offer.unwrap_or_default(),
                    cx,
                );
            }
            Action::Filter(filter) => {
                self.filter = filter;
                self.search(self.query.read(cx).value().to_owned(), false, cx);
                self.query.update(cx, |input, cx| input.focus(window, cx));
            }
            Action::Rename(_) | Action::New => unreachable!(),
        }
    }

    pub(super) fn context_menu(
        &self,
        menu: &Menu,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let filter = matches!(menu.rows[0].action, Action::Filter(_));
        let content = column()
            .id("queue-menu")
            .occlude()
            .w(px(if filter { 176. } else { 260. }))
            .max_h(window.viewport_size().height * 0.7)
            .p(px(5.))
            .rounded(px(13.))
            .border_1()
            .border_color(t.line)
            .shadow_lg()
            .bg(t.surface)
            .overflow_y_scroll()
            .track_scroll(&menu.scroll)
            .on_mouse_down_out(cx.listener(move |s, event, window, cx| {
                if !filter {
                    crate::input::dismiss_context_click(event, window, cx);
                }
                s.dismiss(window, cx);
            }))
            .children(menu.rows.iter().enumerate().map(|(i, choice)| {
                column()
                    .flex_none()
                    .when(choice.divider, |d| {
                        d.child(div().h(px(1.)).bg(t.line).my(px(4.)))
                    })
                    .child(
                        row()
                            .id(("queue-menu-row", i))
                            .h(px(34.))
                            .rounded(px(8.))
                            .gap(px(8.))
                            .px(px(10.))
                            .when(!choice.enabled, |d| d.opacity(0.4))
                            .when(i == menu.selected, |d| d.bg(t.accent_soft))
                            .when(choice.enabled, |d| {
                                d.cursor_pointer()
                                    .hover(|d| d.bg(t.hover))
                                    .on_hover(cx.listener(move |s, hover, _, cx| {
                                        if *hover && let Some(menu) = &mut s.menu {
                                            menu.selected = i;
                                            cx.notify();
                                        }
                                    }))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        cx.stop_propagation();
                                        s.execute(i, w, cx);
                                    }))
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(choice.name.clone()),
                            )
                            .when(!choice.shortcut.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_color(t.muted)
                                        .text_size(px(12.))
                                        .child(choice.shortcut),
                                )
                            })
                            .when(filter && i == self.filter, |d| {
                                d.child(icon(0xe73e, 12., t.accent))
                            }),
                    )
            }));
        deferred(
            anchored()
                .position(menu.origin)
                .snap_to_window()
                .child(content),
        )
    }

    pub(super) fn key_down(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let key = e.keystroke.key.as_str();
        if let Some(menu) = &mut self.menu {
            match key {
                "up" | "down" => {
                    let n = menu.rows.len();
                    for _ in 0..n {
                        menu.selected = (menu.selected + if key == "up" { n - 1 } else { 1 }) % n;
                        if menu.rows[menu.selected].enabled {
                            break;
                        }
                    }
                    menu.scroll.scroll_to_item(menu.selected);
                    cx.notify();
                }
                "enter" | "space" => {
                    let i = menu.selected;
                    self.execute(i, w, cx);
                }
                "escape" => self.dismiss(w, cx),
                _ => return,
            }
        } else if self.prompt.is_some() {
            if key == "escape" {
                self.dismiss(w, cx);
            } else {
                return;
            }
        } else if key == "escape" {
            if !self.back(w, cx) {
                return;
            }
        } else if self.picker && self.query.read(cx).focus_handle(cx).is_focused(w) {
            if key == "down" && !self.results.is_empty() {
                self.select_result(0, false, false, w, cx);
            } else {
                return;
            }
        } else if self.results_focus.is_focused(w) {
            if !self.picker_key(e, w, cx) {
                return;
            }
        } else if self.list_focus.is_focused(w) {
            let Some(n) = self.opened().map(|q| q.media_ids.len()).filter(|n| *n > 0) else {
                return;
            };
            let selected = self.selected.unwrap_or(0);
            match key {
                "enter" if self.selected.is_some() => self.play_open(Some(selected), cx),
                "delete" if self.selected.is_some() => self.reorder(selected, None, cx),
                "up" | "down" if e.keystroke.modifiers.control && self.selected.is_some() => {
                    let to = if key == "up" {
                        selected.saturating_sub(1)
                    } else {
                        selected + 1
                    };
                    self.reorder(selected, Some(to), cx);
                }
                "up" | "down" | "home" | "end" => {
                    let index = match key {
                        "home" => 0,
                        "end" => n - 1,
                        "up" => selected.saturating_sub(1),
                        _ => self.selected.map_or(0, |i| (i + 1).min(n - 1)),
                    };
                    self.selected = Some(index);
                    self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
                    cx.notify();
                }
                _ => return,
            }
        } else {
            return;
        }
        cx.stop_propagation();
    }
}
