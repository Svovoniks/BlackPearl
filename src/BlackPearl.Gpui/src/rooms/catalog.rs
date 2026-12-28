//! A room offers an immutable snapshot, addressed only by opaque media IDs.
//! Media paths stay on the owner. Only the public projection below goes on wire.
use super::{
    protocol::{LibraryActivity, Wire, now_ms},
    session::{Command, Session, Update},
};
use crate::{
    browse::{
        BrowsePage,
        catalog::{self, Level, Location},
    },
    library::{Library, MediaItem, camera},
};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{HashMap, VecDeque},
    io::{Cursor, Read},
    sync::Arc,
    time::Instant,
};

pub(super) fn limit(text: &str, mut remaining: usize) -> String {
    text.chars()
        .take_while(|c| {
            let Some(n) = remaining.checked_sub(c.len_utf16()) else {
                return false;
            };
            remaining = n;
            true
        })
        .collect()
}
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.encode_utf16().count() <= 128 && !id.contains(['/', '\\', '\0'])
}
#[derive(Clone, Deserialize, Serialize, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Browse {
    pub query: String,
    pub category: u8,
    pub parent_id: Option<String>,
    pub season: Option<i32>,
    pub page: usize,
    pub home: bool,
    pub unwatched: bool,
    pub seed: i32,
}
#[derive(Clone, Deserialize, Serialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Card {
    pub id: String,
    pub title: String,
    pub caption: String,
    pub kind: String,
    pub level: String,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    pub year: Option<i32>,
    pub runtime_minutes: Option<i32>,
    pub overview: String,
    pub thumbnail: Option<String>,
    pub home_section: Option<String>,
    pub episodes: usize,
    pub position_ms: i64,
    #[serde(skip)]
    pub image: Option<Arc<gpui::Image>>,
    #[serde(skip)]
    pub local_art: Option<std::path::PathBuf>,
}
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Page {
    pub entries: Vec<Card>,
    pub total: usize,
    pub page: usize,
    pub location: String,
}
impl Page {
    fn wire(mut self, number: i64) -> Wire {
        let message = |page: &Self| Wire::new("catalog-page").number(number).with(page);
        // Include JSON escaping of the inner data string in the byte budget.
        let fits = |page: &Self| message(page).encode().is_ok_and(|s| s.len() < 62000);
        for n in [200, 100, 50, 25, 12, 6, 3, 1, 0] {
            if fits(&self) {
                break;
            }
            for c in &mut self.entries {
                c.caption = limit(&c.caption, n);
                c.overview = limit(&c.overview, n);
            }
        }
        for i in (0..self.entries.len()).rev() {
            if fits(&self) {
                break;
            }
            self.entries[i].thumbnail = None;
        }
        if fits(&self) {
            message(&self)
        } else {
            Wire::new("catalog-error")
                .number(number)
                .with_text("This library page is too large.")
        }
    }
    pub fn validated(mut self) -> Result<Self> {
        ensure!(
            self.entries.len() <= 8
                && self.page <= 100000
                && self.total <= i32::MAX as usize
                && self.location.encode_utf16().count() <= 240,
            "Invalid page"
        );
        for entry in &mut self.entries {
            ensure!(
                valid_id(&entry.id)
                    && matches!(
                        entry.level.as_str(),
                        "movie" | "series" | "episode" | "season"
                    )
                    && entry.title.encode_utf16().count() <= 180
                    && entry.caption.encode_utf16().count() <= 240
                    && entry.overview.encode_utf16().count() <= 400,
                "Invalid library entry"
            );
            entry.image = entry
                .thumbnail
                .take()
                .as_deref()
                .and_then(received_thumbnail);
        }
        Ok(self)
    }
}
fn received_thumbnail(encoded: &str) -> Option<Arc<gpui::Image>> {
    if encoded.len() > 5400 {
        return None;
    }
    let bytes = STANDARD.decode(encoded).ok()?;
    let (w, h) = image::ImageReader::with_format(Cursor::new(&bytes), image::ImageFormat::Jpeg)
        .into_dimensions()
        .ok()?;
    if w == 0 || h == 0 || w > 256 || h > 512 {
        return None;
    }
    Some(Arc::new(gpui::Image::from_bytes(
        gpui::ImageFormat::Jpeg,
        bytes,
    )))
}
// Decode only a local library poster. Discard metadata and re-encode even
// already-small JPEGs so an attached file can never hitch a ride on a poster.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Resolution {
    Thumbnail,
    Standard,
    FullHd,
}
const MAX_HD_BYTES: usize = 1_400_000;
const PACED_SIZE: usize = 24_000;
const WINDOW: usize = 2;
fn jpeg(path: &str, size: Resolution) -> Option<String> {
    const MAX: u64 = 16 * 1024 * 1024;
    if path.contains("://") || path.starts_with("\\\\") || path.starts_with("//") {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX {
        return None;
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(80 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    if size == Resolution::FullHd {
        let w = image.width().min(1920);
        let h = image.height().min(1080);
        let frame = image.thumbnail(w, h).to_rgb8();
        let mut bytes = Vec::new();
        for quality in [88, 80, 70, 60] {
            bytes.clear();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
                .encode_image(&frame)
                .ok()?;
            if bytes.len() <= MAX_HD_BYTES {
                return Some(STANDARD.encode(bytes));
            }
        }
        // Keep the transfer paced even when a detailed image only fits
        // the budget at the desktop's standard 600-pixel resolution.
    }
    let (sizes, quality, max) = if size != Resolution::Thumbnail {
        ([600, 480, 360], 88, 100000)
    } else {
        ([160, 100, 64], 65, 4000)
    };
    for w in sizes {
        let small = image.thumbnail(w, w * 2).to_rgb8();
        let mut data = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, quality)
            .encode_image(&small)
            .ok()?;
        if data.len() <= max {
            return Some(STANDARD.encode(data));
        }
    }
    None
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Artwork {
    id: String,
    level: String,
    season: Option<i32>,
    #[serde(default)]
    full_hd: bool,
}
impl Artwork {
    fn key(&self) -> String {
        format!(
            "{}:{}:{}",
            self.id,
            self.level,
            self.season.map(|n| n.to_string()).unwrap_or_default()
        )
    }
    fn chunks(&self, data: &str, number: i64) -> Vec<Wire> {
        let key = self.key();
        let (size, limit) = if self.full_hd {
            (PACED_SIZE, 80)
        } else {
            (8000, 25)
        };
        let data = if data.len() <= size * limit { data } else { "" };
        let count = data.len().div_ceil(size).max(1);
        (0..count)
            .map(|index| {
                let part = &data[index * size..data.len().min((index + 1) * size)];
                let payload =
                    json!({"key":key,"index":index,"count":count,"paced":self.full_hd,"data":part});
                Wire::new("catalog-artwork-chunk")
                    .number(number)
                    .with(&payload)
            })
            .collect()
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct DrawRequest {
    pub kind: Option<String>,
    pub length: usize,
    pub seed: i32,
    pub current: Option<String>,
    pub redraw: bool,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Draw {
    pub entry: Option<Card>,
    pub matches: usize,
    pub unseen: usize,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct View {
    pub browse: Browse,
    pub loaded_count: usize,
    #[serde(default)]
    pub scroll_fraction: f64,
    pub selected_id: Option<String>,
    pub hovered_id: Option<String>,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Pointer {
    pub x: f32,
    pub y: f32,
    pub card_id: Option<String>,
    #[serde(default)]
    pub card_x: f32,
    #[serde(default)]
    pub card_y: f32,
}
impl Pointer {
    fn valid(&self) -> bool {
        [self.x, self.y, self.card_x, self.card_y]
            .iter()
            .all(|n| (0.0..=1.0).contains(n))
            && self.card_id.as_deref().is_none_or(valid_id)
    }
}

pub(super) struct Visitor {
    pub id: String,
    pub name: String,
    pub view: Option<View>,
    pub offers: Arc<Offers>,
}

// Home groups versions, unlike ordinary guest browsing. Resolve watch history
// and the preferred copy before stripping private identities and paths. Only
// ranking and playback facts survive, indexed into the public catalog.
struct HomeTitle {
    key: String,
    main: usize,
    started: bool,
}

#[derive(Default)]
struct Home {
    titles: Vec<HomeTitle>,
    // File indices for Continue, title indices for the full Unwatched list.
    continuing: Vec<usize>,
    unwatched: Vec<usize>,
}

fn home_titles(items: Vec<MediaItem>) -> (Home, Vec<MediaItem>) {
    use std::cmp::Reverse;

    let db = catalog::Catalog::new(items);
    // Offline versions contribute watched marks and play times, but can never
    // be offered, selected, or used for their artwork. Map only online files
    // to the indices they will have after retain() below.
    let mut indices = vec![None; db.items.len()];
    let online = db.items.iter().enumerate().filter(|(_, m)| m.available);
    for (index, (original, _)) in online.enumerate() {
        indices[original] = Some(index);
    }

    let mut home = Home::default();
    let mut continuing = Vec::new();
    let mut newest = Vec::new();
    for c in &db.titles {
        let Some(main) = indices[c.main] else {
            continue;
        };
        let m = &db.items[c.main];
        let title = home.titles.len();
        home.titles.push(HomeTitle {
            key: m.title_key(),
            main,
            started: c.started,
        });
        if c.home_unwatched {
            newest.push((title, c.added));
        } else if !c.hidden
            && let Some(next) = c.next.and_then(|i| indices[i])
        {
            continuing.push((next, c.last_played));
        }
    }
    // The offer is immutable. Sort once so browsing further pages of the
    // full Unwatched list only materializes the requested cards.
    continuing.sort_by_key(|&(_, played)| Reverse(played));
    home.continuing = continuing
        .into_iter()
        .take(20)
        .map(|(next, _)| next)
        .collect();
    newest.sort_by_key(|&(title, added)| (Reverse(added), &home.titles[title].key));
    home.unwatched = newest.into_iter().map(|(title, _)| title).collect();

    // Move the media into the ordinary catalog without cloning the library
    // or retaining a second copy of the owner's metadata.
    let mut items = db.items;
    items.retain(|m| m.available);
    (home, items)
}

pub(super) struct Offers {
    folders: Option<tokio::sync::watch::Receiver<camera::Folders>>,
    db: catalog::Catalog,
    home: Home,
    paths: HashMap<String, String>,
}
impl Offers {
    pub fn load(library: &Library) -> Result<Arc<Self>> {
        // Subscribe before reading. A change during the read or while this
        // offer is waiting in the command queue invalidates the whole snapshot.
        let folders = library.camera_folders.subscribe();
        Ok(Self::build(library.all()?, Some(folders)))
    }
    pub(super) fn current(&self) -> bool {
        self.folders
            .as_ref()
            .is_none_or(|folders| matches!(folders.has_changed(), Ok(false)))
    }
    #[cfg(any(test, debug_assertions))]
    pub fn new(items: Vec<MediaItem>) -> Arc<Self> {
        Self::build(items, None)
    }
    fn build(
        mut items: Vec<MediaItem>,
        folders: Option<tokio::sync::watch::Receiver<camera::Folders>>,
    ) -> Arc<Self> {
        items.retain(|m| {
            !m.is_virtual && !m.is_extra && m.extra_of.is_none() && !m.is_music() && valid_id(&m.id)
        });
        let (home, mut items) = home_titles(items);
        let mut paths = HashMap::new();
        for m in &mut items {
            paths.insert(m.id.clone(), std::mem::take(&mut m.path));
            // Keep series identities while listing film copies separately.
            m.show_id = Some(m.show_key());
            m.metadata_id = None;
            m.provider_ids.clear();
            m.provider_title = None;
            m.preferred_version = None;
            m.airs_after_season = None;
        }
        Arc::new(Self {
            folders,
            db: catalog::Catalog::new(items),
            home,
            paths,
        })
    }
    pub(super) fn location(&self, b: &Browse) -> Result<String> {
        ensure!(
            b.category <= 3 && b.page <= 100000 && b.query.encode_utf16().count() <= 100,
            "Invalid library search."
        );
        if let Some(id) = &b.parent_id {
            let parent = self
                .db
                .title(id)
                .ok_or_else(|| anyhow::anyhow!("This title is no longer available."))?;
            ensure!(
                self.db.items[parent.main].series.is_some(),
                "Invalid library folder."
            );
            let suffix = b
                .season
                .map(|n| format!(" · Season {n}"))
                .unwrap_or_default();
            return Ok(limit(&format!("{}{suffix}", parent.title), 240));
        }
        Ok(if b.home {
            "Home"
        } else if b.unwatched {
            "Unwatched"
        } else {
            "All titles"
        }
        .into())
    }
    fn children(&self, id: &str, season: Option<i32>) -> Vec<catalog::Card> {
        if self.db.title(id).is_none() {
            return vec![];
        }
        let mut loc = Location::new(BrowsePage::Library);
        loc.series = Some(id.into());
        loc.season = season;
        self.db.browse(&loc)
    }
    fn entry(&self, c: &catalog::Card, section: Option<&str>, local: bool) -> Card {
        let m = &self.db.items[c.main];
        let (level, season) = match c.level {
            Level::Title if m.series.is_some() => ("series", None),
            Level::Title => ("movie", None),
            Level::Season(s) => ("season", Some(s)),
            Level::File => ("episode", m.season),
        };
        Card {
            id: m.id.clone(),
            title: limit(&c.title, 180),
            caption: limit(&c.caption, 240),
            kind: m.kind.clone(),
            level: level.into(),
            season,
            episode: m.episode,
            year: m.year,
            overview: limit(m.detail_overview().unwrap_or_default(), 400),
            runtime_minutes: m.runtime_minutes,
            thumbnail: if local {
                None
            } else {
                c.art
                    .as_deref()
                    .and_then(|path| jpeg(path, Resolution::Thumbnail))
            },
            local_art: if local {
                c.art.as_deref().map(Into::into)
            } else {
                None
            },
            home_section: section.map(str::to_string),
            episodes: if section.is_some() && m.series.is_some() {
                c.files.len()
            } else {
                0
            },
            // The library snapshot maps watched titles to their rewatch
            // position. Only Continue cards expose that position.
            position_ms: if section == Some("continue") {
                m.position_ms.max(0)
            } else {
                0
            },
            image: None,
        }
    }
    pub(super) fn draw(&self, request: DrawRequest) -> Result<Draw> {
        use sha2::{Digest, Sha256};
        let kind = match request.kind.as_deref() {
            None => 0,
            Some("Movie") => 1,
            Some("Show") => 2,
            Some("Anime") => 3,
            _ => anyhow::bail!("Invalid random pick."),
        };
        ensure!(
            request.length <= 3 && request.current.as_deref().is_none_or(valid_id),
            "Invalid random pick."
        );
        let choices = [kind, request.length, 0];
        let mut unseen = 0;
        let mut matches = 0;
        let mut pick = None;
        let mut current = None;
        let mut rank = None;
        for title in &self.home.titles {
            if title.started {
                continue;
            }
            unseen += 1;
            let i = self.db.title_for[&title.main];
            if !self.db.matches_pick(i, choices) {
                continue;
            }
            matches += 1;
            let c = &self.db.titles[i];
            let item = &self.db.items[c.main];
            if request.current.as_deref() == Some(&item.id) {
                current = Some(c);
                continue;
            }
            let key = Sha256::digest(format!("{}:draw:{}", request.seed, title.key));
            if rank.is_none_or(|old| key < old) {
                rank = Some(key);
                pick = Some(c);
            }
        }
        let selected = if request.redraw {
            pick.or(current)
        } else {
            current.or(pick)
        };
        Ok(Draw {
            entry: selected.map(|c| self.entry(c, Some("draw"), false)),
            matches,
            unseen,
        })
    }
    fn describe_view(&self, view: &View) -> Result<String> {
        ensure!(
            view.loaded_count <= 100000
                && (0.0..=1.0).contains(&view.scroll_fraction)
                && [&view.selected_id, &view.hovered_id]
                    .into_iter()
                    .flatten()
                    .all(|id| self.paths.contains_key(id)),
            "Invalid library view."
        );
        self.location(&view.browse)
    }
    pub(super) fn page(&self, b: Browse) -> Result<Page> {
        self.cards(b, None)
    }
    pub(super) fn mirror(&self, view: &View) -> Result<Page> {
        self.describe_view(view)?;
        self.cards(view.browse.clone(), Some(view.loaded_count))
    }
    fn cards(&self, b: Browse, local: Option<usize>) -> Result<Page> {
        let location = self.location(&b)?;
        if b.home || b.unwatched {
            return Ok(self.home_page(&b, location, local));
        }
        let q = b.query.trim().to_lowercase();
        let kind = ["", "Movie", "Show", "Anime"][b.category as usize];
        let children = b.parent_id.as_ref().map(|id| self.children(id, b.season));
        let source = children.as_ref().unwrap_or(&self.db.titles);
        let cards: Vec<_> = source
            .iter()
            .filter(|c| {
                let m = &self.db.items[c.main];
                (kind.is_empty() || kind == m.kind)
                    && (q.is_empty()
                        || [&c.title, &c.caption, &m.title]
                            .iter()
                            .any(|s| s.to_lowercase().contains(&q)))
            })
            .collect();
        Ok(page_of(&b, location, local, &cards, |card| {
            self.entry(card, None, local.is_some())
        }))
    }

    fn home_page(&self, b: &Browse, location: String, local: Option<usize>) -> Page {
        use sha2::{Digest, Sha256};
        let home = &self.home;
        let title = |i: usize| &self.db.titles[self.db.title_for[&i]];
        if b.unwatched {
            return page_of(b, location, local, &home.unwatched, |&i| {
                self.entry(
                    title(home.titles[i].main),
                    Some("unwatched"),
                    local.is_some(),
                )
            });
        }
        let rank = |c: &HomeTitle, section: &str| {
            Sha256::digest(format!("{}:{section}:{}", b.seed, c.key))
        };
        let mut cards: Vec<_> = home.continuing.iter().map(|&i| (i, "continue")).collect();
        for kind in ["Anime", "Show", "Movie"] {
            let mut suggestions: Vec<_> = home
                .titles
                .iter()
                .filter(|c| !c.started && self.db.items[c.main].kind == kind)
                .collect();
            suggestions.sort_by_cached_key(|c| rank(c, "suggestions"));
            cards.extend(
                suggestions
                    .into_iter()
                    .take(7)
                    .map(|c| (c.main, "suggestions")),
            );
        }
        if let Some(c) = home.titles.iter().min_by_key(|c| rank(c, "mystery")) {
            cards.push((c.main, "mystery"));
        }
        let mut unseen = 0;
        for &i in &home.unwatched {
            let c = &home.titles[i];
            if !c.started {
                unseen += 1;
                if unseen > 30 {
                    continue;
                }
            }
            cards.push((c.main, "unwatched"));
        }
        page_of(b, location, local, &cards, |&(index, section)| {
            // Always resolve the complete public card for the exact file. A
            // resume target may differ from the preferred film or episode.
            if section == "continue"
                && let Some(series) = &self.db.items[index].series
            {
                let episode = self.db.card(vec![index], Level::File);
                let mut entry = self.entry(&episode, Some(section), local.is_some());
                entry.title = limit(&format!("{series} · {}", entry.title), 180);
                return entry;
            }
            self.entry(title(index), Some(section), local.is_some())
        })
    }
    fn artwork(&self, a: Artwork, number: i64) -> Vec<Wire> {
        let data = self
            .db
            .by_id
            .get(&a.id)
            .and_then(|&i| {
                let m = &self.db.items[i];
                let art = match a.level.as_str() {
                    "movie" if m.series.is_none() => self.db.title(&a.id)?.art.clone(),
                    "series" if m.series.is_some() => self.db.title(&a.id)?.art.clone(),
                    "season" if m.series.is_some() => {
                        self.children(&a.id, None)
                            .into_iter()
                            .find(|c| matches!(c.level,Level::Season(s) if Some(s)==a.season))?
                            .art
                    }
                    "episode" if m.series.is_some() => self.db.card(vec![i], Level::File).art,
                    _ => None,
                }?;
                jpeg(
                    &art,
                    if a.full_hd {
                        Resolution::FullHd
                    } else {
                        Resolution::Standard
                    },
                )
            })
            .unwrap_or_default();
        a.chunks(&data, number)
    }
    fn start(&self, id: &str, resume: bool) -> Option<Command> {
        if !self.current() {
            return None;
        }
        let m = &self.db.items[*self.db.by_id.get(id)?];
        Some(Command::Start(
            self.paths.get(id)?.clone(),
            m.queue_title(),
            if resume { m.position_ms.max(0) } else { 0 },
        ))
    }
}

fn page_of<T>(
    b: &Browse,
    location: String,
    local: Option<usize>,
    cards: &[T],
    entry: impl Fn(&T) -> Card,
) -> Page {
    let page = if local.is_some() {
        0
    } else {
        b.page.min(cards.len().saturating_sub(1) / 8)
    };
    let entries = cards
        .iter()
        .skip(page * 8)
        .take(local.unwrap_or(8))
        .map(entry)
        .collect();
    Page {
        entries,
        total: cards.len(),
        page,
        location,
    }
}

enum Work {
    Page(Browse),
    Draw(DrawRequest),
    Art(Artwork),
}
pub(super) struct Completed {
    generation: u64,
    paced: bool,
    messages: Vec<Wire>,
}
struct Upload {
    number: i64,
    touched: Instant,
    chunks: std::vec::IntoIter<Wire>,
}
#[derive(Default)]
pub(super) struct Catalog {
    uploads: VecDeque<Upload>,
    pub offers: Option<Arc<Offers>>,
    pub lease: Option<(String, String, Instant)>,
    pub viewing: Option<String>,
    pub viewing_active: bool,
    limits: HashMap<String, (Instant, u16)>,
    pointer_limits: HashMap<String, (Instant, u16)>,
    pub pointers: std::collections::HashSet<String>,
    location: String,
    view: Option<View>,
    query: String,
    generation: u64,
    jobs: VecDeque<(i64, Work)>,
    pub running: Option<tokio::task::JoinHandle<Completed>>,
}
impl Catalog {
    pub(super) fn shared(&self) -> bool {
        self.offers.as_ref().is_some_and(|offers| offers.current())
    }
    pub fn forget(&mut self, id: &str) {
        self.limits.remove(id);
        self.pointer_limits.remove(id);
        self.pointers.remove(id);
        if self.viewing.as_deref() == Some(id) {
            self.viewing = None;
            self.viewing_active = false;
        }
    }
    fn admit(&mut self, id: &str) -> bool {
        Self::within(&mut self.limits, id, 80)
    }
    fn within(limits: &mut HashMap<String, (Instant, u16)>, id: &str, limit: u16) -> bool {
        let (start, count) = limits.entry(id.to_owned()).or_insert((Instant::now(), 0));
        if start.elapsed().as_secs() >= 1 {
            *start = Instant::now();
            *count = 0;
        }
        *count = count.saturating_add(1);
        *count <= limit
    }
    pub fn expire_uploads(&mut self) {
        self.uploads.retain(|u| u.touched.elapsed().as_secs() < 30);
    }
    // The WPF peer acknowledges each paced chunk. Two outstanding chunks
    // allow a continuous transfer without queuing an entire JPEG ahead of controls.
    fn window(&mut self, mut messages: Vec<Wire>) -> Vec<Wire> {
        self.expire_uploads();
        let Some(first) = messages.first() else {
            return messages;
        };
        let number = first.number;
        self.uploads.retain(|u| u.number != number);
        if messages.len() > WINDOW {
            if self.uploads.len() >= 2 {
                self.uploads.pop_front();
            }
            self.uploads.push_back(Upload {
                number,
                touched: Instant::now(),
                chunks: messages.split_off(WINDOW).into_iter(),
            });
        }
        messages
    }
    fn acknowledge(&mut self, viewer: &str, number: i64) -> Option<Wire> {
        if !self.owns(viewer) {
            return None;
        }
        self.expire_uploads();
        let i = self.uploads.iter().position(|u| u.number == number)?;
        let upload = &mut self.uploads[i];
        upload.touched = Instant::now();
        let next = upload.chunks.next();
        if upload.chunks.len() == 0 {
            self.uploads.remove(i);
        }
        next
    }
    pub fn release(&mut self) {
        self.uploads.clear();
        self.view = None;
        self.lease = None;
        self.generation = self.generation.wrapping_add(1);
        self.jobs.clear();
    }
    fn owns(&self, id: &str) -> bool {
        self.lease
            .as_ref()
            .is_some_and(|(owner, _, at)| owner == id && at.elapsed().as_secs() < 45)
    }
    pub fn advance(&mut self) {
        if self.running.is_some() {
            return;
        }
        let Some((number, work)) = self.jobs.pop_front() else {
            return;
        };
        let Some(offers) = self.offers.clone() else {
            return;
        };
        let generation = self.generation;
        self.running = Some(tokio::task::spawn_blocking(move || {
            let paced = matches!(&work, Work::Art(a) if a.full_hd);
            let messages = match work {
                Work::Page(b) => {
                    vec![offers.page(b).map(|p| p.wire(number)).unwrap_or_else(|_| {
                        Wire::new("catalog-error")
                            .number(number)
                            .with_text("Invalid library search.")
                    })]
                }
                Work::Draw(request) => vec![
                    offers
                        .draw(request)
                        .map(|d| Wire::new("catalog-drawn").number(number).with(&d))
                        .unwrap_or_else(|_| {
                            Wire::new("catalog-error")
                                .number(number)
                                .with_text("Invalid random pick.")
                        }),
                ],
                Work::Art(a) => offers.artwork(a, number),
            };
            Completed {
                generation,
                paced,
                messages,
            }
        }));
    }
    pub fn activity(&self) -> Option<LibraryActivity> {
        let (id, name, renewed) = self.lease.as_ref()?;
        Some(LibraryActivity {
            peer: id.clone(),
            name: name.clone(),
            location: self.location.clone(),
            query: self.query.clone(),
            updated_at: now_ms() - renewed.elapsed().as_millis() as i64,
        })
    }
    pub fn share(&self) -> Wire {
        let msg = Wire::new("catalog-share").number(i64::from(self.shared()) | 2 | 4);
        if let Some(activity) = self.activity() {
            msg.with(&activity)
        } else {
            msg
        }
    }
}
impl Session {
    pub(super) async fn publish_catalog(&mut self) {
        let msg = self.catalog.share();
        for (_, p) in self
            .peers
            .iter()
            .filter(|(id, p)| p.negotiated && self.roster.permitted(id))
        {
            let _ = p.send(&msg).await;
        }
        self.tell_owner();
        if self.me.host {
            self.broadcast_state().await;
        }
    }
    fn tell_owner(&self) {
        let visitor = self.catalog.lease.as_ref().and_then(|(id, name, _)| {
            Some(Visitor {
                id: id.clone(),
                name: name.clone(),
                view: self.catalog.view.clone(),
                offers: self.catalog.offers.clone()?,
            })
        });
        let _ = self.tx.try_send(Update::Browser(visitor));
    }
    pub(super) async fn catalog_ready(&mut self, done: Completed) {
        let Some((id, _, _)) = &self.catalog.lease else {
            return;
        };
        if !self.catalog.shared()
            || done.generation != self.catalog.generation
            || !self.catalog.owns(id)
            || !self.roster.permitted(id)
        {
            return;
        }
        if let Some(p) = self.peers.get(id).filter(|p| p.negotiated) {
            let messages = if done.paced {
                self.catalog.window(done.messages)
            } else {
                done.messages
            };
            for msg in messages {
                if p.send(&msg).await.is_err() {
                    break;
                }
            }
        }
    }
    pub(super) async fn catalog_message(&mut self, id: &str, msg: Wire) -> Result<()> {
        let Some(person) = self.roster.people.iter().find(|p| p.approved && p.id == id) else {
            return Ok(());
        };
        // Folder ownership can change before the UI's replacement Share
        // arrives. Drop the old lease, queued work and paced artwork as well.
        if self.catalog.offers.is_some() && !self.catalog.shared() {
            self.catalog.offers = None;
            self.catalog.release();
        }
        match msg.kind.as_str() {
            "artwork-ack" => {
                if let Some(next) = self.catalog.acknowledge(id, msg.number)
                    && let Some(p) = self.peers.get(id).filter(|p| p.negotiated)
                {
                    p.send(&next).await?;
                }
                return Ok(());
            }
            "catalog-share" => {
                if msg.number & 4 != 0 {
                    self.catalog.pointers.insert(id.into());
                } else {
                    self.catalog.pointers.remove(id);
                }
                if self.catalog.viewing.as_deref() == Some(id) {
                    let owns = msg
                        .read::<serde_json::Value>()
                        .ok()
                        .is_some_and(|v| v["peer"].as_str() == Some(self.me.peer.as_str()));
                    if self.catalog.viewing_active && !owns {
                        self.catalog.viewing = None;
                        let _ = self.tx.try_send(Update::CatalogEnded(id.into()));
                    }
                    self.catalog.viewing_active = owns;
                }
                let _ = self
                    .tx
                    .try_send(Update::Sharing(id.into(), msg.number & 1 == 1));
                return Ok(());
            }
            "catalog-page"
            | "catalog-error"
            | "catalog-started"
            | "catalog-artwork-chunk"
            | "catalog-drawn" => {
                if self.catalog.viewing.as_deref() == Some(id) {
                    let _ = self.tx.try_send(Update::Catalog(id.into(), msg));
                }
                return Ok(());
            }
            "catalog-pointer" => {
                if self.catalog.owns(id)
                    && Catalog::within(&mut self.catalog.pointer_limits, id, 30)
                {
                    let pointer = msg.read::<Pointer>().ok().filter(Pointer::valid);
                    let _ = self.tx.try_send(Update::Pointer(id.into(), pointer));
                }
                return Ok(());
            }
            _ => {}
        }
        ensure!(self.catalog.admit(id), "Too many room commands.");
        if self
            .catalog
            .lease
            .as_ref()
            .is_some_and(|(who, _, _)| !self.catalog.owns(who) || !self.roster.permitted(who))
        {
            self.catalog.release();
        }
        let owns = self.catalog.owns(id);
        let error = |s: &str| Wire::new("catalog-error").number(msg.number).with_text(s);
        let reply = if self.catalog.offers.is_none() {
            error("They have turned off library sharing.")
        } else if self.catalog.lease.is_some() && !owns {
            error("Someone else is browsing. Try again when they finish.")
        } else {
            match msg.kind.as_str() {
                "catalog-release" if owns => {
                    self.catalog.release();
                    self.publish_catalog().await;
                    return Ok(());
                }
                "catalog-draw" if owns => {
                    let request = if msg.data.is_none() {
                        Some(DrawRequest::default())
                    } else {
                        msg.read::<DrawRequest>().ok()
                    };
                    if let Some(request) = request {
                        self.catalog
                            .jobs
                            .retain(|(_, work)| !matches!(work, Work::Draw(_)));
                        self.catalog
                            .jobs
                            .push_back((msg.number, Work::Draw(request)));
                        return Ok(());
                    }
                    error("Invalid random pick.")
                }
                "catalog-follow" if owns => {
                    if let Ok(view) = msg.read::<View>()
                        && let Ok(location) =
                            self.catalog.offers.as_ref().unwrap().describe_view(&view)
                    {
                        let changed = self.catalog.location != location
                            || self.catalog.query != view.browse.query;
                        self.catalog.location = location;
                        self.catalog.query = view.browse.query.clone();
                        self.catalog.view = Some(view);
                        self.catalog.lease = Some((id.into(), person.name.clone(), Instant::now()));
                        if changed {
                            self.publish_catalog().await;
                        } else {
                            self.tell_owner();
                        }
                        return Ok(());
                    }
                    error("Invalid library view.")
                }
                "catalog-view" if owns && msg.data.is_none() => {
                    let catalog = self.catalog.offers.as_ref().unwrap();
                    if let Some(i) = msg.target.as_ref().and_then(|id| catalog.db.by_id.get(id)) {
                        self.catalog.location = limit(&catalog.db.items[*i].queue_title(), 240);
                        self.catalog.query.clear();
                        self.catalog.lease = Some((id.into(), person.name.clone(), Instant::now()));
                        self.publish_catalog().await;
                    }
                    return Ok(());
                }
                "catalog-browse" | "catalog-view" if msg.kind == "catalog-browse" || owns => {
                    let Ok((b, location)) = msg.read::<Browse>().and_then(|b| {
                        let location = self.catalog.offers.as_ref().unwrap().location(&b)?;
                        Ok((b, location))
                    }) else {
                        return self.peers[id].send(&error("Invalid library search.")).await;
                    };
                    self.catalog.lease = Some((id.into(), person.name.clone(), Instant::now()));
                    self.catalog.location = location;
                    self.catalog.query = b.query.clone();
                    // Keep following the existing page while the next one loads.
                    if b.page == 0 {
                        self.catalog.view = None;
                    }
                    if msg.kind == "catalog-view" {
                        self.publish_catalog().await;
                        return Ok(());
                    }
                    // A newer page supersedes queued, unrendered ones.
                    self.catalog
                        .jobs
                        .retain(|(_, work)| !matches!(work, Work::Page(_)));
                    self.catalog.jobs.push_front((msg.number, Work::Page(b)));
                    self.publish_catalog().await;
                    return Ok(());
                }
                "catalog-renew" if owns => {
                    if let Some((_, _, at)) = &mut self.catalog.lease {
                        *at = Instant::now()
                    }
                    return Ok(());
                }
                "catalog-watch" if owns => {
                    if let Some(cmd) = self.catalog.offers.as_ref().and_then(|o| {
                        o.start(
                            msg.target.as_deref().unwrap_or_default(),
                            msg.text.as_deref() == Some("resume"),
                        )
                    }) {
                        if self.command(cmd).await.is_ok() {
                            Wire::new("catalog-started")
                                .number(msg.number)
                                .to(msg.target.as_deref().unwrap_or_default())
                        } else {
                            error("That video could not be opened.")
                        }
                    } else {
                        error("This video is no longer available.")
                    }
                }
                "catalog-artwork" if owns => {
                    if let Ok(art) = msg.read::<Artwork>()
                        && valid_id(&art.id)
                        && matches!(
                            art.level.as_str(),
                            "movie" | "series" | "season" | "episode"
                        )
                        && self.catalog.jobs.len() < 12
                    {
                        if art.full_hd && self.artwork_busy() {
                            return self.peers[id].send(&art.chunks("", msg.number)[0]).await;
                        }
                        self.catalog.jobs.push_back((msg.number, Work::Art(art)));
                        return Ok(());
                    }
                    error("Artwork is unavailable.")
                }
                _ => error("Library browsing ended. Try again."),
            }
        };
        self.peers[id].send(&reply).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn film(index: usize) -> MediaItem {
        MediaItem {
            id: format!("film-{index}"),
            title: format!("Film {index}"),
            path: format!("/private/directory/{index}.mp4"),
            year: Some(2001),
            runtime_minutes: Some(107),
            ..Default::default()
        }
    }
    fn episode(season: i32, episode: i32) -> MediaItem {
        MediaItem {
            id: format!("s{season}e{episode}"),
            kind: "Show".into(),
            series: Some("Northern lights".into()),
            episode_title: Some(format!("Chapter {episode}")),
            season: Some(season),
            episode: Some(episode),
            ..film(episode as usize)
        }
    }

    #[test]
    fn guest_browses_hierarchy_searches_public_text_and_opens_only_offered_files() {
        let mut a = film(1);
        a.provider_ids.insert("tmdb".into(), "number".into());
        let mut b = film(2);
        b.provider_ids = a.provider_ids.clone();
        let db = Offers::new(vec![
            a,
            b,
            episode(1, 1),
            episode(1, 2),
            episode(2, 1),
            MediaItem {
                is_virtual: true,
                ..film(3)
            },
            MediaItem {
                is_extra: true,
                ..film(4)
            },
            MediaItem {
                available: false,
                ..film(5)
            },
            MediaItem {
                kind: "Music".into(),
                ..film(6)
            },
            MediaItem {
                extra_of: Some("film-1".into()),
                ..film(7)
            },
        ]);
        let page = db.page(Default::default()).unwrap();
        assert_eq!(page.total, 3);
        assert!(!page.wire(4).encode().unwrap().contains("/private"));
        let query = |text: &str, category| {
            db.page(Browse {
                query: text.into(),
                category,
                ..Default::default()
            })
            .unwrap()
        };
        assert_eq!(query("private", 0).total, 0);
        assert_eq!(query("  2001 ", 1).total, 2);
        assert_eq!(query("Northern", 3).total, 0);
        let shows = query(" NORTHERN ", 2);
        assert_eq!(shows.total, 1);
        assert_eq!(shows.entries[0].level, "series");
        assert_eq!(shows.entries[0].season, None);
        let seasons = db
            .page(Browse {
                parent_id: Some(shows.entries[0].id.clone()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(seasons.total, 2);
        assert_eq!(seasons.entries[0].level, "season");
        let files = db
            .page(Browse {
                parent_id: Some(seasons.entries[0].id.clone()),
                season: seasons.entries[0].season,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(files.total, 2);
        assert_eq!(files.entries[1].level, "episode");
        assert_eq!(files.entries[1].id, "s1e2");
        assert_eq!(files.location, "Northern lights · Season 1");
        assert!(db.start("/private/directory/2.mp4", true).is_none());
        for i in 3..=7 {
            assert!(db.start(&format!("film-{i}"), false).is_none())
        }
        assert!(
            matches!(db.start("s1e2",false),Some(Command::Start(path,_,0)) if path=="/private/directory/2.mp4")
        );
    }

    #[test]
    fn home_resume_and_hidden_unwatched_are_distinct_from_library_pages() {
        let db = Offers::new(vec![
            MediaItem {
                position_ms: 22000,
                last_played: 15,
                ..episode(1, 1)
            },
            MediaItem {
                position_ms: 25000,
                last_played: 17,
                hidden_at: 17,
                ..film(2)
            },
            MediaItem {
                watched: true,
                position_ms: 60000,
                ..film(3)
            },
            film(4),
        ]);
        let home = db
            .page(Browse {
                home: true,
                ..Default::default()
            })
            .unwrap();
        let resume = &home.entries[0];
        assert_eq!(resume.home_section.as_deref(), Some("continue"));
        assert_eq!(resume.id, "s1e1");
        assert_eq!(resume.position_ms, 22000);
        assert!(matches!(
            db.start(&resume.id, true),
            Some(Command::Start(_, _, 22000))
        ));
        assert!(matches!(
            db.start(&resume.id, false),
            Some(Command::Start(_, _, 0))
        ));
        let rewatch = &home.entries[1];
        assert_eq!(rewatch.id, "film-3");
        assert_eq!(rewatch.home_section.as_deref(), Some("continue"));
        assert_eq!(rewatch.position_ms, 60000);
        assert!(matches!(
            db.start(&rewatch.id, true),
            Some(Command::Start(_, _, 60000))
        ));
        assert!(matches!(
            db.start(&rewatch.id, false),
            Some(Command::Start(_, _, 0))
        ));
        let unstarted = db
            .page(Browse {
                unwatched: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(unstarted.total, 2);
        assert!(
            unstarted
                .entries
                .iter()
                .all(|c| matches!(c.id.as_str(), "film-2" | "film-4"))
        );
        assert!(
            db.page(Default::default())
                .unwrap()
                .entries
                .iter()
                .all(|c| c.position_ms == 0)
        );
    }

    fn version(id: &str) -> MediaItem {
        MediaItem {
            id: id.into(),
            title: format!("Example {id}"),
            path: format!("/private/Film {id}.mkv"),
            overview: Some(format!("{id} description")),
            provider_ids: HashMap::from([("tmdb".into(), "987612345".into())]),
            local_poster_url: Some("https://example.invalid/private-token".into()),
            preferred_version: Some("HD".into()),
            ..Default::default()
        }
    }

    fn home(offers: &Offers) -> Page {
        offers
            .page(Browse {
                home: true,
                ..Default::default()
            })
            .unwrap()
    }

    fn unwatched(offers: &Offers) -> Page {
        offers
            .page(Browse {
                unwatched: true,
                ..Default::default()
            })
            .unwrap()
    }

    #[test]
    fn room_home_resumes_one_exact_film_copy_even_when_another_is_pinned() {
        let dir = tempfile::tempdir().unwrap();
        let mut hd = version("HD");
        hd.position_ms = 24_000;
        hd.last_played = 2;
        hd.year = Some(2001);
        hd.runtime_minutes = Some(95);
        let mut uhd = version("UHD");
        uhd.position_ms = 42_000;
        uhd.last_played = 4;
        uhd.year = Some(2002);
        uhd.runtime_minutes = Some(105);
        for (file, color) in [(&mut hd, [190, 0, 0]), (&mut uhd, [0, 0, 190])] {
            let path = dir.path().join(format!("private-{}.png", file.id));
            image::RgbImage::from_pixel(80, 120, image::Rgb(color))
                .save(&path)
                .unwrap();
            file.poster = Some(path.to_string_lossy().into_owned());
        }
        let art = uhd.poster.clone().unwrap();
        for pinned in [false, true] {
            let offers = Offers::new(
                [hd.clone(), uhd.clone()]
                    .into_iter()
                    .map(|mut file| {
                        if !pinned {
                            file.preferred_version = None;
                        }
                        file
                    })
                    .collect(),
            );
            let ordinary = offers.page(Browse::default()).unwrap();
            assert_eq!(ordinary.total, 2);
            assert!(ordinary.entries.iter().all(|c| c.position_ms == 0));
            let page = home(&offers);
            let rows: Vec<_> = page
                .entries
                .iter()
                .filter(|c| c.home_section.as_deref() == Some("continue"))
                .collect();
            assert_eq!(rows.len(), 1);
            let resume = rows[0];
            assert_eq!((resume.id.as_str(), resume.position_ms), ("UHD", 42_000));
            assert_eq!(resume.title, "Example UHD");
            assert_eq!(resume.overview, "UHD description");
            assert!(resume.caption.contains("2002"));
            assert_eq!(
                (resume.year, resume.runtime_minutes),
                (Some(2002), Some(105))
            );
            assert_eq!(resume.thumbnail, jpeg(&art, Resolution::Thumbnail));
            assert_ne!(resume.thumbnail, ordinary.entries[0].thumbnail);
            let preview = offers
                .mirror(&View {
                    browse: Browse {
                        home: true,
                        ..Default::default()
                    },
                    loaded_count: 2,
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(
                preview.entries[0].local_art.as_deref(),
                Some(std::path::Path::new(&art))
            );
            let chunks = offers.artwork(
                Artwork {
                    id: resume.id.clone(),
                    level: "movie".into(),
                    season: None,
                    full_hd: true,
                },
                -1,
            );
            let full: String = chunks
                .iter()
                .map(|c| {
                    c.read::<serde_json::Value>().unwrap()["data"]
                        .as_str()
                        .unwrap()
                        .to_owned()
                })
                .collect();
            assert_eq!(Some(full), jpeg(&art, Resolution::FullHd));
            assert!(
                matches!(offers.start(&resume.id,true),Some(Command::Start(path,_,42_000)) if path==uhd.path)
            );
            assert!(
                matches!(offers.start(&resume.id,false),Some(Command::Start(path,_,0)) if path==uhd.path)
            );
            let pick = page
                .entries
                .iter()
                .find(|c| c.home_section.as_deref() == Some("mystery"))
                .unwrap();
            assert_eq!(pick.id, if pinned { "HD" } else { "UHD" });
            assert_eq!(pick.position_ms, 0);
            assert!(unwatched(&offers).entries.is_empty());
            assert_eq!(offers.draw(Default::default()).unwrap().unseen, 0);
            for page in [page, ordinary, preview] {
                let packet = page.wire(1).encode().unwrap();
                assert!(
                    !packet.contains("private")
                        && !packet.contains("987612345")
                        && !packet.contains("tmdb")
                );
            }
        }
    }

    #[test]
    fn room_home_and_draw_count_titles_while_guest_browsing_keeps_copies() {
        let hd = version("HD");
        let mut uhd = version("UHD");
        uhd.added_at = 30;
        let offers = Offers::new(vec![
            hd.clone(),
            uhd.clone(),
            MediaItem {
                added_at: 20,
                ..film(8)
            },
        ]);
        assert_eq!(offers.page(Browse::default()).unwrap().total, 3);
        let page = unwatched(&offers);
        assert_eq!(page.total, 2);
        assert_eq!(page.entries[0].id, "HD");
        let draw = offers
            .draw(DrawRequest {
                current: Some("HD".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!((draw.unseen, draw.matches), (2, 2));
        assert_eq!(draw.entry.unwrap().id, "HD");
        let page = home(&offers);
        for section in ["suggestions", "unwatched"] {
            assert_eq!(
                page.entries
                    .iter()
                    .filter(|c| c.home_section.as_deref() == Some(section))
                    .count(),
                2
            );
        }
        assert!(page.entries.iter().all(|c| c.id != "UHD"));
        // Parts have the same provider ID but remain separate titles. Group
        // before hiding paths so that the filename part numbers still count.
        let parts = Offers::new(vec![version("CD1"), version("CD2")]);
        assert_eq!(unwatched(&parts).total, 2);
        assert_eq!(parts.draw(Default::default()).unwrap().unseen, 2);
    }

    #[test]
    fn grouped_unwatched_paging_keeps_hidden_titles_beyond_the_home_limit() {
        let mut files = vec![];
        for n in 1..=33 {
            for suffix in ["HD", "UHD"] {
                let mut file = version(&format!("{n}-{suffix}"));
                file.preferred_version = Some(format!("{n}-HD"));
                file.provider_ids.insert("tmdb".into(), n.to_string());
                if suffix == "UHD" {
                    file.added_at = n;
                    if n == 1 {
                        file.position_ms = 42_000;
                        file.hidden_at = 9;
                    }
                }
                files.push(file);
            }
        }
        let offers = Offers::new(files);
        assert_eq!(offers.page(Default::default()).unwrap().total, 66);
        let first = unwatched(&offers);
        assert_eq!(first.total, 33);
        assert_eq!(first.entries[0].id, "33-HD");
        let last = offers
            .page(Browse {
                unwatched: true,
                page: 99,
                ..Default::default()
            })
            .unwrap();
        assert_eq!((last.page, last.entries.len()), (4, 1));
        assert_eq!(last.entries[0].id, "1-HD");
        let all = offers
            .mirror(&View {
                browse: Browse {
                    home: true,
                    ..Default::default()
                },
                loaded_count: 100,
                ..Default::default()
            })
            .unwrap();
        let ids = all
            .entries
            .iter()
            .filter(|e| e.home_section.as_deref() == Some("unwatched"))
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids.len(), 31);
        assert_eq!(&ids[29..], &["4-HD", "1-HD"]);
        assert_eq!(offers.draw(Default::default()).unwrap().unseen, 32);
    }

    #[test]
    fn room_hidden_resume_on_a_special_only_returns_unfinished_shows() {
        let mut regular = episode(1, 1);
        regular.watched = true;
        let special = MediaItem {
            position_ms: 42_000,
            hidden_at: 10,
            ..episode(0, 2)
        };
        let finished = Offers::new(vec![regular.clone(), special.clone()]);
        assert!(unwatched(&finished).entries.is_empty());
        regular.watched = false;
        let unfinished = Offers::new(vec![regular, special]);
        assert_eq!(unwatched(&unfinished).total, 1);
    }

    #[test]
    fn hidden_and_offline_versions_contribute_history_but_never_supply_a_missing_file() {
        let mut hd = version("HD");
        let mut uhd = version("UHD");
        uhd.position_ms = 42_000;
        uhd.last_played = 7;
        hd.hidden_at = 8;
        let hidden = Offers::new(vec![hd.clone(), uhd.clone()]);
        assert_eq!(unwatched(&hidden).entries[0].id, "HD");
        assert!(
            home(&hidden)
                .entries
                .iter()
                .all(|c| c.home_section.as_deref() != Some("continue"))
        );
        assert_eq!(hidden.draw(Default::default()).unwrap().unseen, 0);
        hd.watched = true;
        let finished = Offers::new(vec![hd.clone(), uhd.clone()]);
        assert!(unwatched(&finished).entries.is_empty());
        // A disconnected copy's resume point must not start another copy.
        uhd.available = false;
        let offline = Offers::new(vec![uhd, version("HD"), film(9)]);
        assert!(offline.start("UHD", true).is_none());
        assert_eq!(offline.page(Browse::default()).unwrap().total, 2);
        assert_eq!(unwatched(&offline).total, 1);
        let page = home(&offline);
        assert!(
            page.entries
                .iter()
                .all(|c| c.home_section.as_deref() != Some("continue"))
        );
        assert!(!page.wire(1).encode().unwrap().contains("UHD"));
        assert_eq!(offline.draw(Default::default()).unwrap().unseen, 1);
    }

    #[test]
    fn shared_continue_uses_the_rewatched_episode_and_its_saved_place() {
        let db = Offers::new(vec![
            MediaItem {
                watched: true,
                last_played: 5,
                ..episode(1, 1)
            },
            MediaItem {
                watched: true,
                last_played: 7,
                ..episode(1, 2)
            },
            MediaItem {
                id: "second-copy".into(),
                path: "/private/directory/other.mp4".into(),
                watched: true,
                position_ms: 42_000,
                last_played: 12,
                ..episode(1, 2)
            },
        ]);
        // The regular season page uses a different release of episode 2.
        assert_eq!(db.db.titles[0].files, [0, 1]);
        let home = db
            .page(Browse {
                home: true,
                ..Default::default()
            })
            .unwrap();
        let card = &home.entries[0];
        assert_eq!(card.home_section.as_deref(), Some("continue"));
        assert_eq!(card.id, "second-copy");
        assert_eq!(card.level, "episode");
        assert_eq!(card.position_ms, 42_000);
        assert!(matches!(
            db.start(&card.id, true),
            Some(Command::Start(path, _, 42_000)) if path == "/private/directory/other.mp4"
        ));
        assert!(matches!(
            db.start(&card.id, false),
            Some(Command::Start(_, _, 0))
        ));
    }

    #[test]
    fn pages_clamp_and_utf16_and_nested_json_limits_apply() {
        let db = Offers::new((0..10).map(film).collect());
        let page = db
            .page(Browse {
                page: 100000,
                ..Default::default()
            })
            .unwrap();
        assert_eq!((page.page, page.total, page.entries.len()), (1, 10, 2));
        for b in [
            Browse {
                query: "😊".repeat(51),
                ..Default::default()
            },
            Browse {
                category: 4,
                ..Default::default()
            },
            Browse {
                page: 100001,
                ..Default::default()
            },
            Browse {
                parent_id: Some("not-present".into()),
                ..Default::default()
            },
        ] {
            assert!(db.page(b).is_err())
        }
        let mut page = db.page(Default::default()).unwrap();
        for c in &mut page.entries {
            c.title = "😊".repeat(90);
            c.overview = "\u{0001}".repeat(400);
            c.caption = "\u{0001}".repeat(240);
            c.thumbnail = Some("+".repeat(5400));
        }
        let msg = page.wire(i64::MAX);
        assert_eq!(msg.kind, "catalog-page");
        assert!(msg.encode().unwrap().len() < 62000);
        assert_eq!(msg.read::<Page>().unwrap().entries.len(), 8);
        assert_eq!(limit("a😊b", 2), "a");
    }
    #[test]
    fn posters_are_reencoded_bounded_and_matched_by_media_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private.jpg");
        image::RgbImage::from_fn(160, 220, |x, y| {
            image::Rgb([x as u8, y as u8, (x ^ y) as u8])
        })
        .save(&path)
        .unwrap();
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"private-metadata")
            .unwrap();
        let db = Offers::new(vec![MediaItem {
            poster: Some(path.to_string_lossy().to_string()),
            ..film(1)
        }]);
        let page = db.page(Default::default()).unwrap();
        let thumbnail = page.entries[0].thumbnail.as_deref().unwrap();
        assert!(thumbnail.len() <= 5400);
        let decoded = STANDARD.decode(thumbnail).unwrap();
        assert!(!decoded.windows(16).any(|w| w == b"private-metadata"));
        let wire = page.wire(3);
        assert!(!wire.encode().unwrap().contains("private"));
        assert!(
            wire.read::<Page>().unwrap().validated().unwrap().entries[0]
                .image
                .is_some()
        );
        assert!(received_thumbnail(&"+".repeat(5401)).is_none());
        assert!(received_thumbnail("/tmp/path").is_none());
        let art = |id: &str| {
            db.artwork(
                Artwork {
                    id: id.into(),
                    level: "movie".into(),
                    season: None,
                    full_hd: false,
                },
                -12,
            )
        };
        let chunks = art("film-1");
        assert!((1..=25).contains(&chunks.len()));
        let mut full = String::new();
        for (i, c) in chunks.iter().enumerate() {
            let v: serde_json::Value = c.read().unwrap();
            assert_eq!(c.number, -12);
            assert_eq!(v["index"], i);
            assert_eq!(v["count"], chunks.len());
            assert_eq!(v["key"], "film-1:movie:");
            let data = v["data"].as_str().unwrap();
            assert!(data.len() <= 8000);
            full.push_str(data);
        }
        assert!(image::load_from_memory(&STANDARD.decode(full).unwrap()).is_ok());
        assert_eq!(
            art("no-media")[0].read::<serde_json::Value>().unwrap()["data"],
            ""
        );
    }
    #[test]
    fn guest_random_pick_keeps_matches_and_redraws_from_the_unstarted_pool() {
        let db = Offers::new(vec![
            film(1),
            film(2),
            MediaItem {
                watched: true,
                ..film(3)
            },
            episode(1, 1),
        ]);
        let a = DrawRequest {
            kind: Some("Movie".into()),
            length: 2,
            seed: 42,
            ..Default::default()
        };
        let result = db.draw(a.clone()).unwrap();
        assert_eq!(result.matches, 2);
        assert_eq!(result.unseen, 3);
        let id = result.entry.unwrap().id;
        let keep = DrawRequest {
            current: Some(id.clone()),
            seed: -3,
            ..a.clone()
        };
        assert_eq!(db.draw(keep.clone()).unwrap().entry.unwrap().id, id);
        assert_ne!(
            db.draw(DrawRequest {
                redraw: true,
                ..keep
            })
            .unwrap()
            .entry
            .unwrap()
            .id,
            id
        );
        assert_eq!(
            db.draw(DrawRequest {
                length: 1,
                ..a.clone()
            })
            .unwrap()
            .matches,
            0
        );
        assert!(db.draw(DrawRequest { length: 99, ..a }).is_err());
    }
    #[test]
    fn follow_describes_only_shared_selections_and_bounded_scroll() {
        let db = Offers::new(vec![film(1)]);
        let mut v = View {
            browse: Browse::default(),
            loaded_count: 1,
            scroll_fraction: 0.25,
            selected_id: Some("film-1".into()),
            hovered_id: None,
        };
        assert_eq!(db.describe_view(&v).unwrap(), "All titles");
        v.scroll_fraction = 1.1;
        assert!(db.describe_view(&v).is_err());
        v.scroll_fraction = 1.0;
        v.hovered_id = Some("unknown".into());
        assert!(db.describe_view(&v).is_err());
    }

    #[test]
    fn follow_uses_the_offered_order_without_publicizing_scroll_selection_or_local_art() {
        let db = Offers::new(
            (0..19)
                .map(|n| MediaItem {
                    poster: Some(format!("art-{n}.jpg")),
                    ..film(n)
                })
                .collect(),
        );
        let view = View {
            browse: Browse::default(),
            loaded_count: 10,
            selected_id: Some("film-0".into()),
            hovered_id: Some("film-8".into()),
            scroll_fraction: 0.75,
        };
        let local = db.mirror(&view).unwrap();
        assert_eq!(local.entries.len(), 10);
        assert!(
            local
                .entries
                .iter()
                .all(|c| c.local_art.is_some() && c.thumbnail.is_none())
        );
        assert!(!serde_json::to_string(&local).unwrap().contains("art-"));
        let mut published = db.page(Browse::default()).unwrap().entries;
        published.extend(
            db.page(Browse {
                page: 1,
                ..Default::default()
            })
            .unwrap()
            .entries,
        );
        assert!(
            local
                .entries
                .iter()
                .zip(published.iter())
                .all(|(a, b)| a.id == b.id)
        );
        let catalog = Catalog {
            offers: Some(db),
            lease: Some(("guest".into(), "Guest".into(), Instant::now())),
            view: Some(view),
            ..Default::default()
        };
        let msg = catalog.share();
        assert_eq!(msg.number, 7);
        let data: serde_json::Value = msg.read().unwrap();
        assert_eq!(data["peer"], "guest");
        assert!(data["view"].is_null());
        assert!(!msg.data.unwrap().contains("film-"));
    }

    #[test]
    fn pointer_uses_its_own_budget_and_only_normalized_coordinates() {
        let mut catalog = Catalog::default();
        for _ in 0..30 {
            assert!(Catalog::within(&mut catalog.pointer_limits, "peer", 30));
        }
        assert!(!Catalog::within(&mut catalog.pointer_limits, "peer", 30));
        assert!(catalog.admit("peer"));
        assert!(
            Pointer {
                x: 1.,
                y: 0.7,
                ..Default::default()
            }
            .valid()
        );
        assert!(
            !Pointer {
                card_x: f32::NAN,
                ..Default::default()
            }
            .valid()
        );
        assert!(
            !Pointer {
                card_y: -0.01,
                ..Default::default()
            }
            .valid()
        );
        assert!(
            !Pointer {
                card_id: Some("unknown/path".into()),
                ..Default::default()
            }
            .valid()
        );
    }

    #[test]
    fn full_hd_maintains_aspect_without_upscaling_or_revealing_the_source() {
        let dir = tempfile::tempdir().unwrap();
        for (i, (width, height, expected)) in [
            (2000, 250, (1920, 240)),
            (240, 1200, (216, 1080)),
            (100, 50, (100, 50)),
        ]
        .into_iter()
        .enumerate()
        {
            let file = dir.path().join(format!("large-{i}.png"));
            image::RgbImage::new(width, height).save(&file).unwrap();
            let encoded = jpeg(file.to_str().unwrap(), Resolution::FullHd).unwrap();
            let data = STANDARD.decode(encoded).unwrap();
            assert!(data.len() <= MAX_HD_BYTES);
            assert_eq!(
                image::ImageReader::new(Cursor::new(&data))
                    .with_guessed_format()
                    .unwrap()
                    .into_dimensions()
                    .unwrap(),
                expected
            );
        }
    }

    #[test]
    fn acknowledgements_advance_only_the_active_viewer_and_request() {
        let mut c = Catalog {
            lease: Some(("guest".into(), "Viewer".into(), Instant::now())),
            ..Default::default()
        };
        let request = Artwork {
            id: "film".into(),
            level: "movie".into(),
            season: None,
            full_hd: true,
        };
        let data = "a".repeat(4 * PACED_SIZE + 10);
        let chunks = |n| request.chunks(&data, n);
        let initial = c.window(chunks(-32));
        assert_eq!(initial.len(), 2);
        assert!(c.acknowledge("guest", -30).is_none());
        assert!(c.acknowledge("other", -32).is_none());
        for index in 2..5 {
            let frame = c.acknowledge("guest", -32).unwrap();
            let v: serde_json::Value = frame.read().unwrap();
            assert_eq!(v["index"], index);
            assert_eq!(v["count"], 5);
            assert_eq!(v["paced"], true);
            assert!(frame.encode().unwrap().len() < 65536);
        }
        assert!(c.acknowledge("guest", -32).is_none());
        for i in 1..=3 {
            c.window(chunks(i));
        }
        assert!(c.acknowledge("guest", 1).is_none());
        c.uploads.front_mut().unwrap().touched -= std::time::Duration::from_secs(31);
        assert!(c.acknowledge("guest", 2).is_none());
        c.release();
        assert!(c.acknowledge("guest", 3).is_none());
        assert!(c.uploads.is_empty());
    }
    #[test]
    fn exclusive_lease_expires_and_revocation_invalidates_queued_replies() {
        let mut c = Catalog {
            offers: Some(Offers::new(vec![])),
            lease: Some(("guest".into(), "Viewer".into(), Instant::now())),
            ..Default::default()
        };
        assert!((0..80).all(|_| c.admit("guest")));
        assert!(!c.admit("guest"));
        assert!(c.admit("another"));
        c.forget("guest");
        assert!(c.admit("guest"));
        assert!(c.owns("guest"));
        assert!(!c.owns("someone-else"));
        let generation = c.generation;
        c.jobs.push_back((1, Work::Page(Default::default())));
        c.lease.as_mut().unwrap().2 -= std::time::Duration::from_secs(45);
        assert!(!c.owns("guest"));
        c.release();
        assert_ne!(generation, c.generation);
        assert!(c.jobs.is_empty());
        assert!(c.share().data.is_none());
    }
}
