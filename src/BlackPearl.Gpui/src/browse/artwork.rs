use super::*;
use gpui::{PathPromptOptions, RenderImage};
use image::ImageReader;
use std::sync::Arc;

// WPF's clipped UniformToFill artwork starts at the image's top-left.
// Keep GPUI's normal decoder and aspect calculation, changing only the origin.
fn cover_image(
    image: Arc<RenderImage>,
    radius: f32,
    original_width: Option<f32>,
) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            // Fold the already cropped artwork with its card. Recomputing
            // Cover at the narrow width would pan across the poster.
            let mut original = bounds;
            if let Some(width) = original_width {
                original.size.width = px(width);
            }
            let mut scaled = ObjectFit::Cover.get_bounds(original, image.size(0));
            if original.size.width > px(0.) {
                scaled.size.width *= bounds.size.width / original.size.width;
            }
            scaled.origin = bounds.origin;
            let _ = window.paint_image(
                bounds,
                scaled,
                gpui::Corners::all(px(radius)),
                image,
                0,
                false,
            );
        },
    )
    .size_full()
}

#[derive(IntoElement)]
pub(super) struct Cover {
    source: gpui::Resource,
    radius: f32,
    original_width: Option<f32>,
    fallback: Option<Box<dyn FnOnce() -> AnyElement>>,
}

impl Cover {
    pub(super) fn new(path: &str, radius: f32) -> Self {
        Self {
            source: gpui::Resource::Path(PathBuf::from(path).into()),
            radius,
            original_width: None,
            fallback: None,
        }
    }
    pub(super) fn original_width(mut self, width: f32) -> Self {
        self.original_width = Some(width);
        self
    }
    pub(super) fn with_fallback(mut self, fallback: impl FnOnce() -> AnyElement + 'static) -> Self {
        self.fallback = Some(Box::new(fallback));
        self
    }
}

impl RenderOnce for Cover {
    fn render(self, window: &mut Window, cx: &mut gpui::App) -> impl IntoElement {
        match window.use_asset::<gpui::ImgResourceLoader>(&self.source, cx) {
            Some(Ok(data)) if data.frame_count() > 1 => img(data)
                .size_full()
                .rounded(px(self.radius))
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            Some(Ok(data)) => {
                cover_image(data, self.radius, self.original_width).into_any_element()
            }
            Some(Err(_)) if self.fallback.is_some() => self.fallback.unwrap()(),
            _ => div().size_full().into_any_element(),
        }
    }
}

#[derive(Default)]
pub(super) struct Artwork {
    pub root: PathBuf,
    pub expanded: bool,
    pub editor: Option<Entity<TextInput>>,
    pub message: String,
    path: Option<String>,
    backdrop: Option<Arc<RenderImage>>,
}

fn blur(path: &str) -> Option<Arc<RenderImage>> {
    let image = ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    let mut pixels = crate::theme::blurred_artwork(image, 160, 640, 5.5);
    for p in pixels.pixels_mut() {
        p.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
}

fn copy_poster(root: &std::path::Path, from: &std::path::Path) -> anyhow::Result<String> {
    anyhow::ensure!(!root.as_os_str().is_empty(), "No data directory is open.");
    let input = ImageReader::open(from)?.with_guessed_format()?;
    let ext = match input.format() {
        Some(image::ImageFormat::Png) => "png",
        Some(image::ImageFormat::Jpeg) => "jpg",
        _ => anyhow::bail!("Choose a JPEG or PNG poster."),
    };
    input.decode()?;
    let dir = root.join("posters");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.{}", uuid::Uuid::new_v4().simple(), ext));
    std::fs::copy(from, &path)?;
    Ok(path.to_string_lossy().into_owned())
}

fn corrected(entries: &[MediaItem], members: &[usize], field: &str, value: &str) -> Vec<MediaItem> {
    members
        .iter()
        .map(|&i| {
            let mut item = entries[i].clone();
            item.matched = true;
            if !item
                .locked_fields
                .iter()
                .any(|key| key.eq_ignore_ascii_case(field))
            {
                item.locked_fields.push(field.to_owned());
            }
            if field == "Title" {
                item.title = value.to_string();
                if item.series.is_some() {
                    item.series = Some(value.to_owned());
                }
            } else {
                item.poster = Some(value.to_owned());
                item.series_poster = item.series.as_ref().map(|_| value.to_owned());
                item.poster_source = Some("Local artwork".into());
            }
            item
        })
        .collect()
}

impl Browse {
    pub fn set_root(&mut self, root: PathBuf) {
        self.artwork.root = root;
    }
    pub fn backdrop(&self, scale: f32) -> Option<Div> {
        self.route.location.detail.as_ref()?;
        let image = self.artwork.backdrop.clone()?;
        let canvas = self.theme.canvas;
        // Both pieces of WPF's three-stop gradient must meet on the same
        // physical row. Fractional edges exposed a bright seam at 125/175%.
        let middle = (270. * scale).round() / scale;
        Some(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top_0()
                .h(px(600.))
                .overflow_hidden()
                .child(
                    div().absolute().inset(px(-90.)).child(
                        div()
                            .size_full()
                            .opacity(0.32)
                            .child(cover_image(image, 0., None)),
                    ),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top_0()
                        .h(px(middle))
                        .bg(linear_gradient(
                            180.,
                            linear_color_stop(canvas.opacity(0.), 0.),
                            linear_color_stop(canvas.opacity(79. / 255.), 1.),
                        )),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .top(px(middle))
                        .bg(linear_gradient(
                            180.,
                            linear_color_stop(canvas.opacity(79. / 255.), 0.),
                            linear_color_stop(canvas, 1.),
                        )),
                ),
        )
    }
    pub(super) fn load_backdrop(&mut self, cx: &mut Context<Self>) {
        let path = self
            .route
            .location
            .detail
            .as_ref()
            .and_then(|id| self.db.by_id.get(id))
            .and_then(|&i| episode_art(&self.db.items[i]))
            .map(str::to_owned);
        if path == self.artwork.path {
            return;
        }
        self.artwork.path = path.clone();
        self.artwork.backdrop = None;
        cx.emit(BrowseEvent::BackdropChanged);
        let Some(path) = path else {
            return;
        };
        let work = cx.background_executor().spawn(async move {
            let pixels = blur(&path);
            (path, pixels)
        });
        cx.spawn(async move |this, cx| {
            let (path, pixels) = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.artwork.path.as_ref() == Some(&path) {
                    this.artwork.backdrop = pixels;
                    cx.emit(BrowseEvent::BackdropChanged);
                    cx.notify();
                }
            });
        })
        .detach();
    }
    fn save_metadata(&mut self, id: &str, field: &str, value: &str, cx: &mut Context<Self>) {
        let Some(&i) = self.db.by_id.get(id) else {
            return;
        };
        let movie = [i];
        let members = if self.db.items[i].series.is_some() {
            self.db
                .title(id)
                .map(|c| c.members.as_slice())
                .unwrap_or(&movie)
        } else {
            &movie
        };
        cx.emit(BrowseEvent::SaveItems(corrected(
            &self.db.items,
            members,
            field,
            value,
        )));
        self.artwork.message.clear();
    }
    fn local_poster(&mut self, id: String, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use local poster".into()),
        });
        let root = self.artwork.root.clone();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let result = match picker.await {
                Ok(Ok(Some(files))) => {
                    if let Some(source) = files.into_iter().next() {
                        executor
                            .spawn(async move { copy_poster(&root, &source) })
                            .await
                    } else {
                        return;
                    }
                }
                Ok(Ok(None)) => return,
                _ => Err(anyhow::anyhow!("The image picker could not be opened.")),
            };
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(path) => this.save_metadata(&id, "Poster", &path, cx),
                    Err(err) => this.artwork.message = err.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn close_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.artwork.editor = None;
        self.artwork.message.clear();
        self.focus.focus(window, cx);
        cx.notify();
    }
    fn save_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = &self.artwork.editor else {
            return;
        };
        let Some(id) = self.route.location.detail.clone() else {
            return;
        };
        let title = input.read(cx).value().trim().to_string();
        if title.is_empty() || title.chars().count() > 300 {
            self.artwork.message = if title.is_empty() {
                "Enter a title."
            } else {
                "Use a title with at most 300 characters."
            }
            .into();
            cx.notify();
            return;
        }
        self.save_metadata(&id, "Title", &title, cx);
        self.close_editor(window, cx);
    }
    fn edit_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(&i) = self
            .route
            .location
            .detail
            .as_ref()
            .and_then(|id| self.db.by_id.get(id))
        else {
            return;
        };
        let t = self.theme;
        let title = self.db.items[i].shown_title().to_string();
        let input = cx.new(|cx| {
            let mut field = TextInput::new("Title", t, cx);
            field.set_value(title, cx);
            field
        });
        cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Submit => this.save_title(window, cx),
            InputEvent::Escape => this.close_editor(window, cx),
            InputEvent::Changed(_) => {
                this.artwork.message.clear();
                cx.notify();
            }
        })
        .detach();
        self.artwork.message.clear();
        self.artwork.editor = Some(input.clone());
        input.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }
    pub(super) fn edit_dialog(&self, input: Entity<TextInput>, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let series = self
            .route
            .location
            .detail
            .as_deref()
            .and_then(|id| self.db.title(id))
            .is_some_and(|c| self.db.items[c.main].series.is_some());
        let label = if series {
            "Series title (applies to every episode)"
        } else {
            "Movie title"
        };
        center()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x00000066))
            .child(
                col()
                    .w(px(450.))
                    .max_w_full()
                    .bg(t.surface)
                    .border_1()
                    .border_color(t.line)
                    .shadow_lg()
                    .rounded(px(18.))
                    .p(px(24.))
                    .gap(px(14.))
                    .child(serif("Correct title", 26., t.ink).font_weight(FontWeight::SEMIBOLD))
                    .child(text(label, 14., t.muted))
                    .child(input)
                    .when(!self.artwork.message.is_empty(), |s| {
                        s.child(text(self.artwork.message.clone(), 13., t.danger))
                    })
                    .child(
                        row()
                            .justify_end()
                            .gap(px(8.))
                            .child(control("cancel-title", t).child("Cancel").on_click(
                                cx.listener(|this, _, window, cx| this.close_editor(window, cx)),
                            ))
                            .child(primary("save-title", t).child("Save title").on_click(
                                cx.listener(|this, _, window, cx| this.save_title(window, cx)),
                            )),
                    ),
            )
    }
    pub(super) fn matching_view(&self, m: &MediaItem, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let id = m.id.clone();
        col()
            .mt(px(4.))
            .child(
                disclosure(
                    "artwork-details",
                    "Artwork and matching",
                    self.artwork.expanded,
                    t,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.artwork.expanded = !this.artwork.expanded;
                    cx.notify();
                })),
            )
            .when(self.artwork.expanded, |s| {
                s.child(
                    row()
                        .gap(px(8.))
                        .ml(px(22.))
                        .mt(px(14.))
                        .flex_wrap()
                        .child(control("correct-title", t).child("Correct title").on_click(
                            cx.listener(|this, _, window, cx| this.edit_title(window, cx)),
                        ))
                        .child(
                            control("fix-match", t)
                                .child("Find artwork / fix match")
                                .on_click(self.emit(BrowseEvent::FixMatch(m.id.clone()), cx)),
                        )
                        .child(control("choose-art", t).child("Use local poster").on_click(
                            cx.listener(move |this, _, _, cx| this.local_poster(id.clone(), cx)),
                        )),
                )
            })
            .when(
                !self.artwork.message.is_empty() && self.artwork.editor.is_none(),
                |s| s.child(text(self.artwork.message.clone(), 13., t.danger)),
            )
    }
}

struct HomeBlur;
impl gpui::Asset for HomeBlur {
    type Source = (String, bool);
    type Output = Option<Arc<RenderImage>>;
    // The returned future must be Send + 'static and cannot capture &mut App.
    #[allow(clippy::manual_async_fn)]
    fn load(
        (path, row): Self::Source,
        _: &mut gpui::App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        async move {
            if !row {
                return blur(&path);
            }
            let image = image::ImageReader::open(path)
                .ok()?
                .with_guessed_format()
                .ok()?
                .decode()
                .ok()?;
            // WPF fades a stretched copy of the same blur used in Details.
            let mut pixels = image::imageops::resize(
                &crate::theme::blurred_artwork(image, 160, 640, 5.5),
                180,
                95,
                image::imageops::FilterType::Triangle,
            );
            for (x, y, p) in pixels.enumerate_pixels_mut() {
                let x = x as f32 / 179.;
                let y = y as f32 / 94.;
                let horizontal = if x < 0.14 {
                    x / 0.14
                } else if x < 0.6 {
                    1. - (x - 0.14) * 0.45 / 0.46
                } else {
                    (1. - x) * 0.55 / 0.4
                };
                let vertical = (y / 0.32).min((1. - y) / 0.34).min(1.);
                p.0.swap(0, 2);
                p.0[3] = (p.0[3] as f32 * horizontal * vertical) as u8;
            }
            Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
        }
    }
}
pub(super) fn home_backdrop(
    path: &str,
    row: bool,
    window: &mut Window,
    cx: &mut gpui::App,
) -> Option<Div> {
    let image = window
        .use_asset::<HomeBlur>(&(path.to_owned(), row), cx)
        .flatten()?;
    Some(div().size_full().opacity(0.32).child(if row {
        img(image)
            .size_full()
            .object_fit(ObjectFit::Fill)
            .into_any_element()
    } else {
        cover_image(image, 20., None).into_any_element()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manual_metadata_persists_on_every_episode_without_duplicate_locks() {
        let episode = MediaItem {
            series: Some("Old".into()),
            locked_fields: vec!["Title".into()],
            ..Default::default()
        };
        let edited = corrected(&[episode.clone(), episode], &[0, 1], "Title", "New");
        let edited = corrected(&edited, &[0, 1], "Poster", "cover.png");
        for item in edited {
            assert!(item.matched);
            assert_eq!(item.series.as_deref(), Some("New"));
            assert_eq!(item.title, "New");
            assert_eq!(item.series_poster.as_deref(), Some("cover.png"));
            assert_eq!(item.locked_fields, ["Title", "Poster"]);
        }
    }
    #[test]
    fn poster_picker_copies_valid_files_and_rejects_mislabeled_images() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("cover.png");
        std::fs::write(&image, b"not a picture").unwrap();
        assert!(copy_poster(dir.path(), &image).is_err());
        let pixels = image::RgbaImage::new(8, 8);
        pixels.save(&image).unwrap();
        let copy = copy_poster(dir.path(), &image).unwrap();
        assert!(std::path::Path::new(&copy).starts_with(dir.path().join("posters")));
        assert_eq!(std::fs::read(copy).unwrap(), std::fs::read(image).unwrap());
    }
}
