use super::*;
#[path = "card_menu.rs"]
mod card_menu;

#[derive(Clone)]
enum Choice {
    Filter(usize, String),
    Mystery(usize, usize),
    Action(BrowseEvent),
    Details(String),
    HideContinue(usize, bool),
    Open(usize),
    Select(usize),
    SelectAll,
    Clear,
    Copy(String),
    Submenu(Menu),
    Append(Option<String>),
    Disabled,
    Edit(Option<usize>, MetadataEdit),
}

pub(super) fn language(code: &str) -> &str {
    match code {
        "en" | "eng" => "English",
        "es" | "spa" => "Spanish",
        "fr" | "fra" | "fre" => "French",
        "de" | "deu" | "ger" => "German",
        "it" | "ita" => "Italian",
        "ja" | "jpn" => "Japanese",
        "ko" | "kor" => "Korean",
        "zh" | "zho" | "chi" => "Chinese",
        "ru" | "rus" => "Russian",
        "ar" | "ara" => "Arabic",
        "pt" | "por" => "Portuguese",
        "hi" | "hin" => "Hindi",
        "uk" | "ukr" => "Ukrainian",
        "pl" | "pol" => "Polish",
        "nl" | "nld" | "dut" => "Dutch",
        "fi" | "fin" => "Finnish",
        "sv" | "swe" => "Swedish",
        "da" | "dan" => "Danish",
        "no" | "nor" => "Norwegian",
        "tr" | "tur" => "Turkish",
        "he" | "heb" => "Hebrew",
        "cs" | "ces" | "cze" => "Czech",
        "el" | "ell" | "gre" => "Greek",
        "hu" | "hun" => "Hungarian",
        "ro" | "ron" | "rum" => "Romanian",
        "ta" | "tam" => "Tamil",
        "te" | "tel" => "Telugu",
        "th" | "tha" => "Thai",
        "vi" | "vie" => "Vietnamese",
        "id" | "ind" => "Indonesian",
        "ms" | "msa" => "Malay",
        "fa" | "fas" => "Persian",
        "und" => "Unknown",
        _ => code,
    }
}

impl Browse {
    pub(super) fn search_header(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let search = &self.route.location.search;
        let focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        let frame = row()
            .h(px(46.))
            .w_full()
            .px(px(14.))
            .rounded(px(12.))
            .bg(t.well)
            .border_1()
            .border_color(if focused {
                t.accent
            } else {
                gpui::transparent_black()
            })
            .hover(move |s| s.border_color(if focused { t.accent } else { t.line }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.input.read(cx).focus_handle(cx).focus(window, cx)
                }),
            )
            .child(icon(0xe721, 14., t.muted).mr(px(12.)))
            .child(div().flex_1().min_w_0().child(self.input.clone()))
            .child(
                row()
                    .w(px(56.))
                    .justify_end()
                    .when(search.query.is_empty(), |s| {
                        s.child(
                            text("Ctrl+F", 12., t.muted)
                                .px(px(7.))
                                .py(px(3.))
                                .bg(t.elevated)
                                .rounded(px(7.)),
                        )
                    })
                    .when(!search.query.is_empty(), |s| {
                        s.child(
                            quiet("clear-query", t)
                                .child(icon(0xe711, 12., t.muted))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.set_query(String::new(), cx);
                                    this.input.read(cx).focus_handle(cx).focus(window, cx);
                                })),
                        )
                    }),
            );
        let kinds = row()
            .mt(px(14.))
            .flex_wrap()
            .justify_between()
            .child(self.tabs(true, cx))
            .child(
                row()
                    .ml_auto()
                    .mb(px(12.))
                    .gap(px(14.))
                    .when(search.active(), |s| {
                        s.child(quiet("clear-filters", t).child("Clear filters").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.route.location.search.filters = Default::default();
                                this.filter_changed(cx);
                            }),
                        ))
                    })
                    .child(self.counter()),
            );
        let bounds = self.pill_bounds.clone();
        let pills = row()
            .on_children_prepainted(move |children, _, _| *bounds.borrow_mut() = children)
            .mt(px(12.))
            .flex_wrap()
            .gap(px(8.))
            .children(FILTERS.iter().enumerate().map(|(i, &(name, code, _))| {
                let value = &search.filters[i];
                let disabled = search.category == Category::Music && [0, 1, 4].contains(&i);
                let selected = !value.is_empty();
                let color = if selected { t.accent } else { t.muted };
                let label = if !selected {
                    name
                } else if i < 2 {
                    language(value)
                } else {
                    value
                };
                let pill = control(("filter", i), t)
                    .h(px(34.))
                    .rounded_full()
                    .gap(px(8.))
                    .px(px(13.))
                    .when(selected, |s| s.bg(t.accent_soft))
                    .child(icon(code, 13., color))
                    .child(
                        text(
                            label.to_owned(),
                            13.,
                            if selected { t.ink } else { t.muted },
                        )
                        .max_w(px(200.))
                        .truncate(),
                    )
                    .child(icon(0xe70d, 9., color))
                    .when(selected, |s| {
                        s.child(
                            center()
                                .id(("clear-pill", i))
                                .size(px(18.))
                                .rounded_full()
                                .hover(move |s| s.bg(t.hover))
                                .child(icon(0xe711, 9., t.accent))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.route.location.search.filters[i].clear();
                                    this.filter_changed(cx);
                                })),
                        )
                    });
                if disabled {
                    pill.opacity(0.45).cursor(gpui::CursorStyle::Arrow)
                } else {
                    pill.on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                        let p = this
                            .pill_bounds
                            .borrow()
                            .get(i)
                            .map(|b| b.bottom_left())
                            .unwrap_or(e.position());
                        this.show_menu(Menu::Filter(i), point(p.x, p.y + px(4.)), window, cx);
                    }))
                }
            }));
        col()
            .flex_none()
            .mb(px(16.))
            .child(frame)
            .child(kinds)
            .child(pills)
    }
    fn choices(&self, menu: Menu, cx: &gpui::App) -> Vec<(String, bool, Choice)> {
        match menu {
            Menu::Filter(i) => {
                let mut choices = vec![(
                    FILTERS[i].2.to_string(),
                    self.route.location.search.filters[i].is_empty(),
                    Choice::Filter(i, String::new()),
                )];
                let mut rest: Vec<_> = self.db.filters[i]
                    .iter()
                    .map(|value| {
                        let display = if i < 2 { language(value) } else { value };
                        (
                            display.to_owned(),
                            self.route.location.search.filters[i] == *value,
                            Choice::Filter(i, value.to_owned()),
                        )
                    })
                    .collect();
                if i < 2 {
                    rest.sort_by_key(|(label, _, _)| {
                        (label != "No subtitles", label.to_lowercase())
                    });
                }
                choices.extend(rest);
                choices
            }
            Menu::Mystery(i) => home::MYSTERY[i]
                .iter()
                .enumerate()
                .map(|(n, s)| {
                    (
                        s.to_string(),
                        self.home.choice[i] == n,
                        Choice::Mystery(i, n),
                    )
                })
                .collect(),
            Menu::Continue { slot, keyboard } => {
                let Some((card, item)) = self.continue_card(slot) else {
                    return Vec::new();
                };
                vec![
                    (
                        Self::resume_label(item).into(),
                        false,
                        Choice::Action(self.play_pick(card)),
                    ),
                    ("Details".into(), false, Choice::Details(item.id.clone())),
                    (
                        "Remove from Continue watching".into(),
                        false,
                        Choice::HideContinue(slot, keyboard),
                    ),
                ]
            }
            Menu::Selection => self.selection_choices(None, cx),
            Menu::AddQueue(_) | Menu::AddSelected => {
                let Some(queues) = self.queues.read(cx).local_choices() else {
                    return vec![];
                };
                queues
                    .iter()
                    .map(|q| (q.name.clone(), false, Choice::Append(Some(q.id.clone()))))
                    .chain(std::iter::once((
                        "New queue…".to_string(),
                        false,
                        Choice::Append(None),
                    )))
                    .collect()
            }
            Menu::Card(i) if self.selection.len() > 1 && self.selection.contains(&i) => {
                self.selection_choices(Some(i), cx)
            }
            Menu::Numbering(i) => {
                let m = &self.db.items[self.cards[i].main];
                let mut choices = Vec::new();
                if m.numbering_order.starts_with("group:") {
                    choices.push((
                        "Order matching the file titles (TMDB)".into(),
                        true,
                        Choice::Disabled,
                    ));
                }
                choices.extend(
                    [
                        ("aired", "Aired order"),
                        ("absolute", "Absolute numbering"),
                        ("dvd", "DVD order (TMDB)"),
                    ]
                    .map(|(key, label)| {
                        (
                            label.into(),
                            m.numbering_order == key,
                            Choice::Edit(Some(i), MetadataEdit::Numbering(key)),
                        )
                    }),
                );
                choices
            }
            Menu::Versions(i) => {
                let main = self.cards[i].main;
                let versions = self.db.versions(main);
                versions
                    .iter()
                    .map(|&index| {
                        let version = &self.db.items[index];
                        let label = version_label(&self.db.items, index, &versions);
                        if !version.available {
                            return (
                                format!("{label} · Unavailable"),
                                index == main,
                                Choice::Disabled,
                            );
                        }
                        let key = format!("version:{}", version.title_key());
                        let value = if version.series.is_some() {
                            label.clone()
                        } else {
                            version.id.clone()
                        };
                        (
                            label,
                            index == main,
                            Choice::Action(BrowseEvent::Version(key, value)),
                        )
                    })
                    .collect()
            }
            Menu::Card(i) => {
                let Some(c) = self.cards.get(i) else {
                    return Vec::new();
                };
                let m = &self.db.items[c.main];
                let ids = self.ids(i);
                let group = c.level != Level::File && (m.series.is_some() || m.is_music());
                let mut choices = vec![(
                    if group { "Open" } else { "Details" }.into(),
                    false,
                    Choice::Open(i),
                )];
                let playable = !ids.is_empty();
                let can_queue = self.queues.read(cx).local_choices().is_some();
                choices.push((
                    if group { "Play all" } else { "Play" }.into(),
                    false,
                    if playable {
                        Choice::Action(BrowseEvent::PlayAll(ids))
                    } else {
                        Choice::Disabled
                    },
                ));
                choices.push((
                    "Add to queue".into(),
                    false,
                    if can_queue {
                        Choice::Submenu(Menu::AddQueue(i))
                    } else {
                        Choice::Disabled
                    },
                ));
                let selected = self.selection.contains(&i);
                choices.push((
                    if selected { "Deselect" } else { "Select" }.into(),
                    false,
                    Choice::Select(i),
                ));
                if self.can_acquire(m, cx) && (c.level == Level::File || m.series.is_none()) {
                    choices.push((
                        "Acquire".into(),
                        false,
                        Choice::Action(BrowseEvent::Acquire(m.id.clone(), None)),
                    ));
                }
                let remove = self.removable(std::iter::once(i));
                if !remove.is_empty() {
                    choices.push((
                        if group {
                            "Remove unavailable videos from library"
                        } else {
                            "Remove from library"
                        }
                        .into(),
                        false,
                        Choice::Action(BrowseEvent::Remove(remove)),
                    ));
                }
                if !m.is_music() {
                    let locked = self
                        .metadata_targets(std::iter::once(i), false)
                        .iter()
                        .all(|&j| self.db.items[j].metadata_locked);
                    choices.push((
                        "Lock metadata".into(),
                        locked,
                        Choice::Edit(Some(i), MetadataEdit::Lock(!locked)),
                    ));
                    if m.series.is_some() {
                        choices.push((
                            "Episode numbering".into(),
                            false,
                            Choice::Submenu(Menu::Numbering(i)),
                        ));
                    }
                    if !group && self.db.versions(c.main).len() > 1 {
                        choices.push((
                            "Choose version".into(),
                            false,
                            Choice::Submenu(Menu::Versions(i)),
                        ));
                    }
                    if !group && !m.is_virtual {
                        choices.push((
                            "Export NFO metadata".into(),
                            false,
                            Choice::Action(BrowseEvent::ExportNfo(m.id.clone())),
                        ));
                    }
                }
                if !group {
                    choices.push(("Copy file path".into(), false, Choice::Copy(m.path.clone())));
                }
                choices
            }
        }
    }
    fn selection_choices(
        &self,
        card: Option<usize>,
        cx: &gpui::App,
    ) -> Vec<(String, bool, Choice)> {
        let mut result = vec![];
        let mut add = |label: &str, enabled: bool, choice: Choice| {
            result.push((
                label.into(),
                false,
                if enabled { choice } else { Choice::Disabled },
            ));
        };
        if let Some(i) = card {
            for (label, event, enabled) in self.selection_actions() {
                if matches!(event, BrowseEvent::QueueMany(_)) {
                    add(
                        label,
                        enabled && self.queues.read(cx).local_choices().is_some(),
                        Choice::Submenu(Menu::AddQueue(i)),
                    );
                } else {
                    add(label, enabled, Choice::Action(event));
                }
            }
        }
        let targets = self.metadata_targets(self.selection.iter().copied(), false);
        for (label, lock) in [("Lock metadata", true), ("Unlock metadata", false)] {
            add(
                label,
                targets
                    .iter()
                    .any(|&i| self.db.items[i].metadata_locked != lock),
                Choice::Edit(None, MetadataEdit::Lock(lock)),
            );
        }
        add(
            "Select all",
            self.selection.len() < self.cards.len(),
            Choice::SelectAll,
        );
        add("Clear selection", true, Choice::Clear);
        result
    }

    fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(choice, Choice::Disabled) {
            return;
        }
        let origin = self.menu.take();
        match choice {
            Choice::Disabled => {}
            Choice::Submenu(menu) => {
                if let Some((_, point)) = origin {
                    self.show_menu(menu, point, window, cx);
                }
            }
            Choice::Append(destination) => {
                let ids = match origin {
                    Some((Menu::AddQueue(i), _))
                        if self.selection.len() < 2 || !self.selection.contains(&i) =>
                    {
                        self.ids(i)
                    }
                    Some((Menu::AddQueue(_) | Menu::AddSelected, _)) => {
                        self.selection.iter().flat_map(|&i| self.ids(i)).collect()
                    }
                    _ => return,
                };
                self.queues.update(cx, |queues, cx| {
                    queues.add_from_catalog(destination, ids, window, cx)
                });
            }
            Choice::Edit(index, edit) => {
                let cards = index
                    .into_iter()
                    .chain(self.selection.iter().copied().filter(|_| index.is_none()));
                let targets =
                    self.metadata_targets(cards, matches!(edit, MetadataEdit::Numbering(_)));
                cx.emit(BrowseEvent::EditMetadata(
                    targets
                        .into_iter()
                        .map(|i| self.db.items[i].id.clone())
                        .collect(),
                    edit,
                ));
            }
            Choice::SelectAll => {
                self.selection = (0..self.cards.len()).collect();
                self.anchor = Some(0);
            }
            Choice::Clear => self.clear_selection(cx),
            Choice::Copy(path) => cx.write_to_clipboard(ClipboardItem::new_string(path)),
            Choice::Action(event) => cx.emit(event),
            Choice::Details(id) => self.open_details(id, cx),
            Choice::HideContinue(slot, keyboard) => {
                self.remove_continue(slot, keyboard, window, cx)
            }
            Choice::Open(i) => {
                let c = &self.cards[i];
                self.activate(c.main, c.level, cx);
            }
            Choice::Select(i) => self.select(i, false, cx),
            Choice::Filter(i, value) => {
                self.route.location.search.filters[i] = value;
                self.filter_changed(cx);
            }
            Choice::Mystery(i, n) => {
                self.home.choice[i] = n;
                self.home.fixed = true;
                self.home.draw(&self.db, false);
            }
        }
        cx.notify();
    }
    pub(super) fn menu_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((menu, position)) = self.menu else {
            return;
        };
        let choices = self.choices(menu, cx);
        let len = choices.len();
        if len == 0 {
            self.menu = None;
            cx.notify();
            return;
        }
        let had_highlight = self.menu_highlight;
        self.menu_highlight = true;
        match key {
            "left" | "escape" if menu.parent_card().is_some() => {
                if let Some(i) = menu.parent_card() {
                    self.show_menu(Menu::Card(i), position, window, cx);
                    self.menu_highlight = true;
                    self.menu_index = self
                        .choices(Menu::Card(i), cx)
                        .iter()
                        .position(|(_, _, c)| matches!(c,Choice::Submenu(m) if *m == menu))
                        .unwrap_or(0);
                }
            }
            "right" => {
                if let Some((_, _, choice @ Choice::Submenu(_))) = choices.get(self.menu_index) {
                    self.choose(choice.clone(), window, cx);
                }
            }
            "up" => self.menu_index = (self.menu_index + len - 1) % len,
            "down" if !had_highlight => self.menu_index = 0,
            "down" => self.menu_index = (self.menu_index + 1) % len,
            "home" => self.menu_index = 0,
            "end" => self.menu_index = len - 1,
            "delete" => {
                if let Menu::Continue {
                    slot: slot @ 1.., ..
                } = menu
                {
                    self.remove_continue(slot, true, window, cx);
                }
            }
            "enter" | "space" => {
                if let Some((_, _, choice)) = choices.get(self.menu_index) {
                    self.choose(choice.clone(), window, cx);
                }
            }
            "escape" | "tab" => {
                self.menu = None;
                if let Menu::Continue {
                    slot,
                    keyboard: true,
                } = menu
                {
                    self.focus_continue(slot, window, cx);
                }
            }
            _ => (),
        }
        self.menu_scroll.scroll_to_item(self.menu_index);
        cx.notify();
    }
    pub(super) fn popup(
        &self,
        menu: Menu,
        p: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        if !matches!(
            menu,
            Menu::Filter(_) | Menu::Continue { .. } | Menu::Mystery(_)
        ) {
            return self.card_popup(menu, p, window, cx);
        }
        let heading = match menu {
            Menu::Filter(i) => Some(match i {
                0 => "Audio language",
                1 => "Subtitle language",
                6 => "Watch state",
                _ => FILTERS[i].0,
            }),
            _ => None,
        };
        // Keep the heading and frame fixed. The list alone owns wheel
        // scrolling and the item indices used by menu_key.
        let room = (f32::from(window.viewport_size().height) - 24.).max(100.);
        let max = if heading.is_some() {
            // Frame padding and border (14), heading and margins (25).
            (room - 39.).min(340.)
        } else {
            room.min(360.) - 14.
        };
        let choices = self.choices(menu, cx);
        let list =
            col()
                .id("browse-menu")
                .track_scroll(&self.menu_scroll)
                .overflow_y_scroll()
                .max_h(px(max))
                .pr(px(8.))
                .children(choices.into_iter().enumerate().map(
                    |(index, (label, selected, choice))| {
                        let first = index == 0 && matches!(menu, Menu::Filter(_));
                        let remove = matches!(choice, Choice::HideContinue(..));
                        let disabled = matches!(choice, Choice::Disabled);
                        row()
                            .id(("menu-row", index))
                            .flex_none()
                            .when(!disabled, |s| s.cursor_pointer())
                            .when(disabled, |s| s.opacity(0.45))
                            .h(px(34.))
                            .px(px(10.))
                            .gap(px(8.))
                            .rounded(px(7.))
                            .when(index == self.menu_index, |s| s.bg(t.hover))
                            .on_hover(cx.listener(move |this, inside: &bool, _, cx| {
                                if *inside && this.menu_index != index {
                                    this.menu_index = index;
                                    cx.notify();
                                }
                            }))
                            .active(move |s| s.bg(t.accent_soft))
                            .when(first, |s| s.mb(px(6.)).border_b_1().border_color(t.line))
                            .when(remove, |s| s.mt(px(4.)).border_t_1().border_color(t.line))
                            .child(
                                text(label, 13., if first { t.muted } else { t.ink })
                                    .flex_1()
                                    .truncate()
                                    .when(selected, |s| s.font_weight(FontWeight::SEMIBOLD)),
                            )
                            .when(selected, |s| s.child(icon(0xe73e, 12., t.accent)))
                            .when(matches!(choice, Choice::Submenu(_)), |s| {
                                s.child(icon(0xe76c, 12., t.muted))
                            })
                            .when(matches!(choice, Choice::Select(_)), |s| {
                                s.child(text("Ctrl+Click", 12., t.muted))
                            })
                            .when(
                                remove && matches!(menu, Menu::Continue { slot: 1.., .. }),
                                |s| s.child(text("Del", 12., t.muted)),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.choose(choice.clone(), window, cx);
                            }))
                    },
                ));
        let frame = col()
            .id("browse-menu-frame")
            .occlude()
            .bg(t.elevated)
            .rounded(px(if heading.is_some() { 14. } else { 12. }))
            .p(px(6.))
            .when(heading.is_some(), |d| d.pr(px(4.)))
            .border_1()
            .border_color(t.line)
            .shadow_lg()
            .w(px(if matches!(menu, Menu::Continue { .. }) {
                300.
            } else {
                230.
            }))
            .on_mouse_down_out(cx.listener(move |this, event, window, cx| {
                if matches!(menu, Menu::Continue { .. }) {
                    crate::input::dismiss_context_click(event, window, cx);
                }
                this.menu = None;
                cx.notify();
            }))
            .when_some(heading, |frame, label| {
                frame.child(
                    semibold(label, 11., t.muted)
                        .mx(px(10.))
                        .mt(px(6.))
                        .mb(px(4.)),
                )
            })
            .child(col().relative().child(list).child(crate::scrollbar::slim(
                "browse-menu-scrollbar",
                &self.menu_scroll,
                t,
            )));
        deferred(
            anchored()
                .position(p)
                .snap_to_window_with_margin(px(8.))
                .child(frame),
        )
        .into_any_element()
    }
}
