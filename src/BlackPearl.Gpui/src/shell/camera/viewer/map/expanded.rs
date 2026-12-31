//! The photo stays mounted behind the map, including its zoom and Info scroll.
use super::*;
use tiles::{SIDE, Tile, ZOOM, project, world};

const MIN_ZOOM: f64 = 3.;
const MAX_ZOOM: f64 = 19.;
const HEADER: f32 = 54.;
const FOOTER: f32 = 36.;
// About ten MiB of decoded pixels, enough to retain a neighbouring level.
const KEEP_TILES: usize = 40;

#[derive(Clone, Copy)]
struct View {
    // The displayed zoom is continuous. Only the tile requests use whole levels.
    zoom: f64,
    center: (f64, f64),
}

impl View {
    fn new(location: Location) -> Self {
        Self {
            zoom: ZOOM.into(),
            center: project(location, ZOOM.into()),
        }
    }

    // World coordinates need more precision than GPUI's display pixels at
    // street zoom. Keep the pin and the tiles in the same coordinate system.
    fn constrain(&mut self, height: i64) {
        let side = world(self.zoom);
        let half = height as f64 / 2.;
        self.center.0 = self.center.0.rem_euclid(side);
        self.center.1 = self.center.1.clamp(half, side - half);
    }

    fn pan(&mut self, dx: f64, dy: f64, height: i64) {
        self.center.0 -= dx;
        self.center.1 -= dy;
        self.constrain(height);
    }

    fn zoom_by(&mut self, steps: f64, (dx, dy): (f64, f64), height: i64) {
        let zoom = (self.zoom + steps).clamp(MIN_ZOOM, MAX_ZOOM);
        let factor = world(zoom) / world(self.zoom);
        // Keep the point under the gesture or wheel fixed.
        self.center = (
            (self.center.0 + dx) * factor - dx,
            (self.center.1 + dy) * factor - dy,
        );
        self.zoom = zoom;
        self.constrain(height);
    }

    fn pin(&self, location: Location) -> (f64, f64) {
        let (x, y) = project(location, self.zoom);
        let side = world(self.zoom);
        let dx = (x - self.center.0 + side / 2.).rem_euclid(side) - side / 2.;
        (dx, y - self.center.1)
    }

    fn level(&self) -> u8 {
        self.zoom.round() as u8
    }

    fn visible(&self, corner: (f64, f64), width: i64, height: i64) -> Vec<Tile> {
        // Convert the viewport to source pixels, rounding outwards so that
        // even a fraction of a visible tile is included.
        let level = self.level();
        let ratio = world(level.into()) / world(self.zoom);
        let left = (corner.0 * ratio).floor() as i64;
        let top = (corner.1 * ratio).floor() as i64;
        let right = ((corner.0 + width as f64) * ratio).ceil() as i64;
        let bottom = ((corner.1 + height as f64) * ratio).ceil() as i64;
        let height = bottom.min(SIDE << level) - top;
        let width = right - left;
        let mut tiles: Vec<_> = tiles::visible((left, top), width, height, level).collect();
        tiles.sort_by_key(|&(_, x, y)| {
            (2 * x + SIDE - width).pow(2) + (2 * y + SIDE - height).pow(2)
        });
        tiles.into_iter().map(|(key, _, _)| key).collect()
    }

    // Both current and cached neighbouring levels follow the pinch. Use
    // the nearest copy across the date line, just like the pin.
    fn scaled_tile(&self, key: Tile, corner: (f64, f64)) -> (f64, f64, f64) {
        let world = world(self.zoom);
        let size = world / (1u32 << key.zoom) as f64;
        let x = key.x as f64 * size - corner.0;
        let x = (x + world / 2.).rem_euclid(world) - world / 2.;
        (x, key.y as f64 * size - corner.1, size)
    }
}

#[derive(Default)]
struct Pinch {
    initial: Option<View>,
    scale: f64,
}

impl Pinch {
    fn apply(&mut self, view: &mut View, e: &PinchEvent, anchor: (f64, f64), height: i64) {
        if e.phase == TouchPhase::Cancelled {
            if let Some(initial) = self.initial.take() {
                *view = initial;
            }
            return;
        }
        if e.phase == TouchPhase::Started || self.initial.is_none() {
            self.initial = Some(*view);
            self.scale = 1.;
        }
        // GPUI 0.3 on X11 and Wayland subtracts consecutive absolute
        // scales. Windows Direct Manipulation reports their ratio minus one.
        let delta = f64::from(e.delta);
        if cfg!(target_os = "linux") {
            self.scale += delta;
        } else {
            self.scale *= 1. + delta;
        }
        if self.scale.is_finite()
            && self.scale > 0.
            && delta != 0.
            && let Some(initial) = self.initial
        {
            let target = initial.zoom + self.scale.log2();
            view.zoom_by(target - view.zoom, anchor, height);
        }
        if e.phase == TouchPhase::Ended {
            self.initial = None;
        }
    }
}

fn anchor(position: Point<Pixels>, w: &Window) -> (f64, f64) {
    let offset = position - w.viewport_size().center();
    (
        f32::from(offset.x) as f64,
        f32::from(offset.y + px((FOOTER - HEADER) / 2.)) as f64,
    )
}

pub(in crate::shell::camera::viewer) struct Expanded {
    owner: WeakEntity<Map>,
    location: Location,
    root: PathBuf,
    focus: FocusHandle,
    view: View,
    drag: Option<Point<Pixels>>,
    scroll: f32,
    pinch: Pinch,
    frames: LinkedHashMap<Tile, Preview>,
    pending: HashSet<Tile>,
}

impl Expanded {
    pub(super) fn new(
        owner: WeakEntity<Map>,
        location: Location,
        root: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release(|map, cx| {
            for frame in map.frames.drain().filter_map(|(_, frame)| frame) {
                cx.drop_image(frame, None);
            }
        })
        .detach();
        let focus = cx.focus_handle();
        w.focus(&focus, cx);
        Self {
            owner,
            location,
            root,
            focus,
            view: View::new(location),
            drag: None,
            scroll: 0.,
            pinch: Pinch::default(),
            frames: LinkedHashMap::new(),
            pending: HashSet::new(),
        }
    }

    fn close(&self, w: &mut Window, cx: &mut Context<Self>) {
        let _ = self.owner.update(cx, |map, cx| map.collapse(w, cx));
    }

    fn dimensions(w: &Window) -> (i64, i64) {
        let size = w.viewport_size();
        let width = (f32::from(size.width) - 64.).clamp(1., 768.);
        let height = (f32::from(size.height) - HEADER - FOOTER - 64.).clamp(1., 512.);
        (width as i64, height as i64)
    }

    fn recenter(&mut self, cx: &mut Context<Self>) {
        self.view.center = project(self.location, self.view.zoom);
        cx.notify();
    }

    pub(in crate::shell::camera::viewer) fn key(
        &mut self,
        key: &Keystroke,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (_, height) = Self::dimensions(w);
        match key.key.as_str() {
            "escape" | "i" => self.close(w, cx),
            "left" if key.modifiers.alt => self.close(w, cx),
            "left" => self.view.pan(96., 0., height),
            "right" => self.view.pan(-96., 0., height),
            "up" => self.view.pan(0., 96., height),
            "down" => self.view.pan(0., -96., height),
            "+" | "=" => self.view.zoom_by(1., (0., 0.), height),
            "-" => self.view.zoom_by(-1., (0., 0.), height),
            "0" => self.recenter(cx),
            "tab" => {
                if key.modifiers.shift {
                    w.focus_prev(cx);
                } else {
                    w.focus_next(cx);
                }
                if !self.focus.contains_focused(w, cx) {
                    w.focus(&self.focus, cx);
                }
            }
            "space" | "1" => {}
            "f" | "f11" => w.toggle_fullscreen(),
            _ => return false,
        }
        cx.notify();
        true
    }

    // Submit at most two visible tiles at a time. On completion re-evaluate
    // the current viewport instead of draining an old queue after a long drag.
    fn request(&mut self, key: Tile, cx: &mut Context<Self>) {
        self.pending.insert(key);
        let root = self.root.clone();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let frame = executor
                .spawn(async move {
                    let pixels = tiles::fetch(&root, key)?;
                    Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
                })
                .await;
            let _ = this.update(cx, |map, cx| {
                map.pending.remove(&key);
                map.frames.insert(key, frame);
                if map.frames.len() > KEEP_TILES
                    && let Some((_, Some(old))) = map.frames.pop_front()
                {
                    cx.drop_image(old, None);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn surface(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let (width, height) = Self::dimensions(w);
        self.view.constrain(height);
        let corner = (
            self.view.center.0 - width as f64 / 2.,
            self.view.center.1 - height as f64 / 2.,
        );
        let visible = self.view.visible(corner, width, height);
        self.frames
            .retain(|key, frame| frame.is_some() || visible.contains(key));
        let surface = div()
            .relative()
            .overflow_hidden()
            .flex_none()
            .w(px(width as f32))
            .h(px(height as f32))
            .bg(rgb(0x303934))
            .cursor(if self.drag.is_some() {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|map, e: &MouseDownEvent, _, cx| {
                    map.drag = Some(e.position);
                    cx.notify();
                }),
            )
            // GPUI suppresses hover after a keystroke until the next mouse
            // move. A pinch can start without moving the pointer, so test
            // the gesture position directly while the modal owns input.
            .capture_pinch(cx.listener(move |map, e: &PinchEvent, w, cx| {
                cx.stop_propagation();
                let offset = anchor(e.position, w);
                if (offset.0.abs() * 2. > width as f64 || offset.1.abs() * 2. > height as f64)
                    && (map.pinch.initial.is_none() || e.phase == TouchPhase::Started)
                {
                    map.pinch = Pinch::default();
                    return;
                }
                map.scroll = 0.;
                map.pinch.apply(&mut map.view, e, offset, height);
                cx.notify();
            }))
            .on_scroll(cx.listener(move |map, e: &ScrollEvent, w, cx| {
                cx.stop_propagation();
                let delta = match e.delta {
                    ScrollDelta::Lines(d) => d.y,
                    ScrollDelta::Pixels(d) => f32::from(d.y) / 80.,
                };
                if map.scroll * delta < 0. {
                    map.scroll = 0.;
                }
                map.scroll += delta.clamp(-1., 1.);
                if map.scroll.abs() >= 1. {
                    map.view
                        .zoom_by(map.scroll.signum().into(), anchor(e.position, w), height);
                    map.scroll = 0.;
                    cx.notify();
                }
            }));
        let view = self.view;
        let mut images = Vec::new();
        let mut draw = |key, frame: &Arc<RenderImage>| {
            let (x, y, side) = view.scaled_tile(key, corner);
            if x < width as f64 && y < height as f64 && x + side > 0. && y + side > 0. {
                images.push((frame.clone(), x, y, side));
            }
        };
        if visible
            .iter()
            .any(|key| !matches!(self.frames.get(key), Some(Some(_))))
        {
            // Draw cached coverage first, then replace it tile by tile.
            for distance in [2, 1] {
                for (&key, frame) in &self.frames {
                    if key.zoom.abs_diff(self.view.level()) == distance
                        && let Some(frame) = frame
                    {
                        draw(key, frame);
                    }
                }
            }
        }
        for key in visible {
            if let Some(frame) = self.frames.to_back(&key) {
                if let Some(frame) = frame {
                    draw(key, frame);
                }
            } else if self.pending.len() < 2 && !self.pending.contains(&key) {
                self.request(key, cx);
            }
        }
        // Paint adjoining edges from the same canvas origin. Rounding each
        // tile's position and width separately leaves seams during a pinch.
        let surface = surface.child(
            canvas(
                |_, _, _| (),
                move |area, _, window, _| {
                    let at = |x: f64, y: f64| area.origin + point(px(x as f32), px(y as f32));
                    for (frame, x, y, side) in images {
                        let bounds = Bounds::from_corners(at(x, y), at(x + side, y + side));
                        // The extra texel around each tile is only for filtering.
                        let image = bounds.dilate(px(side as f32 / SIDE as f32));
                        let _ =
                            window.paint_image(bounds, image, Default::default(), frame, 0, false);
                    }
                },
            )
            .absolute()
            .inset_0(),
        );
        let (dx, dy) = self.view.pin(self.location);
        surface.child(
            marker()
                .absolute()
                .left(px(width as f32 / 2. - 9. + dx as f32))
                .top(px(height as f32 / 2. - 9. + dy as f32)),
        )
    }
}

impl Render for Expanded {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::new("", false);
        let (width, height) = Self::dimensions(w);
        let surface = self.surface(w, cx);
        let zoom_button = |id: &'static str, code, tip, step: i8| {
            let available = if step > 0 {
                self.view.zoom < MAX_ZOOM
            } else {
                self.view.zoom > MIN_ZOOM
            };
            button(id, t)
                .size(px(34.))
                .px_0()
                .child(icon(code, 14., if available { t.ink } else { t.muted }))
                .tooltip(hint(tip, t))
                .on_click(cx.listener(move |map, _, _, cx| {
                    map.view.zoom_by(step.into(), (0., 0.), height);
                    cx.notify();
                }))
        };
        let Location { lat, lon } = self.location;
        let toolbar = div()
            .flex()
            .items_center()
            .flex_none()
            .h(px(HEADER))
            .px(px(12.))
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("{lat:.6}, {lon:.6}")),
            )
            .child(zoom_button("map-out", 0xe921, "Zoom out (−)", -1))
            .child(zoom_button("map-in", 0xe710, "Zoom in (+)", 1))
            .child(
                button("map-center", t)
                    .child("Center pin")
                    .tooltip(hint("Return to the recorded location (0)", t))
                    .on_click(cx.listener(|map, _, _, cx| map.recenter(cx))),
            )
            .child(website(self.location, t))
            .child(
                button("map-close", t)
                    .size(px(34.))
                    .px_0()
                    .child(icon(0xe711, 14., t.ink))
                    .tooltip(hint("Close map (Esc)", t))
                    .on_click(cx.listener(|map, _, w, cx| map.close(w, cx))),
            );
        let footer = div()
            .flex()
            .items_center()
            .flex_none()
            .h(px(FOOTER))
            .px(px(10.))
            .text_color(t.muted)
            .text_size(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .when(!self.pending.is_empty(), |d| d.child("Loading map…"))
                    .when(
                        self.pending.is_empty() && self.frames.values().any(Option::is_none),
                        |d| {
                            d.child(
                                button("map-retry", t)
                                    .h(px(24.))
                                    .px(px(8.))
                                    .text_color(t.ink)
                                    .child(icon(0xe72c, 12., t.ink))
                                    .child("Retry missing tiles")
                                    .on_click(cx.listener(|map, _, w, cx| {
                                        w.focus(&map.focus, cx);
                                        map.frames.retain(|_, image| image.is_some());
                                        cx.notify();
                                    })),
                            )
                        },
                    ),
            )
            .child(credit(t));
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(black().opacity(0.65))
            .flex()
            .items_center()
            .justify_center()
            .track_focus(&self.focus)
            .tab_group()
            .tab_stop(false)
            .child(
                div()
                    .on_mouse_down_out(cx.listener(|map, e: &MouseDownEvent, w, cx| {
                        if e.button == MouseButton::Left {
                            cx.stop_propagation();
                            map.close(w, cx);
                        }
                    }))
                    .w(px(width as f32))
                    .flex()
                    .flex_col()
                    .rounded(px(14.))
                    .bg(t.surface)
                    .shadow_lg()
                    .child(toolbar)
                    .child(surface)
                    .child(footer),
            )
            .on_mouse_move(cx.listener(move |map, e: &MouseMoveEvent, _, cx| {
                if let Some(previous) = map.drag.take() {
                    if e.dragging() {
                        let delta = e.position - previous;
                        map.view
                            .pan(f32::from(delta.x) as f64, f32::from(delta.y) as f64, height);
                        map.drag = Some(e.position);
                    }
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::end_drag))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::end_drag))
    }
}

impl Expanded {
    fn end_drag(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Location, MAX_ZOOM, MIN_ZOOM, Pinch, PinchEvent, Tile, TouchPhase, View, ZOOM, world,
    };

    const HERE: Location = Location {
        lat: 51.50073,
        lon: -0.12463,
    };

    #[test]
    fn pinch_is_continuous_anchored_and_cancellable_across_tile_levels() {
        use TouchPhase::*;
        let mut view = View::new(HERE);
        let mut gesture = Pinch::default();
        let mut send = |view: &mut View, phase, delta| {
            let event = PinchEvent {
                phase,
                delta,
                ..Default::default()
            };
            gesture.apply(view, &event, (-240., 96.), 512);
        };
        let check = |view: View, x: f64, y: f64| {
            let (dx, dy) = view.pin(HERE);
            assert!((dx - x).abs() < 0.001 && (dy - y).abs() < 0.001);
        };
        send(&mut view, Started, 0.);
        send(&mut view, Moved, 0.125);
        check(view, 30., -12.);
        send(
            &mut view,
            Moved,
            if cfg!(target_os = "linux") {
                0.125
            } else {
                1. / 9.
            },
        );
        send(&mut view, Ended, 0.);
        check(view, 60., -24.);
        assert_eq!(view.level(), ZOOM);
        let saved = view;
        send(&mut view, Started, 0.);
        send(&mut view, Moved, 0.5);
        check(view, 210., -84.);
        assert_eq!(view.level(), ZOOM + 1);
        send(&mut view, Cancelled, 0.);
        assert_eq!(view.zoom, saved.zoom);
        assert_eq!(view.center, saved.center);
        send(&mut view, Started, 0.);
        send(&mut view, Moved, -0.5);
        send(&mut view, Ended, 0.);
        check(view, -90., 36.);
        assert_eq!(view.level(), ZOOM - 1);
    }

    #[test]
    fn fractional_tiles_cover_the_viewport_across_the_date_line() {
        let mut view = View::new(Location { lat: 0., lon: 180. });
        for zoom in [3.01, 3.5, 14.499, 14.501, 18.95] {
            view.zoom_by(zoom - view.zoom, (0., 0.), 512);
            view.pan(0., 1e10, 512);
            let corner = (view.center.0 - 384., view.center.1 - 256.);
            let visible = view.visible(corner, 768, 512);
            for x in [0., 383.99, 384., 767.99] {
                for y in [0., 255.99, 511.99] {
                    assert!(visible.iter().any(|&key| {
                        let (left, top, size) = view.scaled_tile(key, corner);
                        (left..left + size).contains(&x) && (top..top + size).contains(&y)
                    }));
                }
            }
        }
    }

    #[test]
    fn drag_moves_the_pin_and_zoom_stays_anchored_to_the_pointer() {
        let mut view = View::new(HERE);
        view.pan(110., -56., 512);
        assert_eq!(view.pin(HERE), (110., -56.));
        view.zoom_by(1., (110., -56.), 512);
        assert_eq!(view.pin(HERE), (110., -56.));
        view.zoom_by(-1., (0., 0.), 512);
        assert_eq!(view.pin(HERE), (55., -28.));
    }

    #[test]
    fn panning_wraps_the_pin_and_cached_tiles_together_and_stops_at_the_poles() {
        let point = Location {
            lat: 0.,
            lon: -180.,
        };
        let mut view = View::new(point);
        view.pan(25., 0., 512);
        assert_eq!(view.pin(point), (25., 0.));
        let corner = (view.center.0 - 384., view.center.1 - 256.);
        let tile = Tile {
            zoom: ZOOM - 1,
            x: 0,
            y: 1 << (ZOOM - 2),
        };
        assert_eq!(view.scaled_tile(tile, corner), (409., 256., 512.));
        view.zoom_by(-30., (0., 0.), 512);
        assert_eq!(view.zoom, MIN_ZOOM);
        view.pan(0., 1e9, 512);
        assert_eq!(view.center.1, 256.);
        view.zoom_by(30., (0., 0.), 512);
        assert_eq!(view.zoom, MAX_ZOOM);
        view.pan(0., -1e9, 512);
        assert_eq!(view.center.1, world(MAX_ZOOM) - 256.);
    }
}
