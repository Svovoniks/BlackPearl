use super::*;

pub(super) struct Pill {
    menu: Menu,
    icon: u32,
    text: String,
    detail: String,
}

impl Pill {
    fn track(menu: Menu, icon: u32, tracks: &[native::Track], fallback: &str) -> Self {
        let (text, detail) = tracks
            .iter()
            .find(|t| t.selected)
            .map(languages::parts)
            .unwrap_or_else(|| (fallback.into(), String::new()));
        Self {
            menu,
            icon,
            text,
            detail,
        }
    }

    fn width(&self, layout: Layout, window: &Window) -> f32 {
        // Padding, icon, two gaps, chevron, and the shaped label.
        let mut width = 22.
            + 13.
            + 14.
            + 8.
            + text_width(window, &self.text, FontWeight::SEMIBOLD).min(layout.label_limit());
        if layout.dock_width >= 900. && !self.detail.is_empty() {
            width += 7. + text_width(window, &self.detail, FontWeight::NORMAL).min(96.);
        }
        width
    }
}

fn text_width(window: &Window, text: &str, font_weight: FontWeight) -> f32 {
    let style = gpui::TextStyle {
        font_family: BODY_FONT.into(),
        font_weight,
        ..Default::default()
    };
    let text = text.replace(['\r', '\n'], " ");
    f32::from(
        window
            .text_system()
            .layout_line(text.clone(), px(11.5), &[style.to_run(text.len())], None)
            .width,
    )
    .ceil()
}

impl Layout {
    fn label_limit(self) -> f32 {
        if self.dock_width >= 640. { 130. } else { 72. }
    }
}

// Shuffle gives up its place first, and the remaining pills fold from the
// right. Reserve the ellipsis whenever a button or pill moves to its menu.
fn fit(available: f32, widths: &[f32], allow_shuffle: bool) -> (usize, bool) {
    let mut remaining = available;
    let mut visible = 0;
    for &width in widths {
        let gap = if visible > 0 { 6. } else { 0. };
        if remaining < width + gap + 46. {
            break;
        }
        remaining -= width + gap;
        visible += 1;
    }
    if allow_shuffle
        && widths.iter().sum::<f32>() + (widths.len().saturating_sub(1) as f32) * 6. + 30.
            <= available
    {
        (widths.len(), true)
    } else {
        (visible, false)
    }
}

impl Player {
    fn pill_choices(&self) -> Vec<Pill> {
        let mut pills = vec![
            Pill::track(Menu::Audio, 0xe7f6, &self.state.audio, "Audio"),
            if self.in_room
                && let Some(name) = self.room.active_name()
            {
                Pill {
                    menu: Menu::Subtitles,
                    icon: 0xe7f0,
                    text: name.into(),
                    detail: String::new(),
                }
            } else {
                Pill::track(
                    Menu::Subtitles,
                    0xe7f0,
                    &self.state.subtitles,
                    if self.has_subtitles() {
                        "Off"
                    } else {
                        "Subtitles"
                    },
                )
            },
            Pill {
                menu: Menu::Queue,
                icon: if self.queue.queue_mode() || self.queue.data.series.is_none() {
                    0xe8fd
                } else {
                    0xe7f4
                },
                text: self.queue.title().into(),
                detail: self.queue.detail(),
            },
        ];
        if self.in_room {
            pills.push(Pill {
                menu: Menu::Participants,
                icon: 0xe716,
                text: "Participants".into(),
                detail: self.members.len().to_string(),
            });
            if !self.room.choices.is_empty() {
                pills.push(Pill {
                    menu: Menu::Quality,
                    icon: 0xe7f4,
                    text: "Quality".into(),
                    detail: if self.room.quality == "original" {
                        "Original".into()
                    } else {
                        self.room.quality.clone()
                    },
                });
            }
        }
        pills
    }

    pub(super) fn dock_time(&self) -> String {
        format!(
            "{} / {}",
            time(self.scrub.unwrap_or(self.position_ms())),
            time(self.duration_ms())
        )
    }

    pub(super) fn fit_pills(&mut self, layout: &mut Layout, window: &Window) -> Vec<Pill> {
        let width = layout.dock_width;
        let mut left = 102.; // previous, play, next
        if width >= 540. {
            left += 30.;
        }
        if width >= 580. {
            left += 30.;
        }
        if width >= 440. {
            left += 28. + text_width(window, &self.dock_time(), FontWeight::NORMAL);
        }
        let right = layout.output_width;
        let mut pills = self.pill_choices();
        let widths = pills
            .iter()
            .map(|p| p.width(*layout, window))
            .collect::<Vec<_>>();
        let (visible, shuffle) = fit(width - left - right - 22. - 20., &widths, width >= 610.);
        layout.shuffle = shuffle;
        self.menu_motion.visible_pills = visible;
        pills.truncate(visible);
        if !shuffle {
            pills.push(Pill {
                menu: Menu::More,
                icon: 0xe712,
                text: String::new(),
                detail: String::new(),
            });
        } else if self.menu == Some(Menu::More) {
            self.close_menu();
        }
        pills
    }

    pub(super) fn folded_rows(&self, cx: &Context<Self>) -> Vec<Stateful<Div>> {
        self.pill_choices()
            .into_iter()
            .skip(self.menu_motion.visible_pills)
            .map(|pill| {
                self.menu_row(
                    Action::Menu(pill.menu),
                    pill.text,
                    Some(pill.icon),
                    false,
                    cx,
                )
                .when(!self.can(Action::Menu(pill.menu)), |d| d.opacity(0.45))
                .when(!pill.detail.is_empty(), |d| {
                    d.child(
                        div()
                            .max_w(px(96.))
                            .truncate()
                            .text_color(rgb(MUTED))
                            .child(pill.detail),
                    )
                })
                .child(icon(0xe70e, 8., rgb(MUTED).into()))
            })
            .collect()
    }

    pub(super) fn pill(&self, pill: Pill, layout: Layout, cx: &Context<Self>) -> Div {
        let menu = pill.menu;
        let more = menu == Menu::More;
        let selected = self.menu == Some(menu)
            || (more && self.menu.is_some_and(|m| self.menu_motion.folded(m)));
        let anchor = self.menu_motion.anchors[menu as usize].clone();
        group()
            .on_children_prepainted(move |children, window, _| {
                let bounds = children.first().copied();
                if anchor.replace(bounds) != bounds && selected {
                    window.request_animation_frame();
                }
            })
            .flex_none()
            .when(!self.can(Action::Menu(menu)), |d| d.opacity(0.45))
            .child(
                self.button(Action::Menu(menu), cx)
                    .h(px(28.))
                    .rounded(px(14.))
                    .when(selected, |el| el.bg(rgba(ACTIVE)))
                    .px(px(if more { 13. } else { 11. }))
                    .gap(px(7.))
                    .text_size(px(11.5))
                    .child(icon(
                        pill.icon,
                        if more { 14. } else { 13. },
                        if selected {
                            self.theme.accent
                        } else {
                            rgb(MUTED).into()
                        },
                    ))
                    .when(!more, |el| {
                        el.child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .max_w(px(layout.label_limit()))
                                .truncate()
                                .child(pill.text),
                        )
                        .when(layout.dock_width >= 900. && !pill.detail.is_empty(), |el| {
                            el.child(
                                div()
                                    .max_w(px(96.))
                                    .text_color(rgb(MUTED))
                                    .truncate()
                                    .child(pill.detail),
                            )
                        })
                        .child(icon(
                            if selected { 0xe70d } else { 0xe70e },
                            8.,
                            rgb(MUTED).into(),
                        ))
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folded_controls_leave_room_for_more_and_keep_leading_choices() {
        let pills = [96., 80., 124.];
        assert_eq!(fit(342., &pills, true), (3, true));
        assert_eq!(fit(341., &pills, true), (2, false));
        assert_eq!(fit(225., &pills, true), (1, false));
        assert_eq!(fit(130., &pills, false), (0, false));
        assert_eq!(fit(360., &pills, false), (3, false));
    }
}
