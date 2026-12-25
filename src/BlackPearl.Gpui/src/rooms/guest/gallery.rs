use super::*;
use crate::theme::{DISPLAY_FONT, icon};

fn cursor(t: Theme) -> Div {
    div()
        .absolute()
        .size(px(12.))
        .rounded_full()
        .bg(t.accent)
        .border_2()
        .border_color(t.ink)
}
fn row() -> Div {
    div().flex().flex_row().items_center().min_w_0()
}
fn col() -> Div {
    div().flex().flex_col().min_w_0()
}
fn text(value: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    div()
        .text_size(px(size))
        .line_height(px((size * 1.4).round()))
        .text_color(color)
        .child(value.into())
}
fn serif(value: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    text(value, size, color).font_family(DISPLAY_FONT)
}
fn action(id: &'static str, t: Theme) -> Stateful<Div> {
    action_base(id, t).hover(move |s| s.bg(t.hover))
}
fn primary(id: &'static str, t: Theme) -> Stateful<Div> {
    action_base(id, t).map(t.pebble(true, true))
}
fn action_base(id: &'static str, t: Theme) -> Stateful<Div> {
    row()
        .id(id)
        .tab_stop(true)
        .cursor_pointer()
        .flex_none()
        .gap(px(8.))
        .h(px(40.))
        .px(px(14.))
        .rounded(px(11.))
        .text_size(px(14.))
        .text_color(t.ink)
        .focus_visible(crate::theme::keyboard_focus(t.accent))
}
const TABS: [(&str, u8, bool, bool); 6] = [
    ("Home", 0, true, false),
    ("All", 0, false, false),
    ("Anime", 3, false, false),
    ("Shows", 2, false, false),
    ("Movies", 1, false, false),
    ("Unwatched", 0, false, true),
];
fn tab(b: &Browse) -> &'static str {
    TABS.iter()
        .find(|(_, category, home, unwatched)| {
            *category == b.category && *home == b.home && *unwatched == b.unwatched
        })
        .map_or("All", |t| t.0)
}
impl Rooms {
    fn guest_header(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        if let Some(follow) = &self.guest.follow {
            let location = self.page.as_ref().map_or("", |p| p.location.as_str());
            return row()
                .flex_none()
                .w_full()
                .mb(px(14.))
                .gap(px(12.))
                .child(serif(format!("Following {}", follow.name), 20., t.ink).truncate())
                .child(
                    text(location.to_string(), 14., t.muted)
                        .min_w_0()
                        .flex_1()
                        .truncate(),
                )
                .child(
                    action("stop-following", t)
                        .child("Stop following")
                        .on_click(cx.listener(|this, _, _, cx| this.close_catalog(cx))),
                );
        }
        let detail = self.guest.detail.is_some();
        let nested = detail || !self.guest.history.is_empty();
        let mut header = row()
            .flex_none()
            .w_full()
            .flex_wrap()
            .justify_between()
            .gap_y(px(6.))
            .mb(px(14.));
        if nested {
            let parent = self.page.as_ref().map_or_else(
                || "Library".to_owned(),
                |p| {
                    if self.location.parent_id.is_some() {
                        if self.location.season.is_some() && !detail {
                            p.location.rsplit_once(" · ").map_or_else(
                                || p.location.clone(),
                                |(_, season)| season.to_string(),
                            )
                        } else {
                            p.location.clone()
                        }
                    } else {
                        tab(&self.location).to_owned()
                    }
                },
            );
            let current = self
                .guest
                .detail
                .and_then(|i| self.page.as_ref()?.entries.get(i))
                .map(|c| c.title.clone());
            let crumb = if detail {
                parent.clone()
            } else {
                self.guest
                    .history
                    .last()
                    .map(|r| {
                        if r.browse.parent_id.is_some() {
                            r.page.location.clone()
                        } else {
                            tab(&r.browse).to_owned()
                        }
                    })
                    .unwrap_or_default()
            };
            header = header.child(
                row()
                    .flex_1()
                    .mr(px(12.))
                    .child(
                        action("guest-back", t)
                            .px(px(8.))
                            .ml(px(-8.))
                            .child(icon(0xe72b, 14., t.muted))
                            .child(serif(crumb, 17., t.muted).max_w(px(220.)).truncate())
                            .on_click(cx.listener(|this, _, _, cx| this.guest_back(cx))),
                    )
                    .child(icon(0xe76c, 9., t.muted))
                    .child(
                        serif(current.unwrap_or(parent), 17., t.ink)
                            .ml(px(8.))
                            .flex_1()
                            .truncate(),
                    ),
            );
        } else {
            header = header.child(
                row().flex_wrap().gap_x(px(26.)).mr(px(14.)).children(
                    TABS.into_iter()
                        .enumerate()
                        .map(|(i, (label, category, home, unwatched))| {
                            let selected = tab(&self.location) == label;
                            col()
                                .id(("guest-tab", i))
                                .relative()
                                .h(px(46.))
                                .tab_stop(true)
                                .cursor_pointer()
                                .items_center()
                                .text_color(if selected { t.ink } else { t.muted })
                                .hover(move |s| s.text_color(t.ink))
                                .focus_visible(move |s| s.text_color(t.accent))
                                .child(
                                    row()
                                        .h(px(34.))
                                        .font_family(DISPLAY_FONT)
                                        .text_size(px(19.))
                                        .child(label),
                                )
                                .when(selected, |s| {
                                    s.child(
                                        div()
                                            .absolute()
                                            .left(px(-7.))
                                            .right(px(-7.))
                                            .bottom(px(10.))
                                            .h(px(2.))
                                            .rounded_full()
                                            .bg(linear_gradient(
                                                90.,
                                                linear_color_stop(t.accent, 0.),
                                                linear_color_stop(rgb(0x9a7ae6), 1.),
                                            )),
                                    )
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.guest.focus.focus(window, cx);
                                    let Some(owner) = this.viewing.clone() else {
                                        return;
                                    };
                                    let query = if home || unwatched {
                                        String::new()
                                    } else {
                                        catalog::limit(this.catalog_input.read(cx).value(), 100)
                                    };
                                    this.guest.history.clear();
                                    this.browse_catalog(
                                        owner,
                                        Browse {
                                            category,
                                            home,
                                            unwatched,
                                            query,
                                            ..Default::default()
                                        },
                                        cx,
                                    )
                                }))
                        }),
                ),
            );
        }
        let count = self.page.as_ref().map(|p| p.total);
        let width = (self.guest.width - 716.).clamp(170., 290.);
        header.child(
            row()
                .flex_none()
                .ml_auto()
                .gap(px(8.))
                .when(!nested, |s| {
                    s.child(
                        row()
                            .w(px(width))
                            .child(div().min_w_0().flex_1().child(self.catalog_input.clone()))
                            .when(!self.location.query.is_empty(), |r| {
                                r.child(
                                    action("guest-clear", t)
                                        .px(px(6.))
                                        .child(icon(0xe711, 12., t.muted))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.catalog_input
                                                .update(cx, |input, cx| input.set_value("", cx));
                                            this.search_catalog(cx);
                                        })),
                                )
                            }),
                    )
                })
                .when(!detail, |s| {
                    s.when_some(count, |d, n| {
                        d.child(
                            serif(crate::browse::catalog::count(n, "item"), 15., t.muted)
                                .min_w(px(62.))
                                .text_right(),
                        )
                    })
                })
                .child(
                    action("guest-close", t)
                        .child("Close")
                        .on_click(cx.listener(|this, _, _, cx| this.close_catalog(cx))),
                ),
        )
    }
    fn guest_frame(&self, c: &Card, w: f32, h: f32) -> Div {
        let t = self.theme;
        let title = c.title.clone();
        let fallback = move || {
            col()
                .items_center()
                .justify_center()
                .size_full()
                .px(px(14.))
                .gap(px(12.))
                .child(icon(0xe714, 30., t.muted))
                .child(
                    text(title.clone(), 16., t.ink)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_center()
                        .line_clamp(((h - 54.) / 23.).floor().max(1.) as usize),
                )
                .into_any_element()
        };
        let frame = row()
            .justify_center()
            .relative()
            .flex_none()
            .w(px(w))
            .h(px(h))
            .rounded(px(12.))
            .bg(t.elevated)
            .shadow_md()
            .overflow_hidden();
        if let Some(path) = &c.local_art {
            frame.child(
                img(path.clone())
                    .size_full()
                    .rounded(px(12.))
                    .object_fit(ObjectFit::Cover)
                    .with_fallback(fallback),
            )
        } else if let Some(image) = self.guest.art.image(c) {
            frame.child(
                img(image)
                    .size_full()
                    .rounded(px(12.))
                    .object_fit(ObjectFit::Cover)
                    .with_fallback(fallback),
            )
        } else {
            frame.child(fallback())
        }
    }
    fn guest_tile(
        &self,
        index: usize,
        card: &Card,
        home: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let t = self.theme;
        let episode = !home && card.level == "episode";
        let (w, h) = if home {
            (140., 210.)
        } else if episode {
            (288., 162.)
        } else {
            (168., 248.)
        };
        let followed = self.guest.follow.as_ref();
        let hovered = followed
            .and_then(|f| f.view.as_ref())
            .and_then(|v| v.hovered_id.as_ref())
            == Some(&card.id);
        let pointer = followed
            .and_then(|f| f.pointer.as_ref())
            .filter(|p| p.card_id.as_ref() == Some(&card.id));
        col()
            .id(("guest-card", index))
            .relative()
            .when(followed.is_none(), |d| d.tab_stop(true).cursor_pointer())
            .flex_none()
            .w(px(w + 12.))
            .h(px(if home {
                276.
            } else if episode {
                278.
            } else {
                312.
            }))
            .mr(px(if home { 2. } else { 14. }))
            .p(px(6.))
            .rounded(px(12.))
            .when(followed.is_none(), |d| {
                d.hover(move |s| s.bg(t.surface))
                    .focus_visible(move |s| s.bg(t.hover))
            })
            .when(hovered, |d| d.bg(t.accent_soft))
            .child(self.guest_frame(card, w, h))
            .child(
                text(card.title.clone(), if home { 13. } else { 14. }, t.ink)
                    .font_weight(FontWeight::SEMIBOLD)
                    .mx(px(2.))
                    .mt(px(10.))
                    .mb(px(3.))
                    .when(episode, |s| s.line_clamp(2).line_height(px(20.)))
                    .when(!episode, |s| s.truncate()),
            )
            .child(
                text(card.caption.clone(), 12., t.muted)
                    .truncate()
                    .mx(px(2.)),
            )
            .when_some(pointer, |d, p| {
                d.child(
                    cursor(t)
                        .left(px(p.card_x * (w + 12.) - 6.))
                        .top(px(p.card_y * (h + 64.) - 6.)),
                )
            })
            .when(followed.is_none(), |d| {
                d.on_hover(
                    cx.listener(move |this, enter: &bool, _, cx| {
                        this.guest_hover(index, *enter, cx)
                    }),
                )
                .on_click(
                    cx.listener(move |this, _, window, cx| this.activate_card(index, window, cx)),
                )
            })
    }
    fn guest_details(&self, c: &Card, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let wide = c.level == "episode" && self.guest.width > 850.;
        let (w, h) = if wide {
            (400., 225.)
        } else if c.level == "episode" {
            (288., 162.)
        } else {
            (230., 340.)
        };
        let label = if self.guest.watching {
            "Starting…"
        } else {
            "Play in room"
        };
        let mut metadata = c.caption.clone();
        if let Some(n) = c.runtime_minutes.filter(|n| *n > 0)
            && !metadata.contains("min")
        {
            if !metadata.is_empty() {
                metadata.push_str(" · ")
            }
            metadata.push_str(&format!("{n} min"));
        }
        let content = col()
            .flex_1()
            .mt(px(6.))
            .child(
                text(self.guest_title().unwrap_or_default(), 13., t.accent)
                    .font_weight(FontWeight::SEMIBOLD)
                    .mb(px(8.)),
            )
            .child(
                serif(c.title.clone(), 38., t.ink)
                    .font_weight(FontWeight::SEMIBOLD)
                    .mb(px(10.)),
            )
            .child(text(metadata, 14., t.muted).mb(px(24.)))
            .when(!self.following(), |d| {
                d.child(
                    row()
                        .flex_wrap()
                        .gap(px(8.))
                        .child(
                            primary("guest-watch", t)
                                .px(px(20.))
                                .child(icon(0xf5b0, 14., t.accent))
                                .child(label)
                                .when(!self.guest.watching, |s| {
                                    s.on_click(cx.listener(|this, _, _, cx| this.play_guest(cx)))
                                }),
                        )
                        .when(self.host_queues().is_some(), |row| {
                            row.child(
                                action_base("guest-queue", t)
                                    .px(px(16.))
                                    .bg(t.elevated)
                                    .map(t.pebble(false, true))
                                    .child(icon(0xe710, 13., t.ink))
                                    .child("Add to queue")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.host_queues().is_some()
                                            && let Some(card) = this
                                                .guest
                                                .detail
                                                .and_then(|i| this.page.as_ref()?.entries.get(i))
                                        {
                                            cx.emit(RoomEvent::AddToHostQueue(card.id.clone()));
                                        }
                                    })),
                            )
                        }),
                )
            })
            .when_some(self.guest.notice.clone(), |d, n| {
                d.child(text(n, 14., t.muted).mt(px(12.)))
            })
            .child(
                text(c.overview.clone(), 15., t.muted)
                    .max_w(px(720.))
                    .line_height(px(24.))
                    .mt(px(16.)),
            );
        div()
            .id("guest-detail")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                col()
                    .max_w(px(1100.))
                    .mx_auto()
                    .pr(px(8.))
                    .pb(px(24.))
                    .pt(px(10.))
                    .child(
                        row()
                            .items_start()
                            .gap(px(32.))
                            .when(self.guest.width < 570., |s| s.flex_col())
                            .child(self.guest_frame(c, w, h))
                            .child(content),
                    ),
            )
            .into_any_element()
    }
    fn guest_home(&self, page: &Page, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let mut content = col().w_full().pb(px(20.));
        for (i, (section, label)) in [
            ("continue", "Continue watching"),
            ("unwatched", "Unwatched"),
            ("suggestions", "Suggestions"),
            ("mystery", "Random pick"),
        ]
        .into_iter()
        .enumerate()
        {
            let cards = page
                .entries
                .iter()
                .enumerate()
                .filter(|(_, c)| c.home_section.as_deref() == Some(section))
                .collect::<Vec<_>>();
            if cards.is_empty() {
                continue;
            }
            content = content.child(
                row()
                    .justify_between()
                    .mb(px(8.))
                    .child(text(label, 22., t.ink).font_weight(FontWeight::SEMIBOLD))
                    .when(section == "unwatched", |d| {
                        d.child(
                            action("guest-unwatched", t)
                                .child("See all")
                                .child(icon(0xe76c, 10., t.muted))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(id) = this.viewing.clone() {
                                        this.browse_catalog(
                                            id,
                                            Browse {
                                                unwatched: true,
                                                ..Default::default()
                                            },
                                            cx,
                                        )
                                    }
                                })),
                        )
                    })
                    .when(section == "mystery", |d| {
                        d.child(
                            action("guest-draw", t)
                                .child("Pick another")
                                .on_click(cx.listener(|this, _, _, cx| this.guest_draw(cx))),
                        )
                    }),
            );
            content = content.child(
                row()
                    .id(("guest-shelf", i))
                    .ml(px(-6.))
                    .mb(px(12.))
                    .overflow_x_scroll()
                    .children(
                        cards
                            .into_iter()
                            .map(|(i, c)| self.guest_tile(i, c, true, cx)),
                    ),
            );
        }
        let n = page.entries.len();
        if n < 96 && n < page.total && !self.guest.more {
            self.defer_visible(0..n, cx);
        } else {
            self.defer_visible(0..n.min(24), cx);
        }
        div()
            .id("guest-home")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.guest.home_scroll)
            .child(content)
            .into_any_element()
    }
    fn defer_visible(&self, range: Range<usize>, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let request = self.request;
        cx.defer(move |cx| {
            let _ = weak.update(cx, |this, cx| {
                if this.request == request {
                    this.visible(range, cx)
                }
            });
        });
    }
    fn guest_grid(&self, page: &Page, cx: &mut Context<Self>) -> AnyElement {
        let wide = page.entries.first().is_some_and(|c| c.level == "episode");
        let columns = follow::columns(self.guest.width, wide);
        let rows = page.entries.len().div_ceil(columns);
        let background_pointer = self
            .guest
            .follow
            .as_ref()
            .and_then(|follow| follow.pointer.as_ref())
            .filter(|p| {
                // When the two windows fit different numbers of columns, the
                // guest's card may be off screen here. Fall back to the grid.
                let Some(id) = &p.card_id else { return true };
                let handle = self.guest.scroll.0.borrow().base_handle.clone();
                let h = if wide { 296. } else { 330. };
                let top = -f32::from(handle.offset().y);
                let first = (top / h).floor() as usize * columns;
                let last = ((top + self.guest.height) / h).ceil() as usize * columns;
                !page
                    .entries
                    .iter()
                    .skip(first)
                    .take(last.saturating_sub(first))
                    .any(|c| &c.id == id)
            });
        div()
            .id("guest-grid")
            .on_hover(cx.listener(|this, entered: &bool, _, cx| {
                if !entered {
                    this.pointer_move(None, cx)
                }
            }))
            .relative()
            .on_scroll(cx.listener(|this, _, _, cx| this.schedule_view(cx)))
            .flex_1()
            .min_h_0()
            .ml(px(-6.))
            .child(
                uniform_list(
                    "guest-posters",
                    rows,
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        let Some(page) = &this.page else {
                            return vec![];
                        };
                        this.defer_visible(
                            range.start * columns..(range.end * columns).min(page.entries.len()),
                            cx,
                        );
                        range
                            .map(|r| {
                                row()
                                    .items_start()
                                    .h(px(if wide { 296. } else { 330. }))
                                    .children(
                                        (r * columns..((r + 1) * columns).min(page.entries.len()))
                                            .map(|i| {
                                                this.guest_tile(i, &page.entries[i], false, cx)
                                            }),
                                    )
                            })
                            .collect()
                    }),
                )
                .track_scroll(&self.guest.scroll)
                .size_full(),
            )
            .when_some(background_pointer, |d, p| {
                d.child(cursor(self.theme).left(relative(p.x)).top(relative(p.y)))
            })
            .into_any_element()
    }
    pub(in crate::rooms) fn guest_view(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let weak = cx.weak_entity();
        let width = self.guest.width;
        let height = self.guest.height;
        let scroll = self
            .guest
            .follow
            .as_ref()
            .is_some_and(|f| f.scroll.is_some())
            && self.guest.detail.is_none()
            && self.page.is_some();
        let main = match self.page.as_ref() {
            None if self.following() && self.browser.is_none() => text(
                "Following continues when they return to your library.",
                14.,
                t.muted,
            )
            .into_any_element(),
            None => text("Loading library…", 14., t.muted).into_any_element(),
            Some(p) if p.entries.is_empty() => text(
                "No matching titles. Try another search or category.",
                14.,
                t.muted,
            )
            .into_any_element(),
            Some(page) if let Some(c) = self.guest.detail.and_then(|i| page.entries.get(i)) => {
                self.guest_details(c, cx)
            }
            Some(page)
                if !self.following()
                    && self.location.home
                    && page.entries.iter().any(|c| c.home_section.is_some()) =>
            {
                self.guest_home(page, cx)
            }
            Some(page) => self.guest_grid(page, cx),
        };
        col()
            .size_full()
            .relative()
            .min_h_0()
            .text_color(t.ink)
            .track_focus(&self.guest.focus)
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.pointer_move(Some(event.position), cx)
            }))
            .child(self.guest_header(cx))
            .child(main)
            .when(self.guest.detail.is_none(), |s| {
                s.when_some(self.guest.notice.clone(), |d, n| {
                    d.child(text(n, 14., t.muted))
                })
            })
            .when(self.guest.replacing.is_some(), |s| {
                s.child(
                    col()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .items_center()
                        .justify_center()
                        .bg(t.canvas.opacity(0.75))
                        .child(
                            col()
                                .max_w(px(420.))
                                .rounded(px(20.))
                                .p(px(22.))
                                .gap(px(14.))
                                .bg(t.surface)
                                .shadow(t.slab())
                                .child(serif("Play this for the room?", 22., t.ink))
                                .child(text(
                                    "This will replace the current video for everyone.",
                                    14.,
                                    t.muted,
                                ))
                                .child(
                                    row()
                                        .gap(px(12.))
                                        .child(
                                            action("guest-keep", t)
                                                .child("Keep watching")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.guest_back(cx)
                                                })),
                                        )
                                        .child(
                                            primary("guest-replace", t).child("Play it").on_click(
                                                cx.listener(|this, _, _, cx| this.play_guest(cx)),
                                            ),
                                        ),
                                ),
                        ),
                )
            })
            .on_children_prepainted(move |children, _, cx| {
                if scroll {
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| this.apply_scroll(cx));
                    });
                }
                if let Some(bound) = children.first() {
                    let actual = f32::from(bound.size.width);
                    let grid_height = children.get(1).map_or(0., |b| f32::from(b.size.height));
                    if actual > 0.
                        && ((width - actual).abs() > 0.5 || (height - grid_height).abs() > 0.5)
                    {
                        let weak = weak.clone();
                        cx.defer(move |cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.guest.width = actual;
                                this.guest.height = grid_height;
                                // Reapply the guest's percentage once the new number
                                // of rows and the new viewport have both been laid out.
                                this.place_mirror(cx);
                                cx.notify();
                            });
                        });
                    }
                }
            })
    }
}

#[::core::prelude::v1::test]
fn guest_primary_actions_set_hover_only_once() {
    // GPUI panics on construction when a second hover callback is installed.
    for id in ["guest-watch", "guest-replace"] {
        let _button = primary(id, Theme::new("sage", false));
    }
}
