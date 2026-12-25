//! A library owner may opt in to following a guest. Only the owner receives
//! the private view and cursor. The mirror is rebuilt from the same immutable
//! offer that supplied the guest's pages, without any network reads.
use super::*;
use crate::browse::guest::{Cursor, LibraryAction, LibraryActivity, Mirror};
use catalog::{Pointer, View, Visitor};
use std::sync::Arc;
impl EventEmitter<LibraryAction> for Rooms {}

pub(super) struct Follow {
    pub peer: String,
    pub name: String,
    pub view: Option<View>,
    pub pointer: Option<Pointer>,
    pub ids: Option<Arc<[String]>>,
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

    pub(crate) fn follow_guest(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(visitor) = self.browser.as_ref().filter(|v| {
            v.view.is_some()
                && self.viewing.is_none()
                && self.sharing_library()
                && self.roster.permitted(&v.id)
        }) else {
            return false;
        };
        self.guest.reset();
        self.page = None;
        self.guest.follow = Some(Follow {
            peer: visitor.id.clone(),
            name: visitor.name.clone(),
            view: None,
            pointer: None,
            ids: None,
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
        true
    }
    pub(crate) fn stop_following(&mut self, cx: &mut Context<Self>) {
        if self.guest.follow.take().is_some() {
            cx.notify();
        }
    }
    pub(crate) fn library_permissions(&mut self, cx: &mut Context<Self>) {
        if let Some(i) = self.saved.iter().position(|r| self.live(r)) {
            self.selected = i;
            cx.notify();
        }
    }
    fn sharing_library(&self) -> bool {
        self.connected()
            && self
                .active
                .as_ref()
                .and_then(|id| self.details.get(id))
                .is_some_and(|d| d.share)
    }
    pub(crate) fn library_activity(&self) -> Option<LibraryActivity> {
        let enabled = self.sharing_library();
        if self.viewing.is_some() || (!self.connected() && !enabled) {
            return None;
        }
        let visitor = self
            .browser
            .as_ref()
            .filter(|v| enabled && self.roster.permitted(&v.id));
        let follow = self
            .guest
            .follow
            .as_ref()
            .filter(|f| enabled && self.roster.permitted(&f.peer));
        Some(activity(enabled, visitor, follow))
    }
    pub(in crate::rooms) fn visitor(&mut self, visitor: Option<Visitor>, cx: &mut Context<Self>) {
        self.browser = visitor.filter(|v| self.sharing_library() && self.roster.permitted(&v.id));
        self.sync_mirror(cx);
    }
    pub(in crate::rooms) fn guest_pointer(&mut self, id: String, pointer: Option<Pointer>) {
        if self.browser.as_ref().is_some_and(|v| v.id == id)
            && self.roster.permitted(&id)
            && let Some(follow) = self.guest.follow.as_mut().filter(|f| f.peer == id)
        {
            follow.pointer = pointer;
        }
    }

    pub(in crate::rooms) fn sync_mirror(&mut self, cx: &mut Context<Self>) {
        let Some(follow) = self.guest.follow.as_mut() else {
            return;
        };
        if self.browser.as_ref().is_some_and(|v| v.id != follow.peer)
            || !self.roster.permitted(&follow.peer)
        {
            self.stop_following(cx);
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
            follow.ids = None;
            return;
        };
        follow.name = visitor.name.clone();
        let changed = follow
            .view
            .as_ref()
            .is_none_or(|old| old.browse != view.browse);
        let reload = changed
            || follow
                .view
                .as_ref()
                .is_none_or(|old| old.loaded_count != view.loaded_count);
        if follow.view.is_some() && changed || view.selected_id.is_some() || view.browse.home {
            follow.pointer = None;
        }
        follow.view = Some(view.clone());
        if !reload {
            return;
        }
        follow.ids = None;
        follow.task = None;
        if view.browse.home {
            return;
        }
        let offers = visitor.offers.clone();
        let view = view.clone();
        self.request += 1;
        let request = self.request;
        follow.task = Some(cx.spawn(async move |this, cx| {
            let page = cx
                .background_executor()
                .spawn(async move {
                    offers.mirror(&view).map(|p| {
                        p.entries
                            .into_iter()
                            .map(|c| c.id)
                            .collect::<Arc<[String]>>()
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if request != this.request {
                    return;
                }
                let Some(follow) = this.guest.follow.as_mut() else {
                    return;
                };
                match page {
                    Ok(ids) => {
                        follow.ids = Some(ids);
                        cx.notify();
                    }
                    Err(_) => this.stop_following(cx),
                }
            });
        }));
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

fn activity(enabled: bool, visitor: Option<&Visitor>, follow: Option<&Follow>) -> LibraryActivity {
    let mut result = LibraryActivity::default();
    let visitor = visitor.filter(|_| enabled);
    let follow = follow.filter(|f| enabled && visitor.is_none_or(|v| f.peer == v.id));
    if let Some(follow) = follow {
        result.following = true;
        result.button = Some("Stop following".into());
        if visitor.is_none() {
            result.label = format!(
                "{} left your library · Following continues when they come back",
                follow.name
            );
            return result;
        }
    }
    let Some(v) = visitor else {
        result.label = if enabled {
            "People in the room can browse your library"
        } else {
            "People in the room can’t browse your library"
        }
        .into();
        return result;
    };
    result.label = format!("{} is browsing your library", v.name);
    let Some(view) = &v.view else {
        return result;
    };
    let b = &view.browse;
    let title = b.parent_id.as_ref().and_then(|_| v.offers.location(b).ok());
    let location = if b.home {
        "Home"
    } else if b.unwatched {
        "Unwatched"
    } else if let Some(title) = title.as_deref() {
        title
    } else {
        match b.category {
            1 => "Movies",
            2 => "Shows",
            3 => "Anime",
            _ => "All titles",
        }
    };
    result.label = format!("{} · {location}", v.name);
    if !b.query.is_empty() {
        result.label.push_str(" · ");
        result.label.push_str(&b.query);
    }
    let Some(f) = follow else {
        result.button = Some(format!("Follow {}", v.name));
        return result;
    };
    result.loading = !b.home && f.ids.is_none();
    if !b.home
        && let Some(ids) = &f.ids
    {
        result.mirror = Some(Mirror {
            ids: ids.clone(),
            query: b.query.clone(),
            category: b.category,
            series: b.parent_id.clone(),
            season: b.parent_id.as_ref().and(b.season),
            selected: view.selected_id.clone(),
            hovered: view.hovered_id.clone(),
            fraction: view.scroll_fraction as f32,
            pointer: f.pointer.as_ref().map(|p| Cursor {
                grid: (p.x, p.y),
                card: p.card_id.clone().map(|id| (id, p.card_x, p.card_y)),
            }),
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn following_is_opt_in_and_private_view_does_not_move_to_a_new_visitor() {
        let mut visitor = Visitor {
            id: "guest".into(),
            name: "Alex".into(),
            view: Some(View {
                loaded_count: 1,
                scroll_fraction: 0.8,
                hovered_id: Some("movie".into()),
                browse: Browse {
                    query: "Harbor".into(),
                    category: 1,
                    ..Default::default()
                },
                ..Default::default()
            }),
            offers: catalog::Offers::new(vec![]),
        };
        let follow = Follow {
            peer: visitor.id.clone(),
            name: visitor.name.clone(),
            ids: Some(vec!["movie".into()].into()),
            task: None,
            pointer: Some(Pointer {
                x: 0.5,
                y: 0.25,
                ..Default::default()
            }),
            view: visitor.view.clone(),
        };
        let ready = activity(true, Some(&visitor), None);
        assert_eq!(ready.label, "Alex · Movies · Harbor");
        assert_eq!(ready.button.as_deref(), Some("Follow Alex"));
        assert!(ready.mirror.is_none());
        let shown = activity(true, Some(&visitor), Some(&follow))
            .mirror
            .unwrap();
        assert_eq!(shown.fraction, 0.8);
        assert_eq!(shown.hovered.as_deref(), Some("movie"));
        assert_eq!(shown.pointer.unwrap().grid, (0.5, 0.25));
        let waiting = activity(true, None, Some(&follow));
        assert_eq!(waiting.button.as_deref(), Some("Stop following"));
        assert!(waiting.mirror.is_none() && waiting.following);
        visitor.view.as_mut().unwrap().browse.home = true;
        assert!(
            activity(true, Some(&visitor), Some(&follow))
                .mirror
                .is_none()
        );
        visitor.view.as_mut().unwrap().browse.home = false;
        visitor.id = "different".into();
        assert!(
            activity(true, Some(&visitor), Some(&follow))
                .mirror
                .is_none()
        );
        assert!(activity(false, None, None).button.is_none());
    }
}
