//! A room offers an immutable snapshot, addressed only by opaque media IDs.
//! Media paths stay on the owner. Only the public projection below goes on wire.
use super::{
    protocol::{Wire, now_ms},
    session::{Command, Session, Update},
};
use crate::{
    browse::{
        BrowsePage,
        catalog::{self, Level, Location},
    },
    library::MediaItem,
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
#[derive(Clone, Deserialize, Serialize, Default)]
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
fn jpeg(path: &str, large: bool) -> Option<String> {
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
    let (sizes, quality, max) = if large {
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
}
pub(super) struct Offers {
    db: catalog::Catalog,
    paths: HashMap<String, String>,
}
impl Offers {
    pub fn new(items: Vec<MediaItem>) -> Arc<Self> {
        let mut paths = HashMap::new();
        let items = items
            .into_iter()
            .filter(|m| {
                m.available
                    && !m.is_virtual
                    && !m.is_extra
                    && m.extra_of.is_none()
                    && !m.is_music()
                    && valid_id(&m.id)
            })
            .map(|mut m| {
                paths.insert(m.id.clone(), std::mem::take(&mut m.path));
                // Keep series identities while listing film copies separately.
                m.show_id = Some(m.show_key());
                m.metadata_id = None;
                m.provider_ids.clear();
                m.provider_title = None;
                m.preferred_version = None;
                m.airs_after_season = None;
                m
            })
            .collect();
        Arc::new(Self {
            db: catalog::Catalog::new(items),
            paths,
        })
    }
    fn location(&self, b: &Browse) -> Result<String> {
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
    fn entry(&self, c: &catalog::Card, section: Option<&str>) -> Card {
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
            thumbnail: c.art.as_deref().and_then(|path| jpeg(path, false)),
            home_section: section.map(str::to_string),
            episodes: if section.is_some() && m.series.is_some() {
                c.files.len()
            } else {
                0
            },
            position_ms: if section == Some("continue") && !m.watched {
                m.position_ms.max(0)
            } else {
                0
            },
            image: None,
        }
    }
    fn page(&self, b: Browse) -> Result<Page> {
        let location = self.location(&b)?;
        let q = b.query.trim().to_lowercase();
        let kind = ["", "Movie", "Show", "Anime"][b.category as usize];
        let children = b.parent_id.as_ref().map(|id| self.children(id, b.season));
        let source = children.as_ref().unwrap_or(&self.db.titles);
        let mut cards = Vec::new();
        if b.home || b.unwatched {
            let mut newest: Vec<_> = source
                .iter()
                .filter(|c| !c.started || (c.hidden && !c.watched))
                .collect();
            newest.sort_by_key(|c| {
                (
                    std::cmp::Reverse(c.added),
                    self.db.items[c.main].title_key(),
                )
            });
            if b.home {
                let mut continuing: Vec<_> = source
                    .iter()
                    .filter(|c| c.started && !c.watched && !c.hidden && c.next.is_some())
                    .collect();
                continuing.sort_by_key(|c| std::cmp::Reverse(c.last_played));
                cards.extend(
                    continuing
                        .into_iter()
                        .take(20)
                        .map(|c| (c, Some("continue"))),
                );
                use sha2::{Digest, Sha256};
                let rank = |c: &catalog::Card, section: &str| {
                    Sha256::digest(format!(
                        "{}:{section}:{}",
                        b.seed,
                        self.db.items[c.main].title_key()
                    ))
                };
                for kind in ["Anime", "Show", "Movie"] {
                    let mut suggestions: Vec<_> = newest
                        .iter()
                        .copied()
                        .filter(|c| !c.started && self.db.items[c.main].kind == kind)
                        .collect();
                    suggestions.sort_by_cached_key(|c| rank(c, "suggestions"));
                    cards.extend(
                        suggestions
                            .into_iter()
                            .take(7)
                            .map(|c| (c, Some("suggestions"))),
                    );
                }
                if let Some(c) = source.iter().min_by_key(|c| rank(c, "mystery")) {
                    cards.push((c, Some("mystery")));
                }
                let mut unseen = 0;
                newest.retain(|c| {
                    c.started || {
                        unseen += 1;
                        unseen <= 30
                    }
                });
            }
            cards.extend(newest.into_iter().map(|c| (c, Some("unwatched"))));
        } else {
            cards.extend(
                source
                    .iter()
                    .filter(|c| {
                        let m = &self.db.items[c.main];
                        (kind.is_empty() || kind == m.kind)
                            && (q.is_empty()
                                || [&c.title, &c.caption, &m.title]
                                    .iter()
                                    .any(|s| s.to_lowercase().contains(&q)))
                    })
                    .map(|c| (c, None)),
            );
        }
        let page = b.page.min(cards.len().saturating_sub(1) / 8);
        let entries = cards
            .iter()
            .skip(page * 8)
            .take(8)
            .map(|&(card, section)| {
                if section == Some("continue")
                    && let Some(next) = card.next
                {
                    let m = &self.db.items[next];
                    if let Some(series) = &m.series
                        && let Some(episode) = self
                            .children(&m.id, Some(m.season.unwrap_or(-1)))
                            .into_iter()
                            .find(|c| c.main == next)
                    {
                        let mut entry = self.entry(&episode, section);
                        entry.title = limit(&format!("{series} · {}", entry.title), 180);
                        return entry;
                    }
                }
                self.entry(card, section)
            })
            .collect();
        Ok(Page {
            entries,
            total: cards.len(),
            page,
            location,
        })
    }
    fn artwork(&self, a: Artwork, number: i64) -> Vec<Wire> {
        let key = format!(
            "{}:{}:{}",
            a.id,
            a.level,
            a.season.map(|n| n.to_string()).unwrap_or_default()
        );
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
                    "episode" if m.series.is_some() => {
                        self.children(&a.id, Some(m.season.unwrap_or(-1)))
                            .into_iter()
                            .find(|c| c.main == i)?
                            .art
                    }
                    _ => None,
                }?;
                jpeg(&art, true)
            })
            .unwrap_or_default();
        let count = data.len().div_ceil(8000).max(1);
        // Older clients accept the 600 px copy for a full-HD request.
        (0..count)
            .map(|index| {
                let part = &data[index * 8000..data.len().min((index + 1) * 8000)];
                let payload = json!({
                    "key":key, "index":index, "count":count, "paced":false, "data":part
                });
                Wire::new("catalog-artwork-chunk")
                    .number(number)
                    .with(&payload)
            })
            .collect()
    }
    fn start(&self, id: &str, resume: bool) -> Option<Command> {
        let m = &self.db.items[*self.db.by_id.get(id)?];
        Some(Command::Start(
            self.paths.get(id)?.clone(),
            m.queue_title(),
            if resume && !m.watched {
                m.position_ms.max(0)
            } else {
                0
            },
        ))
    }
}

enum Work {
    Page(Browse),
    Art(Artwork),
}
pub(super) struct Completed {
    generation: u64,
    messages: Vec<Wire>,
}
#[derive(Default)]
pub(super) struct Catalog {
    pub offers: Option<Arc<Offers>>,
    pub lease: Option<(String, String, Instant)>,
    pub viewing: Option<String>,
    pub viewing_active: bool,
    limits: HashMap<String, (Instant, u16)>,
    location: String,
    query: String,
    generation: u64,
    jobs: VecDeque<(i64, Work)>,
    pub running: Option<tokio::task::JoinHandle<Completed>>,
}
impl Catalog {
    pub fn forget(&mut self, id: &str) {
        self.limits.remove(id);
        if self.viewing.as_deref() == Some(id) {
            self.viewing = None;
            self.viewing_active = false;
        }
    }
    fn admit(&mut self, id: &str) -> bool {
        let (start, count) = self
            .limits
            .entry(id.to_owned())
            .or_insert((Instant::now(), 0));
        if start.elapsed().as_secs() >= 1 {
            *start = Instant::now();
            *count = 0;
        }
        *count = count.saturating_add(1);
        *count <= 80
    }
    pub fn release(&mut self) {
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
            let messages = match work {
                Work::Page(b) => {
                    vec![offers.page(b).map(|p| p.wire(number)).unwrap_or_else(|_| {
                        Wire::new("catalog-error")
                            .number(number)
                            .with_text("Invalid library search.")
                    })]
                }
                Work::Art(a) => offers.artwork(a, number),
            };
            Completed {
                generation,
                messages,
            }
        }));
    }
    pub fn share(&self) -> Wire {
        let msg = Wire::new("catalog-share").number(i64::from(self.offers.is_some()));
        if let Some((id, name, _)) = &self.lease {
            msg.with(&json!({"peer":id,"name":name,"location":self.location,"query":self.query,"updatedAt":now_ms()}))
        } else {
            msg
        }
    }
}
impl Session {
    pub(super) async fn publish_catalog(&self) {
        let msg = self.catalog.share();
        for (_, p) in self
            .peers
            .iter()
            .filter(|(id, p)| p.negotiated && self.roster.permitted(id))
        {
            let _ = p.send(&msg).await;
        }
        let _ = self.tx.try_send(Update::Browser(
            self.catalog.lease.as_ref().map(|(_, name, _)| name.clone()),
        ));
    }
    pub(super) async fn catalog_ready(&self, done: Completed) {
        let Some((id, _, _)) = &self.catalog.lease else {
            return;
        };
        if done.generation != self.catalog.generation
            || !self.catalog.owns(id)
            || !self.roster.permitted(id)
        {
            return;
        }
        if let Some(p) = self.peers.get(id).filter(|p| p.negotiated) {
            for msg in done.messages {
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
        match msg.kind.as_str() {
            "catalog-share" => {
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
            "catalog-page" | "catalog-error" | "catalog-started" => {
                if self.catalog.viewing.as_deref() == Some(id) {
                    let _ = self.tx.try_send(Update::Catalog(id.into(), msg));
                }
                return Ok(());
            }
            "catalog-pointer" | "catalog-follow" | "catalog-artwork-chunk" | "catalog-drawn" => {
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
        assert!(matches!(
            db.start("film-3", true),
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
