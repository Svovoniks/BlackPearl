//! Settings selectors follow BlackPearl.Desktop's ThreadBar. The canvas is
//! attached to the measured word, so the light follows font and wrap changes.
use super::*;
use gpui::{Hsla, RenderImage, canvas, fill, linear_color_stop, linear_gradient};
use std::{cell::OnceCell, sync::Arc};
use std::{cell::RefCell, f32::consts::PI, rc::Rc, time::Instant};

pub(super) type Lights = OnceCell<Arc<RenderImage>>;

// ThreadBar in App.xaml uses a vertical gradient clipped by a radial opacity
// mask. GPUI supports two-stop linear gradients, so cache the masked glow at
// several intensities and one halo, shared by all selectors in this theme.
const STEPS: usize = 12;
const HALO: usize = STEPS + 1;
fn light_mask(accent: Hsla) -> Arc<RenderImage> {
    let a = accent.to_rgb();
    let v = rgb(0x9a7ae6);
    let mut frames = Vec::new();
    for frame in 0..=HALO {
        frames.push(image::Frame::new(image::RgbaImage::from_fn(
            160,
            40,
            |x, y| {
                let x = ((x as f32 + 0.5) / 160. - 0.5).abs();
                let y = 1. - (y as f32 + 0.5) / 40.;
                let (mix, alpha) = if frame == HALO {
                    let fade = ((0.5 - x) / 0.2).min(1.);
                    (0., 0.45 * fade * (1. - (2. * y - 1.).abs()))
                } else {
                    let radius = (x / 0.55).hypot(y);
                    let mask = ((1. - radius) / 0.55).clamp(0., 1.);
                    let alpha = if y < 0.5 {
                        1. - 1.2 * y
                    } else {
                        0.8 * (1. - y)
                    };
                    (
                        (2. * y).min(1.),
                        0.55 * alpha * mask * frame as f32 / STEPS as f32,
                    )
                };
                let channel = |a: f32, b: f32| ((a + (b - a) * mix) * 255.).round() as u8;
                // GPUI's image atlas uses BGRA.
                image::Rgba([
                    channel(a.b, v.b),
                    channel(a.g, v.g),
                    channel(a.r, v.r),
                    (alpha * 255.).round() as u8,
                ])
            },
        )));
    }
    Arc::new(RenderImage::new(frames))
}

#[derive(Default)]
pub(super) struct ThreadBar(Rc<RefCell<Option<Glide>>>);

#[derive(Clone, Copy, PartialEq)]
struct Light {
    x: f32,
    y: f32,
    width: f32,
}
impl Light {
    fn between(self, to: Self, progress: f32) -> (Self, f32) {
        let phase = progress * PI;
        let travelled = (1. - phase.cos()) / 2.;
        let speed = phase.sin().max(0.);
        let lerp = |a: f32, b: f32| a + (b - a) * travelled;
        let width = lerp(self.width, to.width);
        let bead = 12_f32.min(self.width).min(to.width);
        (
            Self {
                x: lerp(self.x, to.x),
                y: lerp(self.y, to.y),
                width: width - (width - bead) * speed,
            },
            1. - speed,
        )
    }

    fn paint(
        self,
        rise: f32,
        glow: f32,
        accent: Hsla,
        lights: &Arc<RenderImage>,
        window: &mut Window,
    ) {
        let violet = Hsla::from(rgb(0x9a7ae6));
        let left = self.x - self.width * 0.5;
        let gradient = |angle, a, b| {
            linear_gradient(angle, linear_color_stop(a, 0.), linear_color_stop(b, 1.))
        };
        let rect = |x, y, w, h| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let frame = (glow * STEPS as f32).round() as usize;
        for (area, index) in [
            (rect(left, self.y - rise, self.width, rise), frame),
            (rect(left, self.y - 5., self.width, 10.), HALO),
        ] {
            let _ =
                window.paint_image(area, area, Default::default(), lights.clone(), index, false);
        }
        let edge = self.width * 0.14;
        for (x, w, a, b) in [
            (left, edge, accent.opacity(0.), accent),
            (left + edge, self.width - 2. * edge, accent, violet),
            (left + self.width - edge, edge, violet, violet.opacity(0.)),
        ] {
            window.paint_quad(fill(rect(x, self.y - 1., w, 2.), gradient(90., a, b)));
        }
    }
}

struct Glide {
    id: ElementId,
    start: Option<Instant>,
    from: Light,
    to: Light,
}
impl Glide {
    fn current(&self, now: Instant) -> (Light, f32, bool) {
        if let Some(start) = self.start {
            let progress = now.duration_since(start).as_secs_f32() / 0.28;
            if progress < 1. {
                let (light, glow) = self.from.between(self.to, progress);
                return (light, glow, true);
            }
        }
        (self.to, 1., false)
    }
}

impl ThreadBar {
    pub fn light(
        &self,
        id: ElementId,
        big: bool,
        accent: Hsla,
        lights: &Lights,
    ) -> impl IntoElement + use<> {
        let state = self.0.clone();
        let lights = lights.get_or_init(|| light_mask(accent)).clone();
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let now = Instant::now();
                let target = Light {
                    x: bounds.center().x.into(),
                    y: f32::from(bounds.bottom()).round() - 0.5,
                    width: f32::from(bounds.size.width) + 14.,
                };
                let mut state = state.borrow_mut();
                let glide = state.get_or_insert_with(|| Glide {
                    id: id.clone(),
                    start: None,
                    from: target,
                    to: target,
                });
                if glide.id != id {
                    glide.from = glide.current(now).0;
                    glide.start = Some(now);
                    glide.id = id;
                } else if glide.to != target {
                    // Relayout and scrolling should move a selected word and its light together.
                    glide.start = None;
                }
                glide.to = target;
                let (light, glow, moving) = glide.current(now);
                light.paint(if big { 24. } else { 16. }, glow, accent, &lights, window);
                if moving {
                    window.request_animation_frame();
                }
            },
        )
        .absolute()
        .inset_0()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn thread_contracts_to_a_bead_across_wrapped_rows() {
        let from = Light {
            x: 100.,
            y: 35.,
            width: 80.,
        };
        let to = Light {
            x: 400.,
            y: 81.,
            width: 190.,
        };
        let (middle, glow) = from.between(to, 0.5);
        assert!((middle.x - 250.).abs() < 0.001 && (middle.y - 58.).abs() < 0.001);
        assert_eq!(middle.width, 12.);
        assert_eq!(glow, 0.);
        assert_eq!(from.between(to, 1.).0.width, 190.);
    }
}
