use super::*;

impl Queues {
    pub(super) fn add_videos(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.host.is_some() {
            return;
        }
        self.query.update(cx, |input, cx| input.focus(window, cx));
        if self.picker {
            return;
        }
        self.picker = true;
        self.checking_library = true;
        self.results_status = "Checking available videos…".into();
        self.search(String::new(), false, cx);
        cx.notify();
    }

    pub(super) fn clear_picker(&mut self, cx: &mut Context<Self>) {
        self.picker = false;
        self.search_task = None;
        self.results.clear();
        self.results_status.clear();
        self.picks.clear();
        self.anchor = None;
        self.highlighted = None;
        self.query.update(cx, |input, cx| input.set_value("", cx));
    }

    pub(super) fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_picker(cx);
        self.list_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn search(&mut self, query: String, delay: bool, cx: &mut Context<Self>) {
        let source = self.catalog.clone();
        let filter = self.filter;
        let check_files = self.checking_library;
        // Replacing the task cancels delivery of stale matches when a new search
        // starts, the picker closes, or the underlying catalog changes.
        self.search_task = Some(cx.spawn(async move |view, cx| {
            if delay {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
            }
            let result = cx
                .background_spawn(async move {
                    if check_files && !source.items.iter().any(available) {
                        return None;
                    }
                    let rows = source.search(&query, filter);
                    let n = rows
                        .iter()
                        .filter(|row| matches!(row, PickRow::Video(_)))
                        .count();
                    let caption = if n > 0 {
                        video_count(n)
                    } else if query.trim().is_empty() {
                        "No available videos.".into()
                    } else {
                        format!("Nothing matches “{}”.", query.trim())
                    };
                    Some((rows, caption))
                })
                .await;
            let _ = view.update(cx, |s, cx| {
                if let Some((rows, caption)) = result {
                    s.checking_library = false;
                    s.results = rows;
                    s.results_status = caption;
                    s.picks.clear();
                    s.anchor = None;
                    s.highlighted = None;
                    s.results_scroll = UniformListScrollHandle::new();
                } else {
                    s.clear_picker(cx);
                    cx.emit(QueueEvent::OpenFolders);
                    status(
                        cx,
                        "Add or reconnect a video folder, then return to Queues to add videos.",
                    );
                }
                cx.notify();
            });
        }));
    }

    fn add_rows(&mut self, chosen: BTreeSet<usize>, cx: &mut Context<Self>) {
        let ids = self.catalog.additions(&self.results, &chosen, &self.queued);
        if !ids.is_empty()
            && let Some(id) = &self.open
        {
            self.append(Some(id.clone()), String::new(), ids, cx);
        }
    }

    pub(super) fn select_result(
        &mut self,
        i: usize,
        ctrl: bool,
        shift: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if i >= self.results.len() {
            return;
        }
        if !ctrl {
            self.picks.clear();
        }
        if shift {
            let anchor = self.anchor.unwrap_or(i);
            self.picks.extend(anchor.min(i)..=anchor.max(i));
        } else {
            if !self.picks.insert(i) {
                self.picks.remove(&i);
            }
            self.anchor = Some(i);
        }
        self.highlighted = Some(i);
        self.results_focus.focus(w, cx);
        self.results_scroll
            .scroll_to_item(i, ScrollStrategy::Nearest);
        cx.notify();
    }

    pub(super) fn picker_key(
        &mut self,
        e: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(last) = self.results.len().checked_sub(1) else {
            return false;
        };
        let mods = e.keystroke.modifiers;
        let current = self.highlighted.unwrap_or_default();
        let next = match e.keystroke.key.as_str() {
            "enter" => {
                self.add_rows(self.picks.clone(), cx);
                return true;
            }
            "a" if mods.control => {
                self.picks.extend(0..=last);
                cx.notify();
                return true;
            }
            "home" => 0,
            "end" => last,
            "down" => self.highlighted.map_or(0, |i| (i + 1).min(last)),
            "up" => current.saturating_sub(1),
            "space" => current,
            _ => return false,
        };
        self.select_result(next, mods.control, mods.shift, w, cx);
        true
    }

    pub(super) fn picker_view(&self, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let results = uniform_list(
            "queue-add-results",
            self.results.len(),
            cx.processor(|s, range: std::ops::Range<usize>, w, cx| {
                range.map(|i| s.result(i, w, cx)).collect()
            }),
        )
        .track_scroll(&self.results_scroll)
        .size_full();
        let filter = self
            .menu_button("queue-filter", menus::Target::Filter, cx)
            .rounded(px(12.))
            .bg(t.elevated)
            .px(px(12.))
            .min_w(px(150.))
            .h(px(36.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .aria_label("Show")
            .child(FILTERS[self.filter])
            .child(icon(0xe70d, 11., t.muted));
        column()
            .w(px(360.))
            .flex_none()
            .ml(px(20.))
            .mb(px(20.))
            .rounded(px(20.))
            .shadow_sm()
            .bg(t.surface)
            .pl(px(16.))
            .pt(px(14.))
            .pr(px(10.))
            .pb(px(10.))
            .child(
                row()
                    .justify_between()
                    .mb(px(12.))
                    .flex_none()
                    .child(
                        div()
                            .text_size(px(17.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Add videos"),
                    )
                    .child(
                        self.control("queue-close-picker", true, cx, |s, _, w, cx| {
                            s.close_picker(w, cx)
                        })
                        .size(px(34.))
                        .rounded(px(8.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .aria_label("Close Add videos")
                        .when(self.show_hints(), |d| {
                            d.tooltip(hint("Done adding (Esc)", t))
                        })
                        .child(icon(0xe711, 12., t.muted)),
                    ),
            )
            .child(
                row()
                    .flex_none()
                    .mr(px(6.))
                    .mb(px(10.))
                    .child(self.query.clone()),
            )
            .child(row().flex_none().mb(px(8.)).child(filter))
            .child(
                div()
                    .mx(px(2.))
                    .mb(px(6.))
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(t.muted)
                    .truncate()
                    .child(self.results_status.clone()),
            )
            .child(
                div()
                    .id("queue-results")
                    .relative()
                    .track_focus(&self.results_focus)
                    .aria_label("Videos to add")
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(results)
                    .child(scrollbar::vertical(
                        "queue-results-scrollbar",
                        &self.results_scroll.0.borrow().base_handle,
                        t,
                    )),
            )
    }

    fn result(&self, i: usize, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let item = &self.results[i];
        let members = item.members();
        let queued = members.iter().filter(|i| self.queued.contains(i)).count();
        let all = queued > 0 && queued == members.len();
        let group = !matches!(item, PickRow::Video(_));
        let (title, caption, media) = match item {
            PickRow::Season(name, videos) => {
                let mut caption = if videos.len() == 1 {
                    "1 episode".into()
                } else {
                    format!("{} episodes", videos.len())
                };
                if queued > 0 && !all {
                    caption.push_str(&format!(" · {queued} in queue"));
                }
                (name.clone(), caption, None)
            }
            PickRow::Movies(n) => ("Movies and other videos".into(), video_count(*n), None),
            PickRow::Video(index) => {
                let m = &self.catalog.items[*index];
                let runtime = m
                    .runtime_minutes
                    .filter(|n| *n > 0)
                    .map(|n| format!("{n} min"));
                if m.series.is_some() {
                    (
                        m.episode_display_title(),
                        runtime.unwrap_or_else(|| m.caption()),
                        Some(m),
                    )
                } else {
                    let mut caption = m.caption();
                    if let Some(time) = runtime {
                        caption.push_str(&format!(" · {time}"));
                    }
                    (m.shown_name().to_owned(), caption, Some(m))
                }
            }
        };
        let selected = self.picks.contains(&i);
        let mut card = row()
            .id(("queue-result", i))
            .h(px(48.))
            .w_full()
            .rounded(px(8.))
            .aria_label(format!("{title}, {caption}"))
            .aria_selected(selected)
            .border_1()
            .border_color(transparent_black())
            .when(
                self.highlighted == Some(i) && self.results_focus.is_focused(w),
                |d| d.border_color(t.accent),
            )
            .px(px(3.))
            .gap(px(8.))
            .hover(|d| d.bg(t.hover))
            .when(selected, |d| d.bg(t.accent_soft))
            .on_click(cx.listener(move |s, e: &ClickEvent, w, cx| {
                cx.stop_propagation();
                let mods = e.modifiers();
                s.select_result(i, mods.control, mods.shift, w, cx);
                if e.click_count() == 2 {
                    s.add_rows(BTreeSet::from([i]), cx);
                }
            }));
        if let Some(m) = media {
            card = card.child(self.still(Some(m), true, true, w, cx));
        }
        card = card.child(
            column()
                .flex_1()
                .gap(px(2.))
                .child(
                    div()
                        .truncate()
                        .line_height(px(18.))
                        .text_size(px(if group { 14. } else { 13. }))
                        .font_weight(if group {
                            FontWeight::BOLD
                        } else {
                            FontWeight::SEMIBOLD
                        })
                        .child(title.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .line_height(px(15.))
                        .text_size(px(11.))
                        .text_color(t.muted)
                        .child(caption),
                ),
        );
        if all {
            card = card.child(
                div()
                    .id(("queued", i))
                    .w(px(34.))
                    .flex()
                    .justify_center()
                    .when(self.show_hints(), |d| {
                        d.tooltip(hint("Already in this queue", t))
                    })
                    .child(icon(0xe73e, 13., t.success)),
            );
        } else if !members.is_empty() {
            let label = if group {
                format!("Add the rest of {title} to the queue")
            } else {
                format!("Add {title} to the queue")
            };
            card = card.child(
                self.control(("queue-add", i), true, cx, move |s, _, _, cx| {
                    s.add_rows(BTreeSet::from([i]), cx)
                })
                .flex_none()
                .rounded(px(8.))
                .px(px(9.))
                .py(px(4.))
                .text_size(px(12.))
                .text_color(t.muted)
                .aria_label(label.clone())
                .when(self.show_hints(), |d| d.tooltip(hint(label, t)))
                .child(if group { "Add all" } else { "Add" }),
            );
        }
        div()
            .w_full()
            .h(px(49.))
            .when(self.results_scroll.is_scrollable(), |d| {
                d.pr(px(scrollbar::WIDTH))
            })
            .child(card)
    }
}
