use super::*;

// LibraryCardView.SetPlayback displays a file's position against its
// whole-minute runtime. Use precise duration when no runtime is available.
pub(super) fn file_progress(m: &MediaItem) -> f32 {
    let duration = m
        .runtime_minutes
        .filter(|&minutes| minutes > 0)
        .map(|minutes| i64::from(minutes) * 60_000)
        .unwrap_or(m.duration_ms);
    if m.watched {
        1.
    } else if duration > 0 {
        (m.position_ms as f32 / duration as f32).clamp(0., 1.)
    } else {
        0.
    }
}

// ProgressLip.cs masks a rising glow over the last 28 DIP of progress.
// Rasterize the two gradients together and clip the glow and thread to the
// artwork's rounded lower corners. Each rendered width shares an image key.
fn progress_lip(t: Theme, w: f32, h: f32, progress: f32) -> gpui::Img {
    let reach = (w * progress.clamp(0., 1.)).round();
    let fade = if reach < w { reach.min(28.) } else { 0. };
    let start = reach - fade;
    let accent = u32::from(t.accent.to_rgb()) >> 8;
    let thread = u32::from(t.accent.blend(gpui::white().opacity(0.35)).to_rgb()) >> 8;
    let mask = if fade > 0. {
        r#"mask="url(#tail)""#
    } else {
        ""
    };
    let doc = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}">
        <defs>
            <linearGradient id="glow" x2="0" y2="1">
                <stop offset="0" stop-color="#{accent:06x}" stop-opacity="0"/>
                <stop offset=".55" stop-color="#{accent:06x}" stop-opacity=".18"/>
                <stop offset="1" stop-color="#{accent:06x}" stop-opacity=".65"/>
            </linearGradient>
            <linearGradient id="fade" gradientUnits="userSpaceOnUse" x1="{start}" x2="{reach}">
                <stop offset="0" stop-color="white"/><stop offset="1" stop-color="white" stop-opacity="0"/>
            </linearGradient>
            <mask id="tail"><rect width="{w}" height="{h}" fill="url(#fade)"/></mask>
        </defs>
        <rect width="{reach}" height="{h}" fill="url(#glow)" {mask}/>
        <rect width="{reach}" y="{y}" height="2" fill="#{thread:06x}"/>
    </svg>"##,
        y = h - 2.
    );
    img(std::sync::Arc::new(gpui::Image::from_bytes(
        gpui::ImageFormat::Svg,
        doc.into_bytes(),
    )))
    .absolute()
    .bottom_0()
    .left_0()
    .w(px(w))
    .h(px(h))
    .rounded_b(px(12.))
}

const POSTER_PADDING: f32 = 14.;

// Fade the placeholder while the folding edges are still in the padding.
// Leave a few pixels for glyph overhang and fractional display scaling.
fn placeholder_opacity(width: f32, visible: f32) -> f32 {
    let inset = (width - visible) / 2.;
    (1. - inset / (POSTER_PADDING - 4.)).clamp(0., 1.)
}

#[test]
fn folding_poster_hides_the_placeholder_before_the_edges_reach_the_text() {
    assert_eq!(placeholder_opacity(128., 128.), 1.);
    assert!(0. < placeholder_opacity(128., 118.) && placeholder_opacity(128., 118.) < 1.);
    for width in 1..=100 {
        assert_eq!(placeholder_opacity(128., width as f32), 0.);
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
            view = view.child(match self.state {
                CatalogState::Loading => self.pending_posters(),
                CatalogState::Failed => self.unavailable(),
                CatalogState::Ready => self.empty(cx),
            });
        } else {
            // Render only the visible rows. Poster art is loaded by GPUI's image
            // pipeline when a cell comes into view, never during a text search.
            let handle = self.route.grid.0.borrow().base_handle.clone();
            let posters = uniform_list(
                "library-posters",
                rows,
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .map(|r| {
                            let end = ((r + 1) * columns).min(this.cards.len());
                            row()
                                .items_start()
                                .h(px(if wide { 296. } else { 330. }))
                                .children((r * columns..end).map(|index| this.tile(index, cx)))
                        })
                        .collect()
                }),
            )
            .track_scroll(&self.route.grid)
            .size_full();
            // LibraryScroll extends into the shell's right margin. Keep the
            // poster viewport unchanged when the floating thumb appears.
            view = view.child(
                col()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .ml(px(-6.))
                    .mr(px(-24.))
                    .child(div().h_full().mr(px(24.)).child(posters))
                    .children(self.guest_overlay(wide, columns, cx))
                    .child(crate::scrollbar::slim(
                        "poster-scrollbar",
                        &handle,
                        self.theme,
                    )),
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
        let thread = if search {
            &self.search_thread
        } else {
            &self.category_thread
        };
        row()
            .flex_wrap()
            .children(categories.into_iter().map(|cat| {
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
                let id: gpui::ElementId = SharedString::from(format!("category-{label}")).into();
                col()
                    .id(id.clone())
                    .flex_none()
                    .pr(px(26.))
                    .mb(px(12.))
                    .tab_stop(true)
                    .cursor_pointer()
                    .text_color(if selected { t.ink } else { t.muted })
                    .hover(move |s| s.text_color(t.ink))
                    .focus_visible(move |s| s.text_color(t.accent))
                    .active(|s| s.opacity(0.7))
                    .child(
                        row()
                            .relative()
                            .h(px(34.))
                            .gap(px(6.))
                            .font_family(DISPLAY_FONT)
                            .text_size(px(19.))
                            .line_height(px(26.))
                            .when(selected, |s| {
                                s.child(thread.light(id, true, t.accent, &self.lights))
                            })
                            .child(label)
                            .when(n > 0, |s| s.child(n.to_string())),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus.focus(window, cx);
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
    pub(super) fn pending_posters(&self) -> Div {
        let (w, h, gap, count) = match self.route.location.page {
            BrowsePage::Home => (140., 210., 14., (self.width / 154.).ceil() as usize),
            BrowsePage::Music => (168., 168., 26., self.columns()),
            _ => (168., 248., 26., self.columns()),
        };
        row()
            .gap(px(gap))
            .w_full()
            .items_start()
            .overflow_hidden()
            .when(self.route.location.page != BrowsePage::Home, |r| {
                r.mt(px(6.))
            })
            .children((0..count).map(|_| {
                div()
                    .w(px(w))
                    .h(px(h))
                    .flex_none()
                    .rounded(px(12.))
                    .bg(self.theme.elevated)
            }))
    }

    pub(super) fn unavailable(&self) -> Div {
        center()
            .size_full()
            .text_color(self.theme.muted)
            .child("Could not read the library.")
    }

    pub(super) fn counter(&self) -> Div {
        if self.state != CatalogState::Ready {
            return div();
        }
        serif(count(self.cards.len(), "item"), 15., self.theme.muted)
            .flex_none()
            .ml(px(12.))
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
            .gap_x(px(16.))
            .gap_y(px(10.));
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
            .child(self.counter().min_w(px(100.)))
            .child(
                quiet("rescan", t)
                    .px(px(12.))
                    .child("Rescan")
                    .on_click(self.emit(BrowseEvent::Rescan, cx)),
            )
            .when(loc.page != BrowsePage::Music, |a| {
                a.child(
                    quiet("add-title", t)
                        .ml(px(4.))
                        .px(px(14.))
                        .gap(px(9.))
                        .font_weight(FontWeight::SEMIBOLD)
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
                    disclosure("season-details", "Season details", self.file_details, t)
                        .mb(px(10.))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.file_details = !this.file_details;
                            cx.notify();
                        })),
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
                        .ml(px(22.))
                        .mt(px(2.))
                        .max_w(px(760.))
                        .mb(px(18.)),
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
        if loc.season.is_none()
            && let Some(title) = loc.series.as_deref().and_then(|id| self.db.title(id))
            && let Some(panel) = self.tracking_panel(&self.db.items[title.main], cx)
        {
            head = head.child(panel);
        }
        head
    }
    pub(super) fn crumbs(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let levels = self.db.trail(&self.route.location);
        let count = levels.len();
        row()
            .min_w_0()
            .ml(px(-8.))
            .flex_wrap()
            .children(levels.into_iter().enumerate().map(|(i, (name, location))| {
                let current = i + 1 == count;
                row()
                    .when(i > 0, |el| el.child(icon(0xe76c, 10., t.muted).mx(px(2.))))
                    .child(
                        quiet(("breadcrumb", i), t)
                            .h(px(32.))
                            .px(px(8.))
                            .child(
                                text(name, 15., if current { t.ink } else { t.muted })
                                    .when(current, |el| el.font_weight(FontWeight::SEMIBOLD))
                                    .max_w(px(300.))
                                    .truncate(),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.focus.focus(window, cx);
                                if !current {
                                    this.push(location.clone(), cx);
                                }
                            })),
                    )
            }))
    }
    fn empty(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let base = col()
            .items_center()
            .max_w(px(420.))
            .text_align(TextAlign::Center);
        let body = if self.db.items.is_empty() {
            base.child(
                center()
                    .size(px(76.))
                    .rounded_full()
                    .bg(t.accent_soft)
                    .mb(px(22.))
                    .child(icon(0xe8b7, 30., t.accent)),
            )
            .child(semibold("Your library starts here", 24., t.ink).line_height(px(32.)))
            .child(
                text(
                    "Add a video folder to discover movies and shows. Your files stay where they are.",
                    14.,
                    t.muted,
                )
                .line_height(px(21.))
                .mt(px(10.))
                .mb(px(24.)),
            )
            .child(
                center()
                    .gap(px(8.))
                    .mb(px(8.))
                    .flex_wrap()
                    .child(
                        primary("empty-folder", t)
                            .gap(px(9.))
                            .child(icon(0xe710, 12., t.accent))
                            .child("Add folder")
                            .on_click(self.emit(BrowseEvent::OpenFolders, cx)),
                    )
                    .child(
                        control("empty-room", t)
                            .gap(px(9.))
                            .child(icon(0xe716, 14., t.ink))
                            .child("Join a friend")
                            .on_click(self.emit(BrowseEvent::JoinRoom, cx)),
                    )
                    .child(
                        control("empty-title", t)
                            .gap(px(9.))
                            .child(icon(0xe710, 12., t.ink))
                            .child("Add a title")
                            .on_click(self.emit(BrowseEvent::AddTitle(String::new()), cx)),
                    ),
            )
        } else {
            let search = self.route.location.page == BrowsePage::Search;
            let query = self.route.location.search.query.trim();
            base.child(icon(0xe721, 40., t.muted).mb(px(20.)))
                .child(serif("No titles found", 26., t.ink).font_weight(FontWeight::SEMIBOLD))
                .child(
                    text("Try another search or clear your filters.", 14., t.muted)
                        .line_height(px(21.))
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
        col().flex_1().min_h_0().ml(px(-6.)).child(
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
                m.is_music()
                    || episode
                        && m.episode_poster.is_none()
                        && m.generated_episode_poster.is_none(),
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
        if !m.is_music() && (episode || !c.progress_label.is_empty()) {
            let height = if episode { 40. } else { 55. };
            let progress = c.progress;
            if !episode {
                poster = poster.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(px(height))
                        .rounded_b(px(12.))
                        .bg(linear_gradient(
                            180.,
                            linear_color_stop(gpui::transparent_black(), 0.),
                            linear_color_stop(rgba(0x000000e0), 0.55),
                        )),
                );
            }
            if progress * w >= 1. {
                poster = poster.child(progress_lip(t, w, height, progress));
            }
            if !episode {
                poster = poster.child(
                    semibold(c.progress_label.clone(), 12., gpui::rgb(0xf4f4f7).into())
                        .line_height(px(16.))
                        .absolute()
                        .left(px(10.))
                        .right(px(10.))
                        .bottom(px(17.))
                        .truncate(),
                );
            }
        }
        if selected {
            poster = poster.child(
                center()
                    .absolute()
                    .inset_0()
                    .rounded(px(12.))
                    .bg(rgba(0x00000066))
                    .border(px(3.))
                    .border_color(t.accent)
                    .child(
                        center()
                            .rounded_full()
                            .size(px(40.))
                            .bg(t.accent)
                            .child(icon(0xe73e, 18., t.accent_ink)),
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
                    .hover(move |s| s.bg(if state { gpui::black() } else { t.ink }))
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
                        let ids = this.watch_ids(&this.cards[index], state);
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
            .when(!selected && self.cursor == Some(index), |s| s.bg(t.hover))
            .when(self.guest_hovered(&m.id), |s| s.bg(t.accent_soft))
            .child(poster)
            .child(
                semibold(c.title.clone(), 14., t.ink)
                    .mx(px(2.))
                    .mt(px(10.))
                    .mb(px(3.))
                    .when(episode, |s| s.line_clamp(2).line_height(px(20.)))
                    .when(!episode, |s| s.line_height(px(19.)).truncate()),
            )
            .child(
                text(c.caption.clone(), 12., t.muted)
                    .line_height(px(16.))
                    .truncate()
                    .mx(px(2.)),
            )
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
        self.frame_at_width(art, title, w, h, contain, w)
    }

    pub(super) fn frame_at_width(
        &self,
        art: Option<&str>,
        title: &str,
        w: f32,
        h: f32,
        contain: bool,
        visible: f32,
    ) -> Div {
        let t = self.theme;
        let mut frame = center()
            .relative()
            .flex_none()
            .w(px(visible))
            .h(px(h))
            .rounded(px(12.))
            .bg(t.elevated)
            .when(!contain, |frame| frame.shadow(t.poster()))
            .overflow_hidden();
        let title = title.to_owned();
        let fallback = move || {
            col()
                .items_center()
                .justify_center()
                // Use the same layout for missing and undecodable posters.
                // Only the outer card changes width during a turn.
                .w(px(w))
                .flex_none()
                .h_full()
                .px(px(POSTER_PADDING))
                .when(visible < w, |s| s.opacity(placeholder_opacity(w, visible)))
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
            frame = if contain {
                frame.child(
                    img(PathBuf::from(path))
                        .size_full()
                        .rounded(px(12.))
                        .object_fit(ObjectFit::Contain)
                        .with_fallback(fallback),
                )
            } else {
                frame.child(
                    artwork::Cover::new(path, 12.)
                        .original_width(w)
                        .with_fallback(fallback),
                )
            };
        } else {
            frame = frame.child(fallback());
        }
        frame
    }
    fn watch_ids(&self, card: &Card, watched: bool) -> Vec<String> {
        self.db
            .marked(card.main, card.level, watched)
            .into_iter()
            .filter(|&i| !self.db.items[i].is_virtual)
            .map(|i| self.db.items[i].id.clone())
            .collect()
    }
    pub(super) fn ids(&self, index: usize) -> Vec<String> {
        self.db.action_ids(
            [&self.cards[index]],
            self.display_specials,
            self.route.location.library_filter(),
        )
    }
    pub(super) fn selected_ids(&self) -> Vec<String> {
        self.db.action_ids(
            self.selection.iter().map(|&i| &self.cards[i]),
            self.display_specials,
            self.route.location.library_filter(),
        )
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
    pub(super) fn selection_actions(&self) -> [(&'static str, BrowseEvent, bool); 5] {
        let ids = self.selected_ids();
        let playable = !ids.is_empty();
        let removal = self.removal(self.selection.iter().copied(), true);
        let removable = !removal.is_empty();
        let watchable = self
            .selection
            .iter()
            .map(|&i| &self.cards[i])
            .filter(|card| {
                !self.db.items[card.main].is_music()
                    && card.members.iter().any(|&id| !self.db.items[id].is_virtual)
            });
        let can_watch = watchable.clone().any(|card| !card.watched);
        let can_reset = watchable
            .clone()
            .any(|card| card.watched || card.progress > 0.);
        let mut files = Vec::new();
        let mut grouped = Vec::new();
        for card in watchable.clone() {
            if card.level == Level::File || self.db.items[card.main].series.is_none() {
                files.extend(self.watch_ids(card, true));
            } else {
                grouped.extend(self.watch_ids(card, true));
            }
        }
        let clear = watchable
            .flat_map(|card| self.watch_ids(card, false))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        [
            ("Play all", BrowseEvent::PlayAll(ids.clone()), playable),
            ("Add to queue", BrowseEvent::QueueMany(ids), playable),
            (
                "Mark as watched",
                BrowseEvent::MarkSelectedWatched { files, grouped },
                can_watch,
            ),
            (
                "Mark as unwatched",
                BrowseEvent::SetWatched(clear, false),
                can_reset,
            ),
            (
                "Remove from library…",
                BrowseEvent::Remove(removal),
                removable,
            ),
        ]
    }

    fn selection_bar(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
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
            .shadow(t.poster())
            .child(semibold(format!("{} selected", self.selection.len()), 14., t.ink).mr(px(8.)))
            .child(
                row()
                    .flex_1()
                    .flex_wrap()
                    .gap(px(8.))
                    .items_start()
                    .children(self.selection_actions().into_iter().enumerate().map(
                        |(n, (label, event, enabled))| {
                            let icon_code = match n {
                                0 => Some(0xf5b0),
                                1 => Some(0xe710),
                                _ => None,
                            };
                            let enabled = enabled
                                && (n != 1 || self.queues.read(cx).local_choices().is_some());
                            control_base(("selection", n), t)
                                .map(t.pebble(false, enabled))
                                .gap(px(9.))
                                .when_some(icon_code, |button, glyph| {
                                    button.child(icon(glyph, 12., t.ink))
                                })
                                .child(label.trim_end_matches('…'))
                                .when(!enabled, |s| s.opacity(0.45))
                                .when(enabled, |s| {
                                    s.on_click(cx.listener(
                                        move |this, click: &ClickEvent, window, cx| {
                                            if matches!(event, BrowseEvent::QueueMany(_)) {
                                                this.show_menu(
                                                    Menu::AddSelected,
                                                    click.position(),
                                                    window,
                                                    cx,
                                                );
                                            } else {
                                                cx.emit(event.clone());
                                            }
                                        },
                                    ))
                                })
                        },
                    ))
                    .child(
                        quiet("selection-more", t)
                            .size(px(40.))
                            .child(icon(0xe712, 14., t.ink))
                            .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                                this.show_menu(Menu::Selection, event.position(), window, cx);
                            })),
                    )
                    .pb(px(8.)),
            )
            .child(
                quiet("clear-selection", t)
                    .size(px(32.))
                    .mr(px(6.))
                    .child(icon(0xe711, 12., t.ink))
                    .on_click(cx.listener(|this, _, _, cx| this.clear_selection(cx))),
            )
    }
}
