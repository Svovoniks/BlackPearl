mod backdrop;
mod menu;
mod pills;
mod queue;
use super::*;
use crate::theme::{BODY_FONT, icon};
pub(super) use backdrop::Backdrop;
use gpui::{
    Div, FontWeight, Hsla, MouseButton, MouseMoveEvent, ObjectFit, ScrollEvent, SharedString,
    Stateful, div, img, relative, rgb, rgba, svg,
};
pub(super) use menu::MenuMotion;

const INK: u32 = 0xe8ebe9;
const MUTED: u32 = 0xb9c1bd;
const PANEL: u32 = 0x343b37d6;
const HEADER: u32 = 0x2d3531d6;
const POPUP: u32 = 0x2b322fe3;
const ACTIVE: u32 = 0xffffff18;
const TRACK: u32 = 0xeaf0ec3b;
const THUMB: u32 = 0xf2f5f3;
const DOCK_HEIGHT: f32 = 66.;
const DOCK_BOTTOM: f32 = 16.;
const GROUP_HEIGHT: f32 = 28.;
const PIP_BOTTOM: f32 = 12.;
const CONTROL_CLEARANCE: f32 = 20.;
const PIP_FOOTER: f32 = PIP_BOTTOM + GROUP_HEIGHT + CONTROL_CLEARANCE;
const PIP_TITLE_HEIGHT: f32 = 20.;
const PIP_TITLE_GAP: f32 = 6.;
const VOLUME_BOTTOM: f32 = DOCK_BOTTOM + 9. + 28. + 8.;
const VOLUME_HEIGHT: f32 = 136.;

fn row() -> Div {
    div().flex().flex_row().items_center()
}
fn center() -> Div {
    row().justify_center()
}
fn column() -> Div {
    div().flex().flex_col()
}
fn group() -> Div {
    row().h(px(GROUP_HEIGHT)).rounded(px(14.))
}
pub(crate) fn time(ms: i64) -> String {
    let seconds = ms.max(0) / 1000;
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

#[derive(Copy, Clone)]
struct Layout {
    width: f32,
    height: f32,
    dock_width: f32,
    dock_left: f32,
    seek_width: f32,
    output_width: f32,
    shuffle: bool,
    episode_end: bool,
}
// A resumed file has a saved position before mpv knows its length.
// Don't show a full bar for that first frame or an unbounded stream.
fn timeline_fraction(position: i64, duration: i64) -> f32 {
    if duration <= 0 {
        return 0.;
    }
    position.clamp(0, duration) as f32 / duration as f32
}

fn show_quality_offer(room: &room::Room, pip: bool, host: bool) -> bool {
    !pip && host && room.offer.is_some()
}

impl Layout {
    fn subtitle_margin(self, pip: bool, visible: bool) -> u32 {
        if !visible {
            return 22;
        }
        // libmpv uses a 720-line reference frame. Both docks use fixed DIP sizes.
        let footer = if pip {
            PIP_FOOTER
        } else {
            DOCK_BOTTOM + DOCK_HEIGHT + CONTROL_CLEARANCE
        };
        (720. * footer / self.height.max(1.))
            .ceil()
            .clamp(22., 320.) as u32
    }

    fn pip_transport_bottom(self, centered: bool) -> f32 {
        if centered {
            // Use the original PiP play position so bottom cues stay clear
            // without shrinking or shifting the picture on hover.
            (self.height - GROUP_HEIGHT) / 2.
        } else {
            PIP_BOTTOM
        }
    }

    fn pip_cover_size(self) -> f32 {
        // Keep the title stationary when the transport appears or disappears.
        let available = self.height - PIP_FOOTER - PIP_TITLE_GAP - PIP_TITLE_HEIGHT;
        (self.height * 0.65).min((available - 16.).max(1.))
    }

    fn new(w: f32, h: f32, episode_end: bool) -> Self {
        let dock_width = (w - if h < 420. { 20. } else { 32. }).clamp(1., 1010.);
        let output_width: f32 = 64.
            + if dock_width >= 500. { 34. } else { 0. }
            + if dock_width >= 520. { 30. } else { 0. };
        // The episode button and output group share the rightmost column.
        let end_column = if episode_end {
            10. + output_width.max(114f32)
        } else {
            0.
        };
        Self {
            width: w,
            height: h,
            dock_width,
            dock_left: (w - dock_width) * 0.5,
            seek_width: (dock_width - 34. - end_column).max(1.),
            output_width,
            shuffle: false,
            episode_end,
        }
    }
    fn dock_bottom(self) -> f32 {
        if self.height < 420. { 8. } else { DOCK_BOTTOM }
    }
    fn flyout_bottom(self) -> f32 {
        self.dock_bottom() + DOCK_HEIGHT + 8.
    }
    fn menu_bottom(self) -> f32 {
        // Measured from the top of the 28-DIP pill. The popup's transparent
        // 12-DIP shadow overhang minus its 4-DIP vertical offset leaves 8.
        self.dock_bottom() + 9. + 28. + 8.
    }
    fn position(self, x: f32, duration: i64) -> i64 {
        let ratio = ((x - self.dock_left - 17.) / self.seek_width).clamp(0., 1.);
        (ratio as f64 * duration.max(0) as f64).round() as i64
    }
    fn volume(self, y: f32) -> u8 {
        let ratio = (self.height - (VOLUME_BOTTOM + self.dock_bottom() - DOCK_BOTTOM) - 14. - y)
            / (VOLUME_HEIGHT - 28.);
        (ratio.clamp(0., 1.) * 100.).round() as u8
    }
    fn volume_left(self) -> f32 {
        self.dock_left + self.dock_width
            - 11.
            - 2.
            - 30.
            - if self.dock_width >= 520. { 30. } else { 0. }
            - if self.dock_width >= 500. { 34. } else { 0. }
            - 15.
            - 20.
    }
}

#[derive(Default)]
pub(crate) struct ControlHover(Rc<Cell<bool>>);

impl ControlHover {
    pub(crate) fn clear(&self) {
        self.0.set(false);
    }

    pub(crate) fn active(&self) -> bool {
        self.0.get()
    }

    // Use each visible panel's bounds, even when one mouse move reveals it
    // under a stationary pointer. Exclude empty title-bar space.
    pub(crate) fn area(&self) -> impl IntoElement + Styled + use<> {
        let hovered = self.0.clone();
        gpui::canvas(
            move |bounds, window, _| {
                if window.is_window_hovered() && bounds.contains(&window.mouse_position()) {
                    hovered.set(true);
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    pub(crate) fn idle_cursor(&self) -> impl IntoElement + use<> {
        let hovered = self.0.clone();
        gpui::canvas(
            |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
            move |_, hitbox, window, cx| {
                // Use the hit test that keeps working after a keyboard
                // shortcut but still excludes dialogs covering the player.
                if !hovered.get() && hitbox.should_handle_scroll(window) {
                    cx.global::<CursorPlatform>()
                        .0
                        .hide_cursor_until_mouse_moves();
                }
            },
        )
        .absolute()
        .inset_0()
    }
}

impl Player {
    fn hint(&self, action: Action) -> Option<&'static str> {
        Some(match action {
            Action::Play if self.intends_playback() => "Pause (Space)",
            Action::Play => "Play (Space)",
            Action::Stop => "Stop (S)",
            Action::Previous => "Previous or restart (P)",
            Action::Next => "Next (N)",
            Action::Sound if self.phone_sound.is_some() => "Play sound here",
            Action::Sound if self.volume.muted => "Unmute (M)",
            Action::Sound => "Mute (M)",
            Action::Shuffle if self.shuffle => "Turn shuffle off (R)",
            Action::Shuffle => "Turn shuffle on (R)",
            Action::Repeat => match self.repeat {
                Repeat::One => "Loop one (L)",
                Repeat::All => "Loop all (L)",
                Repeat::Off => "Loop off (L)",
            },
            Action::Back => "Back",
            Action::Minimize => "Minimize",
            Action::Maximize => "Maximize or restore",
            Action::Exit => "Close window",
            Action::Fullscreen if self.fullscreen => "Exit fullscreen (Esc)",
            Action::Fullscreen => "Fullscreen (F)",
            Action::Pip if self.pip.is_some() => "Back to the full player (Esc or double-click)",
            Action::Pip => "Picture in picture (I)",
            Action::Menu(Menu::Audio) if self.state.audio.is_empty() => "No audio tracks",
            Action::Menu(Menu::Audio) => "Audio track",
            Action::Menu(Menu::Subtitles) => "Subtitles",
            Action::Menu(Menu::Queue) => "Queue",
            Action::PickQueue => "Choose a queue",
            Action::Queue => "Manage queues",
            Action::Menu(Menu::Participants) => "Participants and voice chat",
            Action::Menu(Menu::Quality) => "Stream quality",
            Action::Menu(Menu::More) => "More",
            Action::CancelNext => "Stay on this episode (Esc)",
            Action::PlayNow => "Play the next episode now",
            Action::Finish if self.end_actions.next_episode.is_some() => "Next episode",
            Action::Finish if self.queue.data.series.is_some() => "Mark this episode as watched",
            Action::Finish => "Mark this movie as watched",
            Action::Copy => "Copy room code",
            Action::Mic if self.voice.muted => "Unmute microphone (V)",
            Action::Mic => "Mute microphone (V)",
            Action::Voice if self.voice.joining => "Cancel joining voice chat",
            Action::Voice if self.voice.joined => "Leave voice chat",
            Action::Voice => "Join voice chat to talk while you watch",
            Action::Share => "Let everyone in the room play, pause and seek",
            Action::EditQueue(QueueChange::Earlier(_)) => "Move earlier",
            Action::EditQueue(QueueChange::Later(_)) => "Move later",
            Action::EditQueue(QueueChange::Remove(_)) => "Remove from queue",
            _ => return None,
        })
    }
    fn button(&self, action: Action, cx: &Context<Self>) -> Stateful<Div> {
        let enabled = self.can(action);
        let (focus, hover, pressed) = match action {
            Action::Play | Action::PlayNow | Action::AnswerQuality(true) => {
                (rgb(0xb6f3c7), rgb(0xffffff), rgb(0xd4ddd8))
            }
            _ => (rgba(0xffffff30), rgba(ACTIVE), rgba(0xffffff26)),
        };
        let caption = matches!(action, Action::Minimize | Action::Maximize | Action::Exit);
        center()
            .id(SharedString::from(format!("player-{action:?}")))
            .h(px(24.))
            .flex_none()
            .rounded(px(12.))
            .when_some(self.hint(action), |d, text| {
                d.aria_label(text).when(self.menu.is_none(), |d| {
                    let player = cx.entity();
                    d.tooltip(move |_, cx| {
                        cx.new(|cx| {
                            cx.observe(&player, |_, _, cx| cx.notify()).detach();
                            ControlHint(player.clone(), action)
                        })
                        .into()
                    })
                })
            })
            .when(!enabled && !matches!(action, Action::Menu(_)), |el| {
                el.opacity(0.36)
            })
            .when(enabled, |el| {
                el.cursor_pointer()
                    .tab_index(0)
                    .focus_visible(|d| d.bg(focus))
                    .when(!caption, |el| {
                        el.hover(|d| d.bg(hover)).active(|d| d.bg(pressed))
                    })
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            window.focus(&this.focus, cx);
                            let action = match action {
                                Action::SelectRow(i) if event.click_count() >= 2 => {
                                    Action::PlayIndex(i)
                                }
                                _ => action,
                            };
                            this.activate(action, window, cx);
                            cx.stop_propagation();
                        }),
                    )
            })
    }

    fn play_button(&self, cx: &Context<Self>) -> Stateful<Div> {
        // Use the same solid glyphs on systems with and without Segoe icons.
        let glyph = if self.intends_playback() {
            r#"<svg width="24" height="24" xmlns="http://www.w3.org/2000/svg"><path d="M7 3v18M17 3v18" stroke="white" stroke-width="3.5" stroke-linecap="round"/></svg>"#
        } else {
            r#"<svg width="24" height="24" xmlns="http://www.w3.org/2000/svg"><path d="M5 2l16 10L5 22z" fill="white" stroke="white" stroke-width="2" stroke-linejoin="round"/></svg>"#
        };
        self.button(Action::Play, cx)
            .w(px(38.))
            .bg(rgba(0xffffffef))
            .child(
                svg()
                    .data(glyph.as_bytes())
                    .size(px(13.5))
                    .text_color(rgb(0x111716)),
            )
    }

    fn segment(&self, action: Action, code: u32, cx: &Context<Self>) -> Stateful<Div> {
        let on = (action == Action::Shuffle && self.shuffle)
            || (action == Action::Repeat && self.repeat != Repeat::Off);
        let color = if on {
            self.theme.accent
        } else {
            rgb(0xcdd4d0).into()
        };
        self.button(action, cx)
            .w(px(30.))
            .child(icon(code, 13., color))
            .when(on, |el| {
                el.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .size(px(3.))
                        .rounded_full()
                        .bg(color),
                )
            })
    }

    fn header_chip(&self) -> Div {
        group()
            .child(self.frost(HEADER, 14.))
            .child(self.over_controls.area())
    }

    fn header(
        &self,
        layout: Layout,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let full = window.is_fullscreen();
        let room = self.in_room;
        let compact = layout.width < 720.;
        let tiny = layout.width < 560.;
        let title = if self.title.is_empty() {
            "BlackPearl player"
        } else {
            &self.title
        };
        // Episode queue titles already contain the series and episode number.
        let show_caption = !self.caption.is_empty() && self.caption != title;
        let mut bar = row()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(if layout.height < 420. { 47. } else { 61. }))
            .pb(px(if layout.height < 420. { 1. } else { 15. }))
            .pl(px(9.))
            .gap(px(6.))
            .child(
                self.header_chip().flex_none().child(
                    self.button(Action::Back, cx)
                        .size(px(28.))
                        .rounded_full()
                        .child(icon(0xe72b, 11., rgb(INK).into())),
                ),
            )
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .h(px(46.))
                    .overflow_hidden()
                    .when(!full, crate::window_controls::titlebar)
                    .child(
                        self.header_chip()
                            .px(px(13.))
                            .gap(px(8.))
                            .min_w_0()
                            .max_w_full()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title.to_owned()),
                            )
                            .when(show_caption, |el| {
                                el.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(rgb(MUTED))
                                        .child(self.caption.clone()),
                                )
                            }),
                    ),
            );
        if layout.height >= 300. {
            let (color, text): (Hsla, &str) = if !room {
                (rgb(0xa1afa6).into(), "Local playback")
            } else if !self.state.ready {
                (rgb(0xe0a84a).into(), "Buffering…")
            } else {
                (rgb(0x82d5a7).into(), "Connected")
            };
            bar = bar.child(
                self.header_chip()
                    .px(px(11.))
                    .gap(px(7.))
                    .text_size(px(11.5))
                    .text_color(rgb(0xd7dcda))
                    .child(div().size(px(7.)).rounded_full().bg(color))
                    .when(!compact, |d| d.child(text)),
            );
        }
        if room && layout.height >= 300. {
            bar = bar.child(
                self.header_chip().child(
                    self.button(Action::Share, cx)
                        .px(px(11.))
                        .gap(px(6.))
                        .child(icon(
                            if self.shared_controls { 0xe785 } else { 0xe72e },
                            11.,
                            self.theme.accent,
                        ))
                        .when(!compact, |d| {
                            d.child(if self.shared_controls {
                                "Everyone can control"
                            } else if self.is_host {
                                "Only you control"
                            } else {
                                "Streamer controls"
                            })
                        }),
                ),
            );
        }
        bar = bar.child(
            self.header_chip()
                .flex_none()
                .p(px(2.))
                .when(room, |el| {
                    el.when(self.voice.joined, |el| {
                        el.child(
                            self.segment(
                                Action::Mic,
                                if self.voice.muted { 0xec54 } else { 0xe720 },
                                cx,
                            )
                            .when(self.voice.muted, |el| {
                                el.bg(self.theme.danger.opacity(0.33))
                            }),
                        )
                    })
                    .child(
                        self.button(Action::Voice, cx)
                            .gap(px(6.))
                            .px(px(10.))
                            .child(icon(
                                if self.voice.joined { 0xe778 } else { 0xe95b },
                                13.,
                                rgb(MUTED).into(),
                            ))
                            .when(layout.width >= 1000., |d| {
                                d.child(if self.voice.joining {
                                    "Joining…"
                                } else if self.voice.joined {
                                    "Leave voice"
                                } else {
                                    "Voice"
                                })
                            })
                            .when(self.voice.others > 0, |d| {
                                d.child(
                                    center()
                                        .h(px(16.))
                                        .min_w(px(16.))
                                        .px(px(5.))
                                        .rounded(px(8.))
                                        .bg(rgb(0x3fb97a))
                                        .text_color(rgb(0x0b0b0e))
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::BOLD)
                                        .child(self.voice.others.to_string()),
                                )
                            }),
                    )
                    .child(self.segment(Action::Copy, 0xe71b, cx))
                    .child(
                        self.button(Action::Leave, cx)
                            .px(px(10.))
                            .child(if compact { "Leave" } else { "Leave room" }),
                    )
                })
                .when(!room, |el| {
                    el.child(
                        self.button(Action::Close, cx)
                            .px(px(10.))
                            .child(if compact { "Close" } else { "Close player" }),
                    )
                }),
        );
        if !full {
            let mut caption = row()
                .flex_none()
                .h(px(46.))
                .child(
                    self.frost(HEADER, 14.)
                        .top(px(9.))
                        .bottom(px(9.))
                        .right(px(6.)),
                )
                .child(self.over_controls.area());
            for (action, code) in [
                (Action::Minimize, 0xe921),
                (
                    Action::Maximize,
                    if window.is_maximized() {
                        0xe923
                    } else {
                        0xe922
                    },
                ),
                (Action::Exit, 0xe8bb),
            ] {
                if tiny && action != Action::Exit {
                    continue;
                }
                // Keep the full title-bar hit targets, including the screen
                // corner, while the highlight stays inside the glass.
                let hover: Hsla = if action == Action::Exit {
                    rgb(0xc42b1c).into()
                } else {
                    rgba(ACTIVE).into()
                };
                caption = caption.child(
                    self.button(action, cx)
                        .group("caption-button")
                        .h(px(46.))
                        .w(px(if compact { 40. } else { 46. }))
                        .rounded_full()
                        .child(
                            center()
                                .id("caption-highlight")
                                .h(px(24.))
                                .w(px(if compact { 24. } else { 30. }))
                                .rounded(px(12.))
                                .group_hover("caption-button", |s| s.bg(hover))
                                .group_active("caption-button", |s| s.bg(rgba(0xffffff30)))
                                .child(icon(code, 10., rgb(INK).into())),
                        ),
                );
            }
            bar = bar.child(caption);
        } else {
            bar = bar.pr(px(14.));
        }
        bar.occlude()
    }

    fn timeline(&self, layout: Layout, cx: &Context<Self>) -> impl IntoElement + use<> {
        let position = self.scrub.unwrap_or(self.position_ms());
        let fraction = timeline_fraction(position, self.duration_ms());
        let filled = layout.seek_width * fraction;
        let enabled = self.can_control && self.duration_ms() > 0;
        let accent = self.theme.accent;
        let hovering = self.drag == Some(Drag::Time);
        let thumb = if hovering { 14. } else { 10.5 };
        let slider = row()
            .id("timeline")
            .group("timeline")
            .relative()
            .h(px(24.))
            .w(px(layout.seek_width + 12.))
            .when(enabled, |el| {
                el.cursor_pointer()
                    .track_focus(&self.seek_focus)
                    .focus_visible(|d| d.rounded(px(10.)).bg(self.theme.accent.opacity(0.25)))
                    .on_key_down(
                        cx.listener(|this, event, _, cx| this.slider_key(Drag::Time, event, cx)),
                    )
                    .on_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, _, cx| {
                        if matches!(
                            event.keystroke.key.as_str(),
                            "left" | "right" | "up" | "down" | "home" | "end"
                        ) {
                            this.commit_keyboard_seek(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                            window.focus(&this.seek_focus, cx);
                            this.close_menu();
                            this.drag = Some(Drag::Time);
                            this.scrub =
                                Some(layout.position(event.position.x.into(), this.duration_ms()));
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
                    .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                        let direction: f32 = event.delta.pixel_delta(px(20.)).y.into();
                        this.user_seek(this.position_ms() + 5_000 * direction.signum() as i64, cx);
                        cx.stop_propagation();
                    }))
            })
            .child(
                div()
                    .absolute()
                    .left(px(6.))
                    .w(px(layout.seek_width))
                    .rounded_full()
                    .h(px(3.))
                    .bg(rgba(TRACK)),
            )
            .when_some(self.room.buffered, |d, end| {
                let fraction = timeline_fraction(end, self.duration_ms());
                d.child(
                    div()
                        .absolute()
                        .left(px(6.))
                        .w(px(layout.seek_width * fraction))
                        .h(px(3.))
                        .rounded_full()
                        .bg(rgba(0xffffff88)),
                )
            })
            .child(
                div()
                    .absolute()
                    .left(px(6.))
                    .w(px(filled))
                    .rounded_full()
                    .h(px(3.))
                    .bg(accent),
            )
            .child(
                div()
                    .absolute()
                    .left(px(6. + filled - thumb / 2.))
                    .size(px(thumb))
                    .rounded_full()
                    .bg(rgb(THUMB))
                    .group_hover("timeline", move |el| el.size(px(14.)).left(px(filled - 1.))),
            );
        row()
            .w_full()
            .h(px(24.))
            .flex_none()
            .gap(px(10.))
            .mb(px(2.))
            .child(slider)
            .when(layout.episode_end, |el| {
                el.child(
                    center()
                        .flex_none()
                        .w(px(layout.output_width.max(114.)))
                        .child(
                            self.button(Action::Finish, cx)
                                .px(px(9.))
                                .bg(rgba(ACTIVE))
                                .child(if self.end_actions.next_episode.is_some() {
                                    "Next episode →"
                                } else {
                                    "Finish ✓"
                                }),
                        ),
                )
            })
    }
    fn dock(
        &self,
        pills: Vec<pills::Pill>,
        layout: Layout,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let width = layout.dock_width;
        let loop_icon = if self.repeat == Repeat::One {
            0xe8ed
        } else {
            0xe8ee
        };
        let mut left = row().flex_none().gap(px(6.)).child(
            group()
                .p(px(2.))
                .child(self.segment(Action::Previous, 0xe892, cx))
                .child(self.play_button(cx))
                .child(self.segment(Action::Next, 0xe893, cx))
                .when(width >= 540., |el| {
                    el.child(self.segment(Action::Stop, 0xee95, cx))
                })
                .when(layout.shuffle, |el| {
                    el.child(self.segment(Action::Shuffle, 0xe8b1, cx))
                })
                .when(width >= 580., |el| {
                    el.child(self.segment(Action::Repeat, loop_icon, cx))
                }),
        );
        if width >= 440. {
            left = left.child(
                group()
                    .px(px(11.))
                    .text_size(px(11.5))
                    .text_color(rgb(0xd7dcda))
                    .child(self.dock_time()),
            );
        }
        let pills = center()
            .flex_1()
            .gap(px(6.))
            .children(pills.into_iter().map(|p| self.pill(p, layout, cx)));
        let volume_icon = if self.phone_sound.is_some() {
            0xe8ea
        } else if self.volume.muted {
            0xe74f
        } else {
            match self.volume.level {
                0 => 0xe992,
                1..=33 => 0xe993,
                34..=66 => 0xe994,
                _ => 0xe995,
            }
        };
        let volume = row()
            .id("volume-group")
            .hover_listener_mode(gpui::HoverListenerMode::InputModalityIndependent)
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.volume_hover(VolumePart::Button, *hovered, cx);
            }))
            .child(
                self.segment(Action::Sound, volume_icon, cx)
                    .track_focus(&self.mute_focus),
            )
            .when(width >= 500., |el| {
                el.child(
                    div()
                        .w(px(34.))
                        .text_size(px(10.5))
                        .text_color(rgb(MUTED))
                        .child(if self.phone_sound.is_some() {
                            "Phone".to_owned()
                        } else if self.volume.muted {
                            "Muted".to_owned()
                        } else {
                            format!("{}%", self.volume.level)
                        }),
                )
            });
        let output = group()
            .flex_none()
            .p(px(2.))
            .child(volume)
            .when(width >= 520., |el| {
                el.child(self.segment(Action::Pip, 0xe8a7, cx))
            })
            .child(self.segment(
                Action::Fullscreen,
                if window.is_fullscreen() {
                    0xe73f
                } else {
                    0xe740
                },
                cx,
            ));

        center()
            .absolute()
            .bottom_0()
            .w_full()
            .pt(px(if layout.height < 420. { 12. } else { 40. }))
            .pb(px(layout.dock_bottom()))
            .child(
                column()
                    .occlude()
                    .on_scroll(cx.listener(Self::volume_wheel))
                    .w(px(width))
                    .h(px(DOCK_HEIGHT))
                    .rounded(px(16.))
                    .px(px(11.))
                    .pt(px(3.))
                    .pb(px(9.))
                    .child(self.frost(PANEL, 16.))
                    // The entire dock, including the gaps between groups, is one panel.
                    .child(self.over_controls.area())
                    .child(self.timeline(layout, cx))
                    .child(
                        row()
                            .w_full()
                            .h(px(28.))
                            .flex_none()
                            .child(left)
                            .child(pills)
                            .child(output),
                    ),
            )
    }
    fn volume_hover(&mut self, part: VolumePart, hovered: bool, cx: &mut Context<Self>) {
        // Moving directly to the slider can deliver its enter before the button's leave.
        if !hovered && self.volume_hovered != Some(part) {
            return;
        }
        self.volume_hovered = hovered.then_some(part);
        self.volume_shown = Some(Instant::now());
        cx.notify();
    }
    fn volume_slider(&self, layout: Layout, cx: &Context<Self>) -> impl IntoElement + use<> {
        let filled = (VOLUME_HEIGHT - 28.) * f32::from(self.volume.level) / 100.;
        let rail = |height: f32, color: Hsla| {
            div()
                .absolute()
                .bottom(px(14.))
                .w(px(3.))
                .h(px(height))
                .rounded_full()
                .bg(color)
        };
        center()
            .id("volume-slider")
            .hover_listener_mode(gpui::HoverListenerMode::InputModalityIndependent)
            .track_focus(&self.volume_focus)
            .focus_visible(|d| {
                d.shadow(vec![
                    gpui::BoxShadow::new(px(0.), px(0.), self.theme.accent.opacity(0.6))
                        .blur_radius(px(9.)),
                ])
            })
            .on_key_down(cx.listener(|this, event, _, cx| this.slider_key(Drag::Volume, event, cx)))
            .absolute()
            .bottom(px(VOLUME_BOTTOM + layout.dock_bottom() - DOCK_BOTTOM))
            .left(px(layout.volume_left()))
            .w(px(40.))
            .h(px(VOLUME_HEIGHT))
            .rounded(px(20.))
            .child(self.frost(POPUP, 20.))
            .cursor_pointer()
            .occlude()
            .on_scroll(cx.listener(Self::volume_wheel))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.volume_hover(VolumePart::Slider, *hovered, cx)
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    window.focus(&this.volume_focus, cx);
                    this.drag = Some(Drag::Volume);
                    this.set_volume(layout.volume(event.position.y.into()), cx);
                    cx.stop_propagation();
                }),
            )
            .child(rail(VOLUME_HEIGHT - 28., rgba(TRACK).into()))
            .child(rail(filled, self.theme.accent))
            .child(
                div()
                    .absolute()
                    .bottom(px(8.5 + filled))
                    .size(px(11.))
                    .rounded_full()
                    .bg(rgb(THUMB)),
            )
    }

    fn menu_row(
        &self,
        action: Action,
        text: String,
        code: Option<u32>,
        selected: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        self.button(action, cx)
            .w_full()
            .h(px(32.))
            .gap(px(8.))
            .justify_start()
            .px(px(10.))
            .rounded(px(8.))
            .when(selected, |el| el.bg(rgba(ACTIVE)))
            .child(
                center()
                    .w(px(16.))
                    .flex_none()
                    .when_some(if selected { Some(0xe73e) } else { code }, |el, code| {
                        el.child(icon(code, 12., self.theme.accent))
                    }),
            )
            .child(div().flex_1().min_w_0().truncate().child(text))
    }
    fn track_row(
        &self,
        action: Action,
        track: &native::Track,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let (name, detail) = languages::parts(track);
        self.menu_row(action, name, None, track.selected, cx)
            .when(!detail.is_empty(), |d| {
                d.child(
                    div()
                        .max_w(px(146.))
                        .truncate()
                        .text_color(rgb(MUTED))
                        .child(detail),
                )
            })
    }
    fn popup(
        &self,
        menu: Menu,
        layout: Layout,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let width = match menu {
            Menu::Queue => 380f32,
            Menu::Participants => 360.,
            _ => 300.,
        }
        .min(layout.width - 24.);
        let mut list = column()
            .id("player-choices")
            .track_scroll(&self.menu_scroll)
            .max_h(px((layout.height
                - if menu == Menu::Subtitles { 230. } else { 146. })
            .clamp(64., 320.)))
            .overflow_y_scroll();
        let mut tail = column().w_full().flex_none();
        let title = match menu {
            Menu::Audio => {
                for track in &self.state.audio {
                    list = list.child(self.track_row(Action::Audio(track.id), track, cx));
                }
                if self.state.audio.is_empty() {
                    list = list.child(quiet("No audio tracks."));
                }
                if let Some(hint) = self.audio_detector.hint() {
                    tail = tail.child(quiet(hint));
                }
                if !self.preferences.audio.is_empty() {
                    tail = tail.child(quiet(&format!(
                        "Settings › Preferred audio: {}",
                        self.preferences.audio.join(", ")
                    )));
                }
                "Audio"
            }
            Menu::Subtitles => {
                list = list.child(self.menu_row(
                    Action::Subtitle(-1),
                    "Off".into(),
                    None,
                    self.subtitles_off(),
                    cx,
                ));
                for track in &self.state.subtitles {
                    if self.in_room && track.external.is_some() {
                        continue;
                    }
                    list = list.child(self.track_row(Action::Subtitle(track.id), track, cx));
                }
                if self.in_room {
                    for (i, (id, name, _)) in self.room.assets.iter().enumerate() {
                        list = list.child(self.menu_row(
                            Action::Asset(i),
                            name.clone(),
                            None,
                            self.room.active.as_ref() == Some(id),
                            cx,
                        ));
                    }
                }
                tail = tail
                    .pt(px(6.))
                    .mt(px(5.))
                    .child(self.menu_row(
                        Action::Load,
                        "Load from file…".into(),
                        Some(0xe8e5),
                        false,
                        cx,
                    ))
                    .child(self.menu_row(
                        Action::Search,
                        "Search online…".into(),
                        Some(0xe721),
                        false,
                        cx,
                    ));
                if let Some(hint) = self.detector.hint() {
                    tail = tail.child(quiet(hint));
                }
                "Subtitles"
            }
            Menu::Queue => {
                list = column()
                    .id("player-choices")
                    .flex_none()
                    .child(self.queue_popup(layout, cx));
                ""
            }
            Menu::Participants => {
                let status = if self.voice.joining {
                    "Joining…".into()
                } else if self.voice.others > 0 {
                    format!(
                        "{} in voice",
                        self.voice.others + usize::from(self.voice.joined)
                    )
                } else if self.voice.joined {
                    "You’re in voice".into()
                } else {
                    "No one in voice".into()
                };
                list = list.child(
                    row()
                        .p(px(10.))
                        .mb(px(8.))
                        .gap(px(8.))
                        .rounded(px(14.))
                        .bg(rgba(ACTIVE))
                        .child(
                            center()
                                .size(px(32.))
                                .rounded(px(11.))
                                .bg(self.theme.accent.opacity(0.14))
                                .child(icon(0xe95b, 15., self.theme.accent)),
                        )
                        .child(
                            column()
                                .flex_1()
                                .min_w_0()
                                .child(div().font_weight(FontWeight::SEMIBOLD).child("Voice chat"))
                                .child(
                                    div()
                                        .text_color(rgb(MUTED))
                                        .text_size(px(11.5))
                                        .truncate()
                                        .child(status),
                                ),
                        )
                        .when(self.voice.joined, |d| {
                            d.child(self.button(Action::Mic, cx).size(px(32.)).child(icon(
                                if self.voice.muted { 0xec54 } else { 0xe720 },
                                14.,
                                if self.voice.muted {
                                    self.theme.danger
                                } else {
                                    rgb(INK).into()
                                },
                            )))
                        })
                        .child(
                            self.button(Action::Voice, cx)
                                .h(px(30.))
                                .px(px(12.))
                                .rounded(px(8.))
                                .bg(rgba(ACTIVE))
                                .when(!self.voice.joined && !self.voice.joining, |d| {
                                    d.bg(self.theme.accent).text_color(self.theme.accent_ink)
                                })
                                .child(if self.voice.joining {
                                    "Cancel"
                                } else if self.voice.joined {
                                    "Leave"
                                } else {
                                    "Join"
                                }),
                        ),
                );
                for name in &self.members {
                    list = list.child(
                        row()
                            .flex_none()
                            .h(px(32.))
                            .gap(px(8.))
                            .px(px(10.))
                            .child(icon(0xe77b, 13., rgb(MUTED).into()))
                            .child(div().min_w_0().truncate().child(name.clone())),
                    );
                }
                tail = tail
                    .when(!self.is_host, |d| {
                        d.child(self.menu_row(
                            Action::RoomLibrary,
                            "Room library".into(),
                            Some(0xe8f1),
                            false,
                            cx,
                        ))
                    })
                    .child(self.menu_row(
                        Action::Participants,
                        "Room settings".into(),
                        Some(0xe716),
                        false,
                        cx,
                    ));
                "Participants"
            }
            Menu::Quality => {
                for (i, quality) in self.room.choices.iter().enumerate() {
                    let name = if quality == "original" {
                        "Original".to_string()
                    } else {
                        quality.clone()
                    };
                    list = list.child(self.menu_row(
                        Action::Quality(i),
                        name,
                        None,
                        *quality == self.room.quality,
                        cx,
                    ));
                }
                if !self.is_host {
                    tail = tail.child(quiet("Whoever is streaming chooses the quality."));
                } else if let Some((_, text)) = &self.room.offer {
                    tail = tail.child(quiet(text));
                }
                "Stream quality"
            }
            Menu::More => {
                let rows = self.folded_rows(cx);
                if !rows.is_empty() {
                    list = list.children(rows).child(div().h(px(9.)));
                }
                for (action, name, code) in [
                    (Action::Stop, "Stop", 0xee95),
                    (Action::Shuffle, "Shuffle", 0xe8b1),
                    (
                        Action::Repeat,
                        match self.repeat {
                            Repeat::One => "Loop one",
                            Repeat::All => "Loop all",
                            _ => "Loop off",
                        },
                        0xe8ee,
                    ),
                    (Action::Pip, "Picture in picture", 0xe8a7),
                ] {
                    if (action == Action::Stop && layout.dock_width >= 540.)
                        || (action == Action::Shuffle && layout.shuffle)
                        || (action == Action::Repeat && layout.dock_width >= 580.)
                        || (action == Action::Pip && layout.dock_width >= 520.)
                    {
                        continue;
                    }
                    list = list.child(self.menu_row(
                        action,
                        name.into(),
                        Some(code),
                        action == Action::Shuffle && self.shuffle,
                        cx,
                    ));
                }
                "More"
            }
        };
        let content = column()
            .id("player-menu")
            .max_h(px((layout.height - layout.menu_bottom() - 10.).max(48.)))
            .overflow_y_scroll()
            .rounded(px(14.))
            .px(px(4.))
            .py(px(6.))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .when(!title.is_empty(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .px(px(10.))
                        .pt(px(4.))
                        .pb(px(6.))
                        .text_size(px(11.))
                        .text_color(rgb(MUTED))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
            })
            .child(div().relative().child(list).when(menu != Menu::Queue, |d| {
                d.child(crate::scrollbar::slim(
                    "player-choices-scroll",
                    &self.menu_scroll,
                    self.theme,
                ))
            }))
            .child(tail);
        self.menu_motion
            .wrap(content, menu, layout, width, window, self.frost(POPUP, 14.))
    }
    fn quality_card(&self, target: &str, explanation: &str, cx: &Context<Self>) -> Div {
        column()
            .w_full()
            .px(px(15.))
            .py(px(13.))
            .rounded(px(16.))
            .occlude()
            .child(self.frost(PANEL, 16.))
            .child(self.over_controls.area())
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(self.theme.accent)
                    .font_weight(FontWeight::SEMIBOLD)
                    .mb(px(3.))
                    .child("Stream quality"),
            )
            .child(div().text_size(px(12.5)).child(explanation.to_owned()))
            .child(
                row()
                    .justify_end()
                    .gap(px(4.))
                    .mt(px(10.))
                    .child(
                        self.button(Action::AnswerQuality(false), cx)
                            .h(px(26.))
                            .px(px(12.))
                            .child("Not now"),
                    )
                    .child(
                        self.button(Action::AnswerQuality(true), cx)
                            .h(px(26.))
                            .px(px(12.))
                            .bg(rgb(INK))
                            .text_color(rgb(0x111216))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("Switch to {target}")),
                    ),
            )
    }

    fn up_next(&self, layout: Layout, pip: bool, cx: &Context<Self>) -> Div {
        let (
            Some(start),
            Autoplay::Episode {
                title,
                episode,
                art,
                ..
            },
        ) = (self.countdown, &self.end_actions.autoplay)
        else {
            return div();
        };
        let remaining = COUNTDOWN.saturating_sub(start.elapsed()).as_secs_f32();
        let meter = div()
            .h(px(3.))
            .rounded_full()
            .w_full()
            .bg(rgba(0xffffff26))
            .child(
                div()
                    .h_full()
                    .rounded_full()
                    .bg(self.theme.accent)
                    .w(relative(remaining / COUNTDOWN.as_secs_f32())),
            );
        if pip {
            return column()
                .absolute()
                .bottom_0()
                .w_full()
                .child(self.frost(POPUP, 0.))
                .occlude()
                .child(self.over_controls.area())
                .child(
                    row()
                        .pl(px(10.))
                        .pr(px(6.))
                        .py(px(6.))
                        .gap(px(4.))
                        .child(
                            column()
                                .flex_1()
                                .min_w_0()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(self.theme.accent)
                                        .truncate()
                                        .child("Up next"),
                                )
                                .child(div().truncate().child(episode.clone())),
                        )
                        .child(
                            self.button(Action::CancelNext, cx)
                                .occlude()
                                .size(px(30.))
                                .child(icon(0xe711, 11., rgb(INK).into())),
                        )
                        .child(
                            self.button(Action::PlayNow, cx)
                                .occlude()
                                .h(px(30.))
                                .px(px(10.))
                                .rounded(px(8.))
                                .bg(self.theme.accent)
                                .text_color(self.theme.accent_ink)
                                .font_weight(FontWeight::SEMIBOLD)
                                .when(layout.width >= 210., |d| d.child("Play now"))
                                .when(layout.width < 210., |d| {
                                    d.child(icon(0xf5b0, 11., self.theme.accent_ink))
                                }),
                        ),
                )
                .when(!self.countdown_paused, |d| d.child(meter));
        }
        let choices = row()
            .gap(px(6.))
            .child(
                self.button(Action::CancelNext, cx)
                    .px(px(9.))
                    .child("Cancel"),
            )
            .child(
                self.button(Action::PlayNow, cx)
                    .px(px(10.))
                    .bg(rgb(INK))
                    .gap(px(7.))
                    .text_color(rgb(0x111216))
                    .child(icon(0xf5b0, 10., rgb(0x111216).into()))
                    .child("Play now"),
            );
        let count = format!("{}s", remaining.ceil() as u32);
        column()
            .w_full()
            .p(px(12.))
            .rounded(px(16.))
            .occlude()
            .child(self.frost(PANEL, 16.))
            .child(self.over_controls.area())
            .gap(px(10.))
            .child(
                row()
                    .gap(px(12.))
                    .when_some(art.clone(), |el, path| {
                        el.child(
                            div()
                                .w(px(96.))
                                .h(px(54.))
                                .flex_none()
                                .rounded(px(8.))
                                .overflow_hidden()
                                .bg(rgb(0x23242e))
                                .child(img(path).size_full().object_fit(ObjectFit::Cover)),
                        )
                    })
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(self.theme.accent)
                                    .child("Up next"),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_color(rgb(MUTED))
                                    .child(episode.clone()),
                            ),
                    ),
            )
            .when(!self.countdown_paused, |d| d.child(meter))
            .child(
                row()
                    .justify_between()
                    .child(div().text_color(rgb(MUTED)).text_size(px(11.5)).child(
                        if self.countdown_paused {
                            "Autoplay paused".into()
                        } else {
                            format!("Playing in {count}")
                        },
                    ))
                    .child(choices),
            )
    }
    fn music_view(&self, layout: Layout, pip: bool) -> Div {
        let music = self.music.as_ref();
        let artist = music
            .map(|m| &m.artist)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.state.artist);
        let album = music
            .map(|m| &m.album)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.state.album);
        let cover = music.and_then(|m| m.cover.clone());
        let size = if pip {
            layout.pip_cover_size()
        } else {
            (layout.height - 370.).clamp(84., 320.)
        };
        column()
            .size_full()
            .justify_center()
            .items_center()
            .bg(rgb(0x0b0b0e))
            .pb(px(if pip { PIP_FOOTER } else { 74. }))
            .child(
                center()
                    .size(px(size))
                    .bg(rgb(0x23242e))
                    .rounded(px(14.))
                    .overflow_hidden()
                    .shadow_lg()
                    .mb(px(if pip { PIP_TITLE_GAP } else { 28. }))
                    .when(cover.is_none(), |el| {
                        el.child(icon(0xe8d6, size * 0.3, rgb(0x6b6d7a).into()))
                    })
                    .when_some(cover, |el, path| {
                        el.child(img(path).size_full().object_fit(ObjectFit::Cover))
                    }),
            )
            .child(
                div()
                    .text_size(px(if pip { 15. } else { 30. }))
                    .line_height(px(if pip { PIP_TITLE_HEIGHT } else { 40. }))
                    .max_w(relative(0.85))
                    .truncate()
                    .font_weight(FontWeight::BOLD)
                    .child(self.title.clone()),
            )
            .when(!pip, |el| {
                el.child(
                    div()
                        .text_size(px(17.))
                        .line_height(px(23.))
                        .mt(px(8.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(self.theme.accent)
                        .max_w(relative(0.85))
                        .truncate()
                        .child(artist.clone()),
                )
                .child(
                    div()
                        .text_size(px(15.))
                        .line_height(px(20.))
                        .mt(px(4.))
                        .text_color(rgb(MUTED))
                        .max_w(relative(0.85))
                        .truncate()
                        .child(album.clone()),
                )
            })
    }
}

fn quiet(text: &str) -> Div {
    div()
        .text_size(px(11.))
        .text_color(rgb(MUTED))
        .px(px(10.))
        .py(px(5.))
        .child(text.to_owned())
}

impl Player {
    fn move_pointer(&mut self, layout: Layout, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let x: f32 = event.position.x.into();
        let y: f32 = event.position.y.into();
        self.show_controls(cx);
        match self.drag {
            Some(Drag::Volume) => self.set_volume(layout.volume(y), cx),
            Some(Drag::Time) => {
                self.scrub = Some(layout.position(x, self.duration_ms()));
                cx.notify();
            }
            None => {}
        }
    }
    fn volume_wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let y: f32 = event.delta.pixel_delta(px(20.)).y.into();
        if y != 0. {
            self.adjust_volume(if y > 0. { 5 } else { -5 }, cx);
        }
        cx.stop_propagation();
    }
    fn finish_drag(&mut self, layout: Layout, event: &gpui::MouseUpEvent, cx: &mut Context<Self>) {
        if let Some(drag) = self.drag.take() {
            match drag {
                Drag::Time => {
                    self.scrub = None;
                    self.user_seek(
                        layout.position(event.position.x.into(), self.duration_ms()),
                        cx,
                    );
                }
                Drag::Volume => {
                    self.set_volume(layout.volume(event.position.y.into()), cx);
                    self.volume_shown = Some(Instant::now());
                }
            }
            cx.notify();
        }
    }
    fn surface_press(
        &mut self,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        self.show_controls(cx);
        if self.menu.is_some() {
            self.close_menu();
            cx.notify();
            return;
        }
        if event.click_count == 2 {
            self.pending_click = None;
            self.activate(Action::Fullscreen, window, cx);
            cx.stop_propagation();
        } else if self.pip == Some(window.window_handle()) {
            crate::window_controls::move_video_window(window)
        } else if self.session.is_some() {
            self.pending_click = Some(Instant::now());
        }
    }
    fn empty(&self, cx: &Context<Self>) -> Div {
        column()
            .size_full()
            .justify_center()
            .items_center()
            .pb(px(56.))
            .bg(rgb(0x0b0b0e))
            .child(
                center()
                    .size(px(76.))
                    .rounded_full()
                    .bg(self.theme.accent.opacity(0.13))
                    .child(icon(0xf5b0, 28., self.theme.accent)),
            )
            .child(
                div()
                    .mt(px(20.))
                    .text_size(px(21.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if self.error.is_some() {
                        "Could not play this file"
                    } else {
                        "Choose a video to play"
                    }),
            )
            .when_some(self.error.clone(), |el, text| {
                el.child(
                    div()
                        .max_w(px(420.))
                        .mt(px(8.))
                        .text_color(rgb(MUTED))
                        .text_size(px(13.))
                        .text_center()
                        .child(text),
                )
            })
            .child(
                row()
                    .mt(px(20.))
                    .gap(px(8.))
                    .child(
                        self.button(Action::Back, cx)
                            .h(px(32.))
                            .px(px(15.))
                            .bg(self.theme.accent)
                            .text_color(self.theme.accent_ink)
                            .child("Browse library"),
                    )
                    .child(
                        self.button(Action::Open, cx)
                            .h(px(32.))
                            .px(px(15.))
                            .bg(rgba(ACTIVE))
                            .child("Open file…"),
                    ),
            )
    }
    fn pip_controls(&self, bottom: f32, cx: &Context<Self>) -> Div {
        center()
            .absolute()
            .inset_0()
            .when(self.countdown.is_none(), |d| {
                d.child(
                    group()
                        .absolute()
                        .bottom(px(bottom))
                        .p(px(2.))
                        .occlude()
                        .child(self.frost(PANEL, 14.))
                        .child(self.over_controls.area())
                        .child(self.segment(Action::Previous, 0xe892, cx))
                        .child(self.play_button(cx))
                        .child(self.segment(Action::Next, 0xe893, cx)),
                )
            })
            .child(
                div()
                    .occlude()
                    .absolute()
                    .top(px(6.))
                    .right(px(6.))
                    .size(px(32.))
                    .rounded_full()
                    .child(self.frost(HEADER, 16.))
                    .child(self.over_controls.area())
                    .child(
                        self.button(Action::Pip, cx)
                            .size_full()
                            .rounded_full()
                            .child(icon(0xe740, 15., rgb(INK).into())),
                    ),
            )
    }
}

impl Render for Player {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pip = self.pip == Some(window.window_handle());
        self.over_controls.clear();
        let target = output_size(window);
        if pip || self.pip.is_none() {
            self.present_frame(window, cx);
        }
        if (pip || self.pip.is_none()) && self.size != target {
            self.size = target;
            if let Some(session) = &self.session {
                session.resize(target.0, target.1);
            }
        }
        if !pip {
            self.fullscreen = window.is_fullscreen();
        }
        let viewport = window.viewport_size();
        let show_controls = self.controls_visible && (!pip || window.is_window_hovered());
        let audio_only = self.music.is_some() || self.state.audio_only;
        let near_end = self.episode_action && !audio_only;
        let mut layout = Layout::new(viewport.width.into(), viewport.height.into(), near_end);
        let centered_transport = pip && !audio_only && self.state.positioned_subtitles;
        // Follow what is actually drawn, including PiP hover, exit and resize.
        if (pip || self.pip.is_none())
            && let Some(session) = &self.session
        {
            let footer_visible =
                (show_controls && !centered_transport) || (pip && self.countdown.is_some());
            let margin = layout.subtitle_margin(pip, footer_visible);
            if self.last_subtitle_margin != Some(margin) {
                session.send(Command::SubtitleMargin(margin));
                self.last_subtitle_margin = Some(margin);
            }
        }
        let show_offer = self.in_room && show_quality_offer(&self.room, pip, self.is_host);
        let show_notices = self.in_room && !self.room.notices.is_empty();
        self.prepare_backdrop(
            viewport,
            show_controls || self.countdown.is_some() || show_notices || show_offer,
        );
        let pills = if self.controls_visible && !pip {
            self.fit_pills(&mut layout, window)
        } else {
            Vec::new()
        };
        let edge = pip
            .then(|| resize_edge(window.mouse_position(), viewport))
            .flatten();
        let mut root = crate::window_controls::fill_surface(div(), window)
            .id("player")
            .track_focus(&self.focus)
            .tab_group()
            .tab_stop(false)
            .relative()
            .overflow_hidden()
            .bg(rgb(0x000000))
            .font_family(BODY_FONT)
            .text_color(rgb(INK))
            .text_size(px(12.))
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, _, cx| {
                if event.keystroke.key == "v" && this.voice_pressed {
                    this.voice_key(false, cx);
                    cx.stop_propagation();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event, _, cx| this.finish_drag(layout, event, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |this, event, _, cx| this.finish_drag(layout, event, cx)),
            )
            .on_scroll(cx.listener(Self::volume_wheel));
        if self.session.is_none() {
            root = root.child(self.empty(cx));
        } else {
            let mut surface = center()
                .absolute()
                .left_0()
                .top_0()
                .size_full()
                .when(pip, |d| pip_resize_area(d, edge))
                .on_mouse_down(MouseButton::Left, cx.listener(Self::surface_press));
            if audio_only {
                surface = surface.child(self.music_view(layout, pip));
            } else if let Some(frame) = &self.frame {
                surface = surface.child(
                    img(frame.clone())
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                );
            } else if !self.state.ready {
                surface = surface.child(div().text_color(rgb(MUTED)).child("Opening…"));
            }
            root = root.child(surface);
        }
        if show_controls {
            if pip {
                root = root
                    .child(self.pip_controls(layout.pip_transport_bottom(centered_transport), cx));
            } else {
                root = root
                    .child(self.header(layout, window, cx))
                    .child(self.dock(pills, layout, window, cx));
                if window.is_fullscreen() {
                    root = root.child(
                        center().absolute().top(px(75.)).w_full().child(
                            div()
                                .child(self.over_controls.area())
                                .px(px(18.))
                                .py(px(9.))
                                .rounded(px(20.))
                                .child(self.frost(POPUP, 20.))
                                .text_size(px(13.))
                                .child("Fullscreen · Esc to exit · Move the mouse for controls"),
                        ),
                    );
                }
                if self.volume_shown.is_some() && self.menu.is_none() {
                    root = root.child(self.volume_slider(layout, cx));
                }
            }
        }
        if show_notices {
            root = root.child(
                column()
                    .absolute()
                    .items_start()
                    .gap(px(5.))
                    .left(px(9.))
                    .max_w(px((layout.width - 18.).max(1.)))
                    .top(px(if self.controls_visible && !pip {
                        54.
                    } else {
                        9.
                    }))
                    .children(
                        self.room
                            .notices
                            .iter()
                            .rev()
                            .take(if pip { 1 } else { 3 })
                            .rev()
                            .map(|notice| {
                                self.header_chip()
                                    .px(px(11.))
                                    .max_w_full()
                                    .child(div().min_w_0().truncate().child(notice.clone()))
                            }),
                    ),
            );
        }
        if pip && self.countdown.is_some() {
            // The countdown covers the bottom edge. Its buttons still take
            // precedence over the resize area, just like the video controls.
            root = root.child(pip_resize_area(self.up_next(layout, true, cx), edge));
        }
        if !pip {
            let offer = self.room.offer.as_ref().filter(|_| show_offer);
            if offer.is_some() || self.countdown.is_some() {
                let width = (layout.width - 16.).clamp(240., 340.);
                let bottom = if self.controls_visible {
                    layout.flyout_bottom()
                } else {
                    layout.dock_bottom()
                };
                root = root.child(
                    column()
                        .absolute()
                        .bottom(px(bottom))
                        .left(px((layout.width - width) / 2.))
                        .w(px(width))
                        .gap(px(8.))
                        .when_some(offer, |d, (target, text)| {
                            d.child(self.quality_card(target, text, cx))
                        })
                        .when(self.countdown.is_some(), |d| {
                            d.child(self.up_next(layout, false, cx))
                        }),
                );
            }
            if let Some(menu) = self.menu {
                root = root.child(self.popup(menu, layout, window, cx));
            } else if let Some(folding) = self.menu_motion.folding(window, self.frost(POPUP, 14.)) {
                root = root.child(folding);
            }
        }
        // Listen above the occluding bars and cards, but let clicks and
        // scrolls through to their usual targets.
        root = root.child(
            div()
                .absolute()
                .inset_0()
                .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                    if pip && edge != resize_edge(event.position, viewport) {
                        cx.notify();
                    }
                    this.move_pointer(layout, event, cx)
                }))
                .on_mouse_exit(cx.listener(|this, _, window, cx| {
                    this.over_controls.clear();
                    this.volume_hovered = None;
                    if this.pip == Some(window.window_handle()) {
                        this.controls_visible = false;
                        cx.notify();
                    }
                })),
        );
        if self.cursor_idle
            && self.session.is_some()
            && self.music.is_none()
            && !self.state.audio_only
            && !self.interacting()
            && window.is_window_hovered()
            && cx.is_cursor_visible()
        {
            root = root.child(self.over_controls.idle_cursor());
        }
        root
    }
}

fn pip_resize_area(area: Div, edge: Option<gpui::ResizeEdge>) -> Div {
    area.when_some(edge, |d, edge| {
        use gpui::{CursorStyle::*, ResizeEdge::*};
        d.cursor(match edge {
            TopLeft | BottomRight => ResizeUpLeftDownRight,
            TopRight | BottomLeft => ResizeUpRightDownLeft,
            Left | Right => ResizeLeftRight,
            Top | Bottom => ResizeUpDown,
        })
    })
    // A quick second grab is still a resize. Handle it before the video's
    // double-click action, using the press position even between frames.
    .capture_any_mouse_down(|event, window, cx| {
        if event.button == MouseButton::Left
            && let Some(edge) = resize_edge(event.position, window.viewport_size())
        {
            crate::window_controls::resize_window(window, edge);
            cx.stop_propagation();
        }
    })
}

fn resize_edge(
    p: gpui::Point<gpui::Pixels>,
    view: gpui::Size<gpui::Pixels>,
) -> Option<gpui::ResizeEdge> {
    use gpui::ResizeEdge::*;
    // Allow a wider diagonal grab without taking away the move area along
    // the rest of the window. Even at minimum width the transport fits between corners.
    let corner = px(16.);
    let edge = px(8.);
    match (p.x, p.y) {
        (x, y) if x < corner && y < corner => Some(TopLeft),
        (x, y) if x >= view.width - corner && y < corner => Some(TopRight),
        (x, y) if x < corner && y >= view.height - corner => Some(BottomLeft),
        (x, y) if x >= view.width - corner && y >= view.height - corner => Some(BottomRight),
        (x, _) if x < edge => Some(Left),
        (_, y) if y < edge => Some(Top),
        (x, _) if x >= view.width - edge => Some(Right),
        (_, y) if y >= view.height - edge => Some(Bottom),
        _ => None,
    }
}

struct ControlHint(gpui::Entity<Player>, Action);
impl Render for ControlHint {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let player = self.0.read(cx);
        let text = if self.1 == Action::Sound
            && let Some(phone) = &player.phone_sound
        {
            format!("The sound is playing on {phone}. Press to hear it here (M)")
        } else {
            player.hint(self.1).unwrap_or_default().to_owned()
        };
        div()
            .rounded(px(7.))
            .child(player.frost(POPUP, 7.))
            .text_color(rgb(INK))
            .text_size(px(12.))
            .px(px(10.))
            .py(px(6.))
            .max_w(px(280.))
            .child(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pip_corners_allow_a_diagonal_grab_inside_the_edge_strips() {
        use gpui::ResizeEdge::*;
        for (w, h) in [(480., 270.), (135., 135.), (271., 481.)] {
            let view = size(px(w), px(h));
            let edge = |x, y| resize_edge(gpui::point(px(x), px(y)), view);
            for (x, y) in [(4., 4.), (11., 11.), (15., 3.), (3., 15.)] {
                assert_eq!(edge(x, h - y), Some(BottomLeft));
                assert_eq!(edge(w - x, h - y), Some(BottomRight));
                assert_eq!(edge(x, y), Some(TopLeft));
                assert_eq!(edge(w - x, y), Some(TopRight));
            }
            assert_eq!(edge(20., h - 4.), Some(Bottom));
            assert_eq!(edge(4., h - 20.), Some(Left));
            assert_eq!(edge(w - 4., h - 20.), Some(Right));
            assert_eq!(edge(20., h - 20.), None);
            assert_eq!(edge(w / 2., h / 2.), None);
        }
    }

    #[test]
    fn pip_subtitles_clear_the_transport_only_while_visible() {
        for height in [135., 180., 270., 540.] {
            let layout = Layout::new(height * 16. / 9., height, false);
            let bottom = layout.subtitle_margin(true, true) as f32 * height / 720.;
            assert!(bottom >= PIP_BOTTOM + GROUP_HEIGHT);
            assert_eq!(layout.subtitle_margin(true, false), 22);
        }
        let main = Layout::new(1280., 720., false);
        assert_eq!(main.subtitle_margin(false, true), 102);
        assert_eq!(main.subtitle_margin(false, false), 22);
    }

    #[test]
    fn pip_transport_clears_positioned_subtitles_without_moving_the_cues() {
        for height in [135., 180., 270., 540.] {
            let layout = Layout::new(height * 16. / 9., height, false);
            for codec in [
                "ass",
                "ssa",
                "hdmv_pgs_subtitle",
                "dvd_subtitle",
                "dvb_subtitle",
            ] {
                let bottom = layout.pip_transport_bottom(native::positioned_subtitle(codec));
                // Keep the bottom quarter free even for cues with fixed coordinates.
                assert!(bottom >= height / 4., "{codec} at {height}");
                assert!(bottom + GROUP_HEIGHT <= height);
            }
            for codec in ["subrip", "srt", "text"] {
                assert_eq!(
                    layout.pip_transport_bottom(native::positioned_subtitle(codec)),
                    PIP_BOTTOM
                );
            }
        }
    }

    #[test]
    fn pip_artwork_and_title_fit_above_the_transport() {
        for height in [135., 180., 270., 540.] {
            let layout = Layout::new(height * 16. / 9., height, false);
            let cover = layout.pip_cover_size();
            assert!(cover > 0.);
            assert!(cover + PIP_TITLE_GAP + PIP_TITLE_HEIGHT <= height - PIP_FOOTER);
        }
    }

    #[test]
    fn only_a_visible_host_offer_needs_frost() {
        let mut room = room::Room::default();
        assert!(!show_quality_offer(&room, false, true));
        room.offer = Some(("720p", "Switch quality?".into()));
        assert!(show_quality_offer(&room, false, true));
        assert!(!show_quality_offer(&room, true, true));
        assert!(!show_quality_offer(&room, false, false));
    }

    #[test]
    fn track_coordinates_are_clamped_at_common_display_scales() {
        for scale in [1., 1.25, 1.5, 1.75] {
            let w = 1920. / scale;
            let h = 1080. / scale;
            let layout = Layout::new(w, h, false);
            assert_eq!(layout.position(0., 2000), 0);
            assert_eq!(layout.position(w * 0.5, 2000), 1000);
            assert_eq!(layout.position(w, 2000), 2000);
            assert_eq!(layout.volume(h), 0);
            assert_eq!(layout.volume(0.), 100);
            assert_eq!(layout.volume(h - VOLUME_BOTTOM - VOLUME_HEIGHT / 2.), 50);
        }
    }
    #[test]
    fn resume_waits_for_a_known_duration_before_filling_the_track() {
        assert_eq!(timeline_fraction(22000, 0), 0.);
        assert_eq!(timeline_fraction(22000, 88000), 0.25);
        assert_eq!(timeline_fraction(90000, 88000), 1.);
    }
    #[test]
    fn elapsed_time_format() {
        assert_eq!(time(-4), "00:00");
        assert_eq!(time(60000), "01:00");
        assert_eq!(time(8_011_000), "2:13:31");
    }
}
