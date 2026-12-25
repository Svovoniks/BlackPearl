//! Shared-library navigation. A route keeps exactly the cards the owner sent.
//! Nothing in a remote card is resolved as a file, URL, or local library ID.
use super::*;
use catalog::{Browse, Card, Page};
use std::ops::Range;

mod artwork;
#[cfg(debug_assertions)]
mod fixture;
mod follow;
mod gallery;

struct Route {
    page: Page,
    browse: Browse,
    scroll: UniformListScrollHandle,
    home_scroll: ScrollHandle,
}

pub(super) struct Guest {
    focus: FocusHandle,
    width: f32,
    height: f32,
    history: Vec<Route>,
    scroll: UniformListScrollHandle,
    home_scroll: ScrollHandle,
    more: bool,
    detail: Option<usize>,
    replacing: Option<String>,
    watching: bool,
    draw: i64,
    notice: Option<String>,
    art: artwork::Artwork,
    follow: Option<follow::Follow>,
    motion: follow::Motion,
    #[cfg(debug_assertions)]
    fixture: Option<std::sync::Arc<catalog::Offers>>,
    #[cfg(debug_assertions)]
    opened: bool,
}
impl Guest {
    pub fn new(cx: &mut Context<Rooms>) -> Self {
        Self {
            focus: cx.focus_handle(),
            width: 900.,
            height: 0.,
            history: vec![],
            scroll: UniformListScrollHandle::new(),
            home_scroll: ScrollHandle::new(),
            more: false,
            detail: None,
            replacing: None,
            watching: false,
            draw: 0,
            notice: None,
            art: Default::default(),
            follow: None,
            motion: Default::default(),
            #[cfg(debug_assertions)]
            fixture: fixture::library(),
            #[cfg(debug_assertions)]
            opened: false,
        }
    }
    #[cfg(debug_assertions)]
    pub fn offline_fixture(&self) -> bool {
        self.fixture.is_some()
    }
    pub fn reset(&mut self) {
        self.history.clear();
        self.follow = None;
        self.reset_route();
        self.art.reset();
    }
    fn reset_route(&mut self) {
        self.motion = Default::default();
        self.scroll = UniformListScrollHandle::new();
        self.home_scroll = ScrollHandle::new();
        self.more = false;
        self.detail = None;
        self.watching = false;
        self.notice = None;
        self.replacing = None;
    }
}

impl Rooms {
    pub(crate) fn guest_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.viewing.is_none() {
            return;
        }
        if self.guest.detail.is_some()
            || !self.guest.history.is_empty()
            || self.location.home
            || self.location.unwatched
        {
            self.search_catalog(cx);
        }
        self.catalog_input.focus_handle(cx).focus(window, cx);
    }
    pub(super) fn search_catalog(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.viewing.clone() {
            let query = catalog::limit(self.catalog_input.read(cx).value(), 100);
            self.guest.history.clear();
            self.browse_catalog(
                id,
                Browse {
                    query,
                    category: self.location.category,
                    ..Default::default()
                },
                cx,
            );
        }
    }
    pub(super) fn browse_catalog(&mut self, id: String, location: Browse, cx: &mut Context<Self>) {
        self.catalog_search = None;
        if self.catalog_input.read(cx).value() != location.query {
            self.catalog_input
                .update(cx, |input, cx| input.set_value(location.query.clone(), cx));
        }
        if self.viewing.as_ref() != Some(&id) {
            self.guest.reset();
        }
        self.guest.reset_route();
        self.viewing = Some(id);
        self.page = None;
        self.location = location;
        self.request_page(cx);
        cx.notify();
    }
    fn request_page(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.viewing.clone() else {
            return;
        };
        self.request += 1;
        let mut browse = self.location.clone();
        if self.guest.more {
            browse.page += 1
        }
        #[cfg(debug_assertions)]
        if let Some(offers) = &self.guest.fixture {
            if let Ok(mut page) = offers.page(browse) {
                fixture::posters(&mut page);
                self.receive_page(page, cx);
            }
            return;
        }
        self.send(
            Command::Catalog(
                id,
                Wire::new("catalog-browse")
                    .number(self.request)
                    .with(&browse),
            ),
            cx,
        );
    }
    pub(super) fn receive_page(&mut self, mut page: Page, cx: &mut Context<Self>) {
        if self.guest.more
            && let Some(previous) = &mut self.page
        {
            self.guest.more = false;
            if page.page != previous.page + 1 || page.entries.is_empty() {
                // A shrinking collection can clamp paging back to page zero.
                previous.total = previous.entries.len();
            } else {
                previous.total = page.total;
                previous.page = page.page;
                self.location.page = page.page;
                previous.entries.append(&mut page.entries);
            }
        } else {
            self.location.page = page.page;
            self.page = Some(page);
        }
        self.schedule_view(cx);
        cx.notify();
    }
    fn activate_card(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(owner) = self.viewing.clone() else {
            return;
        };
        let Some(card) = self.page.as_ref().and_then(|p| p.entries.get(index)) else {
            return;
        };
        self.guest.focus.focus(window, cx);
        self.catalog_search = None;
        if matches!(card.level.as_str(), "series" | "season") {
            if self.guest.history.len() >= 2 {
                return;
            }
            let location = Browse {
                parent_id: Some(card.id.clone()),
                season: card.season,
                ..Default::default()
            };
            self.guest.history.push(Route {
                page: self.page.take().unwrap(),
                browse: self.location.clone(),
                scroll: self.guest.scroll.clone(),
                home_scroll: self.guest.home_scroll.clone(),
            });
            self.browse_catalog(owner, location, cx);
        } else {
            self.pointer_move(None, cx);
            self.guest.detail = Some(index);
            self.share_guest_view(cx);
            self.guest.notice = None;
            self.request_art(index..index + 1, cx);
            cx.notify();
        }
    }
    pub(crate) fn guest_back(&mut self, cx: &mut Context<Self>) {
        if self.following() {
            self.close_catalog(cx);
            return;
        }
        if self.guest.replacing.take().is_some() {
            cx.notify();
            return;
        }
        if self.guest.detail.take().is_some() {
            self.share_guest_view(cx);
            self.guest.notice = None;
            cx.notify();
            return;
        }
        if self.guest.history.is_empty() && !self.catalog_input.read(cx).value().is_empty() {
            self.catalog_input
                .update(cx, |input, cx| input.set_value("", cx));
            self.search_catalog(cx);
            return;
        }
        if let Some(route) = self.guest.history.pop() {
            self.catalog_search = None;
            self.request += 1;
            self.guest.reset_route();
            self.guest.scroll = route.scroll;
            self.guest.home_scroll = route.home_scroll;
            self.location = route.browse;
            self.catalog_input.update(cx, |input, cx| {
                input.set_value(self.location.query.clone(), cx)
            });
            self.page = Some(route.page);
            self.schedule_view(cx);
            if let Some(id) = self.viewing.clone()
                && self.sender.is_some()
            {
                let mut view = self.location.clone();
                view.page = 0;
                self.send(
                    Command::Catalog(id, Wire::new("catalog-view").with(&view)),
                    cx,
                );
            }
            cx.notify();
        } else {
            self.close_catalog(cx)
        }
    }
    pub(super) fn close_catalog(&mut self, cx: &mut Context<Self>) {
        if self.following() {
            self.page = None;
            cx.notify();
        }
        self.catalog_search = None;
        self.guest.reset();
        if let Some(id) = self.viewing.take() {
            if self.sender.is_some() {
                self.send(Command::Catalog(id, Wire::new("catalog-release")), cx);
            }
            self.page = None;
            cx.notify();
        }
    }
    fn visible(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        if self.following() || self.guest.detail.is_some() || self.guest.watching {
            return;
        }
        let Some(page) = &self.page else { return };
        let more = !self.guest.more
            && page.page < 100000
            && (page.page + 1) * 8 < page.total
            && range.end + 8 >= page.entries.len();
        self.request_art(range, cx);
        if more {
            self.guest.more = true;
            self.request_page(cx);
        }
    }
    fn play_guest(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.viewing.clone() else {
            return;
        };
        let Some(card) = self
            .guest
            .detail
            .and_then(|i| self.page.as_ref()?.entries.get(i))
        else {
            return;
        };
        if self.guest.watching {
            return;
        }
        if self.roster.host() != Some(id.as_str())
            && let Some(media) = &self.state.media
            && self
                .state
                .playback
                .as_ref()
                .and_then(|p| p.stop.as_ref())
                .and_then(|stop| stop["reason"].as_str())
                != Some("ended")
            && self.guest.replacing.as_deref() != Some(&media.id)
        {
            self.guest.replacing = Some(media.id.clone());
            cx.notify();
            return;
        }
        self.guest.replacing = None;
        let resume = card.home_section.as_deref() == Some("continue");
        #[cfg(debug_assertions)]
        if self.guest.fixture.is_some() {
            self.guest.notice = Some(
                if resume {
                    "Resume requested (offline preview)."
                } else {
                    "Play requested (offline preview)."
                }
                .into(),
            );
            cx.notify();
            return;
        }
        self.request += 1;
        let mut message = Wire::new("catalog-watch").number(self.request).to(&card.id);
        if resume {
            message = message.with_text("resume");
        }
        self.guest.watching = true;
        self.guest.more = false;
        self.send(Command::Catalog(id, message), cx);
        cx.notify();
    }
}
impl Rooms {
    fn share_guest_view(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.viewing.clone().filter(|_| self.sender.is_some()) else {
            return;
        };
        let Some(page) = &self.page else { return };
        let mut browse = self.location.clone();
        browse.page = 0;
        let selected = self
            .guest
            .detail
            .and_then(|i| page.entries.get(i))
            .map(|c| &c.id);
        let handle = if browse.home {
            self.guest.home_scroll.clone()
        } else {
            self.guest.scroll.0.borrow().base_handle.clone()
        };
        let fraction = (-f32::from(handle.offset().y) / f32::from(handle.max_offset().y).max(1.))
            .clamp(0., 1.);
        let view = serde_json::json!({"browse":browse,"loadedCount":page.entries.len().min(100000),
            "scrollFraction":fraction,"hoveredId":self.hovered_card(),"selectedId":selected});
        self.send(
            Command::Catalog(id, Wire::new("catalog-follow").with(&view)),
            cx,
        );
    }
    fn guest_draw(&mut self, cx: &mut Context<Self>) {
        let Some(owner) = self.viewing.clone() else {
            return;
        };
        let current = self
            .page
            .as_ref()
            .and_then(|p| {
                p.entries
                    .iter()
                    .find(|c| c.home_section.as_deref() == Some("mystery"))
            })
            .map(|c| c.id.clone());
        self.guest.draw -= 1;
        let request = catalog::DrawRequest {
            seed: now_ms() as i32,
            current,
            redraw: true,
            ..Default::default()
        };
        let seq = i64::MIN / 2 + self.guest.draw;
        #[cfg(debug_assertions)]
        if let Some(offers) = &self.guest.fixture {
            if let Ok(draw) = offers.draw(request) {
                self.guest_drawn(Wire::new("catalog-drawn").number(seq).with(&draw), cx);
            }
            return;
        }
        self.send(
            Command::Catalog(owner, Wire::new("catalog-draw").number(seq).with(&request)),
            cx,
        );
    }
    pub(super) fn guest_drawn(&mut self, msg: Wire, cx: &mut Context<Self>) {
        if msg.number != i64::MIN / 2 + self.guest.draw || !self.location.home {
            return;
        }
        let Ok(draw) = msg.read::<catalog::Draw>() else {
            return;
        };
        let Some(entry) = draw.entry else {
            self.guest.notice = Some("No unwatched titles to pick from.".into());
            return;
        };
        let Ok(mut response) = (Page {
            entries: vec![entry],
            location: "Home".into(),
            total: 1,
            page: 0,
        })
        .validated() else {
            return;
        };
        #[cfg(debug_assertions)]
        if self.guest.fixture.is_some() {
            fixture::posters(&mut response);
        }
        if let Some(slot) = self.page.as_mut().and_then(|page| {
            page.entries
                .iter_mut()
                .find(|c| c.home_section.as_deref() == Some("mystery"))
        }) {
            *slot = response.entries.remove(0);
            slot.home_section = Some("mystery".into());
            cx.notify();
        }
    }
}
