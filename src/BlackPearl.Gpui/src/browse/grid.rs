use super::*;

/// Values relative to the selected word, using the actual layout of each
/// category (including wrapped labels). See ThreadBar.Placed / Glided.
pub(super) struct Glide {
    pub start: Instant,
    from: f32,
    to: f32,
    dx: f32,
    dy: f32,
}
impl Glide {
    fn new(bounds: &[gpui::Bounds<Pixels>], from: usize, to: usize) -> Option<Self> {
        if from == to {
            return None;
        }
        let (a, b) = (bounds.get(from)?, bounds.get(to)?);
        Some(Self {
            start: Instant::now(),
            from: f32::from(a.size.width) + 14.,
            to: f32::from(b.size.width) + 14.,
            dx: f32::from(a.center().x - b.center().x),
            dy: f32::from(a.center().y - b.center().y),
        })
    }
}
impl Browse {
    fn thread_light(&self) -> Div {
        let t = self.theme;
        let violet = Hsla::from(gpui::rgb(0x9a7ae6));
        let mut light = center()
            .absolute()
            .left(px(-7.))
            .right(px(-7.))
            .bottom(px(6.))
            .h(px(10.));
        let mut opacity = 0.55;
        if let Some(g) = &self.glide {
            let phase =
                (g.start.elapsed().as_secs_f32() / 0.28).clamp(0., 1.) * std::f32::consts::PI;
            let travelled = (1. - phase.cos()) / 2.;
            let speed = phase.sin();
            let width = g.from + (g.to - g.from) * travelled;
            let width = width - (width - 12.) * speed;
            let offset = g.dx * (1. - travelled);
            let trim = (g.to - width) / 2. - 7.;
            opacity *= 1. - speed;
            light = light
                .left(px(trim + offset))
                .right(px(trim - offset))
                .bottom(px(6. - g.dy * (1. - travelled)));
        }
        light
            .child(
                div()
                    .absolute()
                    .bottom(px(5.))
                    .w_full()
                    .h(px(23.))
                    .rounded_full()
                    .opacity(opacity)
                    .bg(fade(t.accent.opacity(0.65), 0.)),
            )
            .child(
                div()
                    .absolute()
                    .w_full()
                    .h(px(7.))
                    .rounded_full()
                    .bg(t.accent.opacity(0.12)),
            )
            .child(
                row()
                    .w_full()
                    .h(px(2.))
                    .child(div().w(relative(0.14)).h_full().bg(fade(t.accent, 270.)))
                    .child(div().flex_1().h_full().bg(linear_gradient(
                        90.,
                        linear_color_stop(t.accent, 0.),
                        linear_color_stop(violet, 1.),
                    )))
                    .child(div().w(relative(0.14)).h_full().bg(fade(violet, 90.))),
            )
    }
}

impl Browse {
    pub fn title(&self) -> Option<String> {
        let loc = &self.route.location;
        loc.detail
            .as_ref()
            .and_then(|id| self.db.by_id.get(id))
            .map(|&i| {
                if self.db.items[i].is_music() {
                    "Music".to_owned()
                } else {
                    "Library".to_owned()
                }
            })
    }
    pub(super) fn columns(&self) -> usize {
        let width = if self.cards.first().is_some_and(|c| c.level == Level::File) {
            314.
        } else {
            194.
        };
        (((self.width + 6.) / width).floor() as usize).max(1)
    }
    pub(super) fn grid(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let loc = &self.route.location;
        let search = loc.page == BrowsePage::Search && loc.series.is_none();
        let header = if search {
            self.search_header(window, cx)
        } else {
            self.toolbar(cx)
        };
        let columns = self.columns();
        let rows = self.cards.len().div_ceil(columns);
        let wide = self.cards.first().is_some_and(|c| c.level == Level::File);
        let mut view = col().size_full().min_h_0().min_w_0().child(header);
        if self.cards.is_empty() {
            view = view.child(self.empty(cx));
        } else {
            // Render only the visible rows. Poster art is loaded by GPUI's image
            // pipeline when a cell comes into view, never during a text search.
            view = view.child(
                div().flex_1().min_h_0().ml(px(-6.)).child(
                    uniform_list(
                        "library-posters",
                        rows,
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            range
                                .map(|r| {
                                    let end = ((r + 1) * columns).min(this.cards.len());
                                    row()
                                        .items_start()
                                        .h(px(if wide { 296. } else { 330. }))
                                        .children(
                                            (r * columns..end).map(|index| this.tile(index, cx)),
                                        )
                                })
                                .collect()
                        }),
                    )
                    .track_scroll(&self.route.grid)
                    .size_full(),
                ),
            );
        }
        if !self.selection.is_empty() {
            view = view.child(self.selection_bar(cx));
        }
        view.into_any_element()
    }
    pub(super) fn tabs(&self, search: bool, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let categories = if search {
            vec![
                Category::All,
                Category::Movies,
                Category::Shows,
                Category::Anime,
                Category::Music,
            ]
        } else {
            let mut cats = vec![
                Category::All,
                Category::Anime,
                Category::Shows,
                Category::Movies,
            ];
            if self.db.unavailable > 0 {
                cats.push(Category::Unavailable);
            }
            if self.db.missing > 0 {
                cats.push(Category::Missing);
            }
            if self.db.unmatched > 0 {
                cats.push(Category::Unmatched);
            }
            cats
        };
        let active = if search {
            self.route.location.search.category
        } else {
            self.route.location.category
        };
        let bounds = self.tab_bounds.clone();
        let start = categories
            .iter()
            .position(|&cat| cat == active)
            .unwrap_or(0);
        row()
            .flex_wrap()
            .gap_x(px(26.))
            .on_children_prepainted(move |children, _, _| *bounds.borrow_mut() = children)
            .children(categories.into_iter().enumerate().map(|(index, cat)| {
                let selected = active == cat;
                let label = if cat == Category::All && search {
                    "All videos"
                } else {
                    cat.label()
                };
                let n = match cat {
                    Category::Missing => self.db.missing,
                    Category::Unmatched => self.db.unmatched,
                    _ => 0,
                };
                col()
                    .id(SharedString::from(format!("category-{label}")))
                    .relative()
                    .h(px(46.))
                    .items_center()
                    .tab_stop(true)
                    .cursor_pointer()
                    .text_color(if selected { t.ink } else { t.muted })
                    .hover(move |s| s.text_color(t.ink))
                    .focus_visible(move |s| s.text_color(t.accent))
                    .when(selected, |s| s.child(self.thread_light()))
                    .child(
                        row()
                            .h(px(34.))
                            .gap(px(6.))
                            .font_family(DISPLAY_FONT)
                            .text_size(px(19.))
                            .child(label)
                            .when(n > 0, |s| s.child(n.to_string())),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.glide = Glide::new(&this.tab_bounds.borrow(), start, index);
                        if search {
                            let params = &mut this.route.location.search;
                            params.category = cat;
                            if cat == Category::Music {
                                for i in [0, 1, 4] {
                                    params.filters[i].clear();
                                }
                            }
                        } else {
                            this.route.location.category = cat;
                        }
                        this.filter_changed(cx);
                    }))
            }))
    }
    pub(super) fn counter(&self) -> Div {
        serif(count(self.cards.len(), "item"), 15., self.theme.muted)
            .flex_none()
            .min_w(px(72.))
            .text_align(TextAlign::Right)
            .mr(px(8.))
    }
    fn toolbar(&self, cx: &mut Context<Self>) -> Div {
        let loc = &self.route.location;
        let t = self.theme;
        let mut header = row()
            .min_h(px(40.))
            .flex_none()
            .mb(px(14.))
            .flex_wrap()
            .justify_between()
            .gap_y(px(6.));
        if loc.series.is_some() {
            header = header.child(self.crumbs(cx));
        } else if loc.page == BrowsePage::Library {
            header = header.child(self.tabs(false, cx));
        } else {
            header = header.child(space());
        }
        let actions = row()
            .flex_none()
            .ml_auto()
            .when(
                loc.page == BrowsePage::Library && loc.series.is_none(),
                |s| s.mb(px(12.)),
            )
            .child(self.counter())
            .child(
                quiet("rescan", t)
                    .child("Rescan")
                    .on_click(self.emit(BrowseEvent::Rescan, cx)),
            )
            .when(loc.page != BrowsePage::Music, |a| {
                a.child(
                    quiet("add-title", t)
                        .ml(px(10.))
                        .px(px(14.))
                        .text_color(t.accent)
                        .child(icon(0xe710, 12., t.accent))
                        .child("Add title")
                        .on_click(self.emit(BrowseEvent::AddTitle(String::new()), cx)),
                )
            });
        let mut head = col().flex_none().child(header.child(actions));
        if let Some(s) = loc.season
            && let Some(series) = loc.series.as_deref().and_then(|id| self.db.title(id))
        {
            let data = series.members.iter().map(|&i| &self.db.items[i]).find(|m| {
                m.season == Some(s) && (m.season_overview.is_some() || m.season_title.is_some())
            });
            if let Some(m) = data {
                head = head.child(
                    row().mb(px(10.)).child(
                        quiet("season-details", t)
                            .child(icon(
                                if self.file_details { 0xe70d } else { 0xe76c },
                                10.,
                                t.muted,
                            ))
                            .child("Season details")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.file_details = !this.file_details;
                                cx.notify();
                            })),
                    ),
                );
                if self.file_details {
                    head = head.child(
                        text(
                            [m.season_title.clone(), m.season_overview.clone()]
                                .into_iter()
                                .flatten()
                                .collect::<Vec<_>>()
                                .join("\n"),
                            14.,
                            t.muted,
                        )
                        .mb(px(12.)),
                    );
                }
            }
        }
        if let Some(series) = loc.series.as_deref().and_then(|id| self.db.title(id))
            && let Some(engine) = &self.acquisition
        {
            let m = &self.db.items[series.main];
            let season = loc.season.filter(|&s| {
                series.members.iter().any(|&i| {
                    let item = &self.db.items[i];
                    item.season == Some(s) && self.can_acquire(item, cx)
                })
            });
            let follow = engine.read(cx).follow_label(m);
            if season.is_some() || follow.is_some() {
                head = head.child(
                    row()
                        .gap(px(8.))
                        .mb(px(8.))
                        .flex_wrap()
                        .when_some(season, |s, n| {
                            s.child(
                                control("acquire-season", t)
                                    .rounded_full()
                                    .h(px(34.))
                                    .child("Acquire season")
                                    .on_click(
                                        self.emit(BrowseEvent::Acquire(m.id.clone(), Some(n)), cx),
                                    ),
                            )
                        })
                        .when_some(follow, |s, label| {
                            s.child(
                                control("follow", t)
                                    .rounded_full()
                                    .h(px(34.))
                                    .child(label)
                                    .on_click(self.emit(BrowseEvent::Follow(m.id.clone()), cx)),
                            )
                        }),
                );
            }
        }
        head
    }
    pub(super) fn crumbs(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let loc = &self.route.location;
        let mut levels: Vec<(String, usize)> = Vec::new();
        for (i, route) in self.history.iter().enumerate() {
            let old = &route.location;
            let label = if let Some(id) = &old.detail {
                self.db
                    .by_id
                    .get(id)
                    .map(|&i| self.db.items[i].episode_display_title())
                    .unwrap_or_default()
            } else if let Some(s) = old.season {
                season_name(s, false)
            } else if let Some(title) = old.series.as_deref().and_then(|id| self.db.title(id)) {
                title.title.clone()
            } else if old.page == BrowsePage::Library {
                old.category.label().to_owned()
            } else {
                old.page.label().to_owned()
            };
            if !label.is_empty() {
                levels.push((label, i));
            }
        }
        let current = if let Some(id) = &loc.detail {
            self.db
                .by_id
                .get(id)
                .map(|&i| self.db.items[i].episode_display_title())
                .unwrap_or_default()
        } else if let Some(s) = loc.season {
            season_name(s, self.cards.iter().all(|c| self.db.items[c.main].is_bonus))
        } else {
            loc.series
                .as_deref()
                .and_then(|id| self.db.title(id))
                .map(|c| c.title.clone())
                .unwrap_or_default()
        };
        row()
            .min_w_0()
            .ml(px(-8.))
            .flex_wrap()
            .children(levels.into_iter().map(|(name, i)| {
                row()
                    .child(
                        quiet(("breadcrumb", i), t)
                            .px(px(8.))
                            .child(serif(name, 17., t.muted).max_w(px(240.)).truncate())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.history.truncate(i + 1);
                                this.selection.clear();
                                this.menu = None;
                                this.back(window, cx);
                            })),
                    )
                    .child(icon(0xe76c, 9., t.muted))
            }))
            .child(
                serif(current, 17., t.ink)
                    .ml(px(8.))
                    .max_w(px(360.))
                    .truncate(),
            )
    }
    fn empty(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let base = col()
            .items_center()
            .max_w(px(420.))
            .text_align(TextAlign::Center);
        let body = if self.db.items.is_empty() {
            base.child(center().size(px(76.)).rounded_full().bg(t.accent_soft).mb(px(22.)).child(icon(0xe8b7,30.,t.accent)))
                .child(semibold("Your library starts here",24.,t.ink))
                .child(text("Add a video folder to discover movies and shows. Your files stay where they are.",14.,t.muted).mt(px(10.)).mb(px(24.)))
                .child(center().gap(px(8.)).flex_wrap()
                    .child(primary("empty-folder",t).child(icon(0xe710,12.,t.accent)).child("Add folder").on_click(self.emit(BrowseEvent::OpenFolders,cx)))
                    .child(control("empty-room",t).child(icon(0xe716,14.,t.ink)).child("Join a friend").on_click(self.emit(BrowseEvent::JoinRoom,cx)))
                    .child(control("empty-title",t).child(icon(0xe710,12.,t.ink)).child("Add a title").on_click(self.emit(BrowseEvent::AddTitle(String::new()),cx))))
        } else {
            let search = self.route.location.page == BrowsePage::Search;
            let query = self.route.location.search.query.trim();
            base.child(icon(0xe721, 32., t.muted).mb(px(18.)))
                .child(serif("No titles found", 26., t.ink).font_weight(FontWeight::SEMIBOLD))
                .child(
                    text("Try another search or clear your filters.", 14., t.muted)
                        .mt(px(10.))
                        .mb(px(22.)),
                )
                .child(
                    center()
                        .gap(px(8.))
                        .flex_wrap()
                        .child(
                            control("reset", t)
                                .child(if search {
                                    "Clear search and filters"
                                } else {
                                    "Show all titles"
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if search {
                                        this.route.location.search = Search::default();
                                        this.input.read(cx).focus_handle(cx).focus(window, cx);
                                    } else {
                                        this.route.location = Location::new(BrowsePage::Library);
                                        this.history.clear();
                                    }
                                    this.filter_changed(cx);
                                })),
                        )
                        .when(search && !query.is_empty(), |r| {
                            r.child(
                                primary("find", t).child("Find a title").on_click(
                                    self.emit(BrowseEvent::AddTitle(query.to_string()), cx),
                                ),
                            )
                        }),
                )
        };
        col().flex_1().min_h_0().child(
            center()
                .size_full()
                .id("empty-scroll")
                .overflow_y_scroll()
                .child(body),
        )
    }

    fn tile(&self, index: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let c = &self.cards[index];
        let t = self.theme;
        let m = &self.db.items[c.main];
        let episode = c.level == Level::File;
        let selected = self.selection.contains(&index);
        let w = if episode { 288. } else { 168. };
        let h = if episode {
            162.
        } else if m.is_music() {
            168.
        } else {
            248.
        };
        let mut poster = self
            .frame(
                c.art.as_deref(),
                &c.title,
                w,
                h,
                episode
                    && (m.is_music()
                        || m.episode_poster.is_none() && m.generated_episode_poster.is_none()),
            )
            .when(!c.status.is_empty(), |s| {
                s.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(12.))
                        .bg(t.canvas.opacity(0.46)),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(9.))
                        .left(px(9.))
                        .bg(rgba(0x080909dc))
                        .rounded(px(6.))
                        .px(px(7.))
                        .py(px(3.))
                        .child(semibold(
                            c.status,
                            11.,
                            if c.status == "Upcoming" {
                                t.accent
                            } else {
                                t.danger
                            },
                        )),
                )
            });
        if !c.progress_label.is_empty() && !episode && !m.is_music() {
            poster = poster.child(
                col()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .rounded_b(px(12.))
                    .h(px(58.))
                    .justify_end()
                    .pb(px(10.))
                    .px(px(9.))
                    .bg(fade(rgba(0x000000eb).into(), 0.))
                    .child(semibold(c.progress_label.clone(), 11., gpui::white()).truncate()),
            );
        }
        if c.progress > 0.0 && !m.is_music() {
            poster = poster.child(
                div()
                    .absolute()
                    .left(px(7.))
                    .bottom_0()
                    .h(px(4.))
                    .rounded(px(2.))
                    .w(px((w - 14.) * c.progress.clamp(0., 1.)))
                    .bg(t.accent),
            );
        }
        if selected {
            poster = poster.child(
                center()
                    .absolute()
                    .inset_0()
                    .rounded(px(12.))
                    .bg(rgba(0x00000055))
                    .border_2()
                    .border_color(t.accent)
                    .child(
                        center()
                            .rounded_full()
                            .size(px(38.))
                            .bg(t.accent)
                            .child(icon(0xe73e, 19., t.accent_ink)),
                    ),
            );
        } else if !m.is_music() && !m.is_virtual {
            let state = !c.watched;
            poster = poster.child(
                center()
                    .id(("watched", index))
                    .absolute()
                    .top(px(8.))
                    .right(px(8.))
                    .size(px(28.))
                    .rounded_full()
                    .bg(if c.watched {
                        t.accent
                    } else {
                        rgba(0x090909dc).into()
                    })
                    .opacity(0.)
                    .group_hover("poster", |s| s.opacity(1.))
                    .hover(move |s| s.bg(t.accent_soft))
                    .child(icon(
                        0xe73e,
                        13.,
                        if c.watched {
                            t.accent_ink
                        } else {
                            gpui::white()
                        },
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        let ids = this.ids(index);
                        if !ids.is_empty() {
                            cx.emit(BrowseEvent::SetWatched(ids, state));
                        }
                    })),
            );
        }
        col()
            .id(("library-card", index))
            .group("poster")
            .cursor_pointer()
            .flex_none()
            .w(px(w + 12.))
            .h(px(if episode { 278. } else { 312. }))
            .mr(px(14.))
            .p(px(6.))
            .rounded(px(12.))
            .hover(move |s| s.bg(t.surface))
            .when(self.cursor == Some(index), |s| s.bg(t.hover))
            .child(poster)
            .child(
                semibold(c.title.clone(), 14., t.ink)
                    .mx(px(2.))
                    .mt(px(10.))
                    .mb(px(3.))
                    .when(episode, |s| s.line_clamp(2).line_height(px(20.)))
                    .when(!episode, |s| s.truncate()),
            )
            .child(text(c.caption.clone(), 12., t.muted).truncate().mx(px(2.)))
            .when(episode && !c.progress_label.is_empty(), |s| {
                s.child(
                    text(c.progress_label.clone(), 12., t.muted)
                        .mt(px(7.))
                        .mx(px(2.))
                        .truncate(),
                )
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.show_menu(Menu::Card(index), event.position, window, cx);
                }),
            )
            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                if e.is_right_click() {
                    return;
                }
                this.focus.focus(window, cx);
                let mods = e.modifiers();
                if mods.control || mods.platform || mods.shift || !this.selection.is_empty() {
                    this.select(index, mods.shift, cx);
                    return;
                }
                let c = &this.cards[index];
                this.activate(c.main, c.level, cx);
            }))
    }
    pub(super) fn frame(
        &self,
        art: Option<&str>,
        title: &str,
        w: f32,
        h: f32,
        contain: bool,
    ) -> Div {
        let t = self.theme;
        let mut frame = center()
            .relative()
            .flex_none()
            .w(px(w))
            .h(px(h))
            .rounded(px(12.))
            .bg(t.elevated)
            .shadow_md()
            .overflow_hidden();
        let title = title.to_owned();
        let fallback = move || {
            col()
                .items_center()
                .justify_center()
                .w_full()
                .h_full()
                .px(px(14.))
                .gap(px(12.))
                .child(icon(0xe714, 30., t.muted))
                .child(
                    semibold(title.clone(), 16., t.ink)
                        .text_align(TextAlign::Center)
                        .line_clamp(((h - 54.) / 23.).floor().max(1.) as usize),
                )
                .into_any_element()
        };
        if let Some(path) = art {
            frame = frame.child(
                picture(
                    path,
                    if contain {
                        ObjectFit::Contain
                    } else {
                        ObjectFit::Cover
                    },
                )
                .with_fallback(fallback),
            );
        } else {
            frame = frame.child(fallback());
        }
        frame
    }
    pub(super) fn ids(&self, index: usize) -> Vec<String> {
        self.db
            .playable(&self.cards[index])
            .iter()
            .map(|&i| self.db.items[i].id.clone())
            .collect()
    }
    pub(super) fn select(&mut self, i: usize, shift: bool, cx: &mut Context<Self>) {
        if shift && let Some(anchor) = self.anchor {
            self.selection.extend(anchor.min(i)..=anchor.max(i));
        } else {
            if !self.selection.insert(i) {
                self.selection.remove(&i);
            }
            self.anchor = Some(i);
        }
        self.cursor = Some(i);
        cx.notify();
    }
    fn selection_bar(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let ids: Vec<String> = self.selection.iter().flat_map(|&i| self.ids(i)).collect();
        row()
            .flex_none()
            .mt(px(10.))
            .mb(px(16.))
            .mr(px(8.))
            .pl(px(16.))
            .pr(px(8.))
            .py(px(6.))
            .gap(px(8.))
            .rounded(px(16.))
            .bg(t.elevated)
            .shadow_md()
            .child(semibold(format!("{} selected", self.selection.len()), 14., t.ink).mr(px(8.)))
            .child(
                row().flex_1().flex_wrap().gap(px(6.)).children(
                    [
                        ("Play all", BrowseEvent::PlayAll(ids.clone())),
                        ("Remove from library", BrowseEvent::Remove(ids.clone())),
                        ("Add to queue", BrowseEvent::QueueMany(ids.clone())),
                        (
                            "Mark as watched",
                            BrowseEvent::SetWatched(ids.clone(), true),
                        ),
                        (
                            "Mark as unwatched",
                            BrowseEvent::SetWatched(ids.clone(), false),
                        ),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(n, (label, event))| {
                        control(("selection", n), t)
                            .bg(t.surface)
                            .px(px(12.))
                            .child(label)
                            .when(ids.is_empty(), |s| s.opacity(0.45))
                            .when(!ids.is_empty(), |s| {
                                s.on_click(cx.listener(move |this, _, _, cx| {
                                    this.clear_selection(cx);
                                    cx.emit(event.clone());
                                }))
                            })
                    }),
                ),
            )
            .child(
                quiet("clear-selection", t)
                    .child(icon(0xe711, 12., t.ink))
                    .on_click(cx.listener(|this, _, _, cx| this.clear_selection(cx))),
            )
    }
}
