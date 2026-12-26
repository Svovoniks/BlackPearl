use super::*;

fn stepped(index: Option<usize>, len: usize, key: &str) -> Option<usize> {
    let last = len.checked_sub(1)?;
    match key {
        "home" => Some(0),
        "end" => Some(last),
        "up" => Some(index.map_or(last, |i| i.saturating_sub(1).min(last))),
        "down" => Some(index.map_or(0, |i| i.saturating_add(1).min(last))),
        _ => None,
    }
}

impl Player {
    pub(super) fn menu_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = self.menu else { return false };
        if key == "escape" {
            if menu == Menu::Queue && self.queue.picking {
                self.queue.picking = false;
            } else {
                self.close_menu();
            }
            window.focus(&self.focus, cx);
            return true;
        }
        // A focused button handles Enter/Space through GPUI's keyboard click.
        if !self.focus.is_focused(window) {
            return false;
        }
        if menu == Menu::Queue && !self.queue.picking {
            let q = &self.queue;
            let action = match (key, q.selected) {
                ("enter", Some(i)) => Some(Action::PlayIndex(i)),
                ("delete", Some(i)) if q.data.active.is_some() => {
                    Some(Action::EditQueue(QueueChange::Remove(i)))
                }
                _ => stepped(q.selected, q.visible_rows().len(), key).map(Action::SelectRow),
            };
            if let Some(action) = action {
                self.activate(action, window, cx);
                return true;
            }
        } else if matches!(menu, Menu::Audio | Menu::Subtitles | Menu::Quality) {
            if key == "enter" {
                self.close_menu();
                return true;
            }
            if !matches!(key, "up" | "down" | "home" | "end") {
                return false;
            }
            let choices = self.menu_tracks(menu);
            if let Some(i) = stepped(self.menu_cursor, choices.len(), key) {
                let action = choices[i].0;
                if self.can(action) {
                    self.menu = None;
                    self.activate(action, window, cx);
                    self.menu = Some(menu);
                    self.menu_cursor = Some(i);
                    self.menu_scroll.scroll_to_item(i);
                }
            }
            return true;
        }
        false
    }

    pub(super) fn menu_tracks(&self, menu: Menu) -> Vec<(Action, bool)> {
        match menu {
            Menu::Audio => self
                .state
                .audio
                .iter()
                .map(|t| (Action::Audio(t.id), t.selected))
                .collect(),
            Menu::Subtitles => {
                let mut choices = vec![(
                    Action::Subtitle(-1),
                    !self.state.subtitles.iter().any(|t| t.selected),
                )];
                choices.extend(
                    self.state
                        .subtitles
                        .iter()
                        .filter(|t| !self.in_room || t.external.is_none())
                        .map(|t| (Action::Subtitle(t.id), t.selected)),
                );
                if self.in_room {
                    choices.extend(self.room.assets.iter().enumerate().map(|(i, (id, _, _))| {
                        (Action::Asset(i), self.room.active.as_ref() == Some(id))
                    }));
                }
                choices
            }
            Menu::Quality => self
                .room
                .choices
                .iter()
                .enumerate()
                .map(|(i, quality)| (Action::Quality(i), quality == &self.room.quality))
                .collect(),
            _ => vec![],
        }
    }

    pub(super) fn slider_key(
        &mut self,
        slider: Drag,
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) {
        let stroke = &event.keystroke;
        if stroke.modifiers.modified() {
            return;
        }
        let key = stroke.key.as_str();
        let step = match key {
            "left" | "down" => -1,
            "right" | "up" => 1,
            "home" | "end" => 0,
            _ => return,
        };
        match slider {
            Drag::Time if self.can_control && self.duration_ms() > 0 => {
                let ms = match key {
                    "home" => 0,
                    "end" => self.duration_ms(),
                    _ => self
                        .scrub
                        .unwrap_or(self.position_ms())
                        .saturating_add(5000 * step),
                };
                self.scrub = Some(ms.clamp(0, self.duration_ms()));
            }
            Drag::Volume => {
                let volume = match key {
                    "home" => 0,
                    "end" => 100,
                    _ => (i64::from(self.volume.level) + 5 * step).clamp(0, 100) as u8,
                };
                self.set_volume(volume, cx);
                self.volume_shown = Some(Instant::now());
            }
            _ => {}
        }
        self.show_controls(cx);
        cx.stop_propagation();
        cx.notify();
    }
    pub(super) fn commit_keyboard_seek(&mut self, cx: &mut Context<Self>) {
        if self.drag.is_none()
            && let Some(ms) = self.scrub.take()
        {
            self.user_seek(ms, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arrows_and_endpoints_stay_in_the_visible_list() {
        assert_eq!(stepped(None, 0, "down"), None);
        assert_eq!(stepped(None, 3, "up"), Some(2));
        assert_eq!(stepped(None, 3, "down"), Some(0));
        assert_eq!(stepped(Some(0), 3, "up"), Some(0));
        assert_eq!(stepped(Some(1), 3, "end"), Some(2));
        assert_eq!(stepped(Some(4), 2, "down"), Some(1));
    }
}
