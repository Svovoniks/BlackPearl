use super::*;
use std::{cell::Cell, rc::Rc};

fn volume_at(x: Pixels, bounds: Bounds<Pixels>) -> u16 {
    let part = (x - bounds.left()) / bounds.size.width.max(px(1.));
    (part.clamp(0., 1.) * 200.).round() as u16
}

impl Rooms {
    pub(super) fn voice_summary(&self, cx: &Context<Self>) -> Div {
        let others: Vec<_> = self
            .state
            .voice
            .iter()
            .flatten()
            .filter(|m| m.joined && self.joined.as_ref().is_some_and(|me| me.peer != m.peer))
            .map(|m| {
                self.roster
                    .people
                    .iter()
                    .find(|p| p.id == m.peer)
                    .map_or_else(|| "Someone".into(), |p| p.name.clone())
            })
            .collect();
        let status = if self.voice_pending {
            "Connecting to the room… You’ll join voice automatically.".into()
        } else if self.voice_joining {
            "Opening your microphone and speakers…".into()
        } else if self.voice_active {
            if others.is_empty() {
                "You’re the only one in voice. Others hear you when they join.".into()
            } else {
                format!("Talking with {}.", names(&others))
            }
        } else {
            format!(
                "{} {} in voice.",
                names(&others),
                if others.len() == 1 { "is" } else { "are" }
            )
        };
        column()
            .gap(px(6.))
            .child(self.hint(status))
            .when(self.voice_active, |d| {
                d.child(self.hint(self.voice_hint()))
                    .when_some(self.voice_input_meter(), |d, level| {
                        d.child(
                            div()
                                .h(px(4.))
                                .w_full()
                                .rounded_full()
                                .bg(self.theme.well)
                                .child(
                                    div()
                                        .w(relative(level))
                                        .h_full()
                                        .rounded_full()
                                        .bg(self.theme.success),
                                ),
                        )
                    })
                    .child(self.volume_control(cx))
            })
    }

    fn volume_control(&self, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let value = self.voice_output_volume();
        let fill = relative(value as f32 / 200.);
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let down = bounds.clone();
        let movement = bounds.clone();
        let control = row()
            .id("room-voice-volume")
            .tab_index(0)
            .w_full()
            .h(px(30.))
            .px(px(10.))
            .rounded_full()
            .border_1()
            .border_color(transparent_black())
            .focus_visible(|d| d.border_color(t.accent))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, ev: &MouseDownEvent, _, cx| {
                    s.adjust_voice_volume(volume_at(ev.position.x, down.get()), false, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |s, ev: &MouseMoveEvent, _, cx| {
                if ev.dragging() && s.voice_control.dragging {
                    s.adjust_voice_volume(volume_at(ev.position.x, movement.get()), false, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|s, _, _, cx| {
                    if s.voice_control.dragging {
                        s.adjust_voice_volume(s.voice_output_volume(), true, cx);
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|s, _, _, cx| {
                    if s.voice_control.dragging {
                        s.adjust_voice_volume(s.voice_output_volume(), true, cx);
                    }
                }),
            )
            .on_key_down(cx.listener(|s, ev: &KeyDownEvent, _, cx| {
                let value = i32::from(s.voice_output_volume());
                let next = match ev.keystroke.key.as_str() {
                    "left" | "down" => value - 5,
                    "right" | "up" => value + 5,
                    "pageup" => value + 10,
                    "pagedown" => value - 10,
                    "home" => 0,
                    "end" => 200,
                    _ => return,
                };
                s.adjust_voice_volume(next.clamp(0, 200) as u16, true, cx);
                cx.stop_propagation();
            }))
            .child(
                row()
                    .w_full()
                    .h(px(6.))
                    .relative()
                    .rounded_full()
                    .bg(t.well)
                    .child(div().w(fill).h_full().rounded_full().bg(t.accent))
                    .child(
                        div()
                            .absolute()
                            .left(fill)
                            .ml(px(-8.))
                            .size(px(16.))
                            .rounded_full()
                            .bg(t.accent)
                            .shadow_sm(),
                    ),
            );
        row()
            .max_w(px(460.))
            .child(self.hint("Voice volume").flex_none())
            .child(
                div()
                    .flex_1()
                    .on_children_prepainted(move |children, _, _| {
                        if let Some(b) = children.first() {
                            bounds.set(Bounds::new(
                                point(b.left() + px(11.), b.top()),
                                size(b.size.width - px(22.), b.size.height),
                            ));
                        }
                    })
                    .child(control),
            )
            .child(
                self.label(format!("{value}%"))
                    .text_right()
                    .w(px(43.))
                    .flex_none(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::volume_at;
    use gpui::{Bounds, point, px, size};
    #[test]
    fn volume_uses_rendered_rail_and_clamps_overshoot() {
        let bounds = Bounds::new(point(px(14.), px(0.)), size(px(114.), px(6.)));
        assert_eq!(volume_at(px(0.), bounds), 0);
        assert_eq!(volume_at(px(71.), bounds), 100);
        assert_eq!(volume_at(px(160.), bounds), 200);
    }
}
