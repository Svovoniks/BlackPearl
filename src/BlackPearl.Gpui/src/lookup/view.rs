use super::*;
use gpui::{Anchor, Bounds, Pixels, anchored, deferred, point};
use std::{cell::Cell, rc::Rc, time::Instant};

pub(super) struct Menu {
    target: Bounds<Pixels>,
    options: Vec<(String, Action)>,
    cursor: usize,
    scroll: ScrollHandle,
    prefix: String,
    last_key: Instant,
}
use crate::theme::{DISPLAY_FONT, icon};
use gpui::{
    ClickEvent, Div, FontWeight, KeyDownEvent, MouseButton, ObjectFit, SharedString, div, img, px,
    rgba,
};

#[derive(Clone, Copy)]
enum Action {
    Cancel,
    Accept,
    Back,
    Search,
    Filter(usize),
    Category(&'static str),
    Season(i32),
    Follow,
    Seen,
    Watched(i32),
    Language(usize),
}

impl Lookup {
    fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending == Pending::Save && !matches!(action, Action::Cancel) {
            return;
        }
        self.menu = None;
        match action {
            Action::Cancel => self.close(cx),
            Action::Accept => self.accept(cx),
            Action::Search => self.search(false, cx),
            Action::Back => {
                self.stop.cancel();
                self.stop = Stop::default();
                self.pending = Pending::Idle;
                self.error = false;
                self.status.clear();
                if self.page == Page::Configure {
                    self.page = Page::Add;
                    self.add = None;
                    self.choices
                        .iter_mut()
                        .filter(|c| c.preview.is_none())
                        .for_each(|c| {
                            c.attempted = false;
                            c.loading = false;
                        });
                    self.filter(self.filters, cx);
                } else {
                    self.page = Page::Find;
                    self.clear();
                }
                self.input.update(cx, |i, cx| i.focus(window, cx));
            }
            Action::Filter(n) => self.filter(n, cx),
            Action::Language(n) => {
                self.language = n;
                self.search(false, cx);
            }
            Action::Season(_) | Action::Follow => {
                let (tracked, follow) = if let Some(edit) = &mut self.editing {
                    (&mut edit.seasons, &mut edit.add_new_seasons)
                } else if let Some(add) = &mut self.add {
                    (&mut add.tracked, &mut add.follow)
                } else {
                    return;
                };
                if let Action::Season(n) = action {
                    if !tracked.remove(&n) {
                        tracked.insert(n);
                    }
                } else {
                    *follow = !*follow;
                }
            }
            action => {
                if let Some(add) = self.add.as_mut() {
                    match action {
                        Action::Category(kind) => add.category = kind,
                        Action::Seen => add.seen = !add.seen,
                        Action::Watched(n) => add.watched = n,
                        _ => {}
                    }
                }
            }
        }
        cx.notify();
    }
    pub(super) fn choose(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.take()
            && let Some((_, action)) = menu.options.get(menu.cursor)
        {
            match *action {
                Action::Language(index) => {
                    self.language = index;
                    self.search(false, cx);
                }
                Action::Watched(season) => {
                    if let Some(add) = self.add.as_mut() {
                        add.watched = season;
                    }
                }
                _ => {}
            }
        }
        cx.notify();
    }
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        match key {
            "escape" => self.escape(cx),
            _ if self.pending == Pending::Save => {}
            "tab" => {
                self.menu = None;
                if event.keystroke.modifiers.shift {
                    window.focus_prev(cx)
                } else {
                    window.focus_next(cx)
                }
                if !self.focus.contains_focused(window, cx) {
                    self.focus.focus(window, cx);
                }
                cx.notify();
            }
            "enter" | "space" if self.menu.is_some() => self.choose(cx),
            _ if self.menu.is_some() => {
                let menu = self.menu.as_mut().unwrap();
                let last = menu.options.len().saturating_sub(1);
                match key {
                    "up" => menu.cursor = menu.cursor.saturating_sub(1),
                    "down" => menu.cursor = (menu.cursor + 1).min(last),
                    "home" => menu.cursor = 0,
                    "end" => menu.cursor = last,
                    _ if key.chars().count() == 1 => {
                        if menu.last_key.elapsed() > Duration::from_secs(1) {
                            menu.prefix.clear();
                        }
                        menu.last_key = Instant::now();
                        menu.prefix.push_str(&key.to_lowercase());
                        if let Some(i) = menu
                            .options
                            .iter()
                            .position(|(label, _)| label.to_lowercase().starts_with(&menu.prefix))
                        {
                            menu.cursor = i;
                        }
                    }
                    _ => {}
                }
                menu.scroll.scroll_to_item(menu.cursor);
                cx.notify();
            }
            "up" | "down" if matches!(self.page, Page::Add | Page::Fix | Page::Subtitles) => {
                let visible = self.visible();
                let selected = self
                    .selected
                    .and_then(|n| visible.iter().position(|&i| i == n));
                let next = selected.map_or(0, |i| {
                    if key == "up" {
                        i.saturating_sub(1)
                    } else {
                        (i + 1).min(visible.len().saturating_sub(1))
                    }
                });
                if let Some(&index) = visible.get(next) {
                    self.select(index, cx);
                    self.scroll.scroll_to_item(next);
                    self.focus.focus(window, cx);
                }
            }
            "enter" if self.focus.is_focused(window) => self.accept(cx),
            _ => return,
        }
        cx.stop_propagation();
        window.prevent_default();
    }
    fn button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<String>,
        action: Action,
        primary: bool,
        enabled: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let p = self.theme;
        let id: SharedString = id.into();
        let enabled =
            enabled && (self.pending != Pending::Save || matches!(action, Action::Cancel));
        div()
            .id(id)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .h(px(38.))
            .px(px(15.))
            .border_1()
            .border_color(gpui::transparent_black())
            .text_size(px(13.))
            .map(p.pebble(primary, enabled))
            // Keep neighboring chips in place when the selection changes.
            .when(matches!(action, Action::Season(_)), |b| {
                b.font_weight(FontWeight::SEMIBOLD)
                    .when(!primary, |b| b.text_color(p.muted))
            })
            .when(enabled, |b| {
                b.cursor_pointer()
                    .focusable()
                    .tab_index(0)
                    .focus_visible(move |b| b.border_color(p.accent))
                    .on_click(cx.listener(move |this, _, window, cx| this.act(action, window, cx)))
            })
            .when(!enabled, |b| b.opacity(0.45))
            .when(matches!(action, Action::Search), |b| {
                b.child(icon(0xe721, 14., if primary { p.accent } else { p.ink }))
            })
            .when(
                matches!(action, Action::Accept) && self.page == Page::Subtitles,
                |b| {
                    b.min_w(px(170.)).child(if cfg!(windows) {
                        icon(0xe896, 14., p.accent)
                    } else {
                        div().child("↓")
                    })
                },
            )
            .child(label.into())
    }
    fn segment(
        &self,
        label: &'static str,
        selected: bool,
        action: Action,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let p = self.theme;
        div()
            .id(label)
            .flex_none()
            .px(px(9.))
            .h(px(34.))
            .flex()
            .items_center()
            .justify_center()
            .border_b_2()
            .border_color(if selected { p.accent } else { p.surface })
            .text_size(px(13.))
            .font_weight(if selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(if selected { p.accent } else { p.muted })
            .cursor_pointer()
            .hover(move |el| el.text_color(p.ink).bg(p.hover))
            .focusable()
            .tab_index(0)
            .focus_visible(move |el| el.bg(p.accent_soft))
            .on_click(cx.listener(move |this, _, window, cx| this.act(action, window, cx)))
            .child(label)
    }
    fn check(
        &self,
        label: &'static str,
        checked: bool,
        action: Action,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let p = self.theme;
        div()
            .id(label)
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.))
            .py(px(5.))
            .text_size(px(14.))
            .cursor_pointer()
            .hover(move |el| el.text_color(p.accent))
            .focusable()
            .tab_index(0)
            .focus_visible(move |el| el.bg(p.accent_soft))
            .on_click(cx.listener(move |this, _, window, cx| this.act(action, window, cx)))
            .child(
                div()
                    .flex_none()
                    .size(px(18.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(if checked { p.accent } else { p.muted })
                    .when(checked, |el| {
                        el.flex()
                            .items_center()
                            .justify_center()
                            .bg(p.accent)
                            .text_color(p.accent_ink)
                            .text_size(px(14.))
                            .child("✓")
                    }),
            )
            .child(label)
    }
    fn poster(&self, path: Option<&PathBuf>, width: f32) -> Div {
        div()
            .w(px(width))
            .h(px(width * 1.5))
            .flex_none()
            .rounded(px(if width > 60. { 10. } else { 6. }))
            .overflow_hidden()
            .bg(self.theme.elevated)
            .when_some(path, |frame, path| {
                frame.child(img(path.clone()).size_full().object_fit(ObjectFit::Cover))
            })
    }
    fn muted(&self, text: impl Into<String>) -> Div {
        div()
            .text_size(px(12.5))
            .line_height(px(18.))
            .text_color(self.theme.muted)
            .child(text.into())
    }
    fn row(&self, n: usize, cx: &Context<Self>) -> impl IntoElement {
        let p = self.theme;
        let selected = self.selected == Some(n);
        let base = div()
            .id(("lookup-row", n))
            .w_full()
            .flex_none()
            .flex()
            .gap(px(12.))
            .px(px(9.))
            .py(px(7.))
            .rounded(px(9.))
            .border_1()
            .border_color(if selected { p.accent } else { p.surface })
            .cursor_pointer()
            .when(selected, |r| r.bg(p.accent_soft))
            .when(!selected, |r| r.hover(move |r| r.bg(p.hover)))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.select(n, cx);
                this.focus.focus(window, cx);
                if event.click_count() == 2 {
                    this.accept(cx)
                }
            }));
        if self.page == Page::Subtitles {
            let sub = &self.rows[n];
            let tag = div()
                .flex_none()
                .flex()
                .justify_center()
                .min_w(px(76.))
                .max_w(px(132.))
                .px(px(9.))
                .py(px(3.))
                .rounded(px(10.))
                .bg(if sub.matches {
                    p.accent_soft
                } else {
                    p.elevated
                })
                .text_color(if sub.matches { p.accent } else { p.muted })
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .child(div().truncate().child(subs::language_name(&sub.variant)));
            return base.items_start().child(tag).child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .line_height(px(19.))
                            .truncate()
                            .child(sub.release.clone()),
                    )
                    .child(self.muted(sub.detail.clone())),
            );
        }
        let row = &self.choices[n];
        let fix = self.page == Page::Fix;
        let description = row.title.description(fix);
        let badge = if row.existing.is_some() {
            Some("In library")
        } else if !row.title.tv && providers::upcoming(row.title.date.as_deref()) {
            Some("Upcoming")
        } else {
            None
        };
        base.items_center()
            .when(!fix, |r| r.child(self.poster(row.preview.as_ref(), 44.)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(if fix { 16. } else { 15. }))
                            .line_height(px(21.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(!fix, |el| el.truncate())
                            .child(row.title.name.clone()),
                    )
                    .child(self.muted(description))
                    .when(row.evidence, |r| {
                        r.child(
                            self.muted("Already identified in another local release")
                                .text_color(p.accent),
                        )
                    }),
            )
            .when_some(badge, |r, label| {
                r.child(
                    div()
                        .flex_none()
                        .rounded(px(8.))
                        .px(px(8.))
                        .py(px(2.))
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .bg(p.accent_soft)
                        .text_color(p.accent)
                        .child(label),
                )
            })
    }
    fn preview_area(&self) -> Div {
        let selected = self.selected.and_then(|n| self.choices.get(n));
        let caption = match selected {
            None => "Select a title to preview its poster.".into(),
            Some(c) if c.title.poster.is_none() => "No poster available.".into(),
            Some(c) if c.preview.is_some() => c.title.description(true),
            Some(c) if c.attempted => "Poster unavailable. You can still choose this title.".into(),
            _ => "Loading poster…".into(),
        };
        div()
            .w(px(150.))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(self.poster(selected.and_then(|c| c.preview.as_ref()), 130.))
            .child(self.muted(caption))
    }
    fn picker(
        &self,
        id: &'static str,
        width: f32,
        options: Vec<(String, Action)>,
        selected: usize,
        cx: &Context<Self>,
    ) -> Div {
        let p = self.theme;
        let name = options
            .get(selected)
            .map(|l| l.0.clone())
            .unwrap_or_else(|| "Subtitle language".into());
        let target = Rc::new(Cell::new(Bounds::default()));
        let measured = target.clone();
        let enabled = !options.is_empty() && self.pending != Pending::Save;
        let open = self.menu.is_some();
        let button = div()
            .id(id)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .h(px(40.))
            .w_full()
            .min_w_0()
            .rounded(px(9.))
            .border_1()
            .border_color(if open { p.accent } else { p.line })
            .px(px(12.))
            .bg(p.elevated)
            .when(enabled, |b| {
                b.hover(move |el| el.bg(p.hover))
                    .cursor_pointer()
                    .focusable()
                    .tab_index(0)
                    .focus_visible(move |el| el.border_color(p.accent))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if !open {
                            let scroll = ScrollHandle::new();
                            scroll.scroll_to_item(selected);
                            this.menu = Some(Menu {
                                target: target.get(),
                                options: options.clone(),
                                cursor: selected,
                                scroll,
                                prefix: String::new(),
                                last_key: Instant::now(),
                            });
                            this.focus.focus(window, cx);
                        } else {
                            this.menu = None;
                        }
                        cx.notify();
                    }))
            })
            .when(!enabled, |el| el.opacity(0.5))
            .child(div().min_w_0().truncate().child(name))
            .child(icon(0xe70d, 13., p.muted));
        div()
            .w(px(width))
            .min_w(px(95.))
            .flex_none()
            .on_children_prepainted(move |children, _, _| {
                if let Some(b) = children.first() {
                    measured.set(*b);
                }
            })
            .child(button)
    }
    fn popup(&self, menu: &Menu, window: &Window, cx: &Context<Self>) -> impl IntoElement + use<> {
        let p = self.theme;
        let menu_box =
            div()
                .w(menu.target.size.width)
                .max_h((window.viewport_size().height - px(50.)).clamp(px(50.), px(280.)))
                .id("lookup-options")
                .overflow_y_scroll()
                .track_scroll(&menu.scroll)
                .bg(p.elevated)
                .border_1()
                .border_color(p.line)
                .rounded(px(10.))
                .shadow_lg()
                .p(px(5.))
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.menu = None;
                    cx.notify();
                }))
                .children(
                    menu.options
                        .iter()
                        .enumerate()
                        .map(|(index, (label, action))| {
                            let action = *action;
                            div()
                                .id(("lookup-option", index))
                                .px(px(10.))
                                .py(px(7.))
                                .rounded(px(6.))
                                .cursor_pointer()
                                .truncate()
                                .when(index == menu.cursor, |el| {
                                    el.bg(p.accent_soft).text_color(p.accent)
                                })
                                .hover(move |el| el.bg(p.hover))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.act(action, window, cx)
                                }))
                                .child(label.clone())
                        }),
                );
        deferred(
            anchored()
                .attach(menu.target, Anchor::BottomLeft)
                .offset(point(px(0.), px(4.)))
                .child(menu_box),
        )
        .with_priority(2)
    }
    fn footer(&self, hint: String, action: &'static str, enabled: bool, cx: &Context<Self>) -> Div {
        let back = self.page == Page::Configure;
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .flex_none()
            .mt(px(4.))
            .child(
                self.muted(hint)
                    .flex_1()
                    .min_w_0()
                    .when(self.error, |e| e.text_color(self.theme.danger)),
            )
            .when(self.page == Page::Fix, |el| {
                el.child(self.button("back", "Back", Action::Back, false, true, cx))
            })
            .child(self.button(
                "cancel",
                if back { "Back" } else { "Cancel" },
                if back { Action::Back } else { Action::Cancel },
                false,
                true,
                cx,
            ))
            .child(self.button(
                "continue",
                action,
                Action::Accept,
                true,
                enabled && self.pending == Pending::Idle,
                cx,
            ))
    }
    fn results(&self, cx: &Context<Self>) -> Div {
        let p = self.theme;
        let add = self.page == Page::Add;
        let fix = self.page == Page::Fix;
        let subs = self.page == Page::Subtitles;
        let search = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .flex_none()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(self.pending == Pending::Save, |el| el.opacity(0.55))
                    .child(self.input.clone()),
            )
            .when(add, |r| {
                r.child(
                    div().flex().flex_none().items_center().children(
                        ["Any", "Movie", "Show", "Anime"]
                            .into_iter()
                            .enumerate()
                            .map(|(n, label)| {
                                self.segment(label, n == self.filters, Action::Filter(n), cx)
                            }),
                    ),
                )
            })
            .when(subs, |r| {
                r.child(
                    self.picker(
                        "subtitle-language",
                        250.,
                        self.languages
                            .iter()
                            .enumerate()
                            .map(|(index, (label, _))| (label.clone(), Action::Language(index)))
                            .collect(),
                        self.language,
                        cx,
                    ),
                )
                .child(self.button(
                    "search",
                    "Search",
                    Action::Search,
                    false,
                    self.subtitle.is_some(),
                    cx,
                ))
            });
        let visible = self.visible();
        let list = div()
            .id("lookup-results")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .when(!add, |l| {
                l.p(px(4.)).border_1().border_color(p.line).rounded(px(10.))
            })
            .children(visible.iter().map(|&n| self.row(n, cx)));
        let open = self
            .selected
            .and_then(|i| self.choices.get(i))
            .is_some_and(|c| c.existing.is_some());
        let title = if subs {
            "Download and use"
        } else if fix {
            "Use this match"
        } else if open {
            "Open"
        } else {
            "Continue"
        };
        let hint = if add {
            "Can't find it? Try its original title or the year.".into()
        } else if subs && !self.rows.is_empty() {
            self.status.clone()
        } else {
            String::new()
        };
        div().flex().flex_col().flex_1().min_h_0().gap(px(10.))
            .when(subs,|el|{
                let name=self.subtitle.as_ref().and_then(|s|s.path.file_name()).unwrap_or_default().to_string_lossy();
                el.child(self.muted(format!("Subtitles from OpenSubtitles.com, saved beside {name}")).truncate().flex_none())
            })
            .when(fix,|el|el.child("Choose by year and animation type. Similar names can refer to different adaptations."))
            .when(!fix,|el|el.child(search))
            .when(!subs,|el|el.child(self.muted(self.status.clone()).line_clamp(3).flex_none().when(self.error,|e|e.text_color(p.danger))))
            .child(div().flex_1().min_h_0().flex().gap(px(16.))
                .when(!(subs && visible.is_empty()),|el|el.child(list))
                .when(subs && visible.is_empty(),|el|{
                    let choice=self.languages.get(self.language).filter(|(_,l)|l.len()==1).map(|(label,_)|label.as_str()).unwrap_or("your languages");
                    let query=self.input.read(cx).value().trim();
                    let custom=!query.is_empty() && self.subtitle.as_ref().is_some_and(|s|s.default_query!=query);
                    let (header,detail)=if self.error{("Couldn't search OpenSubtitles",self.status.clone())}else if self.status=="No subtitles found"{("No subtitles found",if custom{format!("Nothing in {choice} matches “{query}”. Try fewer words, or another language.")}else{format!("OpenSubtitles has nothing in {choice} for this video. Try another language, or change the search to the title as OpenSubtitles knows it.")})}else if self.status.is_empty(){("Search OpenSubtitles","Press Enter to search for the new title.".into())}else{(self.status.as_str(),String::new())};
                    el.child(div().size_full().flex().flex_col().items_center().justify_center().gap(px(8.)).text_center()
                        .child(icon(0xe7f0,26.,p.accent))
                        .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(header.to_owned()))
                        .child(self.muted(detail).max_w(px(380.)).line_clamp(5)))
                })
                .when(fix,|el|el.child(self.preview_area())))
            .child(self.footer(hint,title,self.selected.is_some(),cx))
    }
}

impl Lookup {
    fn season_picker(
        &self,
        seasons: impl Iterator<Item = (i32, (usize, usize))>,
        tracked: &std::collections::BTreeSet<i32>,
        follow: bool,
        cx: &Context<Self>,
    ) -> Div {
        let mut seasons = seasons.collect::<Vec<_>>();
        seasons.sort_by_key(|&(n, _)| (n == 0, n));
        let buttons = seasons.into_iter().map(|(n, (total, aired))| {
            let season = if n == 0 {
                "Specials".into()
            } else {
                format!("Season {n}")
            };
            let note = if total == 0 {
                " · not announced"
            } else if aired == 0 {
                " · upcoming"
            } else {
                ""
            };
            self.button(
                format!("season-{n}"),
                format!("{season} · {total} ep{note}"),
                Action::Season(n),
                tracked.contains(&n),
                true,
                cx,
            )
        });
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(7.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .children(buttons),
            )
            .child(self.check(
                "Add new seasons and episodes as they're announced",
                follow,
                Action::Follow,
                cx,
            ))
    }

    fn tracked_seasons(&self, cx: &Context<Self>) -> Div {
        let Some(show) = &self.editing else {
            return self.footer(self.status.clone(), "Save", false, cx);
        };
        let enabled = !show.seasons.is_empty();
        let summary = if enabled {
            let (aired, upcoming) = show
                .known_seasons
                .iter()
                .filter(|s| show.seasons.contains(&s.number))
                .fold((0, 0), |(a, u), s| {
                    (a + s.aired, u + s.episodes.saturating_sub(s.aired))
                });
            format!(
                "{aired} aired and {upcoming} upcoming episodes in the tracked seasons. Files already here stay, even in seasons you stop tracking."
            )
        } else {
            "Choose at least one season to track.".into()
        };
        let controls = div()
            .id("tracked-season-controls")
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(12.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(div().flex_none().child(format!(
                "Choose the seasons of {} whose episodes count as missing.",
                show.title
            )))
            .child(
                self.season_picker(
                    show.known_seasons
                        .iter()
                        .map(|s| (s.number, (s.episodes, s.aired))),
                    &show.seasons,
                    show.add_new_seasons,
                    cx,
                ),
            );
        div()
            .flex()
            .flex_col()
            .min_h_0()
            .gap(px(8.))
            .child(controls)
            .child(self.muted(summary).min_h(px(36.)).flex_none())
            .child(self.footer(String::new(), "Save", enabled, cx))
    }

    fn configure(&self, add: &Add, cx: &Context<Self>) -> Div {
        let t = &add.details;
        let mut facts = Vec::new();
        if let Some(y) = t.year {
            facts.push(y.to_string())
        }
        if t.tv {
            let n = t.seasons.keys().filter(|&&n| n > 0).count();
            facts.push(format!("{n} season{}", if n == 1 { "" } else { "s" }));
        } else if let Some(runtime) = t.runtime {
            facts.push(format!("{runtime} min"))
        }
        facts.push(t.label().into());
        let heading = div()
            .flex()
            .gap(px(20.))
            .items_start()
            .flex_none()
            .mb(px(6.))
            .child(self.poster(add.poster.as_ref(), 110.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(20.))
                            .line_height(px(26.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_clamp(2)
                            .child(t.name.clone()),
                    )
                    .child(self.muted(facts.join(" · ")))
                    .when_some(t.text.clone(), |el, s| {
                        el.child(self.muted(s).line_clamp(5))
                    }),
            );
        let categories = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .flex_none()
            .children(
                [("Movies", "Movie"), ("Shows", "Show"), ("Anime", "Anime")]
                    .into_iter()
                    .map(|(label, cat)| {
                        self.segment(label, cat == add.category, Action::Category(cat), cx)
                    }),
            );
        let mut controls = div()
            .id("lookup-configure")
            .flex()
            .flex_col()
            .min_h_0()
            .flex_1()
            .gap(px(7.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(self.muted("Category").flex_none())
            .child(categories);
        let summary;
        if !t.tv {
            controls =
                controls.child(self.check("I've already seen it", add.seen, Action::Seen, cx));
            summary = if providers::upcoming(t.date.as_deref()) {
                format!(
                    "Shows as Upcoming until {}, then as Missing until a scan finds the file.",
                    t.date.as_deref().unwrap_or_default()
                )
            } else {
                "Shows as Missing until a scan finds the file.".into()
            };
        } else if t.seasons.is_empty() {
            summary = "This source has no episode list for the show. Choose another result.".into();
        } else {
            let mut watched = vec![("Nothing yet".to_owned(), Action::Watched(0))];
            watched.extend(
                t.seasons
                    .iter()
                    .filter(|(s, v)| **s > 0 && v.counts().1 > 0)
                    .map(|(&s, _)| (format!("Through season {s}"), Action::Watched(s))),
            );
            let selected = watched
                .iter()
                .position(|(_, a)| matches!(a,Action::Watched(s) if *s==add.watched))
                .unwrap_or_default();
            controls = controls
                .child(self.muted("Seasons to track").flex_none())
                .child(self.season_picker(
                    t.seasons.iter().map(|(&n, s)| (n, s.counts())),
                    &add.tracked,
                    add.follow,
                    cx,
                ))
                .child(
                    self.muted("New episodes appear as Upcoming, then as Missing once they air.")
                        .pl(px(28.))
                        .flex_none(),
                )
                .child(self.muted("Already watched").mt(px(4.)).flex_none())
                .child(self.picker("watched-through", 220., watched, selected, cx));
            let (aired, upcoming) = add.counts();
            summary = if add.tracked.is_empty() {
                "Choose at least one season to track.".into()
            } else {
                format!(
                    "{aired} episode{} will show as Missing{} · 0 files",
                    if aired == 1 { "" } else { "s" },
                    if upcoming > 0 {
                        format!(", {upcoming} as Upcoming")
                    } else {
                        String::new()
                    }
                )
            };
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(10.))
            .child(heading)
            .child(controls)
            .child(self.footer(
                if self.status.is_empty() {
                    summary
                } else {
                    self.status.clone()
                },
                "Add to library",
                !t.tv || !add.tracked.is_empty(),
                cx,
            ))
    }
}

impl Render for Lookup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme;
        let (title, width, height) = match self.page {
            Page::Add if self.pending == Pending::Details => (
                self.selected
                    .and_then(|i| self.choices.get(i))
                    .map(|c| c.title.name.clone())
                    .unwrap_or_default(),
                720.,
                600.,
            ),
            Page::Add => ("Add a title".to_owned(), 720., 600.),
            Page::Find => (
                "Find artwork".into(),
                520.,
                if self.status.is_empty() { 220. } else { 275. },
            ),
            Page::Fix => ("Choose the correct title".into(), 720., 466.),
            Page::EditSeasons => ("Tracked seasons".into(), 600., 0.),
            Page::Configure => (
                self.add
                    .as_ref()
                    .map(|a| a.details.name.clone())
                    .unwrap_or_default(),
                720.,
                600.,
            ),
            Page::Subtitles => (
                self.subtitle.as_ref().map_or_else(
                    || "Subtitles online".into(),
                    |s| format!("Subtitles online · {}", s.default_query),
                ),
                780.,
                620.,
            ),
        };
        let content = match self.page {
            Page::Find => div()
                .flex()
                .flex_col()
                .flex_1()
                .gap(px(9.))
                .child(self.muted("Search by movie or series title"))
                .child(self.input.clone())
                .when(!self.status.is_empty(), |el| {
                    el.child(
                        self.muted(self.status.clone())
                            .when(self.error, |el| el.text_color(p.danger)),
                    )
                })
                .child(div().flex_1())
                .child(self.footer(String::new(), "Search", true, cx)),
            Page::Configure => self.configure(self.add.as_ref().unwrap(), cx),
            Page::EditSeasons => self.tracked_seasons(cx),
            Page::Add if self.pending == Pending::Details => div()
                .flex()
                .flex_1()
                .justify_center()
                .items_center()
                .text_color(p.muted)
                .text_size(px(15.))
                .child(self.status.clone()),
            _ => self.results(cx),
        };
        if self.focus_results
            || self.pending == Pending::Details
            || matches!(self.page, Page::Fix | Page::Configure | Page::EditSeasons)
                && !self.focus.contains_focused(window, cx)
        {
            self.focus_results = false;
            self.focus.focus(window, cx);
        }
        let heading = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .flex_none()
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .font_family(DISPLAY_FONT)
                    .text_size(px(24.))
                    .line_height(px(32.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                div()
                    .id("lookup-close")
                    .size(px(32.))
                    .rounded_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(move |el| el.bg(p.hover))
                    .cursor_pointer()
                    .child(icon(0xe711, 15., p.muted))
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            );
        let card = div()
            .relative()
            .flex()
            .flex_col()
            .gap(px(14.))
            .w(px(width))
            .max_w_full()
            .when(self.page != Page::EditSeasons, |card| card.h(px(height)))
            .max_h_full()
            .bg(p.surface)
            .border_1()
            .border_color(p.line)
            .rounded(px(18.))
            .shadow_xl()
            .p(px(22.))
            .text_size(px(14.))
            .text_color(p.ink)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(heading)
            .child(content)
            .when_some(self.menu.as_ref(), |card, menu| {
                card.child(self.popup(menu, window, cx))
            });
        div()
            .absolute()
            .inset_0()
            .occlude()
            .size_full()
            .p(px(14.))
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000080))
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close(cx);
                    cx.stop_propagation();
                }),
            )
            .child(card)
    }
}
