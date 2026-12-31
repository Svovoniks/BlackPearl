//! The preview and enlarged map share the same projection and tile cache.
//! The provider receives tile numbers only. The marker stays local.
use super::Location;
use image::{ImageFormat, ImageReader, RgbaImage};
use reqwest::{StatusCode, blocking::Client, header};
use rusqlite::{Connection, OpenFlags, params};
use std::{
    f64::consts::PI,
    io::{Cursor, Read},
    path::Path,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub(super) const ZOOM: u8 = 15;
pub(super) const SIDE: i64 = 256;
const HEIGHT: i64 = 160;
const MAX_BYTES: u64 = 384 * 1024;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct Tile {
    pub zoom: u8,
    pub x: i64,
    pub y: i64,
}

pub(super) fn world(zoom: f64) -> f64 {
    SIDE as f64 * zoom.exp2()
}

pub(super) fn project(location: Location, zoom: f64) -> (f64, f64) {
    let world = world(zoom);
    let x = (location.lon / 360. + 0.5) * world;
    let y = (1. - location.lat.to_radians().tan().asinh() / PI) * 0.5 * world;
    (x, y)
}

// Do not move a polar location onto the map edge.
pub(super) fn origin(location: Location) -> Option<(i64, i64)> {
    let (x, y) = project(location, ZOOM.into());
    let top = y.round() as i64 - HEIGHT / 2;
    (0..=world(ZOOM.into()) as i64 - HEIGHT)
        .contains(&top)
        .then_some((x.round() as i64 - SIDE / 2, top))
}

// Wrap tile numbers at the date line, but keep screen positions continuous.
pub(super) fn visible(
    (left, top): (i64, i64),
    width: i64,
    height: i64,
    zoom: u8,
) -> impl Iterator<Item = (Tile, i64, i64)> {
    let columns = left.div_euclid(SIDE)..=(left + width - 1).div_euclid(SIDE);
    let rows = top / SIDE..=(top + height - 1) / SIDE;
    rows.flat_map(move |y| {
        columns.clone().map(move |x| {
            let key = Tile {
                zoom,
                x: x.rem_euclid(1 << zoom),
                y,
            };
            (key, x * SIDE - left, y * SIDE - top)
        })
    })
}

fn compose(
    origin: (i64, i64),
    mut tile: impl FnMut(Tile) -> Option<RgbaImage>,
) -> Option<RgbaImage> {
    let mut map = RgbaImage::new(SIDE as u32, HEIGHT as u32);
    for (key, x, y) in visible(origin, SIDE, HEIGHT, ZOOM) {
        image::imageops::replace(&mut map, &tile(key)?, x, y);
    }
    Some(map)
}

fn decode(bytes: &[u8]) -> Option<RgbaImage> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(SIDE as u32);
    limits.max_image_height = Some(SIDE as u32);
    limits.max_alloc = Some(2 * 1024 * 1024);
    reader.limits(limits);
    let tile = reader.decode().ok()?;
    if tile.width() != SIDE as u32 || tile.height() != SIDE as u32 {
        return None;
    }
    let mut pixels = tile.into_rgba8();
    // GPUI expects BGRA.
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(pixels)
}

// A bounded, disposable cache in the local profile. No media paths, EXIF
// values or file associations. Keep working if the profile is read-only.
fn cache(root: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        root.join("camera-map-tiles.db"),
        OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS tiles (
        id TEXT PRIMARY KEY, fetched INTEGER NOT NULL, etag TEXT, png BLOB NOT NULL
    )",
    )?;
    Ok(db)
}

fn tile(db: Option<&Connection>, Tile { zoom, x, y }: Tile) -> Option<RgbaImage> {
    let id = format!("{zoom}/{x}/{y}.png");
    // Seven days between checks, then revalidate using the provider's ETag.
    let cached = db.and_then(|db| {
        db.query_row(
            "SELECT fetched > unixepoch() - 604800, etag, png FROM tiles
             WHERE id=?1 AND length(png) <= ?2",
            params![id, MAX_BYTES],
            |row| {
                Ok((
                    row.get::<_, bool>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            },
        )
        .ok()
    });
    let mut validator = None;
    let mut stale = None;
    if let Some((fresh, etag, bytes)) = cached
        && let Some(image) = decode(&bytes)
    {
        if fresh {
            return Some(image);
        }
        validator = etag;
        stale = Some(image);
    }
    let Some(client) = client() else {
        return stale;
    };
    let mut request = client.get(format!("https://tile.openstreetmap.org/{id}"));
    if let Some(tag) = validator {
        request = request.header(header::IF_NONE_MATCH, tag);
    }
    let Ok(response) = request.send() else {
        return stale;
    };
    if response.status() == StatusCode::NOT_MODIFIED
        && let Some(db) = db
    {
        let _ = db.execute("UPDATE tiles SET fetched=unixepoch() WHERE id=?1", [&id]);
        return stale;
    }
    if response.status() != StatusCode::OK {
        return stale;
    }
    let etag = response
        .headers()
        .get(header::ETAG)
        .and_then(|h| h.to_str().ok())
        .map(str::to_owned);
    replace_tile(db, &id, etag, response, stale)
}

// A successful HTTP status can still precede a truncated or invalid PNG.
// Keep serving the cached pixels until a replacement has fully decoded.
fn replace_tile(
    db: Option<&Connection>,
    id: &str,
    etag: Option<String>,
    response: impl Read,
    stale: Option<RgbaImage>,
) -> Option<RgbaImage> {
    let mut png = Vec::new();
    if response.take(MAX_BYTES + 1).read_to_end(&mut png).is_err() || png.len() as u64 > MAX_BYTES {
        return stale;
    }
    let Some(image) = decode(&png) else {
        return stale;
    };
    if let Some(db) = db {
        let _ = db.execute(
            "INSERT OR REPLACE INTO tiles VALUES(?1, unixepoch(), ?2, ?3)",
            params![id, etag, png],
        );
        let _ = db.execute(
            "DELETE FROM tiles WHERE rowid IN (
            SELECT rowid FROM tiles ORDER BY fetched DESC, rowid DESC LIMIT -1 OFFSET 512)",
            [],
        );
    }
    Some(image)
}

fn client() -> Option<&'static Client> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Some(client);
    }
    let client = Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!(
            "BlackPearl/",
            env!("BLACKPEARL_VERSION"),
            " (+https://github.com/Svovoniks/BlackPearl; camera map)"
        ))
        .timeout(Duration::from_secs(8))
        .build()
        .ok()?;
    Some(CLIENT.get_or_init(|| client))
}

pub(super) fn fetch(root: &Path, key: Tile) -> Option<RgbaImage> {
    let pixels = tile(cache(root).ok().as_ref(), key)?;
    // Linear filtering at fractional display scales samples beyond the
    // texture's edge. Repeat the outer pixel instead of blending with the
    // transparent gap between images in the GPU atlas.
    let side = SIDE as u32;
    let edge = |i: u32| i.saturating_sub(1).min(side - 1);
    Some(RgbaImage::from_fn(side + 2, side + 2, |x, y| {
        *pixels.get_pixel(edge(x), edge(y))
    }))
}

pub(super) fn load(root: &Path, origin: (i64, i64), cancelled: &AtomicBool) -> Option<RgbaImage> {
    let db = cache(root).ok();
    compose(origin, |key| {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        tile(db.as_ref(), key)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn street_map_centres_the_location_and_wraps_the_date_line() {
        const TILES: i64 = 1 << ZOOM;
        let london = origin(Location {
            lat: 51.50073,
            lon: -0.12463,
        });
        assert_eq!(london, Some((4_191_272, 2_789_596)));
        for lat in [-90., 90.] {
            assert_eq!(origin(Location { lat, lon: 0. }), None);
        }
        for lon in [-180., 180.] {
            let corner = origin(Location { lat: 0., lon }).unwrap();
            let mut requests = Vec::new();
            let map = compose(corner, |Tile { x, y, .. }| {
                requests.push((x, y));
                Some(RgbaImage::from_pixel(
                    256,
                    256,
                    Rgba([42, y as u8, x as u8, 255]),
                ))
            })
            .unwrap();
            let mid = TILES / 2;
            assert_eq!(
                requests,
                [
                    (TILES - 1, mid - 1),
                    (0, mid - 1),
                    (TILES - 1, mid),
                    (0, mid)
                ]
            );
            // The four neighbours meet exactly under the marker, in BGRA.
            assert_eq!(map.get_pixel(127, 79).0, [42, 255, 255, 255]);
            assert_eq!(map.get_pixel(128, 79).0, [42, 255, 0, 255]);
            assert_eq!(map.get_pixel(127, 80).0, [42, 0, 255, 255]);
            assert_eq!(map.get_pixel(128, 80).0, [42, 0, 0, 255]);
        }
    }

    #[test]
    fn a_cached_map_works_without_network_and_rejects_invalid_tiles() {
        let root = tempfile::tempdir().unwrap();
        let db = cache(root.path()).unwrap();
        let png = |width| {
            let mut out = Cursor::new(Vec::new());
            RgbaImage::from_pixel(width, 256, Rgba([1, 2, 3, 255]))
                .write_to(&mut out, ImageFormat::Png)
                .unwrap();
            out.into_inner()
        };
        assert!(decode(b"not an image").is_none());
        assert!(decode(&png(257)).is_none());
        assert!(decode(&png(255)).is_none());
        let cached = decode(&png(256));
        let truncated = png(256);
        assert_eq!(
            replace_tile(None, "tile", None, &truncated[..32], cached.clone()),
            cached
        );
        assert_eq!(
            replace_tile(None, "tile", None, &b"invalid"[..], cached.clone()),
            cached
        );
        db.execute(
            "INSERT INTO tiles VALUES(?1, unixepoch(), NULL, ?2)",
            params![format!("{ZOOM}/1/2.png"), png(256)],
        )
        .unwrap();
        drop(db);
        let corner = (SIDE, SIDE * 2);
        let stopped = AtomicBool::new(false);
        let map = load(root.path(), corner, &stopped).unwrap();
        assert_eq!(map.get_pixel(128, 80).0, [3, 2, 1, 255]);
        stopped.store(true, Ordering::Relaxed);
        assert!(load(root.path(), corner, &stopped).is_none());
    }
}
