use super::*;
use serde_json::json;

impl Shell {
    pub(super) fn listen_for_files(
        &self,
        mut inbox: crate::handoff::Handoff,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            while this.upgrade().is_some() {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let (next, message) = cx
                    .background_executor()
                    .spawn(async move {
                        let result = inbox.receive();
                        (inbox, result)
                    })
                    .await;
                inbox = next;
                match message {
                    Ok(Some(file)) => {
                        if this
                            .update_in(cx, |s, w, cx| {
                                w.activate_window();
                                match file {
                                    crate::handoff::Request::Media(path) => {
                                        s.open_path(path, w, cx)
                                    }
                                    crate::handoff::Request::Downloads => s.show_downloads(w, cx),
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Ok(None) => (),
                    Err(e) => {
                        eprintln!("Cannot receive files from the file manager. {e}");
                        break;
                    }
                }
            }
        })
        .detach();
    }

    pub(super) fn acquisition_event(
        &mut self,
        _: &Entity<Acquisition>,
        event: &AcquisitionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            AcquisitionEvent::Opened => {}
            AcquisitionEvent::Close => window.focus(&self.focus, cx),
            AcquisitionEvent::Status(text) => self.status = text.clone(),
            AcquisitionEvent::Rescan => self.folder_watch.request_scan(),
            AcquisitionEvent::OpenDownloads => {
                self.navigate(Page::Settings, window, cx);
                self.settings.update(cx, |s, cx| s.open_downloads(cx));
            }
            AcquisitionEvent::Changed => {
                self.settings.update(cx, |s, cx| s.refresh_downloads(cx));
                self.browse.update(cx, |_, cx| cx.notify());
            }
        }
        cx.notify();
    }

    pub(super) fn start_phone(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.phone_status(cx);
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                if this
                    .update_in(cx, |s, window, cx| s.phone_tick(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn phone_status(&self, cx: &mut Context<Self>) {
        self.settings
            .update(cx, |s, cx| s.set_phone_status(&self.phone, cx));
    }

    fn phone_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(windows)]
        if self.page == Page::Settings {
            self.settings.update(cx, |s, cx| s.refresh_home_network(cx));
        }
        // Bound each pass to keep a burst of seeks from starving window events.
        for _ in 0..32 {
            let pending = if self.items.is_empty() {
                None
            } else {
                self.phone_play.take()
            };
            let Some(event) = pending.or_else(|| self.phone.poll()) else {
                break;
            };
            match event {
                PhoneEvent::Paired { television } => {
                    self.status = if television {
                        "TV paired. Open BlackPearl on the TV to browse."
                    } else {
                        "Phone paired. It can now control BlackPearl."
                    }
                    .into();
                    if television {
                        self.settings
                            .update(cx, |s, cx| s.tv_message(&self.status, cx));
                    }
                    self.phone_status(cx);
                    cx.notify();
                }
                PhoneEvent::Changed => {
                    crate::diagnostics::record("phone.connection.changed", &[]);
                    self.phone_status(cx);
                }
                PhoneEvent::Rescan => self.folder_watch.request_scan(),
                PhoneEvent::Progress(progress) => {
                    self.pending_progress.record(&progress);
                    if let Some(item) = self.items.iter_mut().find(|m| m.id == progress.id) {
                        progress.apply(item);
                    }
                    self.browse
                        .update(cx, |b, cx| b.update_progress(&progress, cx));
                    self.queues
                        .update(cx, |q, cx| q.update_progress(&progress, cx));
                }
                PhoneEvent::TitleKey(reply) => {
                    // Provider credentials never enter the phone protocol.
                    // Resolve on the platform keychain outside the UI tick.
                    let key = crate::settings::tmdb_key(self.phone.profile(), cx);
                    cx.spawn(async move |_, _| {
                        let _ = reply.try_send(key.await.unwrap_or_default());
                    })
                    .detach();
                }
                PhoneEvent::Reload => {
                    if self.player.read(cx).paused() {
                        self.save_playback(false, cx);
                    }
                    self.reload(false, None, window, cx);
                    self.queues.update(cx, |q, cx| q.refresh(cx));
                }
                PhoneEvent::Command { action, value } => {
                    if self.playback.title.is_some() || action == "mute" {
                        self.player
                            .update(cx, |p, cx| p.phone_command(&action, value, window, cx));
                    }
                }
                PhoneEvent::Play {
                    id,
                    position_ms,
                    queue,
                } => {
                    if self.rooms.read(cx).connected() || self.rooms.read(cx).joining() {
                        continue;
                    }
                    let Some(mut item) = self
                        .item(&id)
                        .cloned()
                        .filter(|m| m.available && !m.is_virtual && !m.path.is_empty())
                    else {
                        continue;
                    };
                    item.position_ms = position_ms.max(0);
                    if let Some((queue, row)) = queue {
                        let (ids, index) = match self
                            .queues
                            .update(cx, |q, cx| q.activate_from_phone(&queue, row, &id, cx))
                        {
                            Ok(cursor) => cursor,
                            Err(e) => {
                                self.status = e.to_string();
                                cx.notify();
                                continue;
                            }
                        };
                        self.playback.order.reset();
                        self.playback.queue = true;
                        self.playback.ids = ids;
                        self.playback.index = Some(index);
                        self.start_phone_item(item, window, cx);
                    } else {
                        if let Some(m) = self.items.iter_mut().find(|m| m.id == id) {
                            m.position_ms = item.position_ms;
                        }
                        self.play_item(&id, false, window, cx);
                    }
                }
                PhoneEvent::TakeOver { id } => {
                    if !self.playback.room
                        && self
                            .playback
                            .current
                            .as_ref()
                            .is_some_and(|m| m.id == id && !m.is_music())
                    {
                        self.finished(window, cx);
                    }
                }
            }
        }
        // Even when the last phone disconnects, finish the handoff so
        // the PC can restore its previous volume.
        let name = self.phone.sync_sound(
            self.player.read(cx).phone_sound_source(),
            self.rooms.read(cx).connected(),
        );
        self.player.update(cx, |p, cx| p.set_phone_sound(name, cx));
        if !self.phone.active() {
            return;
        }
        let mut state = self.player.read(cx).phone_state();
        // Publishing pause allows phone saves. If a playing sample is still
        // queued, publish on the next tick so it cannot overwrite the phone.
        if state["playing"] == false && !self.playback.progress.can_publish_pause() {
            return;
        }
        state["type"] = json!("state");
        state["media"] = json!(self.playback.title.is_some());
        state["title"] = json!(self.playback.title);
        state["fullscreen"] = json!(window.is_fullscreen());
        state["shown"] = json!(self.page == Page::Player);
        state["queue"] = if self.playback.queue && !self.playback.room {
            self.queues.read(cx).phone_queue().unwrap_or_default()
        } else {
            serde_json::Value::Null
        };
        let local = self
            .playback
            .current
            .as_ref()
            .filter(|m| !self.playback.room && !m.is_music());
        state["mediaId"] = json!(local.map(|m| &m.id));
        // Keep this with the position in the same snapshot. The library's
        // current watched mark can change during a first viewing.
        state["desktopRewatch"] = json!(local.map(|m| self.playback.progress.rewatching(m)));
        let room = self.rooms.read(cx);
        state["room"] = if room.connected() {
            json!({"name":"Watch room","people":room.members().len()})
        } else {
            serde_json::Value::Null
        };
        self.phone.publish(state);
    }
}
