use super::*;
use picker::{Menu, NUMBERING, QUALITY, Stage, count};

pub(super) fn row() -> Div {
    div().flex().items_center().min_w_0()
}
pub(super) fn col() -> Div {
    div().flex().flex_col().min_w_0().min_h_0()
}
pub(super) fn control(
    id: impl Into<ElementId>,
    t: Theme,
    enabled: bool,
    primary: bool,
) -> Stateful<Div> {
    let d = row()
        .id(id)
        .h(px(38.))
        .gap(px(7.))
        .justify_center()
        .rounded(px(14.))
        .px(px(13.))
        .border_1()
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .border_color(transparent_black())
        .map(t.pebble(primary, enabled));
    if !enabled {
        return d.opacity(0.4);
    }
    d.tab_index(0)
        .cursor_pointer()
        .focus_visible(move |s| s.border_color(t.accent))
}

struct Hint(String, Theme);
impl Render for Hint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(520.))
            .rounded(px(10.))
            .shadow_md()
            .p(px(10.))
            .bg(self.1.elevated)
            .text_color(self.1.ink)
            .text_size(px(13.))
            .child(self.0.clone())
    }
}
fn hint(text: String, t: Theme) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |_, cx| cx.new(|_| Hint(text.clone(), t)).into()
}

impl Acquisition {
    pub(super) fn button(
        &self,
        id: &'static str,
        text: impl Into<String>,
        primary: bool,
        enabled: bool,
        cx: &Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let text = text.into();
        control(id, self.theme, enabled, primary)
            .aria_label(text.clone())
            .when(!text.is_empty(), |d| {
                d.child(div().min_w_0().truncate().child(text))
            })
            .when(enabled, |d| {
                d.on_click(cx.listener(move |s, _, w, cx| {
                    cx.stop_propagation();
                    action(s, w, cx)
                }))
            })
    }
    pub(super) fn muted(&self, text: impl Into<String>) -> Div {
        div()
            .text_size(px(12.5))
            .line_height(px(17.))
            .text_color(self.theme.muted)
            .child(text.into())
    }
    fn combo(&self, p: &Picker, which: Menu, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let (id, values, index) = match which {
            Menu::Provider => (
                "providers",
                p.plugins.iter().map(|p| p.name.clone()).collect::<Vec<_>>(),
                p.index,
            ),
            Menu::Quality => (
                "quality",
                QUALITY
                    .iter()
                    .map(|&q| {
                        if q == 0 {
                            "Any quality".into()
                        } else {
                            format!("{q}p")
                        }
                    })
                    .collect(),
                p.quality,
            ),
            Menu::Numbering => (
                "numbering",
                NUMBERING.iter().map(|s| s.to_string()).collect(),
                p.numbering,
            ),
        };
        let open = p.menu == Some(which);
        let button = control(id, t, true, false)
            .w_full()
            .rounded(px(10.))
            .justify_between()
            .child(
                div()
                    .truncate()
                    .flex_1()
                    .min_w_0()
                    .child(values[index].clone()),
            )
            .child(icon(0xe70d, 11., t.muted))
            .on_click(cx.listener(move |s, _, _, cx| {
                if let Some(p) = &mut s.picker {
                    p.menu = if open { None } else { Some(which) }
                }
                cx.stop_propagation();
                cx.notify();
            }));
        col().relative().flex_none().child(button).when(open, |d| {
            let list = col()
                .id(("options", which as usize))
                .w(px(235.))
                .max_h(px(200.))
                .overflow_y_scroll()
                .bg(t.elevated)
                .p(px(5.))
                .rounded(px(12.))
                .shadow_lg()
                .border_1()
                .border_color(t.line)
                .occlude()
                .on_mouse_down_out(cx.listener(|s, _, _, cx| {
                    if let Some(p) = &mut s.picker {
                        p.menu = None;
                    }
                    cx.notify();
                }))
                .children(values.into_iter().enumerate().map(|(i, value)| {
                    control((id, i), t, true, false)
                        .rounded(px(8.))
                        .justify_start()
                        .flex_none()
                        .when(i == index, |d| d.bg(t.accent_soft).text_color(t.accent))
                        .child(div().min_w_0().truncate().child(value))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(p) = &mut s.picker {
                                p.menu = None;
                                match which {
                                    Menu::Provider => {
                                        s.select_provider(i, cx);
                                        return;
                                    }
                                    Menu::Quality => p.quality = i,
                                    Menu::Numbering => p.numbering = i,
                                }
                                s.invalidate(false, cx);
                            }
                        }))
                }));
            d.child(deferred(anchored().snap_to_window().child(list)))
        })
    }

    fn result_row(&self, i: usize, cx: &Context<Self>) -> AnyElement {
        let Some(p) = &self.picker else {
            return div().into_any_element();
        };
        let Some(c) = p.choices.get(i) else {
            return div().into_any_element();
        };
        let t = self.theme;
        let titles = p.stage == Stage::Titles;
        let selected = p.selected.contains(&i);
        let code = c
            .episode
            .clone()
            .or_else(|| rank::episode_in_name(&c.title));
        let badge = if titles {
            row()
                .size(px(32.))
                .rounded(px(8.))
                .bg(t.elevated)
                .justify_center()
                .child(icon(0xe714, 15., t.accent))
        } else {
            row()
                .size(px(20.))
                .rounded_full()
                .justify_center()
                .border_1()
                .border_color(if selected { t.accent } else { t.muted })
                .when(selected, |d| {
                    d.bg(t.accent).child(icon(0xe73e, 12., t.accent_ink))
                })
        };
        row()
            .id(("release", i))
            .border_1()
            .border_color(transparent_black())
            .w_full()
            .h(px(70.))
            .gap(px(11.))
            .px(px(10.))
            .rounded(px(10.))
            .aria_label(c.title.clone())
            .cursor_pointer()
            .hover(move |d| d.bg(t.hover))
            .active(|d| d.opacity(0.8))
            .when(selected, |d| d.bg(t.accent_soft))
            .when(!titles && !c.matches && !c.assignable, |d| d.opacity(0.65))
            .when(p.cursor == i, |d| d.border_color(t.line))
            .child(badge.flex_none())
            .child(
                col()
                    .flex_1()
                    .gap(px(2.))
                    .child(
                        div()
                            .line_clamp(2)
                            .text_size(px(13.5))
                            .line_height(px(17.))
                            .when(titles, |d| d.font_weight(FontWeight::SEMIBOLD))
                            .child(c.title.clone()),
                    )
                    .when_some(c.detail.clone(), |d, detail| {
                        d.child(self.muted(detail).truncate())
                    }),
            )
            .when_some(code.filter(|_| !titles), |d, code| {
                d.child(
                    div()
                        .flex_none()
                        .px(px(7.))
                        .py(px(3.))
                        .max_w(px(82.))
                        .truncate()
                        .rounded(px(9.))
                        .text_size(px(11.5))
                        .border_1()
                        .border_color(t.line)
                        .when(c.episode.is_some(), |d| {
                            d.bg(t.elevated).text_color(t.accent)
                        })
                        .child(code),
                )
            })
            .tooltip(hint(
                format!("{}\n{}", c.title, c.detail.as_deref().unwrap_or("")),
                t,
            ))
            .on_click(cx.listener(move |s, _, w, cx| {
                w.focus(&s.focus, cx);
                s.choose(i, cx)
            }))
            .into_any_element()
    }

    fn results(&self, p: &Picker, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let n = p.choices.len();
        let picks = p.picks().len();
        let matches = p.choices.iter().filter(|x| x.matches).count();
        let title = match p.stage {
            Stage::Titles => format!("Titles on {} · {n}", p.plugin().name),
            Stage::Releases => {
                let mut title = p
                    .picked
                    .as_ref()
                    .map(|s| format!("Releases for {s}"))
                    .unwrap_or_else(|| "Releases".into());
                title += &format!(" · {n}");
                if matches > 0 {
                    title += &format!(" · {matches} requested")
                }
                title
            }
            _ => "Results".into(),
        };
        let mut area = col()
            .flex_1()
            .rounded(px(12.))
            .border_1()
            .border_color(t.line)
            .overflow_hidden();
        if n > 0 {
            let list = uniform_list(
                "acquire-results",
                n,
                cx.processor(|s, range: std::ops::Range<usize>, _, cx| {
                    range.map(|i| s.result_row(i, cx)).collect()
                }),
            )
            .track_scroll(&p.scroll)
            .size_full();
            area = area.child(list);
        } else {
            let name = &p.plugin().name;
            let (primary, detail) = match p.stage {
                _ if !p.plugin().interactive => (
                    format!("{name} gets the video for you"),
                    "It doesn't list releases first. Choose Acquire to send it the request.",
                ),
                Stage::Search | Stage::Loading => (format!("Looking on {name}…"), ""),
                Stage::Debounce => ("Updating releases…".into(), ""),
                Stage::Failed => (
                    format!("Couldn't get results from {name}"),
                    "Try again, choose another provider or check its settings.",
                ),
                Stage::Titles => (
                    "No matching titles".into(),
                    "Try a shorter or different search title.",
                ),
                Stage::Releases => (
                    "No releases to show".into(),
                    "Try another quality, filter or provider.",
                ),
                _ => (
                    format!("Find {} on {name}", p.request.title),
                    "Search to list the provider's matching titles.",
                ),
            };
            area = area.child(
                col()
                    .id("acq-empty")
                    .size_full()
                    .overflow_y_scroll()
                    .p(px(15.))
                    .items_center()
                    .justify_center()
                    .gap(px(9.))
                    .text_center()
                    .child(icon(0xe8ed, 24., t.accent))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(15.))
                            .child(primary),
                    )
                    .child(self.muted(detail).max_w(px(340.)))
                    .when(
                        p.plugin().interactive
                            && p.stage == Stage::Idle
                            && !self.value(1, cx).is_empty(),
                        |d| {
                            d.child(self.button(
                                "saved-page",
                                "Show releases from the saved page",
                                false,
                                true,
                                cx,
                                |s, _, cx| s.browse(true, false, false, cx),
                            ))
                        },
                    ),
            );
        }
        let (_, status) = p.state();
        col()
            .flex_1()
            .gap(px(8.))
            .child(
                row()
                    .flex_none()
                    .h(px(32.))
                    .gap(px(5.))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .min_w_0()
                            .font_weight(FontWeight::SEMIBOLD)
                            .id("acquisition-heading")
                            .tooltip(hint(title.clone(), t))
                            .child(title),
                    )
                    .when(p.stage == Stage::Releases && picks > 0, |d| {
                        d.child(
                            self.button(
                                "select-matches",
                                if p.request.scope == "movie" {
                                    "Select best match".into()
                                } else {
                                    format!("Select best matches · {picks}")
                                },
                                false,
                                true,
                                cx,
                                |s, _, cx| {
                                    if let Some(p) = &mut s.picker {
                                        p.selected = p.picks();
                                        cx.notify()
                                    }
                                },
                            )
                            .h(px(32.))
                            .bg(t.accent_soft)
                            .text_color(t.accent)
                            .child(icon(0xe73e, 12., t.accent)),
                        )
                    }),
            )
            .child(area)
            .child(
                self.muted(status.clone())
                    .id("acq-status")
                    .flex_none()
                    .line_clamp(2)
                    .when(p.stage == Stage::Failed, |d| d.text_color(t.danger))
                    .tooltip(hint(status, t)),
            )
    }

    fn picker_view(&self, p: &Picker, window: &Window, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let r = &p.request;
        let (enabled, _) = p.state();
        let movie = r.scope == "movie";
        let summary = if movie {
            r.year
                .map(|y| format!("Film · {y}"))
                .unwrap_or_else(|| "Film".into())
        } else if p.setup {
            format!("Season {:02}", r.season.unwrap_or_default())
        } else {
            let missing = r.episodes.iter().filter(|e| !e.upcoming).count();
            let upcoming = r.episodes.len() - missing;
            let mut s = count(missing, "missing episode");
            if upcoming > 0 {
                s += &format!(" · {upcoming} upcoming, skipped")
            }
            s
        };
        let short = window.viewport_size().width < px(755.);
        let label = |text: &'static str| {
            div()
                .mt(px(10.))
                .text_color(t.muted)
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(text)
        };
        let sidebar = col()
            .id("acquisition-options")
            .flex_none()
            .w(px(if short { 190. } else { 250. }))
            .border_l_1()
            .border_color(t.line)
            .pl(px(if short { 12. } else { 20. }))
            .pr(px(4.))
            .gap(px(6.))
            .overflow_y_scroll()
            .child(label("QUALITY").mt_0())
            .child(self.combo(p, Menu::Quality, cx))
            .child(label("RELEASE FILTER"))
            .child(div().flex_none().w_full().child(self.inputs[2].clone()))
            .child(
                self.button(
                    "release-template",
                    "Use selected release",
                    false,
                    p.template().is_some(),
                    cx,
                    |s, _, cx| {
                        if let Some(template) = s.picker.as_ref().and_then(Picker::template) {
                            s.set_input(2, template.to_owned(), cx);
                            s.invalidate(false, cx)
                        }
                    },
                )
                .h(px(30.))
                .flex_none()
                .bg(transparent_black())
                .text_color(t.accent),
            )
            .child(
                self.muted("Write <<variable>> where release names change, such as the episode."),
            )
            .when(!movie, |d| {
                d.child(label("EPISODE NUMBERING"))
                    .child(self.combo(p, Menu::Numbering, cx))
                    .when(p.numbering == 2, |d| {
                        d.child(self.muted("Offset added to each episode number"))
                            .child(div().flex_none().w_full().child(self.inputs[3].clone()))
                    })
            })
            .child(label("PROVIDER PAGE"))
            .child(div().flex_none().w_full().child(self.inputs[1].clone()))
            .child(self.muted("Optional. A show page or search address on the provider."));
        let action = if p.setup {
            "Use for auto-download".into()
        } else if !p.plugin().interactive {
            format!("Acquire with {}", p.plugin().name)
        } else if p.selected.is_empty() {
            "Download".into()
        } else {
            format!("Download {}", count(p.selected.len(), "release"))
        };
        let path = r.target_directory.display().to_string();
        let info = if p.setup {
            self.muted("New episodes are found with these options. Nothing downloads during setup.")
                .line_clamp(2)
        } else {
            div().child(
                row()
                    .id("remember")
                    .w_full()
                    .tab_index(0)
                    .rounded(px(9.))
                    .border_1()
                    .border_color(transparent_black())
                    .focus_visible(move |d| d.border_color(t.accent))
                    .gap(px(8.))
                    .cursor_pointer()
                    .child(
                        row()
                            .size(px(17.))
                            .flex_none()
                            .rounded(px(5.))
                            .justify_center()
                            .border_1()
                            .border_color(t.muted)
                            .when(p.remember, |d| {
                                d.bg(t.accent).child(icon(0xe73e, 11., t.accent_ink))
                            }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(format!("Remember these options for {}", r.title)),
                    )
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some(p) = &mut s.picker {
                            p.remember = !p.remember;
                            cx.notify()
                        }
                    })),
            )
        };
        col()
            .flex_1()
            .gap(px(13.))
            .child(
                row()
                    .gap(px(12.))
                    .flex_none()
                    .child(self.muted(summary).truncate())
                    .child(
                        row()
                            .id("acquire-folder")
                            .flex_1()
                            .justify_end()
                            .gap(px(6.))
                            .child(icon(0xe8b7, 12., t.muted))
                            .child(self.muted(path.clone()).min_w_0().truncate())
                            .tooltip(hint(path, t)),
                    ),
            )
            .child(
                row()
                    .flex_none()
                    .gap(px(9.))
                    .child(
                        self.combo(p, Menu::Provider, cx)
                            .w(px(if short { 130. } else { 160. })),
                    )
                    .child(div().flex_1().min_w_0().child(self.inputs[0].clone()))
                    .child(
                        self.button(
                            "acquire-search",
                            "Search",
                            false,
                            p.plugin().interactive,
                            cx,
                            |s, _, cx| s.browse(false, false, false, cx),
                        )
                        .child(icon(0xe721, 13., t.ink)),
                    )
                    .child(
                        self.button(
                            "provider-settings",
                            "",
                            false,
                            p.plugin().schema.is_some(),
                            cx,
                            |s, _, cx| s.configure(cx),
                        )
                        .px_0()
                        .w(px(38.))
                        .child(icon(0xe713, 17., t.muted))
                        .aria_label("Provider settings"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap(px(if short { 12. } else { 22. }))
                    .child(self.results(p, cx))
                    .child(sidebar),
            )
            .child(
                row()
                    .gap(px(8.))
                    .flex_none()
                    .child(info.flex_1())
                    .child(self.button("cancel", "Cancel", false, true, cx, |s, _, cx| s.close(cx)))
                    .child(
                        self.button("acquire", action, true, enabled, cx, |s, _, cx| {
                            s.confirm(cx)
                        })
                        .min_w(px(145.))
                        .max_w(px(255.)),
                    ),
            )
    }
}

impl Acquisition {
    fn prompt(&self, dialog: &Dialog, cx: &Context<Self>) -> (String, Div) {
        let t = self.theme;
        let container = col().gap(px(14.));
        let cancel = || self.button("dismiss", "Cancel", false, true, cx, |s, _, cx| s.close(cx));
        match dialog {
            Dialog::Loading => (
                "Acquire".into(),
                container
                    .child(self.muted("Preparing request…"))
                    .child(cancel()),
            ),
            Dialog::Error(message) => (
                "Acquisition".into(),
                container
                    .child(div().text_color(t.danger).child(message.clone()))
                    .child(cancel()),
            ),
            Dialog::Menu(key) | Dialog::Stop(key) => {
                let title = self
                    .shows
                    .iter()
                    .find(|s| &s.key == key)
                    .map(|s| s.title.clone())
                    .unwrap_or_default();
                let key = key.clone();
                if matches!(dialog, Dialog::Stop(_)) {
                    return ("Stop auto-downloading?".into(),container.child(self.muted(format!("BlackPearl stops looking for new episodes of {title}. Files already downloaded stay where they are.")))
                        .child(row().gap(px(8.)).justify_end().child(cancel()).child(self.button("stop","Stop auto-downloading",true,true,cx,move|s,_,cx|s.stop_show(&key,cx)))));
                }
                let change = key.clone();
                (
                    title,
                    container
                        .child(self.button(
                            "change",
                            "Change download source…",
                            false,
                            true,
                            cx,
                            move |s, w, cx| s.change_source(change.clone(), w, cx),
                        ))
                        .child(self.button(
                            "settings",
                            "Open Downloads settings",
                            false,
                            true,
                            cx,
                            |s, _, cx| {
                                s.close(cx);
                                cx.emit(AcquisitionEvent::OpenDownloads)
                            },
                        ))
                        .child(
                            self.button(
                                "stop-show",
                                "Stop auto-downloading",
                                false,
                                true,
                                cx,
                                move |s, w, cx| s.open(Dialog::Stop(key.clone()), w, cx),
                            )
                            .text_color(t.danger),
                        ),
                )
            }
            Dialog::Backlog => {
                let season = self
                    .picker
                    .as_ref()
                    .and_then(|p| p.request.season)
                    .unwrap_or_default();
                ("Get the episodes that are already out?".into(),container.child(self.muted(format!("BlackPearl can also look for the episodes of Season {season} that aired before today. Either way it asks before downloading anything.")))
                    .child(row().justify_end().gap(px(8.))
                        .child(self.button("new-only","Only new episodes",false,true,cx,|s,_,cx|s.save_show(false,cx)))
                        .child(self.button("backlog","Get them too",true,true,cx,|s,_,cx|s.save_show(true,cx)))))
            }
            Dialog::Ready(refs) => {
                let pending = self.pending(refs);
                let start = pending
                    .iter()
                    .map(|(_, e)| e.start_at)
                    .max()
                    .unwrap_or_default();
                let footer = if start > 0 && self.settings.enabled && self.settings.countdown {
                    let time = chrono::DateTime::from_timestamp_millis(start)
                        .map(|d| d.with_timezone(&chrono::Local).format("%H:%M").to_string())
                        .unwrap_or_default();
                    format!("Downloads at {time} unless you skip it. Review pauses the countdown.")
                } else {
                    "Nothing downloads until you choose Download.".into()
                };
                let (skip, review, download) = (refs.clone(), refs.clone(), refs.clone());
                (
                    format!("{} ready to download", count(pending.len(), "new episode")),
                    container
                        .child(
                            col()
                                .id("new-releases")
                                .max_h(px(240.))
                                .overflow_y_scroll()
                                .gap(px(8.))
                                .children(pending.into_iter().map(|(s, e)| {
                                    col()
                                        .flex_none()
                                        .child(
                                            div().font_weight(FontWeight::SEMIBOLD).child(format!(
                                                "{} {}",
                                                s.title,
                                                e.code()
                                            )),
                                        )
                                        .children(
                                            e.releases
                                                .iter()
                                                .flatten()
                                                .map(|r| self.muted(r.title.clone())),
                                        )
                                })),
                        )
                        .child(self.muted(footer))
                        .child(
                            row()
                                .justify_end()
                                .gap(px(8.))
                                .child(self.button(
                                    "skip",
                                    "Skip",
                                    false,
                                    !self.acting,
                                    cx,
                                    move |s, _, cx| {
                                        s.act(Action::Skip, skip.clone(), cx);
                                        s.close(cx)
                                    },
                                ))
                                .child(self.button(
                                    "review",
                                    "Review",
                                    false,
                                    !self.acting,
                                    cx,
                                    move |s, _, cx| {
                                        s.act(Action::Pause, review.clone(), cx);
                                        s.close(cx);
                                        cx.emit(AcquisitionEvent::OpenDownloads)
                                    },
                                ))
                                .child(self.button(
                                    "download",
                                    "Download",
                                    true,
                                    !self.acting,
                                    cx,
                                    move |s, _, cx| {
                                        s.act(Action::Approve, download.clone(), cx);
                                        s.close(cx)
                                    },
                                )),
                        ),
                )
            }
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            self.back(cx);
            cx.stop_propagation();
            return;
        }
        if self.config.is_some() || self.dialog.is_some() {
            return;
        }
        let Some(p) = &mut self.picker else { return };
        if p.choices.is_empty() || p.menu.is_some() {
            return;
        }
        if matches!(key, "up" | "down") {
            let index = if !self.focus.is_focused(window) {
                0
            } else if key == "up" {
                p.cursor.saturating_sub(1)
            } else {
                (p.cursor + 1).min(p.choices.len() - 1)
            };
            p.cursor = index;
            p.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
            window.focus(&self.focus, cx);
            cx.stop_propagation();
            cx.notify();
        } else if matches!(key, "enter" | "space") && self.focus.is_focused(window) {
            let i = p.cursor;
            self.choose(i, cx);
            cx.stop_propagation();
        }
    }
}

impl Render for Acquisition {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        // A notification can appear without a preceding click. Keep keyboard
        // input on the dialog, including Escape, instead of the covered page.
        if (self.dialog.is_some() || self.config.is_some())
            && !self.focus.contains_focused(window, cx)
        {
            self.focus.focus(window, cx);
        }
        let (title, content, width, height) = if let Some(config) = &self.config {
            (
                config.title.clone(),
                self.configure_view(config, cx),
                580.,
                Some(590.),
            )
        } else if let Some(dialog) = &self.dialog {
            let (title, content) = self.prompt(dialog, cx);
            (title, content, 600., None)
        } else if let Some(p) = &self.picker {
            let title = if p.setup {
                format!("Auto-download · {}", p.request.title)
            } else {
                format!("Acquire · {}", p.request.name)
            };
            (title, self.picker_view(p, window, cx), 880., Some(640.))
        } else {
            return div();
        };
        let header = row()
            .justify_between()
            .gap(px(10.))
            .flex_none()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .line_clamp(2)
                    .font_family(DISPLAY_FONT)
                    .text_size(px(24.))
                    .line_height(px(32.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .id("acquire-heading")
                    .tooltip(hint(title.clone(), t))
                    .child(title),
            )
            .child(
                self.button("acquire-close", "", false, true, cx, |s, _, cx| {
                    s.back(cx);
                })
                .aria_label("Close")
                .size(px(32.))
                .px_0()
                .bg(transparent_black())
                .child(icon(0xe711, 15., t.muted)),
            );
        let card = col()
            .relative()
            .w(px(width))
            .max_w_full()
            .max_h_full()
            .when_some(height, |d, h| d.h(px(h)))
            .rounded(px(18.))
            .p(px(21.))
            .gap(px(13.))
            .bg(t.surface)
            .border_1()
            .border_color(t.line)
            .shadow_xl()
            .text_color(t.ink)
            .text_size(px(14.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(content);
        div()
            .absolute()
            .inset_0()
            .size_full()
            .p(px(12.))
            .occlude()
            .bg(rgba(0x00000080))
            .flex()
            .items_center()
            .justify_center()
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, _, _, cx| {
                    s.back(cx);
                    cx.stop_propagation()
                }),
            )
            .child(card)
    }
}
