use super::*;
use crate::theme::{BODY_FONT, icon};
use gpui::{
    Div, FontWeight, Hsla, MouseButton, MouseMoveEvent, ObjectFit, ScrollEvent, SharedString,
    Stateful, div, img, linear_color_stop, linear_gradient, relative, rgb, rgba,
};

const INK: u32 = 0xf4f4f7;
const MUTED: u32 = 0xb4b6c2;
const PANEL: u32 = 0x111116d9;
const LINE: u32 = 0xffffff1f;
const DOCK_HEIGHT: f32 = 66.;
const DOCK_BOTTOM: f32 = 16.;
const FLYOUT_BOTTOM: f32 = DOCK_BOTTOM + DOCK_HEIGHT + 8.;
const VOLUME_BOTTOM: f32 = DOCK_BOTTOM + 8. + 1. + 28. + 8.;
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
fn glass() -> Div {
    row()
        .h(px(28.))
        .rounded(px(14.))
        .border_1()
        .border_color(rgba(LINE))
        .bg(linear_gradient(
            180.,
            linear_color_stop(rgba(0xffffff21), 0.),
            linear_color_stop(rgba(0xffffff0a), 1.),
        ))
}
fn header_chip() -> Div {
    row()
        .h(px(28.))
        .rounded(px(14.))
        .border_1()
        .border_color(rgba(LINE))
        .bg(rgba(PANEL))
}
fn fade(angle: f32) -> gpui::Background {
    linear_gradient(
        angle,
        linear_color_stop(rgba(0x0b0b0e99), 0.),
        linear_color_stop(rgba(0x0b0b0e00), 1.),
    )
}
fn time(ms: i64) -> String {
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
    details: bool,
    labels: bool,
    overflow: bool,
    episode_end: bool,
}
impl Layout {
    fn new(w: f32, h: f32, room: bool, episode_end: bool) -> Self {
        let dock_width = (w - 32.).clamp(1., 1010.);
        Self {
            width: w,
            height: h,
            dock_width,
            dock_left: (w - dock_width) * 0.5,
            seek_width: (dock_width - 34. - if episode_end { 129. } else { 0. }).max(1.),
            details: dock_width >= 900. && !room,
            labels: dock_width >= if room { 910. } else { 800. },
            overflow: dock_width < if room { 685. } else { 610. },
            episode_end,
        }
    }
    fn position(self, x: f32, duration: i64) -> i64 {
        let ratio = ((x - self.dock_left - 17.) / self.seek_width).clamp(0., 1.);
        (ratio as f64 * duration.max(0) as f64).round() as i64
    }
    fn volume(self, y: f32) -> u8 {
        let ratio = (self.height - VOLUME_BOTTOM - 14. - y) / (VOLUME_HEIGHT - 28.);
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

impl Player {
    fn button(&self, action: Action, cx: &Context<Self>) -> Stateful<Div> {
        let enabled = self.can(action);
        let hover: Hsla = match action {
            Action::Play | Action::PlayNow => rgb(0xffffff).into(),
            Action::Exit => rgb(0xc42b1c).into(),
            _ => rgba(0xffffff21).into(),
        };
        let pressed: Hsla = if action == Action::Play {
            rgb(0xd9dae2).into()
        } else {
            rgba(0xffffff38).into()
        };
        center()
            .id(SharedString::from(format!("player-{action:?}")))
            .h(px(24.))
            .flex_none()
            .rounded(px(12.))
            .when(!enabled, |el| el.opacity(0.36))
            .when(enabled, |el| {
                el.cursor_pointer()
                    .hover(move |el| el.bg(hover))
                    .active(move |el| el.bg(pressed))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.focus, cx);
                        this.activate(action, window, cx);
                        cx.stop_propagation();
                    }))
            })
    }
    fn segment(&self, action: Action, code: u32, cx: &Context<Self>) -> Stateful<Div> {
        let on = (action == Action::Shuffle && self.shuffle)
            || (action == Action::Repeat && self.repeat != Repeat::Off);
        let play = action == Action::Play;
        let color = if play {
            rgb(0x111216).into()
        } else if on {
            self.theme.accent
        } else {
            rgb(INK).into()
        };
        self.button(action, cx)
            .w(px(if play { 38. } else { 30. }))
            .when(on, |el| el.bg(self.theme.accent.opacity(0.14)))
            .when(play, |el| el.bg(rgb(INK)))
            .child(icon(code, 13., color))
    }

    fn header(
        &self,
        layout: Layout,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let full = window.is_fullscreen();
        let room = self.in_room;
        let title = if self.title.is_empty() {
            "BlackPearl player"
        } else {
            &self.title
        };
        let mut bar = row()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(61.))
            .pb(px(15.))
            .pl(px(9.))
            .gap(px(6.))
            .bg(fade(180.))
            .child(header_chip().flex_none().child(
                self.button(Action::Back, cx).size(px(26.)).child(icon(
                    0xe72b,
                    11.,
                    rgb(INK).into(),
                )),
            ))
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .h(px(46.))
                    .overflow_hidden()
                    .when(!full, |el| {
                        el.on_mouse_down(MouseButton::Left, |event, window, _| {
                            if event.click_count == 2 {
                                window.zoom_window()
                            } else {
                                window.start_window_move()
                            }
                        })
                    })
                    .child(
                        header_chip()
                            .px(px(12.))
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
                            .when(!self.caption.is_empty(), |el| {
                                el.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(rgb(0xa9abb8))
                                        .child(self.caption.clone()),
                                )
                            }),
                    ),
            );
        if layout.width >= if room { 990. } else { 590. } {
            let (color, text): (Hsla, &str) = if !room {
                (rgb(0x6b6d7a).into(), "Local playback")
            } else if !self.state.ready {
                (rgb(0xf4b964).into(), "Buffering…")
            } else {
                (self.theme.success, "Connected")
            };
            bar = bar.child(
                header_chip()
                    .px(px(10.))
                    .gap(px(7.))
                    .text_size(px(11.5))
                    .text_color(rgb(0xd9dae2))
                    .child(div().size(px(7.)).rounded_full().bg(color))
                    .child(text),
            );
        }
        if room && self.is_host && layout.width >= 860. {
            bar = bar.child(
                header_chip().child(
                    self.button(Action::Share, cx)
                        .px(px(10.))
                        .gap(px(6.))
                        .child(icon(0xe716, 11., self.theme.accent))
                        .child(if self.shared_controls {
                            "Everyone can control"
                        } else {
                            "Only you can control"
                        }),
                ),
            );
        }
        bar = bar.child(
            header_chip()
                .flex_none()
                .p(px(1.))
                .when(room, |el| {
                    el.when(self.voice, |el| {
                        el.child(
                            self.segment(Action::Mic, 0xe720, cx)
                                .when(self.mic_muted, |el| el.bg(self.theme.danger.opacity(0.33))),
                        )
                    })
                    .child(
                        self.button(Action::Voice, cx)
                            .gap(px(6.))
                            .px(px(10.))
                            .child(icon(0xe95b, 13., rgb(MUTED).into()))
                            .child("Voice"),
                    )
                    .child(self.segment(Action::Copy, 0xe71b, cx))
                    .child(self.button(Action::Leave, cx).px(px(10.)).child("Leave"))
                })
                .when(!room, |el| {
                    el.child(
                        self.button(Action::Close, cx)
                            .px(px(10.))
                            .child("Close player"),
                    )
                }),
        );
        if !full {
            let mut caption = row().flex_none().h(px(46.));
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
                caption = caption.child(
                    self.button(action, cx)
                        .size(px(46.))
                        .rounded_none()
                        .child(icon(code, 10., rgb(INK).into())),
                );
            }
            bar = bar.child(caption);
        } else {
            bar = bar.pr(px(14.));
        }
        bar.occlude().on_mouse_move(
            cx.listener(move |this, event, _, cx| this.move_pointer(layout, event, cx)),
        )
    }

    fn pill(
        &self,
        action: Action,
        code: u32,
        text: &'static str,
        detail: Option<String>,
        layout: Layout,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let selected = matches!(action,Action::Menu(menu) if self.menu==Some(menu));
        glass()
            .flex_none()
            .when(selected, |el| {
                el.border_color(self.theme.accent.opacity(0.65))
                    .bg(self.theme.accent.opacity(0.18))
            })
            .child(
                self.button(action, cx)
                    .h(px(26.))
                    .px(px(if layout.labels { 11. } else { 8. }))
                    .gap(px(7.))
                    .child(icon(
                        code,
                        13.,
                        if selected {
                            self.theme.accent
                        } else {
                            rgb(MUTED).into()
                        },
                    ))
                    .when(layout.labels && !text.is_empty(), |el| {
                        el.child(text)
                            .when_some(detail.filter(|_| layout.details), |el, s| {
                                el.child(
                                    div()
                                        .max_w(px(64.))
                                        .text_color(rgb(MUTED))
                                        .truncate()
                                        .child(s),
                                )
                            })
                            .child(icon(0xe70e, 8., rgb(MUTED).into()))
                    }),
            )
    }
    fn timeline(&self, layout: Layout, cx: &Context<Self>) -> impl IntoElement + use<> {
        let position = self.scrub.unwrap_or(self.position_ms());
        let fraction = (position as f64 / self.duration_ms().max(1) as f64).clamp(0., 1.) as f32;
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
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                            this.menu = None;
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
                    .bg(rgba(0xffffff40)),
            )
            .child(
                div()
                    .absolute()
                    .left(px(6.))
                    .w(px(filled))
                    .rounded_full()
                    .h(px(9.))
                    .bg(accent.opacity(0.2)),
            )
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
                    .bg(rgb(INK))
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
                    self.button(Action::PlayNow, cx)
                        .w(px(119.))
                        .bg(rgba(LINE))
                        .child(if self.has_next {
                            "Next episode →"
                        } else {
                            "Finish ✓"
                        }),
                )
            })
    }
    fn dock(
        &self,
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
            glass()
                .p(px(1.))
                .child(self.segment(Action::Previous, 0xe892, cx))
                .child(self.segment(
                    Action::Play,
                    if self.intends_playback() {
                        0xf8ae
                    } else {
                        0xf5b0
                    },
                    cx,
                ))
                .child(self.segment(Action::Next, 0xe893, cx))
                .when(width >= 540., |el| {
                    el.child(self.segment(Action::Stop, 0xee95, cx))
                })
                .when(width >= 610., |el| {
                    el.child(self.segment(Action::Shuffle, 0xe8b1, cx))
                })
                .when(width >= 580., |el| {
                    el.child(self.segment(Action::Repeat, loop_icon, cx))
                }),
        );
        if width >= 440. {
            left = left.child(
                glass()
                    .px(px(10.))
                    .text_size(px(11.5))
                    .text_color(rgb(0xd9dae2))
                    .child(format!(
                        "{} / {}",
                        time(self.scrub.unwrap_or(self.position_ms())),
                        time(self.duration_ms())
                    )),
            );
        }
        let selected =
            |choices: &[native::Track]| choices.iter().find(|t| t.selected).map(languages::label);
        let mut pills = center().flex_1().gap(px(6.));
        if !layout.overflow {
            pills = pills
                .child(self.pill(
                    Action::Menu(Menu::Audio),
                    0xe7f6,
                    "Audio",
                    selected(&self.state.audio),
                    layout,
                    cx,
                ))
                .child(self.pill(
                    Action::Menu(Menu::Subtitles),
                    0xe7f0,
                    "Subtitles",
                    selected(&self.state.subtitles).or_else(|| Some("Off".into())),
                    layout,
                    cx,
                ))
                .child(self.pill(
                    Action::Menu(Menu::Queue),
                    0xe8fd,
                    "Queue",
                    (!self.queue_detail.is_empty()).then(|| self.queue_detail.clone()),
                    layout,
                    cx,
                ))
                .when(self.in_room, |el| {
                    el.child(self.pill(
                        Action::Menu(Menu::Participants),
                        0xe716,
                        "Participants",
                        None,
                        layout,
                        cx,
                    ))
                })
                .when(self.in_room && !self.room.choices.is_empty(), |el| {
                    el.child(self.pill(
                        Action::Menu(Menu::Quality),
                        0xe7f4,
                        "Quality",
                        Some(self.room.quality.clone()),
                        layout,
                        cx,
                    ))
                });
        } else {
            pills = pills.child(self.pill(Action::Menu(Menu::More), 0xe712, "", None, layout, cx));
        }
        let volume_icon = if self.phone_sound.is_some() {
            0xe8ea
        } else if self.muted || self.volume == 0 {
            0xe74f
        } else {
            0xe992 + u32::from((self.volume - 1) / 25)
        };
        let volume =
            row()
                .id("volume-group")
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    this.volume_hover(*hovered, cx);
                }))
                .child(self.segment(Action::Sound, volume_icon, cx).when_some(
                    self.phone_sound.clone(),
                    |el, phone| {
                        el.tooltip(move |_, cx| cx.new(|_| PhoneHint(phone.clone())).into())
                    },
                ))
                .when(width >= 500., |el| {
                    el.child(
                        div()
                            .w(px(34.))
                            .text_size(px(10.5))
                            .text_color(rgb(MUTED))
                            .child(if self.phone_sound.is_some() {
                                "Phone".to_owned()
                            } else {
                                format!("{}%", if self.muted { 0 } else { self.volume })
                            }),
                    )
                });
        let output = glass()
            .flex_none()
            .p(px(1.))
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
            .pt(px(40.))
            .pb(px(DOCK_BOTTOM))
            .bg(fade(0.))
            .child(
                column()
                    .occlude()
                    .on_mouse_move(
                        cx.listener(move |this, event, _, cx| this.move_pointer(layout, event, cx)),
                    )
                    .on_scroll(cx.listener(Self::volume_wheel))
                    .w(px(width))
                    .h(px(DOCK_HEIGHT))
                    .bg(rgba(PANEL))
                    .border_1()
                    .border_color(rgba(LINE))
                    .rounded(px(16.))
                    .px(px(10.))
                    .pt(px(2.))
                    .pb(px(8.))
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
    fn volume_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.volume_hovered = hovered;
        self.volume_shown = Some(Instant::now());
        cx.notify();
    }
    fn volume_slider(&self, layout: Layout, cx: &Context<Self>) -> impl IntoElement + use<> {
        let filled =
            (VOLUME_HEIGHT - 28.) * f32::from(if self.muted { 0 } else { self.volume }) / 100.;
        let rail = |height: f32, color: Hsla| {
            div()
                .absolute()
                .bottom(px(13.))
                .w(px(3.))
                .h(px(height))
                .rounded_full()
                .bg(color)
        };
        center()
            .id("volume-slider")
            .absolute()
            .bottom(px(VOLUME_BOTTOM))
            .left(px(layout.volume_left()))
            .w(px(40.))
            .h(px(VOLUME_HEIGHT))
            .bg(rgba(0x17181ff7))
            .rounded(px(20.))
            .border_1()
            .border_color(rgba(LINE))
            .cursor_pointer()
            .occlude()
            .on_mouse_move(
                cx.listener(move |this, event, _, cx| this.move_pointer(layout, event, cx)),
            )
            .on_scroll(cx.listener(Self::volume_wheel))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.volume_hover(*hovered, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                    this.drag = Some(Drag::Volume);
                    this.set_volume(layout.volume(event.position.y.into()), cx);
                    cx.stop_propagation();
                }),
            )
            .child(rail(VOLUME_HEIGHT - 28., rgba(0xffffff40).into()))
            .child(rail(filled, self.theme.accent))
            .child(
                div()
                    .absolute()
                    .bottom(px(7.5 + filled))
                    .size(px(11.))
                    .rounded_full()
                    .bg(rgb(INK)),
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
            .when(selected, |el| el.bg(self.theme.accent.opacity(0.13)))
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
    fn popup(&self, menu: Menu, layout: Layout, cx: &Context<Self>) -> impl IntoElement + use<> {
        let width = (if menu == Menu::Queue { 360. } else { 300. } as f32).min(layout.width - 24.);
        let origin = match menu {
            Menu::Audio => 0.45,
            Menu::Subtitles => 0.58,
            Menu::Queue => 0.69,
            Menu::Participants => 0.74,
            Menu::Quality => 0.8,
            Menu::More => 0.57,
        };
        let left = (layout.dock_left + layout.dock_width * origin - width / 2.)
            .clamp(10., (layout.width - width - 10.).max(10.));
        let mut list = column()
            .id("player-choices")
            .max_h(px((layout.height - 230.).clamp(72., 320.)))
            .overflow_y_scroll();
        let mut tail = column().w_full().flex_none();
        let title = match menu {
            Menu::Audio => {
                for track in &self.state.audio {
                    list = list.child(self.menu_row(
                        Action::Audio(track.id),
                        languages::label(track),
                        None,
                        track.selected,
                        cx,
                    ));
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
                    !self.state.subtitles.iter().any(|t| t.selected),
                    cx,
                ));
                for track in &self.state.subtitles {
                    if self.in_room && track.external.is_some() {
                        continue;
                    }
                    list = list.child(self.menu_row(
                        Action::Subtitle(track.id),
                        languages::label(track),
                        None,
                        track.selected,
                        cx,
                    ));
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
                    .border_t_1()
                    .border_color(rgba(LINE))
                    .pt(px(5.))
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
                if self.queue_rows.is_empty() {
                    list = list.child(quiet("Queue is empty."));
                }
                for (index, (name, _)) in self.queue_rows.iter().enumerate() {
                    list = list.child(self.menu_row(
                        Action::PlayIndex(index),
                        name.clone(),
                        None,
                        self.queue_current == Some(index),
                        cx,
                    ));
                }
                tail = tail.child(self.menu_row(
                    Action::Queue,
                    "Manage queues".into(),
                    Some(0xe8fd),
                    false,
                    cx,
                ));
                if self.queue_mode {
                    "Queue"
                } else if self.queue_rows.is_empty() {
                    "Off"
                } else {
                    "Episodes"
                }
            }
            Menu::Participants => {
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
                    .child(
                        self.menu_row(
                            Action::Voice,
                            if self.voice {
                                "Leave voice"
                            } else {
                                "Join voice"
                            }
                            .into(),
                            Some(0xe95b),
                            false,
                            cx,
                        ),
                    )
                    .when(self.voice, |el| {
                        el.child(
                            self.menu_row(
                                Action::Mic,
                                if self.mic_muted {
                                    "Unmute microphone"
                                } else {
                                    "Mute microphone"
                                }
                                .into(),
                                Some(0xe720),
                                false,
                                cx,
                            ),
                        )
                    })
                    .child(self.menu_row(
                        Action::Participants,
                        "Room & chat".into(),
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
                "Stream quality"
            }
            Menu::More => {
                for (action, name, code) in [
                    (Action::Menu(Menu::Audio), "Audio", 0xe7f6),
                    (Action::Menu(Menu::Subtitles), "Subtitles", 0xe7f0),
                    (Action::Menu(Menu::Queue), "Queue", 0xe8fd),
                    (Action::Menu(Menu::Participants), "Participants", 0xe716),
                    (Action::Menu(Menu::Quality), "Stream quality", 0xe7f4),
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
                    if (action == Action::Menu(Menu::Participants) && !self.in_room)
                        || (action == Action::Menu(Menu::Quality)
                            && (!self.in_room || self.room.choices.is_empty()))
                        || (action == Action::Stop && layout.dock_width >= 540.)
                        || (action == Action::Shuffle && layout.dock_width >= 610.)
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
        column()
            .absolute()
            .bottom(px(FLYOUT_BOTTOM))
            .left(px(left))
            .w(px(width))
            .rounded(px(14.))
            .shadow_lg()
            .border_1()
            .border_color(rgba(LINE))
            .p(px(8.))
            .bg(rgba(0x17181ff7))
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .px(px(10.))
                    .py(px(6.))
                    .text_color(rgb(MUTED))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(list)
            .child(tail)
    }
    fn up_next(&self, layout: Layout, pip: bool, cx: &Context<Self>) -> Div {
        let (Some(start), Some((title, episode, art))) = (self.countdown, self.next.as_ref())
        else {
            return div();
        };
        let elapsed = self
            .countdown_paused
            .unwrap_or_else(Instant::now)
            .saturating_duration_since(start);
        let remaining = COUNTDOWN.saturating_sub(elapsed).as_secs_f32();
        let width = if pip { layout.width } else { 340. };
        let bottom = if pip { 0. } else { FLYOUT_BOTTOM };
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
                    .child(if pip { "Play" } else { "Play now" }),
            );
        let count = format!("{} s", remaining.ceil() as u32);
        if pip {
            return column()
                .absolute()
                .bottom_0()
                .w_full()
                .bg(rgba(0x17181ff2))
                .occlude()
                .child(
                    row()
                        .p(px(6.))
                        .gap(px(6.))
                        .child(div().flex_1().truncate().child(episode.clone()))
                        .child(count)
                        .child(choices),
                )
                .child(meter);
        }
        column()
            .absolute()
            .bottom(px(bottom))
            .left(px((layout.width - width) / 2.))
            .w(px(width))
            .p(px(11.))
            .bg(rgba(PANEL))
            .border_1()
            .border_color(rgba(LINE))
            .rounded(px(16.))
            .occlude()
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
                                    .text_color(rgb(0xa9abb8))
                                    .child(episode.clone()),
                            ),
                    ),
            )
            .child(meter)
            .child(
                row()
                    .justify_between()
                    .child(div().text_color(rgb(0xa9abb8)).text_size(px(11.5)).child(
                        if self.countdown_paused.is_some() {
                            "Paused".into()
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
            layout.height * 0.65
        } else {
            (layout.height - 370.).clamp(84., 320.)
        };
        column()
            .size_full()
            .justify_center()
            .items_center()
            .bg(rgb(0x0b0b0e))
            .pb(px(if pip { 0. } else { 74. }))
            .child(
                center()
                    .size(px(size))
                    .bg(rgb(0x23242e))
                    .rounded(px(14.))
                    .overflow_hidden()
                    .shadow_lg()
                    .mb(px(if pip { 6. } else { 28. }))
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
                    .max_w(relative(0.85))
                    .truncate()
                    .font_weight(FontWeight::BOLD)
                    .child(self.title.clone()),
            )
            .when(!pip, |el| {
                el.child(
                    div()
                        .text_size(px(17.))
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
                        .mt(px(4.))
                        .text_color(rgb(0xa9abb8))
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
        self.over_controls = self.pip.is_none()
            && (y < 61.
                || (y >= layout.height - DOCK_HEIGHT - DOCK_BOTTOM
                    && x >= layout.dock_left
                    && x <= layout.dock_left + layout.dock_width));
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
        if self.menu.take().is_some() {
            cx.notify();
            return;
        }
        if event.click_count == 2 {
            self.pending_click = None;
            self.activate(Action::Fullscreen, window, cx);
        } else if self.pip == Some(window.window_handle()) {
            let edge = resize_edge(event.position, window.viewport_size());
            if let Some(edge) = edge {
                window.start_window_resize(edge)
            } else {
                window.start_window_move()
            }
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
                        .text_color(rgb(0xa9abb8))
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
                            .bg(rgba(LINE))
                            .child("Open file…"),
                    ),
            )
    }
    fn pip_controls(&self, cx: &Context<Self>) -> Div {
        center()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(rgba(0x00000066))
            .child(
                self.button(Action::Play, cx)
                    .occlude()
                    .size(px(52.))
                    .rounded_full()
                    .bg(rgb(INK))
                    .child(icon(
                        if self.intends_playback() {
                            0xf8ae
                        } else {
                            0xf5b0
                        },
                        21.,
                        rgb(0x111216).into(),
                    )),
            )
            .child(
                self.button(Action::Pip, cx)
                    .occlude()
                    .absolute()
                    .top(px(6.))
                    .right(px(6.))
                    .size(px(32.))
                    .child(icon(0xe740, 15., rgb(INK).into())),
            )
    }
}

impl Render for Player {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pip = self.pip == Some(window.window_handle());
        let target = output_size(window);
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
        if (pip || self.pip.is_none()) && self.viewport_height != f32::from(viewport.height) {
            self.viewport_height = viewport.height.into();
            self.sync_subtitle_margin();
        }
        let near_end = self.episode_action
            && self.music.is_none()
            && !self.state.audio_only
            && self.countdown.is_none();
        let mut layout = Layout::new(
            viewport.width.into(),
            viewport.height.into(),
            self.in_room,
            near_end,
        );
        if self.in_room && !self.room.choices.is_empty() && layout.dock_width < 1000. {
            layout.labels = false;
        }
        let mut root = div()
            .id("player")
            .track_focus(&self.focus)
            .relative()
            .size_full()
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
            .on_mouse_move(
                cx.listener(move |this, event, _, cx| this.move_pointer(layout, event, cx)),
            )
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
                .on_mouse_down(MouseButton::Left, cx.listener(Self::surface_press));
            if self.music.is_some() || self.state.audio_only {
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
        if self.controls_visible {
            if pip {
                root = root.child(self.pip_controls(cx));
            } else {
                root = root
                    .child(self.header(layout, window, cx))
                    .child(self.dock(layout, window, cx));
                if window.is_fullscreen() {
                    root = root.child(
                        center().absolute().top(px(75.)).w_full().child(
                            div()
                                .px(px(18.))
                                .py(px(9.))
                                .rounded(px(20.))
                                .bg(rgba(0x17181fd9))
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
        if self.countdown.is_some() {
            root = root.child(self.up_next(layout, pip, cx));
        }
        if !pip && let Some(menu) = self.menu {
            root = root.child(self.popup(menu, layout, cx));
        }
        root
    }
}

fn resize_edge(
    p: gpui::Point<gpui::Pixels>,
    view: gpui::Size<gpui::Pixels>,
) -> Option<gpui::ResizeEdge> {
    use gpui::ResizeEdge::*;
    match (
        p.x < px(6.),
        p.y < px(6.),
        p.x > view.width - px(6.),
        p.y > view.height - px(6.),
    ) {
        (true, true, _, _) => Some(TopLeft),
        (_, true, true, _) => Some(TopRight),
        (true, _, _, true) => Some(BottomLeft),
        (_, _, true, true) => Some(BottomRight),
        (true, _, _, _) => Some(Left),
        (_, true, _, _) => Some(Top),
        (_, _, true, _) => Some(Right),
        (_, _, _, true) => Some(Bottom),
        _ => None,
    }
}

struct PhoneHint(String);
impl Render for PhoneHint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .rounded(px(7.))
            .bg(rgb(0x17181f))
            .text_color(rgb(INK))
            .text_size(px(12.))
            .px(px(10.))
            .py(px(6.))
            .max_w(px(280.))
            .child(format!(
                "The sound is playing on {}. Press to hear it here (M)",
                self.0
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn track_coordinates_are_clamped_at_common_display_scales() {
        for scale in [1., 1.25, 1.5, 1.75] {
            let w = 1920. / scale;
            let h = 1080. / scale;
            let layout = Layout::new(w, h, false, false);
            assert_eq!(layout.position(0., 2000), 0);
            assert_eq!(layout.position(w * 0.5, 2000), 1000);
            assert_eq!(layout.position(w, 2000), 2000);
            assert_eq!(layout.volume(h), 0);
            assert_eq!(layout.volume(0.), 100);
            assert_eq!(layout.volume(h - VOLUME_BOTTOM - VOLUME_HEIGHT / 2.), 50);
        }
    }
    #[test]
    fn elapsed_time_format() {
        assert_eq!(time(-4), "00:00");
        assert_eq!(time(60000), "01:00");
        assert_eq!(time(8_011_000), "2:13:31");
    }
}
