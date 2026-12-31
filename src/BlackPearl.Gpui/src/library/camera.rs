//! A camera folder is a live directory, never a collection of movie records.
//! Only paths discovered here are used by the desktop and TV viewers.
use super::*;
use scan::Plan;
use std::fs;

mod cache;
pub(crate) mod search;
pub(super) use cache::Cache;
pub(crate) use cache::Warm;

const THUMB_WIDTH: u32 = 420;
const THUMB_HEIGHT: u32 = 320;

#[derive(Debug, Default)]
pub(crate) struct Folders(Vec<LibraryFolder>);

impl Folders {
    pub(super) fn new(mut folders: Vec<LibraryFolder>) -> Self {
        if !folders.iter().any(LibraryFolder::camera) {
            return Self::default();
        }
        // Keep all nested categories, with the same precedence as the scanner.
        folders.sort_by_key(|f| std::cmp::Reverse(f.path.len()));
        Self(folders)
    }

    pub fn enabled(&self) -> bool {
        !self.0.is_empty()
    }

    pub fn contains(&self, item: &MediaItem) -> bool {
        !item.is_virtual
            && scan::owner(&self.0, Path::new(&item.path)).is_some_and(LibraryFolder::camera)
    }

    pub fn withdraw(&self, items: &mut Vec<MediaItem>) {
        items.retain(|item| !self.contains(item));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Folder,
    Photo,
    Video,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub kind: Kind,
    pub modified: i64,
    pub id: String,
    // Only present for video results from a description search.
    pub match_ms: Option<i64>,
}

fn file_kind(path: &Path) -> Option<Kind> {
    let ext = names::extension(path);
    if ext == "ts" && names::transport_stream(path) == Some(false) {
        return None;
    }
    extension_kind(path)
}

fn extension_kind(path: &Path) -> Option<Kind> {
    let ext = names::extension(path);
    if names::video(path) || matches!(ext.as_str(), "mts" | "3gp" | "3g2") {
        Some(Kind::Video)
    } else if matches!(
        ext.as_str(),
        "jpg"
            | "jpeg"
            | "jpe"
            | "jfif"
            | "png"
            | "bmp"
            | "webp"
            | "gif"
            | "tif"
            | "tiff"
            | "heic"
            | "heif"
            | "avif"
    ) {
        Some(Kind::Photo)
    } else {
        None
    }
}

impl Entry {
    fn new(path: PathBuf, kind: Kind, meta: Option<&fs::Metadata>) -> Self {
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let modified = meta.map(modified).unwrap_or(0);
        let id = entry_id(&path, meta);
        Self {
            path,
            name,
            kind,
            modified,
            id,
            match_ms: None,
        }
    }

    pub(super) fn opened(library: &Library, path: PathBuf, plan: &Plan) -> Result<Self> {
        let kind = file_kind(&path).context("Unsupported camera file")?;
        let meta = fs::metadata(&path)?;
        let entry = Self::new(path, kind, Some(&meta));
        entry.validate_in(library, plan)?;
        Ok(entry)
    }

    pub fn parent(&self) -> Option<Self> {
        Some(Self::new(
            self.path.parent()?.to_owned(),
            Kind::Folder,
            None,
        ))
    }

    pub fn validate(&self, library: &Library) -> Result<()> {
        let plan = Plan::read(&library.connect()?)?;
        self.validate_in(library, &plan)
    }

    fn validate_in(&self, library: &Library, plan: &Plan) -> Result<()> {
        let folder = plan
            .owner(&self.path)
            .filter(|f| f.camera())
            .context("Folder removed")?;
        let root = Path::new(&folder.path);
        ensure!(
            root.is_absolute() && !plan.excluded(&self.path) && !within(&self.path, &library.root),
            "Folder unavailable"
        );
        // Recheck the entire route on a later open, including after a skip,
        // category change or replacement of a directory with a link.
        for path in self.path.ancestors() {
            let meta = fs::symlink_metadata(path)?;
            ensure!(!link(&meta), "Linked folders are skipped");
            if path == self.path && self.kind != Kind::Folder {
                ensure!(
                    meta.is_file() && entry_id(path, Some(&meta)) == self.id,
                    "File changed"
                );
            } else {
                ensure!(
                    meta.is_dir() && !path.join(".nomedia").exists(),
                    "Folder unavailable"
                );
            }
            // The owner may be a separately configured subfolder whose
            // capitalization differs from its directory entry on Windows.
            if path == root || (cfg!(windows) && within(root, path)) {
                return Ok(());
            }
        }
        anyhow::bail!("Folder unavailable")
    }

    pub fn picture(&self, library: &Library, full: bool) -> Result<Vec<u8>> {
        // The TV reads compressed JPEGs over the network.
        if full {
            return self.render(true, 0., &["-q:v", "2", "-c:v", "mjpeg"]);
        }
        let photo = self.grid_thumbnail(library)?;
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 72)
            .encode_image(&image::DynamicImage::ImageRgba8(photo).into_rgb8())?;
        Ok(bytes)
    }

    fn grid_thumbnail(&self, library: &Library) -> Result<image::RgbaImage> {
        library
            .camera_cache
            .get_or_create(library, self, || self.make_thumbnail())
    }

    fn make_thumbnail(&self) -> Result<image::RgbaImage> {
        if let Some(photo) = self.thumbnail() {
            return Ok(photo.into_rgba8());
        }
        let mut pixels = self.frame(false, 0.)?;
        swap_red_blue(&mut pixels);
        Ok(pixels)
    }

    // Most camera files need neither a child process nor a full-size bitmap.
    // Keep FFmpeg for video, unusual encodings and the full-size viewer.
    fn thumbnail(&self) -> Option<image::DynamicImage> {
        use image::{DynamicImage, ImageDecoder, ImageFormat, metadata::Orientation};
        use jpeg_decoder::PixelFormat;

        if self.kind != Kind::Photo {
            return None;
        }
        let format = ImageFormat::from_path(&self.path).ok()?;
        let (mut photo, orientation) = match format {
            ImageFormat::Jpeg => {
                let mut decoder = jpeg_decoder::Decoder::new(std::io::BufReader::new(
                    fs::File::open(&self.path).ok()?,
                ));
                decoder.read_info().ok()?;
                let info = decoder.info()?;
                // Progressive JPEGs can require full-resolution coefficient buffers.
                if u32::from(info.width) * u32::from(info.height) > 24_000_000
                    || !matches!(info.pixel_format, PixelFormat::RGB24 | PixelFormat::L8)
                {
                    return None;
                }
                // A rotation may swap the long axis. Leave enough samples for either.
                let edge = THUMB_WIDTH.max(THUMB_HEIGHT) as u16;
                let (w, h) = decoder.scale(edge, edge).ok()?;
                let pixels = decoder.decode().ok()?;
                let photo = if info.pixel_format == PixelFormat::L8 {
                    DynamicImage::ImageLuma8(image::GrayImage::from_raw(
                        w.into(),
                        h.into(),
                        pixels,
                    )?)
                } else {
                    DynamicImage::ImageRgb8(image::RgbImage::from_raw(w.into(), h.into(), pixels)?)
                };
                (
                    photo,
                    decoder.exif_data().and_then(Orientation::from_exif_chunk),
                )
            }
            ImageFormat::Png | ImageFormat::WebP => {
                let mut decoder = image::ImageReader::open(&self.path)
                    .ok()?
                    .into_decoder()
                    .ok()?;
                if decoder.total_bytes() > 48 * 1024 * 1024 {
                    return None;
                }
                let orientation = decoder.orientation().ok();
                (DynamicImage::from_decoder(decoder).ok()?, orientation)
            }
            _ => return None,
        };
        if let Some(orientation) = orientation {
            photo.apply_orientation(orientation);
        }
        if photo.width() > THUMB_WIDTH || photo.height() > THUMB_HEIGHT {
            photo = photo.thumbnail(THUMB_WIDTH, THUMB_HEIGHT);
        }
        Some(photo)
    }

    pub fn preview_key(&self) -> std::borrow::Cow<'_, str> {
        match self.match_ms {
            Some(ms) => format!("{}-{ms}", self.id).into(),
            None => self.id.as_str().into(),
        }
    }

    /// GPUI uses BGRA. Avoid a lossy JPEG round trip.
    pub fn desktop_picture(&self, library: &Library, full: bool) -> Result<image::RgbaImage> {
        if full {
            return self.frame(true, 0.);
        }
        self.validate(library)?;
        if let Some(ms) = self.match_ms {
            return self.frame(false, ms as f64 / 1000.);
        }
        let mut pixels = self.grid_thumbnail(library)?;
        swap_red_blue(&mut pixels);
        Ok(pixels)
    }

    fn frame(&self, full: bool, seconds: f64) -> Result<image::RgbaImage> {
        let mut data = self.render(
            full,
            seconds,
            &["-c:v", "targa", "-rle", "0", "-pix_fmt", "bgra"],
        )?;
        // FFmpeg's uncompressed, top-left TGA carries the scaled frame size
        // in its 18-byte header. Only accept this exact output format.
        let header = data.get(..18).context("Missing frame header")?;
        ensure!(
            header[..3] == [0, 0, 2] && header[16..] == [32, 0x28],
            "Unexpected frame format"
        );
        let width = u16::from_le_bytes([header[12], header[13]]) as u32;
        let height = u16::from_le_bytes([header[14], header[15]]) as u32;
        ensure!(
            (1..=3840).contains(&width) && (1..=2160).contains(&height),
            "Invalid frame size"
        );
        data.truncate(18 + (width * height * 4) as usize);
        data.drain(..18);
        image::RgbaImage::from_raw(width, height, data).context("Incomplete frame")
    }

    fn render(&self, full: bool, seconds: f64, encoding: &[&str]) -> Result<Vec<u8>> {
        ensure!(self.kind != Kind::Folder, "Choose a file");
        let (w, h) = if full {
            (3840, 2160)
        } else {
            (THUMB_WIDTH, THUMB_HEIGHT)
        };
        let mut command = crate::media_tools::command("ffmpeg");
        if seconds > 0. {
            command.args(["-ss", &format!("{seconds:.3}")]);
        }
        let output = command
            .args([
                "-nostdin",
                "-v",
                "error",
                "-threads",
                "2",
                "-protocol_whitelist",
                "file,pipe",
                "-i",
            ])
            .arg(&self.path)
            .args([
                "-map",
                "0:v:0",
                "-frames:v",
                "1",
                "-vf",
                &format!("scale='min(iw,{w})':'min(ih,{h})':force_original_aspect_ratio=decrease"),
                "-threads",
                "2",
                "-f",
                "image2pipe",
            ])
            .args(encoding)
            .arg("pipe:1")
            .output()?;
        ensure!(
            output.status.success() && !output.stdout.is_empty(),
            "Cannot decode this file"
        );
        Ok(output.stdout)
    }
}

fn swap_red_blue(pixels: &mut image::RgbaImage) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

fn entry_id(path: &Path, meta: Option<&fs::Metadata>) -> String {
    let key = match meta {
        Some(m) => format!("{}:{}:{}", path.display(), modified(m), m.len()),
        None => format!("{}:0", path.display()),
    };
    format!("cam-{}", hash(&key))
}

fn modified(meta: &fs::Metadata) -> i64 {
    meta.modified().ok().map(scan::ticks).unwrap_or(0)
}

fn link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.is_symlink()
}

struct CameraListing {
    entries: Vec<Entry>,
    complete: bool,
}

impl Library {
    pub fn camera_entries(&self, directory: Option<&Entry>) -> Result<Vec<Entry>> {
        let plan = Plan::read(&self.connect()?)?;
        let mut entries = if let Some(parent) = directory {
            self.camera_children(parent, &plan)?.entries
        } else {
            plan.folders
                .iter()
                .filter(|f| f.camera() && !plan.excluded(Path::new(&f.path)))
                .map(|f| Entry::new(PathBuf::from(&f.path), Kind::Folder, None))
                .collect()
        };
        sort_by_name(&mut entries);
        Ok(entries)
    }

    fn camera_children(&self, parent: &Entry, plan: &Plan) -> Result<CameraListing> {
        let mut complete = true;
        let mut entries = Vec::new();
        ensure!(parent.kind == Kind::Folder, "Choose a folder");
        parent.validate_in(self, plan)?;
        for child in fs::read_dir(&parent.path)? {
            let Ok(child) = child else {
                complete = false;
                continue;
            };
            let path = child.path();
            if path.to_str().is_none()
                || plan.excluded(&path)
                || path == self.root
                || !plan.owner(&path).is_some_and(LibraryFolder::camera)
            {
                continue;
            }
            let Ok(meta) = child.metadata() else {
                complete = false;
                continue;
            };
            if link(&meta) {
                continue;
            }
            let kind = if meta.is_dir() {
                if path.join(".nomedia").exists() {
                    continue;
                }
                Kind::Folder
            } else if !meta.is_file() {
                continue;
            } else if let Some(kind) = file_kind(&path) {
                kind
            } else {
                continue;
            };
            entries.push(Entry::new(
                path,
                kind,
                (kind != Kind::Folder).then_some(&meta),
            ));
        }
        Ok(CameraListing { entries, complete })
    }

    /// Use the gallery's visibility rules at every depth. A directory can be
    /// both an explicit selection and a descendant of another selection.
    pub fn camera_slides(&self, folders: &[Entry]) -> Result<Vec<Entry>> {
        Ok(self.camera_listing(folders)?.entries)
    }

    fn camera_listing(&self, folders: &[Entry]) -> Result<CameraListing> {
        let mut complete = true;
        let plan = Plan::read(&self.connect()?)?;
        let mut files = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut pending = folders.to_vec();
        let mut opened = false;
        let mut failure = None;
        while let Some(folder) = pending.pop() {
            if !seen.insert(PathBuf::from(path_key(&folder.path.to_string_lossy()))) {
                continue;
            }
            let children = match self.camera_children(&folder, &plan) {
                Ok(listing) => {
                    complete &= listing.complete;
                    listing.entries
                }
                Err(error) => {
                    complete = false;
                    // One disconnected drive or unreadable subfolder should
                    // not prevent playback of the remaining visible files.
                    failure = Some(error);
                    continue;
                }
            };
            opened = true;
            for entry in children {
                if entry.kind == Kind::Folder {
                    pending.push(entry);
                } else {
                    files.push(entry);
                }
            }
        }
        if !opened && let Some(error) = failure {
            return Err(error);
        }
        sort_by_name(&mut files);
        Ok(CameraListing {
            entries: files,
            complete,
        })
    }
}

pub(crate) fn sort_by_name(entries: &mut [Entry]) {
    entries.sort_by_cached_key(|e| {
        (
            e.kind != Kind::Folder,
            e.name.to_lowercase(),
            e.name.clone(),
            e.path.clone(),
        )
    });
}
