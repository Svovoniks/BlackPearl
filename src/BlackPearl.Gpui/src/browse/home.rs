use super::*;
use sha2::{Digest, Sha256};
use std::{cmp::Reverse, sync::Arc, time::Instant};

pub(super) const MYSTERY: [&[&str]; 3] = [
    &["anything", "a movie", "a show", "an anime"],
    &[
        "of any length",
        "under 30 minutes long",
        "under 2 hours long",
        "for a long night",
    ],
    &["haven't started", "watched before"],
];
impl Catalog {
    pub(super) fn home_pick(&self, c: &Card) -> usize {
        // Continue uses the same file as the time left and episode label.
        // A rewatch may be on another copy of the preferred episode.
        c.next
            .unwrap_or_else(|| self.playable(c).first().copied().unwrap_or(c.main))
    }

    pub(crate) fn matches_pick(&self, i: usize, [kind, length, seen]: [usize; 3]) -> bool {
        let c = &self.titles[i];
        let m = &self.items[c.main];
        if usize::from(c.started) != seen
            || kind > 0 && m.kind != ["", "Movie", "Show", "Anime"][kind]
        {
            return false;
        }
        let minutes = c
            .files
            .iter()
            .map(|&i| &self.items[i])
            .filter(|m| m.available && !m.is_virtual)
            .map(runtime)
            .find(|&min| min > 0)
            .unwrap_or(0);
        match length {
            1 => matches!(minutes, 1..=30),
            2 => matches!(minutes, 1..=120),
            3 if m.series.is_some() => self.playable(c).len() >= 6,
            3 => minutes > 120,
            _ => true,
        }
    }
}

const KINDS: [&str; 3] = ["Anime", "Show", "Movie"];

#[derive(Default)]
pub(super) struct Home {
    continuing: Vec<usize>,
    // Slot zero is Resume (See all when empty). A pill keeps its focus
    // as a new title takes its place.
    focus: Vec<FocusHandle>,
    unseen: Vec<usize>,
    seen: Vec<usize>,
    unwatched: Vec<usize>,
    removed: bool,
    rows: [Vec<usize>; 3],
    seeds: [u32; 3],
    expanded: bool,
    shelves: [ScrollHandle; 4],
    pub choice: [usize; 3],
    pub fixed: bool,
    pick: Option<String>,
    flip: Option<(Instant, Option<String>)>,
    can_draw: bool,
    mystery_art: RefCell<Option<MysteryArt>>,
}

// Keep the glow separate so it stretches with the panel while the deck stays
// the same size. GPUI caches these SVGs and rasterizes them off the UI thread.
struct MysteryArt {
    theme: Theme,
    glow: Arc<gpui::Image>,
    backs: [Arc<gpui::Image>; 2],
}

impl MysteryArt {
    fn new(theme: Theme) -> Self {
        let accent = u32::from(theme.accent.to_rgb()) >> 8;
        let soft = u32::from(theme.accent_soft.to_rgb()) >> 8;
        let svg = |doc: String| {
            Arc::new(gpui::Image::from_bytes(
                gpui::ImageFormat::Svg,
                doc.into_bytes(),
            ))
        };
        let glow = svg(format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="100">
            <defs><radialGradient id="light" gradientTransform="translate(.82 .5) scale(.4 .8)" cx="0" cy="0" r="1">
                <stop offset="0" stop-color="#{accent:06x}" stop-opacity=".22"/>
                <stop offset="1" stop-color="#{accent:06x}" stop-opacity="0"/>
            </radialGradient></defs>
            <rect width="320" height="100" fill="url(#light)"/>
        </svg>"##
        ));
        // MainWindow.xaml: rotate each 128 × 190 card around its bottom
        // midpoint. The extra area around the deck is for SoftShadow.Card.
        // Rasterize the two backs once so the flip can slide them
        // independently without constructing a new SVG on every frame.
        let backs = [(-60, 8, -11), (120, 164, 11)].map(|(left, x, angle)| svg(format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="240" height="274" viewBox="{left} -30 240 274">
            <defs>
                <filter id="shadow" x="-25%" y="-20%" width="150%" height="140%">
                    <feGaussianBlur stdDeviation="8"/>
                </filter>
                <linearGradient id="stripes" gradientUnits="userSpaceOnUse" x1="1" y1="1" x2="14" y2="14" spreadMethod="repeat">
                    <stop offset="0" stop-opacity="0"/>
                    <stop offset=".5" stop-opacity="0"/>
                    <stop offset=".5" stop-color="#{accent:06x}" stop-opacity=".122"/>
                    <stop offset="1" stop-color="#{accent:06x}" stop-opacity=".122"/>
                </linearGradient>
                <g id="back">
                    <rect y="6" width="128" height="190" rx="11" opacity=".35" filter="url(#shadow)"/>
                    <rect x=".5" y=".5" width="127" height="189" rx="11" fill="#{soft:06x}" stroke="#{accent:06x}" stroke-opacity=".35"/>
                    <rect x="1" y="1" width="126" height="188" rx="10" fill="url(#stripes)"/>
                    <text x="64" y="113" text-anchor="middle" font-family="Segoe UI, Noto Sans, sans-serif" font-size="46" font-weight="bold" fill="#{accent:06x}" opacity=".55">?</text>
                </g>
            </defs>
            <use xlink:href="#back" transform="translate({x} 8) rotate({angle} 64 190)"/>
        </svg>"##
        )));
        Self { theme, glow, backs }
    }
}

// The face swaps at the narrowest point. The backs take a little
// longer to fan out, as in the original desktop deck.
struct Flip {
    old_face: bool,
    face_width: f32,
    gather: f32,
    opacity: f32,
}

impl Flip {
    const FOLD: f32 = 170.;
    const END: f32 = Self::FOLD + 420.;

    fn at(ms: f32) -> Self {
        if ms < Self::FOLD {
            let gather = (ms / Self::FOLD).powi(2);
            Self {
                old_face: true,
                face_width: 1. - gather,
                gather,
                opacity: 1. - 0.75 * (ms / 130.).min(1.),
            }
        } else {
            let elapsed = ms - Self::FOLD;
            let remaining = |duration: f32| (1. - elapsed / duration).max(0.).powi(3);
            Self {
                old_face: false,
                face_width: 1. - remaining(300.),
                gather: remaining(420.),
                opacity: 0.25 + 0.75 * (elapsed / 220.).min(1.),
            }
        }
    }
}

impl Home {
    /// Only recency changed. Keep the existing shelves, focus handles and
    /// mystery pick while moving a resumed title up the 20-card strip.
    pub fn promote(&mut self, db: &Catalog, index: usize) {
        let title = &db.titles[index];
        let item = &db.items[title.main];
        if self.continuing.first() == Some(&index)
            || !title.started
            || title.hidden
            || title.next.is_none()
            || !item.available
            || item.is_music()
            || item.is_virtual
        {
            return;
        }
        self.continuing.retain(|&i| i != index);
        let at = self
            .continuing
            .partition_point(|&i| db.titles[i].last_played > title.last_played);
        self.continuing.insert(at, index);
        self.continuing.truncate(20);
    }

    fn collect_titles(&mut self, db: &Catalog) {
        self.continuing.clear();
        self.seen.clear();
        self.unseen.clear();
        self.unwatched.clear();
        self.removed = false;
        for (i, c) in db.titles.iter().enumerate() {
            let m = &db.items[c.main];
            if !m.available || m.is_music() || m.is_virtual {
                continue;
            }
            if c.started {
                self.seen.push(i);
                if c.next.is_some() {
                    if !c.hidden {
                        self.continuing.push(i);
                    } else {
                        self.removed = true;
                        if c.home_unwatched {
                            self.unwatched.push(i);
                        }
                    }
                }
            } else {
                self.unseen.push(i);
            }
        }
        self.continuing
            .sort_by_key(|&i| Reverse(db.titles[i].last_played));
        self.continuing.truncate(20);
        let newest = |&i: &usize| {
            let c = &db.titles[i];
            (Reverse(c.added), db.items[c.main].title_key())
        };
        self.unseen.sort_by_cached_key(newest);
        self.unwatched.extend(self.unseen.iter().take(30));
        self.unwatched.sort_by_cached_key(newest);
    }

    pub fn rebuild(&mut self, db: &Catalog, cx: &gpui::App) {
        self.collect_titles(db);
        self.focus.resize_with(self.continuing.len().max(1), || {
            cx.focus_handle().tab_stop(true)
        });
        for i in 0..3 {
            if self.seeds[i] == 0 {
                self.seeds[i] = rand::random();
            }
            self.suggest(db, i);
        }
        self.draw(db, false);
    }
    fn suggest(&mut self, db: &Catalog, row: usize) {
        let seed = self.seeds[row];
        self.rows[row] = self
            .unseen
            .iter()
            .copied()
            .filter(|&i| db.items[db.titles[i].main].kind == KINDS[row])
            .collect();
        self.rows[row].sort_by_cached_key(|&i| {
            let key = db.items[db.titles[i].main].title_key();
            Sha256::digest(format!("{seed}:suggestions:{key}"))
        });
        self.rows[row].truncate(7);
    }
    // The folding face is only artwork. Actions always resolve the latest draw,
    // including when another click arrives before GPUI has repainted.
    fn current_pick<'a>(&self, db: &'a Catalog) -> Option<&'a Card> {
        db.title(self.pick.as_deref()?)
    }

    pub fn turn_card(&mut self, db: &Catalog, redraw: bool, reduced: bool) {
        let before = self.pick.clone();
        self.draw(db, redraw);
        if reduced {
            self.flip = None;
        } else if !self
            .flip
            .as_ref()
            .is_some_and(|(time, _)| time.elapsed().as_secs_f32() * 1000. < Flip::FOLD)
        {
            // Repeated clicks during the fold update only the reveal.
            self.flip = Some((Instant::now(), before));
        }
    }

    fn draw(&mut self, db: &Catalog, redraw: bool) {
        let pool = || self.unseen.iter().chain(&self.seen).copied();
        let current = self
            .pick
            .as_deref()
            .and_then(|s| db.by_id.get(s))
            .and_then(|i| db.title_for.get(i))
            .copied();
        if !self.fixed
            && (redraw || current.is_none() || !pool().any(|i| db.matches_pick(i, self.choice)))
        {
            let mut options = vec![];
            for seen in 0..2 {
                for kind in 0..4 {
                    for len in 0..4 {
                        let choice = [kind, len, seen];
                        if pool().any(|i| {
                            (!redraw
                                || Some(i) != current
                                || self.unseen.len() + self.seen.len() == 1)
                                && db.matches_pick(i, choice)
                        }) {
                            options.push(choice);
                        }
                    }
                }
            }
            if !options.is_empty() {
                self.choice = options[rand::random_range(0..options.len())];
            }
        }
        let mut matches: Vec<_> = pool()
            .filter(|&i| db.matches_pick(i, self.choice))
            .collect();
        self.can_draw = if self.fixed {
            matches.len() > 1
        } else {
            self.unseen.len() + self.seen.len() > 1
        };
        if !redraw && current.is_some_and(|i| matches.contains(&i)) {
            return;
        }
        if redraw && matches.len() > 1 {
            matches.retain(|i| Some(*i) != current);
        }
        self.pick = if matches.is_empty() {
            None
        } else {
            let i = matches[rand::random_range(0..matches.len())];
            Some(db.items[db.titles[i].main].id.clone())
        };
    }
}
/// WPF's HeroFade starts opaque behind the text, reaches alpha 0xE6 at
/// 38% of the slab and becomes transparent at 80%.
fn hero_fade(t: Theme, radius: f32) -> Div {
    let middle = t.surface.opacity(230. / 255.);
    row()
        .absolute()
        .inset_0()
        .child(
            div()
                .h_full()
                .w(relative(0.38))
                .rounded_l(px(radius))
                .bg(linear_gradient(
                    90.,
                    linear_color_stop(t.surface, 0.),
                    linear_color_stop(middle, 1.),
                )),
        )
        .child(div().h_full().w(relative(0.42)).bg(linear_gradient(
            90.,
            linear_color_stop(middle, 0.),
            linear_color_stop(t.surface.opacity(0.), 1.),
        )))
}

fn watched_tint(t: Theme, progress: f32, radius: f32) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            if progress > 0. {
                let fade_end = progress + 28. / f32::from(bounds.size.width).max(1.);
                let light = linear_gradient(
                    90.,
                    linear_color_stop(t.accent.opacity(0.18), progress),
                    linear_color_stop(t.accent.opacity(0.), fade_end),
                );
                window.paint_quad(gpui::fill(bounds, light).corner_radii(px(radius)));
            }
        },
    )
    .absolute()
    .inset_0()
}

fn duration(minutes: i32) -> String {
    if minutes >= 60 {
        format!("{} h {:02} m", minutes / 60, minutes % 60)
    } else {
        format!("{minutes} min")
    }
}
fn left(m: &MediaItem) -> Option<String> {
    if m.position_ms < 10_000 || runtime(m) <= 0 {
        return None;
    }
    let remaining = i64::from(runtime(m)) * 60_000 - m.position_ms;
    Some(duration(
        ((remaining.max(0) + 59_999) / 60_000).max(1) as i32
    ))
}
fn continue_detail(m: &MediaItem) -> String {
    let mut detail = String::new();
    if let Some(ep) = m.episode {
        if let Some(s) = m.season {
            detail.push_str(&format!("S{s} E{ep} · "));
        } else {
            detail.push_str(&format!("Episode {ep} · "));
        }
    }
    if let Some(d) = left(m) {
        detail.push_str(&format!("{d} left"));
    } else if m.position_ms >= 10_000 {
        detail.push_str("In progress");
    } else if m.episode.is_some() {
        detail.push_str("Up next");
    } else {
        detail.push_str("Not started");
    }
    detail
}

/// WPF excludes the space between words when checking whether the word
/// before it fits. GPUI can wrap that whole word when only the space
/// overflows. Break at the space in that case, preserving the stored title.
fn hero_title(window: &Window, title: &str, size: f32, width: Pixels) -> String {
    let mut text = title.to_owned();
    if !text.contains(' ') || text.contains(['\r', '\n']) {
        return text;
    }
    let line = window.text_system().layout_line(
        text.clone(),
        px(size),
        &[crate::theme::display_style().to_run(text.len())],
        None,
    );
    if let Some(end) = line.index_for_x(width)
        && end > 0
        && text.as_bytes().get(end) == Some(&b' ')
    {
        text.replace_range(end..end + 1, "\n");
    }
    text
}

impl Browse {
    fn facts(&self, c: &Card) -> String {
        let m = &self.db.items[c.main];
        let mut facts = Vec::new();
        if m.series.is_some() {
            facts.push(count(self.db.playable(c).len(), "episode"));
        } else if runtime(m) > 0 {
            facts.push(duration(runtime(m)));
        }
        if let Some(y) = m.year {
            facts.push(y.to_string());
        }
        facts.join(" · ")
    }
    pub(super) fn play_pick(&self, c: &Card) -> BrowseEvent {
        // Start the chosen episode with normal show controls and countdown.
        // Only explicit Play all selections create a temporary queue.
        let pick = self.db.home_pick(c);
        BrowseEvent::Play(self.db.items[pick].id.clone())
    }
    pub(super) fn continue_card(&self, slot: usize) -> Option<(&Card, &MediaItem)> {
        let c = self.db.titles.get(*self.home.continuing.get(slot)?)?;
        Some((c, &self.db.items[c.next.unwrap_or(c.main)]))
    }

    pub(super) fn resume_label(m: &MediaItem) -> &'static str {
        if m.position_ms >= 10_000 {
            "Resume"
        } else if m.series.is_some() {
            "Play next episode"
        } else {
            "Play"
        }
    }

    pub(super) fn focus_continue(&self, slot: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(target) = self.home.focus.get(slot) {
            target.focus(window, cx);
        }
    }

    pub(super) fn remove_continue(
        &mut self,
        slot: usize,
        keyboard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((card, item)) = self.continue_card(slot) else {
            return;
        };
        let event = BrowseEvent::HideContinue {
            id: item.id.clone(),
            title: card.title.clone(),
        };
        if keyboard {
            // The list refreshes asynchronously. Focus an existing slot that
            // will still be present after it shrinks, or Resume for the last pill.
            if self.home.continuing.len() == 1 || slot > 0 || self.focus.is_focused(window) {
                let target = slot.min(self.home.continuing.len().saturating_sub(2));
                self.focus_continue(target, window, cx);
            }
        }
        self.menu = None;
        cx.emit(event);
        cx.notify();
    }

    fn continue_target(&self, target: Div, slot: usize, cx: &Context<Self>) -> Div {
        // The keyboard menu opens at its card, even if the pointer is on another screen.
        let anchor = Rc::new(std::cell::Cell::new(Point::default()));
        let bounds = anchor.clone();
        target
            .on_children_prepainted(move |children, _, _| {
                let child = if slot == 0 {
                    children.last()
                } else {
                    children.first()
                };
                if let Some(b) = child {
                    bounds.set(b.bottom_left());
                }
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.show_menu(
                        Menu::Continue {
                            slot,
                            keyboard: false,
                        },
                        e.position,
                        window,
                        cx,
                    );
                }),
            )
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                let key = &e.keystroke;
                if key.key == "menu" || (key.key == "f10" && key.modifiers.shift) {
                    this.show_menu(
                        Menu::Continue {
                            slot,
                            keyboard: true,
                        },
                        anchor.get(),
                        window,
                        cx,
                    );
                } else if slot > 0 && key.key == "delete" {
                    this.remove_continue(slot, true, window, cx);
                } else {
                    return;
                }
                cx.stop_propagation();
            }))
    }

    pub(super) fn home_view(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        // Keep the real navigation and reserve the hero and shelf space.
        // Empty-library actions are only valid after a successful read.
        match self.state {
            CatalogState::Loading => {
                return col()
                    .size_full()
                    .pr(px(8.))
                    .overflow_hidden()
                    .child(
                        div()
                            .w_full()
                            .h(px(340.))
                            .flex_none()
                            .rounded(px(20.))
                            .bg(t.surface),
                    )
                    .child(self.pending_posters().mt(px(32.)))
                    .into_any_element();
            }
            CatalogState::Failed => return self.unavailable().into_any_element(),
            CatalogState::Ready => {}
        }
        let mut page = col().w_full().pr(px(8.)).pb(px(16.));
        if self.db.items.is_empty() {
            page = page.child(
                text("Add a folder to find something to watch.", 14., t.muted)
                    .line_height(px(21.))
                    .mb(px(14.)),
            );
        }
        if let Some(&i) = self.home.continuing.first() {
            page = page.child(self.hero(i, window, cx));
        } else {
            let intro = if self.home.removed {
                "You removed everything from Continue watching. A title comes back here once you play it."
            } else {
                "Your unfinished movies and shows will appear here once you start watching."
            };
            page = page.child(text(intro, 14., t.muted).line_height(px(21.)).mb(px(22.)));
        }
        if self.home.continuing.len() > 1 {
            page = page.child(self.strip(cx));
        }
        if !self.home.unwatched.is_empty() {
            page = page
                .child(
                    row()
                        .items_end()
                        .child(semibold("Unwatched", 22., t.ink).line_height(px(30.)))
                        .child(space())
                        .child(
                            quiet("see-unwatched", t)
                                .when(self.home.continuing.is_empty(), |s| {
                                    s.track_focus(&self.home.focus[0])
                                })
                                .text_size(px(12.5))
                                .text_color(t.accent)
                                .gap(px(6.))
                                .px(px(8.))
                                .h(px(25.))
                                .child("See all")
                                .child(icon(0xe76c, 9., t.accent))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let mut loc = Location::new(BrowsePage::Search);
                                    loc.search.filters[6] = "Unwatched".into();
                                    this.push(loc, cx);
                                })),
                        ),
                )
                .child(
                    self.shelf(
                        0,
                        self.home.unwatched.len() as f32 * 154.,
                        row()
                            .id("unwatched-row")
                            .items_start()
                            .gap(px(14.))
                            .w_full()
                            .overflow_x_scroll()
                            .restrict_scroll_to_axis()
                            .pt(px(10.))
                            .pr(px(14.))
                            .pb(px(26.))
                            .mb(px(8.))
                            .children(
                                self.home
                                    .unwatched
                                    .iter()
                                    .map(|&i| self.home_tile(i, 0, cx)),
                            ),
                        cx,
                    ),
                );
        }
        page = page.child(self.mystery(window, cx)).child(
            row()
                .mb(px(16.))
                .flex_wrap()
                .items_end()
                .child(semibold("Recommended for you", 22., t.ink).line_height(px(29.)))
                .child(space())
                .child(text("From your library, not started yet", 12., t.muted).mb(px(3.))),
        );
        if self.home.rows.iter().all(Vec::is_empty) {
            page = page.child(
                text(
                    "Everything here has been started. Try a mystery pick or browse your library.",
                    14.,
                    t.muted,
                )
                .line_height(px(21.))
                .mb(px(16.)),
            );
        }
        for (n, indices) in self.home.rows.iter().enumerate() {
            let Some(&spot) = indices.first() else {
                continue;
            };
            let category = Category::for_kind(KINDS[n]);
            let mut section = col().relative().flex_none();
            if let Some(path) = self.db.titles[spot].art.as_ref()
                && let Some(backdrop) = artwork::home_backdrop(path, true, window, cx)
            {
                section = section.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(-40.))
                        .w(px(720.))
                        .h(px(380.))
                        .child(backdrop),
                );
            }
            section = section
                .child(
                    row()
                        .mb(px(12.))
                        .flex_wrap()
                        .child(semibold(category.label(), 19., t.ink))
                        .child(space())
                        .child(
                            quiet(("suggest", n), t)
                                .child(icon(0xe72c, 12., t.muted))
                                .child("New suggestions")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.home.seeds[n] = rand::random();
                                    this.home.suggest(&this.db, n);
                                    cx.notify();
                                })),
                        )
                        .child(
                            quiet(("open-kind", n), t)
                                .child("Open in library")
                                .child(icon(0xe76c, 10., t.muted))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let mut loc = Location::new(BrowsePage::Library);
                                    loc.category = category;
                                    this.push(loc, cx);
                                })),
                        ),
                )
                .child(
                    self.shelf(
                        n + 1,
                        416. + (indices.len() - 1) as f32 * 154.,
                        row()
                            .id(("suggestions", n))
                            .items_start()
                            .gap(px(14.))
                            .w_full()
                            .overflow_x_scroll()
                            .restrict_scroll_to_axis()
                            .pt(px(10.))
                            .pr(px(14.))
                            .pb(px(26.))
                            .mb(px(8.))
                            .child(self.spotlight(spot, window, cx).mr(px(2.)))
                            .children(
                                indices
                                    .iter()
                                    .skip(1)
                                    .map(|&i| self.home_tile(i, n + 1, cx)),
                            ),
                        cx,
                    ),
                );
            page = page.child(section);
        }
        div()
            .id("home-scroll")
            .size_full()
            .track_scroll(&self.route.page)
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .child(page)
            .into_any_element()
    }
    fn shelf(
        &self,
        n: usize,
        content_width: f32,
        content: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = self.theme;
        let handle = &self.home.shelves[n];
        let viewport = (self.width - 8.).max(1.);
        let position = -f32::from(handle.offset().x);
        let mut frame = div()
            .relative()
            .w_full()
            .child(content.track_scroll(handle));
        if content_width > viewport {
            for right in [false, true] {
                if !right && position <= 0. || right && position + viewport + 1. >= content_width {
                    continue;
                }
                let target = if right {
                    position + viewport * 0.8
                } else {
                    position - viewport * 0.8
                };
                let offset = target.clamp(0., content_width - viewport);
                frame = frame
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .w(px(64.))
                            .when(right, |s| s.right_0())
                            .when(!right, |s| s.left_0())
                            .bg(fade(t.canvas, if right { 270. } else { 90. })),
                    )
                    .child(
                        center()
                            .id(("shelf-scroll", n * 2 + usize::from(right)))
                            .absolute()
                            .top(px(95.))
                            .when(right, |s| s.right(px(8.)))
                            .when(!right, |s| s.left(px(8.)))
                            .size(px(40.))
                            .map(t.pebble(false, true))
                            .rounded_full()
                            .cursor_pointer()
                            .child(icon(if right { 0xe76c } else { 0xe76b }, 13., t.ink))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.home.shelves[n].set_offset(point(px(-offset), px(0.)));
                                cx.stop_propagation();
                                cx.notify();
                            })),
                    );
            }
        }
        frame
    }

    fn home_tile(&self, i: usize, section: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let t = self.theme;
        let c = &self.db.titles[i];
        col()
            .id(("home-title", self.db.titles.len() * section + i))
            .cursor_pointer()
            .tab_stop(true)
            .flex_none()
            .w(px(140.))
            .text_color(t.ink)
            .hover(move |s| s.text_color(t.accent))
            .child(self.frame(c.art.as_deref(), &c.title, 140., 210., false))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(13.))
                    .line_height(px(17.))
                    .mx(px(2.))
                    .truncate()
                    .mt(px(9.))
                    .child(c.title.clone()),
            )
            .child(
                text(self.facts(c), 11.5, t.muted)
                    .mx(px(2.))
                    .truncate()
                    .mt(px(1.)),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.activate(this.db.titles[i].main, Level::Title, cx)
            }))
    }
    fn hero(&self, i: usize, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let c = &self.db.titles[i];
        let m = &self.db.items[c.next.unwrap_or(c.main)];
        let id = m.id.clone();
        let mut hero = row()
            .relative()
            .w_full()
            .h(px(340.))
            .shadow(t.slab())
            .flex_none()
            .rounded(px(20.))
            .bg(t.surface)
            .overflow_hidden()
            .mb(px(22.));
        if let Some(path) = episode_art(m).or(c.art.as_deref()) {
            if let Some(bg) = artwork::home_backdrop(path, false, window, cx) {
                hero = hero.child(div().absolute().inset_0().flex().child(bg.rounded(px(20.))));
            }
            hero = hero
                .child(
                    div()
                        .absolute()
                        .right_0()
                        .top_0()
                        .bottom_0()
                        .w(px(620.))
                        .max_w_full()
                        .flex()
                        .child(artwork::Cover::new(path, 20.)),
                )
                .child(hero_fade(t, 20.));
        }
        let label = Self::resume_label(m);
        let play = control("hero-play", t)
            .track_focus(&self.home.focus[0])
            .relative()
            .h(px(44.))
            .min_w(px(178.))
            .justify_start()
            .pl(px(20.))
            .pr(px(22.))
            .gap(px(10.))
            .child(watched_tint(t, grid::file_progress(m), 16.))
            .child(icon(0xf5b0, 12., t.accent))
            .child(semibold(label, 14., t.ink))
            .when_some(left(m), |s, left| {
                s.child(text(left, 12.5, t.muted).ml_auto().pl(px(10.)))
            })
            .on_click(self.emit(self.play_pick(c), cx));
        let actions = row()
            .mt(px(22.))
            .gap(px(10.))
            .child(play)
            .child(
                control("hero-details", t)
                    .tab_index(0)
                    .h(px(44.))
                    .px(px(18.))
                    .child("Details")
                    .on_click(cx.listener(move |this, _, _, cx| this.open_details(id.clone(), cx))),
            )
            .child(
                control("hero-hide", t)
                    .tab_index(0)
                    .size(px(44.))
                    .px_0()
                    .child(icon(0xe711, 13., t.ink))
                    .on_click(cx.listener(|this, e: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.remove_continue(0, e.mouse_position().is_none(), window, cx);
                    })),
            );
        // HomeHeroTitle uses WPF's BlockLineHeight. Scale the reference
        // Sitka Heading family's baseline by its line spacing, then round
        // to the display pixel. Keep the block in the same layout slot.
        const TITLE_SIZE: f32 = 46.;
        const TITLE_LINE: f32 = 50.;
        const MAX_WIDTH: f32 = 500.;
        const INSET: f32 = 34.;
        let baseline = window.pixel_snap(px(TITLE_LINE * 0.882 / 1.250_222_2));
        let width = (self.width - 8. - 2. * INSET).clamp(0., MAX_WIDTH);
        let label = hero_title(window, &c.title, TITLE_SIZE, px(width));
        let mut title = serif(label, TITLE_SIZE, t.ink)
            .font_weight(FontWeight::SEMIBOLD)
            .line_height(px(TITLE_LINE))
            .relative()
            .top(baseline - crate::theme::display_baseline(window, TITLE_SIZE, TITLE_LINE))
            .text_ellipsis();
        // Styled::line_clamp also clips ink to the layout box, cutting off
        // descenders in fallback fonts. Let the text layout limit the lines.
        title.text_style().line_clamp = Some(2);
        self.continue_target(hero, 0, cx).child(
            col()
                .relative()
                .mx(px(INSET))
                .w(px(MAX_WIDTH))
                .min_w_0()
                .child(
                    semibold(
                        format!("Continue watching · {}", continue_detail(m)),
                        13.,
                        t.accent,
                    )
                    .truncate()
                    .mb(px(8.)),
                )
                .child(title)
                .when_some(m.detail_overview(), |s, o| {
                    s.child(
                        text(o.to_string(), 14., t.muted)
                            .mt(px(10.))
                            .line_height(px(21.))
                            .line_clamp(3)
                            .text_ellipsis(),
                    )
                })
                .child(actions),
        )
    }
    fn strip(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let total = self.home.continuing.len() - 1;
        let columns = ((self.width - 150.) / 210.).floor().clamp(1., 4.) as usize;
        let visible = if self.home.expanded { total } else { columns };
        let slot = ((self.width - 8. - 106. - if total > columns { 96. } else { 0. })
            / columns as f32
            - 12.)
            .max(100.);
        let tiles = row().flex_1().flex_wrap().gap(px(12.)).children(
            self.home
                .continuing
                .iter()
                .enumerate()
                .skip(1)
                .take(visible)
                .map(|(place, &i)| {
                    let c = &self.db.titles[i];
                    let m = &self.db.items[c.next.unwrap_or(c.main)];
                    let id = m.id.clone();
                    self.continue_target(row(), place, cx)
                        .id(("continue", place))
                        .group("continue")
                        .track_focus(&self.home.focus[place])
                        .focus_visible(crate::theme::keyboard_focus(t.accent))
                        .cursor_pointer()
                        .w(px(slot))
                        .p(px(6.))
                        .gap(px(10.))
                        .map(t.pebble(false, true))
                        .rounded(px(14.))
                        .relative()
                        .child(watched_tint(t, grid::file_progress(m), 14.))
                        .child(
                            div()
                                .w(px(36.))
                                .h(px(52.))
                                .bg(t.well)
                                .rounded(px(8.))
                                .overflow_hidden()
                                .flex_none()
                                .when_some(episode_art(m), |s, p| {
                                    s.child(artwork::Cover::new(p, 8.))
                                }),
                        )
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .child(semibold(c.title.clone(), 13., t.ink).truncate())
                                .child(text(continue_detail(m), 11.5, t.muted).truncate()),
                        )
                        .child(
                            center()
                                .id(("hide", i))
                                .size(px(16.))
                                .opacity(0.)
                                .group_hover("continue", |s| s.opacity(1.))
                                .child(icon(0xe711, 10., t.muted))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.remove_continue(place, false, window, cx);
                                })),
                        )
                        .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                            if !e.is_right_click() {
                                this.open_details(id.clone(), cx);
                            }
                        }))
                }),
        );
        row()
            .w_full()
            .pt(px(4.))
            .pb(px(8.))
            .mb(px(18.))
            .child(
                col()
                    .w(px(106.))
                    .pl(px(2.))
                    .mb(px(12.))
                    .child(semibold("Not finished", 13., t.ink))
                    .child(text(count(total, "title"), 11.5, t.muted)),
            )
            .child(tiles.mb(px(12.)))
            .when(total > columns, |s| {
                s.child(
                    quiet("more-continue", t)
                        .text_color(t.accent)
                        .child(if self.home.expanded {
                            "Show less".into()
                        } else {
                            format!("All {total}")
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.home.expanded = !this.home.expanded;
                            cx.notify();
                        })),
                )
            })
    }

    fn mystery(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let elapsed = self
            .home
            .flip
            .as_ref()
            .map_or(Flip::END, |(at, _)| at.elapsed().as_secs_f32() * 1000.);
        if elapsed < Flip::END {
            window.request_animation_frame();
        }
        let flip = Flip::at(elapsed);
        let pick = self.home.current_pick(&self.db);
        let face = if flip.old_face {
            self.home
                .flip
                .as_ref()
                .and_then(|(_, id)| self.db.title(id.as_deref()?))
        } else {
            pick
        };
        let populated = !self.home.seen.is_empty() || !self.home.unseen.is_empty();
        let mut prompt = col().flex_1().min_w_0().child(
            serif("Can't decide?", 30., t.ink)
                .font_weight(FontWeight::SEMIBOLD)
                .line_height(px(38.))
                .mb(px(14.)),
        );
        if populated {
            let size = if self.width < 700. { 21. } else { 25. };
            let blank = |i: usize| {
                let chosen = MYSTERY[i][self.home.choice[i]];
                row()
                    .id(("blank", i))
                    .cursor_pointer()
                    .tab_stop(true)
                    .gap(px(6.))
                    .border_b_1()
                    .border_color(t.accent)
                    .hover(move |s| s.bg(t.accent_soft))
                    .child(serif(chosen, size, t.accent))
                    .child(icon(0xe70d, 10., t.accent))
                    .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                        this.show_menu(
                            Menu::Mystery(i),
                            point(e.position().x - px(36.), e.position().y + px(20.)),
                            window,
                            cx,
                        );
                    }))
            };
            prompt = prompt
                .child(
                    row()
                        .gap(px(8.))
                        .flex_wrap()
                        .child(
                            row()
                                .gap(px(7.))
                                .child(serif("Pick", size, t.ink))
                                .child(blank(0)),
                        )
                        .child(blank(1)),
                )
                .child(
                    row()
                        .gap(px(7.))
                        .mt(px(4.))
                        .child(serif("that I", size, t.ink))
                        .child(blank(2))
                        .child(serif(".", size, t.ink)),
                );
        }
        let buttons = row()
            .flex_wrap()
            .gap(px(8.))
            .mt(px(18.))
            .mb(px(8.))
            .child(
                primary("mystery-play", t)
                    .px(px(20.))
                    .gap(px(9.))
                    .child(icon(0xf5b0, 12., t.accent))
                    .child("Play")
                    .when(pick.is_some(), |s| {
                        s.on_click(cx.listener(|this, _, _, cx| {
                            if let Some(card) = this.home.current_pick(&this.db) {
                                this.menu = None;
                                cx.stop_propagation();
                                cx.emit(this.play_pick(card));
                                cx.notify();
                            }
                        }))
                    })
                    .when(pick.is_none(), |s| {
                        s.opacity(0.4).cursor(gpui::CursorStyle::Arrow)
                    }),
            )
            .child(
                control("redraw", t)
                    .gap(px(9.))
                    .child(icon(0xe72c, 13., t.ink))
                    .child("Draw another")
                    .when(self.home.can_draw, |s| {
                        s.on_click(cx.listener(|this, _, _, cx| {
                            this.home.turn_card(&this.db, true, cx.reduce_motion());
                            cx.notify();
                        }))
                    })
                    .when(!self.home.can_draw, |s| {
                        s.opacity(0.4).cursor(gpui::CursorStyle::Arrow)
                    }),
            )
            .when(self.home.fixed, |s| {
                s.child(
                    quiet("random-again", t)
                        .text_color(t.accent)
                        .px(px(12.))
                        .gap(px(9.))
                        .child(icon(0xe8b1, 13., t.accent))
                        .child("Random again")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.home.fixed = false;
                            this.home.turn_card(&this.db, true, cx.reduce_motion());
                            cx.notify();
                        })),
                )
            });
        prompt = prompt.child(buttons);
        let mut cards = center()
            .relative()
            .w(px(300.))
            .h(px(214.))
            .flex_none()
            .mt(px(6.))
            .items_start();
        let mut art = self.home.mystery_art.borrow_mut();
        if art.as_ref().is_some_and(|a| a.theme != t) {
            *art = None;
        }
        let art = art.get_or_insert_with(|| MysteryArt::new(t));
        for (index, back) in art.backs.iter().enumerate() {
            let shift = flip.gather * 68.;
            cards = cards.child(
                img(back.clone())
                    .absolute()
                    .left(px(if index == 0 {
                        -60. + shift
                    } else {
                        120. - shift
                    }))
                    .top(px(-30. - 6. * flip.gather))
                    .w(px(240.))
                    .h(px(274.)),
            );
        }
        let mut title = String::new();
        let mut caption = String::new();
        if let Some(c) = face {
            let m = &self.db.items[c.main];
            cards = cards.child(
                div()
                    .id("picked")
                    .when(pick.is_some(), |s| {
                        s.cursor_pointer()
                            .tab_stop(true)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(card) = this.home.current_pick(&this.db) {
                                    this.activate(card.main, Level::Title, cx);
                                }
                            }))
                    })
                    .child(self.frame_at_width(
                        c.art.as_deref(),
                        &c.title,
                        128.,
                        190.,
                        false,
                        (128. * flip.face_width).max(1.),
                    )),
            );
            title = c.title.clone();
            let state = if !c.started {
                "Not started yet"
            } else if c.watched {
                "Watched"
            } else {
                "In progress"
            };
            caption = [m.kind.clone(), self.facts(c), state.to_string()]
                .into_iter()
                .filter(|v| !v.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
        } else if populated {
            title = "Nothing matches".into();
            caption = if self.home.choice[2] == 1 && self.home.seen.is_empty() {
                "You haven't watched anything yet."
            } else if self.home.choice[2] == 0 && self.home.unseen.is_empty() {
                "You've started everything. Try Watched."
            } else {
                "Try another type or length."
            }
            .into();
        }
        let deck = col()
            .w(px(300.))
            .h(px(262.))
            .flex_none()
            .items_center()
            .child(cards)
            .child(
                semibold(title, 14., t.ink)
                    .opacity(flip.opacity)
                    .max_w(px(300.))
                    .truncate(),
            )
            .child(
                text(caption, 12., t.muted)
                    .opacity(flip.opacity)
                    .mt(px(2.))
                    .max_w(px(300.))
                    .truncate(),
            );
        row()
            .relative()
            .w_full()
            .min_h(px(312.))
            .flex_none()
            .rounded(px(20.))
            .bg(t.surface)
            .shadow(t.slab())
            .overflow_hidden()
            .child(
                img(art.glow.clone())
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Fill)
                    .rounded(px(20.)),
            )
            .pl(px(30.))
            .pt(px(26.))
            .pr(px(40.))
            .pb(px(24.))
            .mb(px(34.))
            .when(self.width < 640., |s| {
                s.flex_col().items_center().gap(px(20.))
            })
            .child(prompt)
            .child(deck)
    }
    fn spotlight(&self, i: usize, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let c = &self.db.titles[i];
        let m = &self.db.items[c.main];
        let t = self.theme;
        let mut view = row()
            .id(("spotlight", i))
            .relative()
            .cursor_pointer()
            .w(px(400.))
            .h(px(210.))
            .flex_none()
            .bg(t.surface)
            .rounded(px(16.))
            .overflow_hidden();
        if let Some(path) = c.art.as_deref() {
            if let Some(bg) = artwork::home_backdrop(path, false, window, cx) {
                view = view.child(div().absolute().inset_0().flex().child(bg.rounded(px(12.))));
            }
            view = view
                .child(
                    div()
                        .absolute()
                        .right_0()
                        .top_0()
                        .bottom_0()
                        .w(px(250.))
                        .flex()
                        .child(artwork::Cover::new(path, 12.)),
                )
                .child(hero_fade(t, 12.));
        }
        let open =
            move |this: &mut Browse, _: &ClickEvent, _: &mut Window, cx: &mut Context<Browse>| {
                cx.stop_propagation();
                this.activate(this.db.titles[i].main, Level::Title, cx);
            };
        view.child(
            col()
                .relative()
                .w(px(250.))
                .h(px(178.))
                .items_start()
                .ml(px(18.))
                .when_some(m.genres.first(), |s, genre| {
                    s.child(
                        semibold(genre.clone(), 11., t.accent)
                            .px(px(8.))
                            .py(px(2.))
                            .bg(t.accent_soft)
                            .rounded(px(9.))
                            .truncate()
                            .mb(px(8.)),
                    )
                })
                .child(
                    semibold(c.title.clone(), 22., t.ink)
                        .font_weight(FontWeight::BOLD)
                        .truncate()
                        .max_w_full(),
                )
                .child(text(self.facts(c), 12., t.muted).mt(px(3.)).truncate())
                .when_some(m.detail_overview(), |s, d| {
                    s.child(
                        text(d.to_string(), 12., t.muted)
                            .line_height(px(17.))
                            .line_clamp(2)
                            .text_ellipsis()
                            .mt(px(7.)),
                    )
                })
                .child(space())
                .child(
                    row()
                        .gap(px(8.))
                        .child(
                            primary(("spot-play", i), t)
                                .h(px(36.))
                                .child(icon(0xf5b0, 12., t.accent))
                                .child("Play")
                                .on_click(self.emit(self.play_pick(c), cx)),
                        )
                        .child(
                            quiet(("spot-info", i), t)
                                .child(icon(0xe946, 16., t.ink))
                                .on_click(cx.listener(open)),
                        ),
                ),
        )
        .on_click(cx.listener(open))
    }
}

#[cfg(test)]
mod hidden_resume {
    use super::*;

    fn check(files: Vec<MediaItem>, next: &str, unwatched: bool) {
        let db = Catalog::new(files);
        let mut home = Home::default();
        home.collect_titles(&db);
        let card = &db.titles[0];
        assert_eq!(db.items[card.next.unwrap()].id, next);
        assert!(!card.watched, "the poster still shows unfinished progress");
        assert!(home.removed && home.continuing.is_empty());
        assert_eq!(home.seen, [0]);
        assert!(home.unseen.is_empty());
        assert_eq!(!home.unwatched.is_empty(), unwatched);
        let mut all = Location::new(BrowsePage::Search);
        all.search.filters[6] = "Unwatched".into();
        assert_eq!(!db.browse(&all).is_empty(), unwatched);
    }

    #[test]
    fn special_or_bonus_does_not_reopen_a_finished_show() {
        let mut episode = MediaItem {
            id: "regular".into(),
            kind: "Show".into(),
            series: Some("Example".into()),
            season: Some(1),
            episode: Some(1),
            watched: true,
            ..Default::default()
        };
        let mut special = MediaItem {
            id: "pilot".into(),
            season: Some(0),
            episode: None,
            watched: false,
            position_ms: 60_000,
            hidden_at: 10,
            ..episode.clone()
        };
        check(vec![episode.clone(), special.clone()], "pilot", false);
        special.is_bonus = true;
        special.season = Some(1);
        check(vec![episode.clone(), special.clone()], "pilot", false);
        episode.position_ms = 30_000; // Rewatching a regular episode.
        check(vec![episode.clone(), special.clone()], "pilot", false);
        episode.position_ms = 0;
        episode.watched = false;
        check(vec![episode, special], "pilot", true);
    }

    #[test]
    fn specials_only_show_still_needs_its_remaining_specials() {
        let first = MediaItem {
            id: "first".into(),
            kind: "Show".into(),
            series: Some("Example".into()),
            season: Some(0),
            episode: Some(1),
            watched: true,
            ..Default::default()
        };
        let second = MediaItem {
            id: "second".into(),
            episode: Some(2),
            watched: false,
            hidden_at: 10,
            ..first.clone()
        };
        check(vec![first, second], "second", true);
    }

    #[test]
    fn a_finished_copy_keeps_a_film_out_of_unwatched() {
        let mut hd = MediaItem {
            id: "HD".into(),
            path: "Film HD.mkv".into(),
            provider_ids: [("tmdb".into(), "123".into())].into(),
            watched: true,
            ..Default::default()
        };
        let uhd = MediaItem {
            id: "UHD".into(),
            path: "Film UHD.mkv".into(),
            watched: false,
            position_ms: 42_000,
            last_played: 7,
            hidden_at: 8,
            ..hd.clone()
        };
        check(vec![hd.clone(), uhd.clone()], "UHD", false);
        hd.available = false;
        check(vec![hd.clone(), uhd.clone()], "UHD", false);
        hd.watched = false;
        check(vec![hd, uhd], "UHD", true);
    }
}

#[test]
fn mystery_deck_renders_stripes_question_marks_and_glow() {
    let art = MysteryArt::new(Theme::new("sage", false));
    let renderer = gpui::SvgRenderer::new(Arc::new(()));
    let glow = renderer.render_single_frame(&art.glow.bytes, 1.).unwrap();
    let channel =
        |image: &gpui::RenderImage, logical_width: usize, x: usize, y: usize, index: usize| {
            let width = image.size(0).width.0 as usize;
            let scale = width / logical_width;
            image.as_bytes(0).unwrap()[4 * (y * width + x) * scale + index]
        };
    // On sage the green channel rises from 51 on the back, to 70 on
    // stripes, to >130 on the bold mark. Sample well inside each card.
    for (back, center) in art.backs.iter().zip([114, 126]) {
        let deck = renderer.render_single_frame(&back.bytes, 1.).unwrap();
        let green = |x, y| channel(&deck, 240, x, y, 1);
        assert!((center - 32..center + 32).any(|x| green(x, 90) == 51));
        assert!((center - 32..center + 32).any(|x| (68..=72).contains(&green(x, 90))));
        assert!((center - 16..center + 16).any(|x| (114..160).any(|y| green(x, y) > 130)));
    }
    assert!(channel(&glow, 320, 262, 50, 3) >= 54);
    assert_eq!(channel(&glow, 320, 100, 50, 3), 0);
}

#[test]
fn mystery_face_changes_only_on_edge_and_deck_returns_to_rest() {
    let closing = Flip::at(135.);
    assert!(closing.old_face && closing.face_width < 0.5 && closing.gather > 0.5);
    let turn = Flip::at(Flip::FOLD);
    assert!(!turn.old_face && turn.face_width == 0. && turn.gather == 1.);
    let opening = Flip::at(Flip::FOLD + 90.);
    assert!(!opening.old_face && opening.face_width > 0.5 && opening.gather > 0.);
    let resting = Flip::at(Flip::END);
    assert_eq!(
        (resting.face_width, resting.gather, resting.opacity),
        (1., 0., 1.)
    );
}

#[test]
fn mystery_play_follows_the_latest_draw_even_during_the_fold() {
    let db = Catalog::new(
        ["Red", "Blue"]
            .map(|name| MediaItem {
                id: name.into(),
                path: format!("{name}.mp4"),
                title: name.into(),
                kind: "Movie".into(),
                available: true,
                ..Default::default()
            })
            .into(),
    );
    let mut home = Home {
        fixed: true,
        pick: Some("Red".into()),
        ..Home::default()
    };
    home.collect_titles(&db);
    let play_id = |home: &Home| {
        home.current_pick(&db)
            .map(|card| db.items[db.home_pick(card)].id.as_str())
    };
    assert_eq!(play_id(&home), Some("Red"));
    home.turn_card(&db, true, false);
    assert_eq!(home.flip.as_ref().unwrap().1.as_deref(), Some("Red"));
    assert_eq!(play_id(&home), Some("Blue"));
    home.choice[0] = 2; // No shows in this library.
    home.turn_card(&db, false, false);
    assert!(home.flip.is_some());
    assert_eq!(play_id(&home), None);

    home.choice[0] = 1;
    home.turn_card(&db, false, true);
    assert!(play_id(&home).is_some());
    assert!(
        home.flip.is_none(),
        "Reduced motion must skip the card turn"
    );
}
