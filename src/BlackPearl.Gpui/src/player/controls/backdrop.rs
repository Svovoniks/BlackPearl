//! GPUI has no backdrop filter. Share one small, blurred copy of the displayed
//! video across the visible panels and sample each panel at its window position.
use super::*;
use gpui::{Corners, ImageId, Pixels, Size, canvas, fill};
use image::{DynamicImage, Frame, Rgba, RgbaImage};

const BLUR: f32 = 16.;
const STEP: f32 = 8.;

pub(crate) struct Backdrop {
    source: ImageId,
    viewport: Size<Pixels>,
    bounds: Bounds<Pixels>,
    image: Arc<RenderImage>,
}

fn blur(frame: &RenderImage, bounds: Bounds<Pixels>) -> Option<Arc<RenderImage>> {
    let source = frame.size(0).map(u32::from);
    let bytes = frame.as_bytes(0)?;
    if source.width == 0 || source.height == 0 {
        return None;
    }
    // Sample the opaque BGRA buffer directly. No full-size image copy or
    // colour conversion. Cap the work even on an ultrawide or 4K monitor.
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let step = STEP.max(width / 320.).max(height / 180.);
    let w = (width / step).ceil().max(1.) as u32;
    let h = (height / step).ceil().max(1.) as u32;
    let small = RgbaImage::from_fn(w, h, |x, y| {
        let sx = (2 * x + 1) * source.width / (2 * w);
        let sy = (2 * y + 1) * source.height / (2 * h);
        let i = ((sy * source.width + sx) * 4) as usize;
        Rgba([bytes[i], bytes[i + 1], bytes[i + 2], 255])
    });
    let blurred = DynamicImage::ImageRgba8(small)
        .blur(BLUR / step)
        .into_rgba8();
    Some(Arc::new(RenderImage::new([Frame::new(blurred)])))
}

impl Player {
    pub(super) fn prepare_backdrop(&mut self, viewport: Size<Pixels>, visible: bool) {
        let Some(frame) = self.frame.as_deref().filter(|_| {
            visible && self.session.is_some() && self.music.is_none() && !self.state.audio_only
        }) else {
            self.backdrop = None;
            return;
        };
        if self
            .backdrop
            .as_ref()
            .is_some_and(|b| b.source == frame.id && b.viewport == viewport)
        {
            return;
        }
        let bounds =
            ObjectFit::Contain.get_bounds(Bounds::new(Default::default(), viewport), frame.size(0));
        self.backdrop = blur(frame, bounds).map(|image| Backdrop {
            source: frame.id,
            viewport,
            bounds,
            image,
        });
    }

    pub(super) fn frost(&self, tint: u32, radius: f32) -> impl IntoElement + Styled + use<> {
        let backdrop = self.backdrop.as_ref().map(|b| (b.bounds, b.image.clone()));
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let corners = Corners::all(px(radius));
                if let Some((video, image)) = backdrop {
                    let _ = window.paint_image(bounds, video, corners, image, 0, false);
                }
                window.paint_quad(fill(bounds, rgba(tint)).corner_radii(corners));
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
    fn frost_blends_across_edges_and_keeps_video_channel_order() {
        let frame = RenderImage::new([Frame::new(RgbaImage::from_fn(160, 80, |x, _| {
            if x < 80 {
                Rgba([255, 0, 0, 255])
            } else {
                Rgba([0, 0, 255, 255])
            }
        }))]);
        let bounds = Bounds::new(Default::default(), size(px(160.), px(80.)));
        let image = blur(&frame, bounds).unwrap();
        assert_eq!(image.size(0).map(u32::from), size(20, 10));
        let pixels = image.as_bytes(0).unwrap();
        assert_eq!(&pixels[..4], &[255, 0, 0, 255]);
        assert_eq!(&pixels[76..80], &[0, 0, 255, 255]);
        assert!(pixels[36] > pixels[38] && pixels[38] > 64);
        assert!(pixels[42] > pixels[40] && pixels[40] > 64);
    }
}
