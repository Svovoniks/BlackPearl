use super::*;
use crate::browse::guest::LibraryAction;

#[derive(Default)]
pub(super) struct Sharing {
    revision: Option<u64>,
    pending: Option<Task<()>>,
    pub owner: Option<String>,
}

impl Shell {
    pub(super) fn library_action(
        &mut self,
        action: LibraryAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            LibraryAction::Follow => {
                if self.rooms.update(cx, |r, cx| r.follow_guest(cx)) {
                    #[cfg(debug_assertions)]
                    if self.items.is_empty()
                        && let Some(items) = self.rooms.read(cx).follow_fixture()
                    {
                        self.browse
                            .update(cx, |b, cx| b.set_items(items, Default::default(), cx));
                    }
                    self.navigate(Page::Browse(BrowsePage::Library), window, cx);
                }
            }
            LibraryAction::Stop => self.rooms.update(cx, |r, cx| r.stop_following(cx)),
            LibraryAction::Permissions => {
                self.rooms.update(cx, |r, cx| r.library_permissions(cx));
                self.navigate(Page::Rooms, window, cx);
            }
        }
    }

    pub(super) fn room_update(&mut self, cx: &mut Context<Self>) {
        self.room_status(cx);
        let visible = matches!(
            self.page,
            Page::Browse(BrowsePage::Library | BrowsePage::Search)
        );
        let activity = self.rooms.read(cx).library_activity();
        self.browse
            .update(cx, |b, cx| b.set_activity(activity, visible, cx));
        let room = self.rooms.read(cx);
        let mut snapshot = room.host_queues().cloned();
        let name = snapshot.as_ref().and_then(|_| room.host_name());
        if let Some(state) = snapshot.as_mut().and_then(|v| v.as_object_mut()) {
            state.insert("hostName".into(), serde_json::json!(name));
        }
        if name != self.sharing.owner {
            self.sharing.owner = name;
            cx.notify();
        }
        self.queues
            .update(cx, |q, cx| q.set_host_queues(snapshot, cx));
        let (changes, volume) = self
            .rooms
            .update(cx, |r, _| (r.take_queue_edits(), r.take_voice_volume()));
        if let Some(volume) = volume {
            self.settings
                .update(cx, |s, cx| s.sync_voice_volume(volume, cx));
        }
        if self.rooms.read(cx).streaming() {
            for (peer, name, edit) in changes {
                if let Err(reason) = self
                    .queues
                    .update(cx, |q, cx| q.guest_edit(&name, &edit, cx))
                {
                    self.rooms
                        .update(cx, |r, cx| r.reject_queue_edit(peer, reason, cx));
                }
            }
        }
        self.publish_queues(cx);
    }

    pub(super) fn publish_queues(&mut self, cx: &mut Context<Self>) {
        if !self.rooms.read(cx).streaming() {
            self.sharing.revision = None;
            self.sharing.pending = None;
            return;
        }
        let revision = self.queues.read(cx).revision();
        if self.sharing.revision == Some(revision) {
            return;
        }
        self.sharing.revision = Some(revision);
        self.sharing.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let _ = this.update(cx, |s, cx| {
                // Recheck the role after the debounce, before preparing the
                // reduced catalog that guests are allowed to see.
                if s.rooms.read(cx).streaming() {
                    let state = s.queues.read(cx).share_state();
                    s.rooms.update(cx, |r, cx| r.share_queues(state, cx));
                }
            });
        }));
    }
}
