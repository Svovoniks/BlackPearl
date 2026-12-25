//! A library owner may opt in to following a guest. Only the owner receives
//! the private view and cursor. The mirror is rebuilt from the same immutable
//! offer that supplied the guest's pages, without any network reads.
use super::*;
use catalog::{Pointer, View, Visitor};

pub(super) struct Follow {
    pub peer: String,
    pub name: String,
    pub view: Option<View>,
    pub pointer: Option<Pointer>,
    pub scroll: Option<f32>,
    pub task: Option<Task<()>>,
}

#[derive(Default)]
pub(super) struct Motion {
    hovered: Option<usize>,
    view_task: Option<Task<()>>,
    pointer_task: Option<Task<()>>,
    pointer: Option<Pointer>,
    sent: Option<Pointer>,
}

pub(super) fn columns(width: f32, wide: bool) -> usize {
    (((width + 6.) / if wide { 314. } else { 194. }).floor() as usize).max(1)
}

impl Rooms {
    pub(in crate::rooms) fn following(&self) -> bool {
        self.guest.follow.is_some()
    }

    pub(in crate::rooms) fn follow_guest(&mut self, cx: &mut Context<Self>) {
        let Some(visitor) = self.browser.as_ref() else {
            return;
        };
        self.guest.reset();
        self.page = None;
        self.guest.follow = Some(Follow {
            peer: visitor.id.clone(),
            name: visitor.name.clone(),
            view: None,
            pointer: None,
            scroll: None,
            task: None,
        });
        #[cfg(debug_assertions)]
        if self.guest.fixture.is_some() && self.sender.is_none() {
            self.guest_pointer(
                visitor.id.clone(),
                Some(Pointer {
                    x: 0.5,
                    y: 0.25,
                    card_id: Some("movie-1".into()),
                    card_x: 0.75,
                    card_y: 0.45,
                }),
            );
        }
        self.sync_mirror(cx);
        cx.notify();
    }
    pub(in crate::rooms) fn visitor(&mut self, visitor: Option<Visitor>, cx: &mut Context<Self>) {
        self.browser = visitor;
        self.sync_mirror(cx);
    }
    pub(in crate::rooms) fn guest_pointer(&mut self, id: String, pointer: Option<Pointer>) {
        if let Some(follow) = self.guest.follow.as_mut().filter(|f| f.peer == id) {
            follow.pointer = pointer;
        }
    }

    fn sync_mirror(&mut self, cx: &mut Context<Self>) {
        let Some(follow) = self.guest.follow.as_mut() else {
            return;
        };
        if self.browser.as_ref().is_some_and(|v| v.id != follow.peer)
            || !self.roster.permitted(&follow.peer)
        {
            self.close_catalog(cx);
            return;
        }
        let Some((visitor, view)) = self
            .browser
            .as_ref()
            .and_then(|v| Some((v, v.view.as_ref()?)))
        else {
            follow.task = None;
            follow.pointer = None;
            follow.view = None;
            self.page = None;
            return;
        };
        let reload = follow
            .view
            .as_ref()
            .is_none_or(|old| old.browse != view.browse || old.loaded_count != view.loaded_count);
        follow.view = Some(view.clone());
        if !reload {
            self.place_mirror(cx);
            return;
        }
        self.page = None;
        self.guest.detail = None;
        let offers = visitor.offers.clone();
        let view = view.clone();
        self.location = view.browse.clone();
        self.request += 1;
        follow.task = Some(cx.spawn(async move |this, cx| {
            let page = cx
                .background_executor()
                .spawn(async move { offers.mirror(&view) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.following() {
                    return;
                }
                match page {
                    Ok(page) => {
                        #[cfg(debug_assertions)]
                        let page = if this.guest.fixture.is_some() {
                            let mut page = page;
                            super::fixture::posters(&mut page);
                            page
                        } else {
                            page
                        };
                        this.page = Some(page);
                        this.place_mirror(cx);
                    }
                    Err(_) => this.close_catalog(cx),
                }
            });
        }));
    }
    pub(super) fn place_mirror(&mut self, cx: &mut Context<Self>) {
        let Some(follow) = self.guest.follow.as_mut() else {
            return;
        };
        let Some(view) = &follow.view else { return };
        self.guest.detail = view
            .selected_id
            .as_ref()
            .and_then(|id| self.page.as_ref()?.entries.iter().position(|c| c.id == *id));
        follow.scroll = Some(view.scroll_fraction as f32);
        cx.notify();
    }
    pub(super) fn apply_scroll(&mut self, cx: &mut Context<Self>) {
        if self.guest.detail.is_some() || self.page.is_none() {
            return;
        }
        if let Some(fraction) = self.guest.follow.as_mut().and_then(|f| f.scroll.take()) {
            let handle = self.guest.scroll.0.borrow().base_handle.clone();
            handle.set_offset(point(px(0.), -handle.max_offset().y * fraction));
            cx.notify();
        }
    }

    pub(super) fn schedule_view(&mut self, cx: &mut Context<Self>) {
        if self.viewing.is_none() || self.sender.is_none() || self.guest.motion.view_task.is_some()
        {
            return;
        }
        self.guest.motion.view_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.guest.motion.view_task = None;
                this.share_guest_view(cx);
            });
        }));
    }
    pub(super) fn guest_hover(&mut self, index: usize, entered: bool, cx: &mut Context<Self>) {
        if self.following() {
            return;
        }
        if entered {
            self.guest.motion.hovered = Some(index);
        } else if self.guest.motion.hovered == Some(index) {
            self.guest.motion.hovered = None;
        }
        self.schedule_view(cx);
    }
    pub(super) fn hovered_card(&self) -> Option<&str> {
        if self.guest.detail.is_some() {
            return None;
        }
        self.guest
            .motion
            .hovered
            .and_then(|i| self.page.as_ref()?.entries.get(i))
            .map(|c| c.id.as_str())
    }
    pub(super) fn pointer_move(&mut self, position: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        if self.sender.is_none() || self.viewing.is_none() || self.location.home {
            return;
        }
        let handle = self.guest.scroll.0.borrow().base_handle.clone();
        let area = handle.bounds();
        let pointer = position
            .filter(|p| area.contains(p) && self.guest.detail.is_none())
            .map(|p| {
                let x = f32::from(p.x - area.origin.x);
                let y = f32::from(p.y - area.origin.y);
                let mut pointer = Pointer {
                    x: (x / f32::from(area.size.width).max(1.)).clamp(0., 1.),
                    y: (y / f32::from(area.size.height).max(1.)).clamp(0., 1.),
                    ..Default::default()
                };
                if let Some(index) = self.guest.motion.hovered
                    && let Some(card) = self.page.as_ref().and_then(|p| p.entries.get(index))
                {
                    let wide = self
                        .page
                        .as_ref()
                        .and_then(|p| p.entries.first())
                        .is_some_and(|c| c.level == "episode");
                    let cols = columns(self.guest.width, wide);
                    let (w, h) = if wide { (314., 296.) } else { (194., 330.) };
                    pointer.card_id = Some(card.id.clone());
                    pointer.card_x = ((x - (index % cols) as f32 * w) / (w - 14.)).clamp(0., 1.);
                    pointer.card_y =
                        ((y - f32::from(handle.offset().y) - (index / cols) as f32 * h)
                            / (h - 18.))
                            .clamp(0., 1.);
                }
                pointer
            });
        self.guest.motion.pointer = pointer;
        if self.guest.motion.pointer_task.is_some()
            || self.guest.motion.sent == self.guest.motion.pointer
        {
            return;
        }
        self.guest.motion.pointer_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(60))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.guest.motion.pointer_task = None;
                if let Some(id) = this.viewing.clone() {
                    let mut msg = Wire::new("catalog-pointer");
                    if let Some(pointer) = &this.guest.motion.pointer {
                        msg = msg.with(pointer);
                    }
                    this.guest.motion.sent = this.guest.motion.pointer.clone();
                    this.send(Command::Catalog(id, msg), cx);
                }
            });
        }));
    }
}
