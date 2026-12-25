use super::*;

#[derive(Clone)]
enum Choice {
    Filter(usize, String),
    Mystery(usize, usize),
    Action(BrowseEvent),
    Details(String),
    HideContinue(usize, bool),
    Open(usize),
    Select(usize),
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
            Menu::Card(i) => {
                let Some(c) = self.cards.get(i) else {
                    return Vec::new();
                };
                let m = &self.db.items[c.main];
                let ids = self.ids(i);
                let mut choices = vec![("Open".to_string(), false, Choice::Open(i))];
                let mut add = |label: &str, event: BrowseEvent| {
                    choices.push((label.to_owned(), false, Choice::Action(event)))
                };
                if let Some(id) = ids.first() {
                    if m.series.is_some() && c.level != Level::File {
                        add("Play all", BrowseEvent::PlayAll(ids.clone()));
                        add("Add to queue", BrowseEvent::QueueMany(ids.clone()));
                    } else {
                        add(
                            if m.is_music() { "Play" } else { "Play locally" },
                            BrowseEvent::Play(id.clone()),
                        );
                        if m.position_ms >= 10_000 {
                            add("Start over", BrowseEvent::Restart(id.clone()));
                        }
                        if !m.is_music() {
                            add("Watch together", BrowseEvent::WatchTogether(id.clone()));
                        }
                        add("Add to queue", BrowseEvent::AddToQueue(id.clone()));
                    }
                    if !m.is_music() {
                        add(
                            if c.watched {
                                "Mark as unwatched"
                            } else {
                                "Mark as watched"
                            },
                            BrowseEvent::SetWatched(ids.clone(), !c.watched),
                        );
                    }
                    add("Open file location", BrowseEvent::OpenFolder(id.clone()));
                }
                if self.can_acquire(m, cx) && (c.level == Level::File || m.series.is_none()) {
                    add("Acquire", BrowseEvent::Acquire(m.id.clone(), None));
                }
                if !m.is_music() && !m.is_virtual {
                    add("Fix match", BrowseEvent::FixMatch(m.id.clone()));
                }
                add(
                    "Remove from library",
                    BrowseEvent::Remove(
                        c.members
                            .iter()
                            .map(|&i| self.db.items[i].id.clone())
                            .collect(),
                    ),
                );
                choices.push((
                    "Select".to_string(),
                    self.selection.contains(&i),
                    Choice::Select(i),
                ));
                choices
            }
        }
    }
    fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        match choice {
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
        let Some((menu, _)) = self.menu else {
            return;
        };
        let choices = self.choices(menu, cx);
        let len = choices.len();
        if len == 0 {
            self.menu = None;
            cx.notify();
            return;
        }
        match key {
            "up" => self.menu_index = (self.menu_index + len - 1) % len,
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
                        row()
                            .id(("menu-row", index))
                            .flex_none()
                            .cursor_pointer()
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
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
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
