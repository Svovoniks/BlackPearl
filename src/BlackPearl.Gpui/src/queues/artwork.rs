use super::*;
use image::{DynamicImage, Frame, Rgba, RgbaImage, imageops::FilterType};
use std::{cell::RefCell, collections::VecDeque};

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
pub(super) enum Shape {
    Still,
    Cover,
    Left,
    Right,
    Backdrop,
}

#[derive(Clone, Hash, Eq, PartialEq)]
struct Source {
    paths: Vec<String>,
    shape: Shape,
    revision: i64,
}

// Load, crop, and downsize only artwork requested by visible rows. GPUI caches
// each asset and notifies the requesting view when the background work finishes.
struct Poster;
impl Asset for Poster {
    type Source = Source;
    type Output = Option<Arc<RenderImage>>;
    // The returned future must be Send + 'static and cannot capture &mut App.
    #[allow(clippy::manual_async_fn)]
    fn load(source: Source, _: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        async move {
            let image = source.paths.iter().find_map(|path| {
                let reader = image::ImageReader::open(path)
                    .ok()?
                    .with_guessed_format()
                    .ok()?;
                reader.decode().ok()
            })?;
            let mut data = match source.shape {
                Shape::Backdrop => crate::theme::blurred_artwork(image, 96, 144, 6.),
                Shape::Still => image.thumbnail(224, 200).into_rgba8(),
                Shape::Cover => image
                    .resize_to_fill(136, 200, FilterType::Triangle)
                    .into_rgba8(),
                Shape::Left | Shape::Right => tilted(image, source.shape == Shape::Right),
            };
            for pixel in data.pixels_mut() {
                pixel.0.swap(0, 2);
            }
            Some(Arc::new(RenderImage::new(vec![Frame::new(data)])))
        }
    }
}

// GPUI's image element has no rotation transform. Sample the two rear covers
// once at 2x, rotating about their bottom centers as in the gallery template.
fn tilted(image: DynamicImage, right: bool) -> RgbaImage {
    let image = image
        .resize_to_fill(136, 200, FilterType::Triangle)
        .into_rgba8();
    let angle = if right { 9_f32 } else { -9_f32 }.to_radians();
    let (sin, cos) = angle.sin_cos();
    RgbaImage::from_fn(200, 224, |x, y| {
        let (u, v) = (x as f32 - 100., y as f32 - 212.);
        let (x, y) = (u * cos + v * sin + 68., v * cos - u * sin + 200.);
        let (dx, dy) = (x - x.clamp(16., 120.), y - y.clamp(16., 184.));
        if dx * dx + dy * dy >= 256. {
            Rgba([0; 4])
        } else {
            *image.get_pixel(x as u32, y as u32)
        }
    })
}

#[derive(Default)]
pub(super) struct Artwork {
    recent: RefCell<VecDeque<Source>>,
}

impl Artwork {
    pub fn load(
        &self,
        m: &MediaItem,
        shape: Shape,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Arc<RenderImage>> {
        let paths = if m.series.is_none() {
            vec![&m.poster, &m.series_poster]
        } else if shape != Shape::Still {
            vec![&m.series_poster, &m.season_poster, &m.poster]
        } else {
            let mut stills = vec![
                &m.episode_poster,
                &m.generated_episode_poster,
                &m.season_poster,
                &m.series_poster,
            ];
            if matches!(m.poster_source.as_deref(), None | Some("Local artwork"))
                && m.poster != m.series_poster
                && m.poster != m.season_poster
            {
                stills.insert(0, &m.poster);
            } else {
                stills.push(&m.poster);
            }
            stills
        };
        let paths: Vec<_> = paths
            .into_iter()
            .flatten()
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .collect();
        if paths.is_empty() {
            return None;
        }
        let key = Source {
            paths,
            shape,
            revision: m.artwork_fetched_at,
        };
        let mut recent = self.recent.borrow_mut();
        if let Some(i) = recent.iter().position(|other| other == &key) {
            recent.remove(i);
        } else if recent.len() >= 160
            && let Some(old) = recent.pop_front()
        {
            if let Some(Some(image)) = window.get_asset::<Poster>(&old, cx) {
                cx.drop_image(image, Some(window));
            }
            cx.remove_asset::<Poster>(&old);
        }
        recent.push_back(key.clone());
        window.use_asset::<Poster>(&key, cx).flatten()
    }
}

impl Queues {
    pub(super) fn still(
        &self,
        media: Option<&MediaItem>,
        small: bool,
        picker: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = self.theme;
        let (width, height, radius) = if small {
            (72., 40., 5.)
        } else {
            (112., 63., 6.)
        };
        let mut frame = row()
            .relative()
            .w(px(width))
            .h(px(height))
            .rounded(px(radius))
            .bg(t.elevated)
            .flex_none()
            .overflow_hidden()
            .justify_center();
        if let Some(m) = media
            && let Some(image) = self.artwork.load(m, Shape::Still, w, cx)
        {
            let size = image.size(0);
            let fit = if size.width > size.height {
                ObjectFit::Cover
            } else {
                ObjectFit::Contain
            };
            frame = frame.child(
                img(image)
                    .object_fit(fit)
                    .size_full()
                    .rounded(px(radius))
                    .when(!picker && (!m.available || m.is_virtual), |d| {
                        d.opacity(0.5)
                    }),
            );
        } else if !picker {
            frame = frame.child(icon(0xe714, 18., t.muted));
        }
        if !picker && let Some(m) = media {
            let length = if m.duration_ms > 0 {
                m.duration_ms
            } else {
                i64::from(m.runtime_minutes.unwrap_or(0)) * 60_000
            };
            let progress = if m.watched {
                1.
            } else if length > 0 {
                (m.position_ms as f32 / length as f32).clamp(0., 1.)
            } else {
                0.
            };
            if progress > 0. {
                frame = frame.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .h(px(3.))
                        .w(relative(progress))
                        .bg(t.accent),
                );
            }
        }
        frame
    }
}
