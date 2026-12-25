//! WPF CardContextMenu and SelectionMenuItems. Lay out the open submenu
//! against its parent row so keyboard navigation does not move the root.
use super::*;

type Entries = Vec<(String, bool, Choice)>;
const ROW: f32 = 33.;
const SEPARATOR: f32 = 9.;
const PAD: f32 = 4.;

impl Menu {
    pub(super) fn parent_card(self) -> Option<usize> {
        match self {
            Self::Numbering(i) | Self::Versions(i) | Self::AddQueue(i) => Some(i),
            _ => None,
        }
    }
}

fn divider(index: usize, choice: &Choice, label: &str) -> bool {
    if index == 0 {
        return false;
    }
    match choice {
        Choice::SelectAll | Choice::Append(None) => true,
        Choice::Action(BrowseEvent::Remove(_)) => !label.ends_with('…'),
        Choice::Edit(None, _) | Choice::Disabled => label == "Lock metadata",
        _ => false,
    }
}

struct Panel {
    menu: Menu,
    rows: Entries,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    active: usize,
}

impl Panel {
    fn new(menu: Menu, rows: Entries, active: usize, window: &Window) -> Self {
        let minimum: f32 = if menu.parent_card().is_some() {
            180.
        } else {
            200.
        };
        let width = rows
            .iter()
            .map(|(label, _, choice)| {
                let arrow = if matches!(choice, Choice::Submenu(_)) {
                    26.
                } else {
                    0.
                };
                let line = window.text_system().shape_line(
                    label.clone().into(),
                    px(13.),
                    &[gpui::TextRun {
                        len: label.len(),
                        font: window.text_style().font(),
                        color: gpui::white(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    }],
                    None,
                );
                f32::from(line.width).ceil() + 32. + arrow
            })
            .fold(minimum, f32::max)
            .min(f32::from(window.viewport_size().width) * 0.5 - 12.);
        let mut panel = Self {
            menu,
            rows,
            x: 0.,
            y: 0.,
            width,
            height: 0.,
            active,
        };
        panel.height = (panel.row_y(panel.rows.len()) + PAD)
            .min(f32::from(window.viewport_size().height) - 16.);
        panel
    }
    fn row_y(&self, n: usize) -> f32 {
        PAD + ROW * n as f32
            + SEPARATOR
                * self
                    .rows
                    .iter()
                    .enumerate()
                    .take(n + 1)
                    .filter(|(i, (label, _, c))| divider(*i, c, label))
                    .count() as f32
    }
    fn place(&mut self, x: f32, y: f32, viewport: gpui::Size<Pixels>) {
        self.x = x.min(f32::from(viewport.width) - self.width - 8.).max(8.);
        self.y = y.min(f32::from(viewport.height) - self.height - 8.).max(8.);
    }
    fn bounds(&self) -> gpui::Bounds<Pixels> {
        gpui::Bounds::new(
            point(px(self.x), px(self.y)),
            gpui::size(px(self.width), px(self.height)),
        )
    }
}

impl Browse {
    pub(super) fn card_popup(
        &self,
        menu: Menu,
        point: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let root = menu.parent_card().map(Menu::Card).unwrap_or(menu);
        let rows = self.choices(root, cx);
        let parent = rows
            .iter()
            .position(|(_, _, choice)| matches!(choice,Choice::Submenu(m) if *m==menu));
        let mut main = Panel::new(root, rows, parent.unwrap_or(self.menu_index), window);
        let viewport = window.viewport_size();
        // ContextMenu offsets (-8, -6) and popup shadow margins (16, 10).
        let y = if matches!(root, Menu::Selection | Menu::AddSelected) {
            f32::from(point.y) - main.height - 28.
        } else {
            f32::from(point.y) + 4.
        };
        main.place(f32::from(point.x) + 8., y, viewport);
        let sub = parent.map(|index| {
            let mut submenu = Panel::new(menu, self.choices(menu, cx), self.menu_index, window);
            let x = if main.x + main.width + submenu.width + 8. > f32::from(viewport.width) {
                main.x - submenu.width
            } else {
                main.x + main.width
            };
            submenu.place(x, main.y + main.row_y(index) - PAD, viewport);
            submenu
        });
        let bounds = main.bounds();
        div()
            .child(self.card_panel(main, sub.as_ref().map(Panel::bounds), point, cx))
            .when_some(sub, |el, sub| {
                el.child(self.card_panel(sub, Some(bounds), point, cx))
            })
            .into_any_element()
    }

    fn card_panel(
        &self,
        panel: Panel,
        other: Option<gpui::Bounds<Pixels>>,
        origin: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let menu = panel.menu;
        let is_child = menu.parent_card().is_some();
        let active = panel.active;
        let highlight =
            self.menu_highlight || self.menu.is_some_and(|(current, _)| current != menu);
        let scrolling = panel.row_y(panel.rows.len()) + PAD > panel.height;
        let bounds = panel.bounds();
        let list = col()
            .id(if is_child {
                "catalog-submenu"
            } else {
                "catalog-menu"
            })
            .when(scrolling, |s| {
                s.overflow_y_scroll().track_scroll(&self.menu_scroll)
            })
            .children(
                panel
                    .rows
                    .into_iter()
                    .enumerate()
                    .map(|(i, (label, _, choice))| {
                        let disabled = matches!(choice, Choice::Disabled);
                        let submenu = if let Choice::Submenu(m) = &choice {
                            Some(*m)
                        } else {
                            None
                        };
                        let separator = divider(i, &choice, &label);
                        let button = row()
                            .id((
                                if is_child {
                                    "submenu-item"
                                } else {
                                    "catalog-item"
                                },
                                i,
                            ))
                            .h(px(ROW))
                            .flex_none()
                            .px(px(12.))
                            .rounded(px(10.))
                            .when(disabled, |s| s.opacity(0.45))
                            .when(!disabled, |s| {
                                s.cursor_pointer()
                                    .when(highlight && i == active, |s| s.bg(t.hover))
                            })
                            .child(text(label, 13., t.ink).truncate().flex_1())
                            .when(submenu.is_some(), |s| s.child(icon(0xe76c, 10., t.muted)))
                            .on_hover(cx.listener(move |this, inside: &bool, window, cx| {
                                if !inside {
                                    return;
                                }
                                let Some((current, _)) = this.menu else {
                                    return;
                                };
                                if let Some(child) = submenu {
                                    if current != child {
                                        this.show_menu(child, origin, window, cx);
                                        this.menu_highlight = false;
                                    }
                                } else if current != menu
                                    || this.menu_index != i
                                    || !this.menu_highlight
                                {
                                    this.menu = Some((menu, origin));
                                    this.menu_index = i;
                                    this.menu_highlight = true;
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.choose(choice.clone(), window, cx);
                            }));
                        col()
                            .flex_none()
                            .when(separator, |s| {
                                s.child(div().h(px(1.)).my(px(4.)).mx(px(8.)).bg(t.line))
                            })
                            .child(button)
                    }),
            );
        let frame = col()
            .id(if is_child {
                "catalog-submenu-frame"
            } else {
                "catalog-menu-frame"
            })
            .occlude()
            .bg(t.elevated)
            .rounded(px(14.))
            .p(px(PAD))
            .shadow(t.slab())
            .w(bounds.size.width)
            .h(bounds.size.height)
            .on_mouse_down_out(cx.listener(
                move |this, event: &gpui::MouseDownEvent, window, cx| {
                    if !other.is_some_and(|rect| rect.contains(&event.position)) {
                        crate::input::dismiss_context_click(event, window, cx);
                        this.menu = None;
                        cx.notify();
                    }
                },
            ))
            .child(list);
        deferred(anchored().position(bounds.origin).child(frame)).into_any_element()
    }
}
