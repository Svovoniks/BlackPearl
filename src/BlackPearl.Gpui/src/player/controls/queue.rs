use super::*;

impl Player {
    fn queue_button(
        &self,
        action: Action,
        label: &'static str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        self.button(action, cx)
            .px(px(12.))
            .h(px(34.))
            .text_size(px(13.))
            .rounded(px(8.))
            .bg(rgba(0xffffff1a))
            .child(label)
    }

    pub(super) fn queue_popup(&self, layout: Layout, cx: &Context<Self>) -> Div {
        let q = &self.queue;
        let mode = q.queue_mode();
        let mut body = column()
            .w_full()
            .flex_none()
            .px(px(6.))
            .py(px(2.))
            .gap(px(6.));
        let mut modes = row()
            .w_full()
            .h(px(36.))
            .p(px(3.))
            .mb(px(2.))
            .rounded(px(11.))
            .bg(rgb(0x0b0c10));
        for (on, code, label) in [
            (
                false,
                if q.data.series.is_none() {
                    0xe711
                } else {
                    0xe7f4
                },
                q.episodes(),
            ),
            (true, 0xe8fd, "Queue"),
        ] {
            modes = modes.child(
                self.button(Action::QueueMode(on), cx)
                    .flex_1()
                    .h(px(28.))
                    .mx(px(1.))
                    .rounded(px(9.))
                    .gap(px(7.))
                    .text_size(px(12.5))
                    .text_color(rgb(MUTED))
                    .when(on == mode, |d| {
                        d.bg(self.theme.accent.opacity(0.22))
                            .text_color(self.theme.accent)
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .child(icon(code, 13., rgb(MUTED).into()))
                    .child(label),
            );
        }
        body = body.child(modes);
        if mode && self.is_host {
            body = body.child(
                row()
                    .gap(px(6.))
                    .child(
                        self.button(Action::PickQueue, cx)
                            .flex_1()
                            .min_w_0()
                            .h(px(34.))
                            .px(px(10.))
                            .rounded(px(11.))
                            .text_size(px(13.))
                            .bg(rgb(0x07070a))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(q.active_name().unwrap_or_default().to_string()),
                            )
                            .child(icon(
                                if q.picking { 0xe70e } else { 0xe70d },
                                10.,
                                rgb(MUTED).into(),
                            )),
                    )
                    .child(
                        self.button(Action::Queue, cx)
                            .w(px(34.))
                            .h(px(34.))
                            .rounded(px(8.))
                            .bg(rgba(0xffffff12))
                            .child(icon(0xe713, 14., rgb(INK).into())),
                    ),
            );
            if q.picking {
                let mut choices = column()
                    .id("queue-choices")
                    .overflow_y_scroll()
                    .max_h(px(238.));
                if q.data.series.is_some() {
                    choices = choices.child(
                        self.menu_row(
                            Action::CreateSeason,
                            if q.data.music {
                                "Create queue from this album"
                            } else {
                                "Create queue from this season"
                            }
                            .into(),
                            Some(0xe710),
                            false,
                            cx,
                        ),
                    );
                }
                for (i, (id, name)) in q.data.choices.iter().enumerate() {
                    choices = choices.child(self.menu_row(
                        Action::SwitchQueue(i),
                        name.clone(),
                        None,
                        q.data.active.as_ref() == Some(id),
                        cx,
                    ));
                }
                if q.data.choices.is_empty() && q.data.series.is_none() {
                    choices = choices.child(quiet("No saved queues yet."));
                }
                return body.child(choices).child(self.menu_row(
                    Action::Queue,
                    "Manage queues".into(),
                    Some(0xe713),
                    false,
                    cx,
                ));
            }
        }
        let rows = q.visible_rows();
        let order = if self.shuffle {
            "shuffled"
        } else {
            "plays in order"
        };
        let message = if let Some(err) = &q.error {
            err.clone()
        } else if !mode && q.data.series.is_none() {
            "No queue. Switch to Queue to line up what plays next.".into()
        } else if !mode {
            let series = q.data.series.as_deref().unwrap_or_default();
            if let Some(n) = q.data.season.filter(|_| !q.data.music) {
                format!("{series} · Season {n} · {order}")
            } else {
                format!("{series} · {order}")
            }
        } else if q.data.active.is_none() {
            "Choose a queue. The current video keeps playing.".into()
        } else if rows.is_empty() {
            "Queue is empty.".into()
        } else if self.is_host && q.data.current.is_none() {
            "This video keeps playing. Next starts the queue from its first video.".into()
        } else {
            format!("{} videos · {order}", rows.len())
        };
        body = body.child(
            div()
                .text_color(rgb(MUTED))
                .px(px(4.))
                .line_height(px(18.))
                .when(rows.is_empty(), |d| d.mb(px(8.)))
                .child(message),
        );
        if !rows.is_empty() {
            let height = (rows.len() as f32 * 34.).min((layout.height - 338.).clamp(70., 240.));
            let list = gpui::uniform_list(
                "playback-queue",
                rows.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .map(|index| this.queue_row(index, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&q.scroll)
            .size_full();
            body = body.child(
                div()
                    .relative()
                    .flex_none()
                    .w_full()
                    .h(px(height))
                    .child(list)
                    .child(crate::scrollbar::slim(
                        "player-queue-scroll",
                        &q.scroll.0.borrow().base_handle,
                        self.theme,
                    )),
            );
            if self.is_host
                && let Some(i) = q.selected.filter(|&i| i < rows.len())
            {
                let mut actions = row().gap(px(8.)).flex_wrap().child(self.queue_button(
                    Action::PlayIndex(i),
                    "Play selected",
                    cx,
                ));
                if mode {
                    for (change, code) in [
                        (QueueChange::Earlier(i), 0xe70e),
                        (QueueChange::Later(i), 0xe70d),
                    ] {
                        actions = actions.child(
                            self.button(Action::EditQueue(change), cx)
                                .size(px(34.))
                                .rounded(px(8.))
                                .bg(rgba(0xffffff1a))
                                .child(icon(code, 11., rgb(INK).into())),
                        );
                    }
                    actions = actions.child(self.queue_button(
                        Action::EditQueue(QueueChange::Remove(i)),
                        "Remove",
                        cx,
                    ));
                } else {
                    actions = actions.child(self.queue_button(
                        Action::AddToQueue(i),
                        "Add to queue…",
                        cx,
                    ));
                }
                body = body.child(actions);
            }
        }
        if self.is_host && mode && q.data.active.is_some() {
            let mut actions = row().gap(px(8.)).flex_wrap();
            if let Some(first) = rows.iter().position(|r| r.available) {
                actions = actions.child(self.queue_button(
                    Action::PlayQueue(first),
                    "Play queue from start",
                    cx,
                ));
            }
            if !q.data.playing_in_queue {
                actions = actions.child(self.queue_button(
                    Action::EditQueue(QueueChange::AddPlaying),
                    "Add current video",
                    cx,
                ));
            }
            body = body.child(actions);
        }
        body
    }

    fn queue_row(&self, index: usize, cx: &Context<Self>) -> Stateful<Div> {
        let q = &self.queue;
        let item = &q.data.rows[index];
        let playing = q.data.current == Some(index);
        let badge = center().flex_none().w(px(24.)).text_color(rgb(MUTED));
        let badge = if playing {
            badge.child(icon(0xf5b0, 11., self.theme.accent))
        } else if item.done {
            badge.child(icon(0xe73e, 11., rgb(MUTED).into()))
        } else {
            badge.child(item.number.map(|n| n.to_string()).unwrap_or_default())
        };
        let duration = item.minutes.filter(|&n| n > 0).map(|n| {
            if n < 60 {
                format!("{n} min")
            } else {
                format!("{} h {:02}", n / 60, n % 60)
            }
        });
        self.button(Action::SelectRow(index), cx)
            .w_full()
            .h(px(34.))
            .pl(px(6.))
            .pr(px(12.))
            .gap(px(6.))
            .rounded(px(7.))
            .when(q.selected == Some(index), |d| {
                d.bg(self.theme.accent.opacity(0.16))
            })
            .when(!item.available && self.is_host, |d| d.opacity(0.55))
            .child(badge)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(item.title.clone()),
            )
            .when_some(duration, |d, s| {
                d.child(div().text_color(rgb(MUTED)).child(s))
            })
    }
}
