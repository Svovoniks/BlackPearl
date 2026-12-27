//! Overlay a tracked scroller with a sibling canvas in the same relative parent.
//! Prepaint runs after the scroller has measured and clamped its offset, even on
//! the first frame and when a uniform list changes length.
use crate::theme::Theme;
use gpui::{
    Bounds, DispatchPhase, ElementId, HitboxBehavior, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, ScrollEvent, ScrollHandle, Styled, TouchDragEvent,
    TouchPhase, canvas, fill, point, px, size,
};
use std::{cell::Cell, rc::Rc};

// WPF's standard ScrollViewer enforces the system minimum width. Its rendered
// grip is 11 DIP with a 3 DIP margin. The sidebar explicitly opts out of that
// minimum, and SlimScrollViewer uses a separate floating template.
pub const WIDTH: f32 = 17.;
#[derive(Clone, Copy)]
enum Style {
    Standard,
    Rail,
    Slim,
}

pub fn vertical<I: Into<ElementId>>(
    id: I,
    handle: &ScrollHandle,
    theme: Theme,
) -> impl IntoElement + use<I> {
    bar(id.into(), handle.clone(), theme, Style::Standard)
}

pub fn rail<I: Into<ElementId>>(
    id: I,
    handle: &ScrollHandle,
    theme: Theme,
) -> impl IntoElement + use<I> {
    bar(id.into(), handle.clone(), theme, Style::Rail)
}

pub fn slim<I: Into<ElementId>>(
    id: I,
    handle: &ScrollHandle,
    theme: Theme,
) -> impl IntoElement + use<I> {
    bar(id.into(), handle.clone(), theme, Style::Slim)
}

#[derive(Clone, Copy)]
struct Track {
    viewport: Pixels,
    max: Pixels,
    travel: Pixels,
    thumb: Pixels,
    start: Pixels,
}

impl Track {
    fn new(height: Pixels, viewport: Pixels, max: Pixels, offset: Pixels) -> Option<Self> {
        if max <= px(0.) || viewport <= px(0.) || height <= px(8.) {
            return None;
        }
        let thumb = (height * (viewport / (viewport + max))).max(px(8.));
        let travel = height - thumb;
        let start = travel * (-offset / max).clamp(0., 1.);
        Some(Self {
            viewport,
            max,
            travel,
            thumb,
            start,
        })
    }

    fn contains(&self, y: Pixels) -> bool {
        y >= self.start && y < self.start + self.thumb
    }

    fn page(&self, y: Pixels, offset: Pixels) -> Pixels {
        let delta = if y < self.start {
            self.viewport
        } else {
            -self.viewport
        };
        (offset + delta).clamp(-self.max, px(0.))
    }

    fn drag(&self, y: Pixels, fraction: f32) -> Pixels {
        -self.max * ((y - self.thumb * fraction) / self.travel).clamp(0., 1.)
    }
}

fn bar(id: ElementId, handle: ScrollHandle, theme: Theme, style: Style) -> impl IntoElement {
    let width = match style {
        Style::Standard => WIDTH,
        Style::Rail => 12.,
        Style::Slim => 10.,
    };
    canvas(
        move |bounds, window, _| {
            let track = Track::new(
                bounds.size.height,
                handle.bounds().size.height,
                handle.max_offset().y,
                handle.offset().y,
            )?;
            // Keep the grabbed fraction across a resize, including a change in thumb length.
            let grab = window.with_global_id(id, |id, window| {
                window.with_element_state(id, |state: Option<Rc<Cell<Option<f32>>>>, _| {
                    let state = state.unwrap_or_default();
                    (state.clone(), state)
                })
            });
            let hit = window.insert_hitbox(bounds, HitboxBehavior::BlockMouse);
            Some((track, handle, grab, hit))
        },
        move |bounds, state, window, _| {
            let Some((track, handle, grab, hit)) = state else {
                return;
            };
            let top = bounds.top();
            let hovered = hit.is_hovered(window) && track.contains(window.mouse_position().y - top);
            let active = grab.get().is_some();
            let (inset, grip, color) = match style {
                Style::Slim => (
                    2.,
                    if hovered || active { 6. } else { 4. },
                    theme.muted.opacity(if active {
                        0.9
                    } else if hovered {
                        0.75
                    } else {
                        0.4
                    }),
                ),
                _ => (
                    3.,
                    width - 6.,
                    if hovered || active {
                        theme.muted
                    } else {
                        theme.line
                    },
                ),
            };
            let grip_bounds = Bounds::new(
                point(
                    bounds.left() + (bounds.size.width - px(grip)) * 0.5,
                    top + track.start + px(inset),
                ),
                size(px(grip), track.thumb - px(2. * inset)),
            );
            window.paint_quad(
                fill(window.pixel_snap_bounds(grip_bounds), color).corner_radii(px(3.)),
            );

            let view = window.current_view();
            let id = hit.id;
            let pressed = grab.clone();
            let target = handle.clone();
            window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || e.button != MouseButton::Left
                    || !id.is_hovered(window)
                {
                    return;
                }
                let y = e.position.y - top;
                if track.contains(y) {
                    pressed.set(Some((y - track.start) / track.thumb));
                } else {
                    let mut pos = target.offset();
                    pos.y = track.page(y, pos.y);
                    target.set_offset(pos);
                }
                cx.notify(view);
                cx.stop_propagation();
                window.prevent_default();
            });
            let moving = grab.clone();
            let target = handle.clone();
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let y = e.position.y - top;
                if let Some(fraction) = moving.get() {
                    if e.dragging() {
                        target.set_offset(point(target.offset().x, track.drag(y, fraction)));
                        cx.stop_propagation();
                    } else {
                        moving.set(None);
                    }
                    cx.notify(view);
                } else if hovered != (id.is_hovered(window) && track.contains(y)) {
                    cx.notify(view);
                }
            });
            let released = grab.clone();
            window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture
                    && e.button == MouseButton::Left
                    && released.take().is_some()
                {
                    cx.notify(view);
                    cx.stop_propagation();
                }
            });

            // Claim direct touches only on the thumb. GPUI handles taps and
            // momentum elsewhere, dispatching the same events as a wheel.
            let target = handle.clone();
            window.on_mouse_event(move |e: &TouchDragEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let y = e.position.y - top;
                match e.phase {
                    TouchPhase::Started
                        if hit.is_hovered_at(e.start_position, window) && track.contains(y) =>
                    {
                        grab.set(Some((y - track.start) / track.thumb));
                        window.prevent_default();
                    }
                    TouchPhase::Moved if let Some(fraction) = grab.get() => {
                        target.set_offset(point(target.offset().x, track.drag(y, fraction)));
                    }
                    TouchPhase::Ended | TouchPhase::Cancelled if grab.take().is_some() => {}
                    _ => return,
                }
                cx.notify(view);
                cx.stop_propagation();
            });
            // The floating bar can extend beyond the content's own hitbox.
            let line = window.line_height();
            window.on_mouse_event(move |e: &ScrollEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble && id.should_handle_scroll(window) {
                    let delta = e.delta.pixel_delta(line);
                    let mut pos = handle.offset();
                    let dy = if delta.y == px(0.) { delta.x } else { delta.y };
                    pos.y = (pos.y + dy).clamp(-track.max, px(0.));
                    handle.set_offset(pos);
                    cx.notify(view);
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .top_0()
    .bottom_0()
    .right_0()
    .w(px(width))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_thumb_or_hitbox_for_empty_or_fitting_views() {
        assert!(Track::new(px(0.), px(0.), px(40.), px(0.)).is_none());
        assert!(Track::new(px(500.), px(500.), px(0.), px(-240.)).is_none());
    }

    #[test]
    fn proportional_thumb_pages_and_clamps_in_both_directions() {
        let track = Track::new(px(600.), px(600.), px(600.), px(-300.)).unwrap();
        assert_eq!(track.thumb, px(300.));
        assert!(track.contains(px(150.)));
        assert!(track.contains(px(449.)));
        assert!(!track.contains(px(450.)));
        assert_eq!(track.page(px(100.), px(-300.)), px(0.));
        assert_eq!(track.page(px(500.), px(-300.)), px(-600.));
        let long = Track::new(px(200.), px(200.), px(800.), px(-400.)).unwrap();
        assert_eq!(long.page(px(20.), px(-400.)), px(-200.));
        assert_eq!(long.page(px(170.), px(-400.)), px(-600.));
    }

    #[test]
    fn drag_keeps_grab_point_and_reaches_both_ends_after_resize() {
        for (height, max) in [(500., 1500.), (250., 1750.), (80., 100_000.)] {
            let track = Track::new(px(height), px(height), px(max), px(-max / 2.)).unwrap();
            assert!(track.thumb >= px(8.));
            let grab = 0.75;
            let initial = track.start + track.thumb * grab;
            assert_eq!(track.drag(initial, grab), px(-max / 2.));
            assert_eq!(track.drag(px(-10.), grab), px(0.));
            assert_eq!(track.drag(px(height + 10.), grab), px(-max));
        }
    }
}
