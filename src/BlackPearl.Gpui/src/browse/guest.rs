//! The owner follows inside their own Library. Only IDs from the owner's
//! immutable offer are mapped back to local cards. Remote catalog pages never
//! enter this code.
use super::*;
use std::sync::Arc;

#[derive(Clone, Copy)]
pub(crate) enum LibraryAction {
    Follow,
    Stop,
    Permissions,
}
impl EventEmitter<LibraryAction> for Browse {}

#[derive(Clone, Default, PartialEq)]
pub(crate) struct LibraryActivity {
    pub label: String,
    pub button: Option<String>,
    pub following: bool,
    pub loading: bool,
    pub mirror: Option<Mirror>,
}

#[derive(Clone, PartialEq)]
pub(crate) struct Cursor {
    pub grid: (f32, f32),
    pub card: Option<(String, f32, f32)>,
}

#[derive(Clone, Default, PartialEq)]
pub(crate) struct Mirror {
    pub ids: Arc<[String]>,
    pub query: String,
    pub category: u8,
    pub series: Option<String>,
    pub season: Option<i32>,
    pub selected: Option<String>,
    pub hovered: Option<String>,
    pub fraction: f32,
    pub pointer: Option<Cursor>,
}

#[derive(Default)]
pub(super) struct Owner {
    activity: Option<LibraryActivity>,
    current: Option<Mirror>,
    pending_scroll: bool,
    extent: Pixels,
    motion: Option<(Cursor, std::time::Instant)>,
}

impl Mirror {
    fn same_grid(&self, other: &Self) -> bool {
        self.query == other.query
            && self.category == other.category
            && self.series == other.series
            && self.season == other.season
            && Arc::ptr_eq(&self.ids, &other.ids)
    }

    fn routes(&self, db: &Catalog) -> Vec<Location> {
        let search = self.series.is_none() && !self.query.is_empty();
        let mut loc = Location::new(if search {
            BrowsePage::Search
        } else {
            BrowsePage::Library
        });
        let category = match self.category {
            1 => Category::Movies,
            2 => Category::Shows,
            3 => Category::Anime,
            _ => Category::All,
        };
        if search {
            loc.search.category = category;
            loc.search.query = self.query.clone();
        } else {
            loc.category = category;
        }
        let mut routes = vec![];
        if let Some(id) = &self.series {
            routes.push(loc.clone());
            loc.series = Some(id.clone());
            if self.season.is_some() {
                routes.push(loc.clone());
                loc.season = self.season;
            }
        }
        if let Some(id) = self
            .selected
            .as_ref()
            .filter(|id| self.ids.contains(id) && available(db, id).is_some())
        {
            routes.push(loc.clone());
            loc.detail = Some(id.clone());
        }
        routes.push(loc);
        routes
    }

    fn cards(&self, db: &Catalog) -> Vec<Card> {
        let parent = self.series.as_deref().and_then(|id| db.title(id));
        if self.series.is_some() && parent.is_none() {
            return vec![];
        }
        let mut seasons = std::collections::HashMap::new();
        if parent.is_some() && self.season.is_none() {
            let mut location = Location::new(BrowsePage::Library);
            location.series = self.series.clone();
            for card in db.browse(&location) {
                if let Level::Season(n) = card.level {
                    seasons.insert(n, card);
                }
            }
        }
        self.ids
            .iter()
            .filter_map(|id| {
                let index = available(db, id)?;
                let item = &db.items[index];
                let mut card = if let Some(parent) = parent {
                    if db.title_for.get(&index) != db.title_for.get(&parent.main) {
                        return None;
                    }
                    let season = item.season.unwrap_or(-1);
                    if let Some(expected) = self.season {
                        if season != expected {
                            return None;
                        }
                        db.card(vec![index], Level::File)
                    } else {
                        seasons.remove(&season)?
                    }
                } else {
                    db.title(id)?.clone()
                };
                // The full catalog can group versions the guest saw separately.
                // Keep the actual offered version as the target of an owner click.
                card.main = index;
                Some(card)
            })
            .collect()
    }
}

fn available(db: &Catalog, id: &str) -> Option<usize> {
    let i = *db.by_id.get(id)?;
    let m = &db.items[i];
    (m.available && !m.is_virtual && !m.is_extra && m.extra_of.is_none() && !m.is_music())
        .then_some(i)
}

impl Browse {
    pub(crate) fn set_activity(
        &mut self,
        activity: Option<LibraryActivity>,
        visible: bool,
        cx: &mut Context<Self>,
    ) {
        if self.owner.activity == activity {
            return;
        }
        self.owner.activity = activity;
        let mirror = self.owner.activity.as_ref().and_then(|a| a.mirror.clone());
        if let Some(mirror) = mirror {
            if visible {
                self.mirror(mirror, cx);
            }
        } else if self.owner.activity.as_ref().is_some_and(|a| a.loading) {
            // Hold the last loaded rows while the next offer is projected.
            // Replacing them with the full library here flashes on every page.
            if let Some(current) = &mut self.owner.current {
                current.pointer = None;
                current.hovered = None;
            }
        } else if self.owner.current.take().is_some() {
            self.restore_library(cx);
        }
        cx.notify();
    }

    pub(super) fn resume_mirror(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(mirror) = self.owner.activity.as_ref().and_then(|a| a.mirror.clone()) else {
            return false;
        };
        self.owner.current = None;
        self.mirror(mirror, cx);
        true
    }

    fn mirror(&mut self, mirror: Mirror, cx: &mut Context<Self>) {
        let changed = self
            .owner
            .current
            .as_ref()
            .is_none_or(|old| !old.same_grid(&mirror) || old.selected != mirror.selected);
        self.owner.pending_scroll |= changed
            || self
                .owner
                .current
                .as_ref()
                .is_none_or(|old| old.fraction != mirror.fraction);
        if changed || self.owner.pending_scroll || mirror.pointer.is_none() {
            self.owner.motion = None;
        } else if let Some(old) = &self.owner.current
            && old.pointer != mirror.pointer
        {
            self.owner.motion = old.pointer.clone().map(|p| (p, std::time::Instant::now()));
        }
        self.owner.current = Some(mirror);
        if !changed {
            return;
        }
        let mut routes = self.owner.current.as_ref().unwrap().routes(&self.db);
        let location = routes.pop().unwrap();
        let page = if location.detail.is_some() {
            BrowsePage::Library
        } else {
            location.page
        };
        self.history = routes.into_iter().map(Route::new).collect();
        self.route = Route::new(location);
        self.refresh(cx);
        cx.emit(BrowseEvent::PageChanged(page));
    }

    pub(super) fn mirroring(&self) -> bool {
        self.owner.current.is_some()
    }
    pub(super) fn mirror_cards(&self) -> Option<Vec<Card>> {
        self.owner.current.as_ref().map(|v| v.cards(&self.db))
    }
    pub(super) fn guest_hovered(&self, id: &str) -> bool {
        self.owner
            .current
            .as_ref()
            .and_then(|m| m.hovered.as_deref())
            == Some(id)
    }

    fn restore_library(&mut self, cx: &mut Context<Self>) {
        self.owner.pending_scroll = false;
        if self.route.location.detail.is_none() {
            // Keep this route's existing scroll handle and its absolute offset.
            self.refresh(cx);
        }
    }

    pub(super) fn detach_guest(&mut self, restore: bool, cx: &mut Context<Self>) {
        let Some(activity) = self.owner.activity.as_mut().filter(|a| a.following) else {
            return;
        };
        activity.following = false;
        activity.loading = false;
        activity.mirror = None;
        activity.button = None;
        if self.owner.current.take().is_some() && restore {
            self.restore_library(cx);
        }
        cx.emit(LibraryAction::Stop);
        cx.notify();
    }

    pub(super) fn activity_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let a = self.owner.activity.as_ref()?;
        let t = self.theme;
        let following = a.following;
        Some(
            row()
                // GPUI activates the focused button on key-up. Keep its key-down
                // away from the grid's independent Enter/Space shortcuts.
                .on_key_down(|event, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                    }
                })
                .flex_none()
                .min_w_0()
                .gap(px(8.))
                .px(px(12.))
                .py(px(6.))
                .mb(px(12.))
                .rounded(px(10.))
                .bg(t.accent_soft)
                .child(icon(0xe716, 14., t.accent))
                .child(
                    text(a.label.clone(), 14., t.ink)
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                )
                .child(
                    quiet("library-permissions", t)
                        .bg(t.accent_soft)
                        .text_color(t.ink)
                        .child("Permissions")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(LibraryAction::Permissions))),
                )
                .when_some(a.button.clone(), |d, label| {
                    d.child(
                        control("library-follow", t)
                            .max_w(px(190.))
                            .h(px(34.))
                            .px(px(12.))
                            .child(div().truncate().child(label))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if following {
                                    this.detach_guest(true, cx)
                                } else {
                                    cx.emit(LibraryAction::Follow)
                                }
                            })),
                    )
                }),
        )
    }
}

fn pointer_in_grid(
    pointer: &Cursor,
    position: Option<usize>,
    columns: usize,
    wide: bool,
    offset: f32,
    width: f32,
    height: f32,
) -> (f32, f32) {
    if let (Some((_, x, y)), Some(index)) = (&pointer.card, position) {
        let (w, h) = if wide { (314., 296.) } else { (194., 330.) };
        let left = (index % columns) as f32 * w;
        let top = (index / columns) as f32 * h + offset;
        let at = (left + x * (w - 14.), top + y * (h - 18.));
        if (0. ..=width).contains(&at.0) && (0. ..=height).contains(&at.1) {
            return at;
        }
    }
    (pointer.grid.0 * width, pointer.grid.1 * height)
}

fn glide(start: (f32, f32), end: (f32, f32), elapsed: std::time::Duration) -> ((f32, f32), bool) {
    let t = (elapsed.as_secs_f32() / 0.060).min(1.);
    (
        (
            start.0 + (end.0 - start.0) * t,
            start.1 + (end.1 - start.1) * t,
        ),
        t < 1.,
    )
}

impl Browse {
    pub(super) fn guest_overlay(
        &self,
        wide: bool,
        columns: usize,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !self.owner.activity.as_ref().is_some_and(|a| a.following) {
            return None;
        }
        let handle = self.route.grid.0.borrow().base_handle.clone();
        let mirror = self.owner.current.as_ref();
        let fraction = mirror.map(|m| m.fraction);
        let pointer = mirror.and_then(|m| m.pointer.clone());
        let card_position = |pointer: &Cursor| {
            pointer.card.as_ref().and_then(|(id, _, _)| {
                self.cards
                    .iter()
                    .position(|c| &self.db.items[c.main].id == id)
            })
        };
        let position = pointer.as_ref().and_then(card_position);
        let motion = self
            .owner
            .motion
            .as_ref()
            .filter(|(_, at)| at.elapsed().as_millis() < 60)
            .map(|(p, at)| (p.clone(), card_position(p), *at));
        let pending = self.owner.pending_scroll;
        let extent = self.owner.extent;
        let t = self.theme;
        let weak = cx.weak_entity();
        Some(
            gpui::canvas(
                move |_, _, cx| {
                    let bounds = handle.bounds();
                    let max = handle.max_offset().y;
                    // The list has laid out now, including new column counts after resizing.
                    if let Some(fraction) = fraction
                        && (pending || extent != max)
                    {
                        let weak = weak.clone();
                        let handle = handle.clone();
                        cx.defer(move |cx| {
                            let _ = weak.update(cx, |this, cx| {
                                if this
                                    .owner
                                    .current
                                    .as_ref()
                                    .is_some_and(|v| v.fraction == fraction)
                                {
                                    this.owner.pending_scroll = false;
                                    this.owner.extent = max;
                                    handle.set_offset(point(px(0.), -max * fraction));
                                    cx.notify();
                                }
                            });
                        });
                    }
                    (bounds, handle.offset().y, max, weak)
                },
                move |area, (bounds, offset, max, weak), window, _| {
                    // Listen during capture, before the list or floating scrollbar
                    // consumes the gesture. The original input still scrolls the list.
                    let scroll = weak.clone();
                    window.on_mouse_event(move |e: &gpui::ScrollEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Capture && bounds.contains(&e.position) {
                            let _ = scroll.update(cx, |this, cx| this.detach_guest(true, cx));
                        }
                    });
                    window.on_mouse_event(move |e: &gpui::MouseDownEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Capture
                            && e.button == MouseButton::Left
                            && max > px(0.)
                            && area.contains(&e.position)
                            && e.position.x >= area.right() - px(10.)
                        {
                            let _ = weak.update(cx, |this, cx| this.detach_guest(true, cx));
                        }
                    });
                    if let Some(pointer) = pointer {
                        let locate = |p: &Cursor, i| {
                            pointer_in_grid(
                                p,
                                i,
                                columns,
                                wide,
                                f32::from(offset),
                                f32::from(bounds.size.width),
                                f32::from(bounds.size.height),
                            )
                        };
                        let mut position = locate(&pointer, position);
                        if let Some((old, index, started)) = motion {
                            let (at, moving) =
                                glide(locate(&old, index), position, started.elapsed());
                            position = at;
                            if moving {
                                window.request_animation_frame();
                            }
                        }
                        let (x, y) = position;
                        let at = bounds.origin + point(px(x), px(y));
                        for (radius, color) in [(6., t.ink), (4., t.accent)] {
                            let circle = gpui::Bounds::new(
                                at - point(px(radius), px(radius)),
                                gpui::size(px(radius * 2.), px(radius * 2.)),
                            );
                            window.paint_quad(gpui::fill(circle, color).corner_radii(px(radius)));
                        }
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
    }
}

impl Browse {
    pub(super) fn leave_mirror(&mut self, page: BrowsePage, cx: &mut Context<Self>) {
        if page == BrowsePage::Search {
            self.detach_guest(false, cx);
        }
        self.owner.current = None;
        self.owner.pending_scroll = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Catalog {
        Catalog::new(vec![
            MediaItem {
                id: "movie".into(),
                title: "Harbor Lights".into(),
                ..Default::default()
            },
            MediaItem {
                id: "other".into(),
                title: "Another Harbor".into(),
                ..Default::default()
            },
            MediaItem {
                id: "lost".into(),
                title: "Unavailable".into(),
                available: false,
                ..Default::default()
            },
            MediaItem {
                id: "wanted".into(),
                title: "Wanted".into(),
                is_virtual: true,
                ..Default::default()
            },
            MediaItem {
                id: "one".into(),
                title: "Beacon".into(),
                kind: "Show".into(),
                series: Some("Beacon".into()),
                show_id: Some("Beacon".into()),
                season: Some(1),
                episode: Some(1),
                ..Default::default()
            },
            MediaItem {
                id: "two".into(),
                title: "Beacon".into(),
                kind: "Show".into(),
                series: Some("Beacon".into()),
                show_id: Some("Beacon".into()),
                season: Some(2),
                episode: Some(1),
                ..Default::default()
            },
        ])
    }

    #[test]
    fn owner_search_retains_guest_category_and_loaded_order_and_stop_restores_results() {
        let db = catalog();
        let mut view = Mirror {
            query: "Harbor".into(),
            category: 1,
            ids: vec!["movie".into()].into(),
            selected: Some("other".into()),
            ..Default::default()
        };
        let routes = view.routes(&db);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].page, BrowsePage::Search);
        assert_eq!(routes[0].search.category, Category::Movies);
        assert_eq!(routes[0].search.query, "Harbor");
        assert_eq!(view.cards(&db).len(), 1);
        assert_eq!(db.browse(&routes[0]).len(), 2);
        view.selected = Some("movie".into());
        let routes = view.routes(&db);
        assert_eq!(routes.len(), 2);
        assert!(routes[0].detail.is_none());
        assert_eq!(routes[1].detail.as_deref(), Some("movie"));
        view.ids = vec![
            "missing".into(),
            "wanted".into(),
            "movie".into(),
            "lost".into(),
            "other".into(),
        ]
        .into();
        let cards = view.cards(&db);
        assert_eq!(cards.len(), 2);
        assert_eq!(db.items[cards[0].main].id, "movie");
        assert_eq!(db.items[cards[1].main].id, "other");
        view.selected = Some("lost".into());
        assert_eq!(view.routes(&db).len(), 1);
    }

    #[test]
    fn seasons_use_local_parent_and_detail_trail_and_ignore_foreign_ids() {
        let db = catalog();
        let mut view = Mirror {
            series: Some("one".into()),
            ids: vec!["one".into(), "two".into(), "movie".into()].into(),
            ..Default::default()
        };
        assert_eq!(
            view.cards(&db).iter().map(|c| c.level).collect::<Vec<_>>(),
            vec![Level::Season(1), Level::Season(2)]
        );
        view.season = Some(2);
        view.selected = Some("two".into());
        let cards = view.cards(&db);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].level, Level::File);
        let routes = view.routes(&db);
        assert_eq!(routes.len(), 4);
        assert!(routes[0].series.is_none());
        assert_eq!(routes[1].series.as_deref(), Some("one"));
        assert_eq!(routes[2].season, Some(2));
        assert_eq!(routes[3].detail.as_deref(), Some("two"));
        view.series = Some("removed".into());
        assert!(view.cards(&db).is_empty());
    }

    #[test]
    fn private_pointer_tracks_card_across_reflow_or_falls_back_to_grid() {
        let from = (15., 25.);
        let to = (25., 55.);
        for (ms, expected) in [(0, from), (30, (20., 40.)), (60, to), (90, to)] {
            assert_eq!(
                glide(from, to, std::time::Duration::from_millis(ms)),
                (expected, ms < 60)
            );
        }
        let p = Cursor {
            grid: (0.5, 0.25),
            card: Some(("movie".into(), 0.75, 0.5)),
        };
        assert_eq!(
            pointer_in_grid(&p, Some(2), 3, false, 0., 600., 400.),
            (523., 156.)
        );
        assert_eq!(
            pointer_in_grid(&p, Some(2), 2, false, -300., 400., 400.),
            (135., 186.)
        );
        assert_eq!(
            pointer_in_grid(&p, Some(2), 2, true, -296., 620., 400.),
            (225., 139.)
        );
        for slot in [None, Some(23)] {
            assert_eq!(
                pointer_in_grid(&p, slot, 3, false, 0., 600., 400.),
                (300., 100.)
            );
        }
    }
}
