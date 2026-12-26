//! Library navigation uses indices into a single snapshot. Never keep a row
//! number across a scan: navigation and playback use stable media ids.
use super::BrowsePage;
use crate::library::MediaItem;
use chrono::{NaiveDate, Utc};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Category {
    #[default]
    All,
    Anime,
    Shows,
    Movies,
    Music,
    Unavailable,
    Missing,
    Unmatched,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Anime => "Anime",
            Self::Shows => "Shows",
            Self::Movies => "Movies",
            Self::Music => "Music",
            Self::Missing => "Missing",
            Self::Unmatched => "Unmatched",
            Self::Unavailable => "Unavailable",
        }
    }

    pub fn for_kind(kind: &str) -> Self {
        match kind {
            "Anime" => Self::Anime,
            "Show" => Self::Shows,
            "Movie" => Self::Movies,
            "Music" => Self::Music,
            _ => Self::All,
        }
    }
}

pub(crate) const FILTERS: [(&str, u32, &str); 7] = [
    ("Audio", 0xe767, "Any audio"),
    ("Subtitles", 0xe7f0, "Any subtitles"),
    ("Genre", 0xe8ec, "Any genre"),
    ("Released", 0xe787, "Any year"),
    ("Length", 0xe916, "Any length"),
    ("Rating", 0xe734, "Any rating"),
    ("Status", 0xe7b3, "All watch states"),
];

#[derive(Default, Clone, Debug)]
pub(crate) struct Search {
    pub query: String,
    pub category: Category,
    pub filters: [String; 7],
}
impl Search {
    pub fn active(&self) -> bool {
        self.filters.iter().any(|s| !s.is_empty())
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Location {
    pub page: BrowsePage,
    pub category: Category,
    pub series: Option<String>,
    pub season: Option<i32>,
    pub detail: Option<String>,
    pub search: Search,
}

impl Location {
    pub fn new(page: BrowsePage) -> Self {
        Self {
            page,
            category: Category::All,
            series: None,
            season: None,
            detail: None,
            search: Search::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Title,
    Season(i32),
    File,
}

#[derive(Clone, Debug)]
pub(crate) struct Card {
    pub main: usize,
    pub members: Vec<usize>,
    pub files: Vec<usize>,
    pub level: Level,
    pub title: String,
    pub caption: String,
    pub art: Option<String>,
    pub status: &'static str,
    pub watched: bool,
    pub started: bool,
    pub progress: f32,
    pub progress_label: String,
    pub unmatched: bool,
    pub added: i64,
    pub last_played: i64,
    pub hidden: bool,
    pub next: Option<usize>,
}
#[derive(Default)]
pub(crate) struct Catalog {
    pub items: Vec<MediaItem>,
    pub by_id: HashMap<String, usize>,
    pub titles: Vec<Card>,
    pub title_for: HashMap<usize, usize>,
    pub filters: [Vec<String>; 7],
    pub extras: HashMap<String, Vec<usize>>,
    pub unavailable: usize,
    pub missing: usize,
    pub unmatched: usize,
}

fn join(parts: impl IntoIterator<Item = String>) -> String {
    parts
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}
pub(crate) fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}
pub(crate) fn clock(seconds: i64) -> String {
    let seconds = seconds.max(0);
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}
pub(crate) fn runtime(m: &MediaItem) -> i32 {
    m.file_runtime_minutes
        .filter(|v| *v > 0)
        .or(m.runtime_minutes)
        .unwrap_or(0)
}
pub(crate) fn season_name(n: i32, extras: bool) -> String {
    match n {
        -1 => "Season unknown".into(),
        0 if extras => "Extras".into(),
        0 => "Specials".into(),
        _ => format!("Season {n}"),
    }
}
pub(crate) fn file_status(m: &MediaItem) -> &'static str {
    if m.is_virtual {
        if m.air_date
            .as_deref()
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
            .is_some_and(|d| d > Utc::now().date_naive())
        {
            "Upcoming"
        } else {
            "Missing"
        }
    } else if !m.available {
        "Unavailable"
    } else {
        ""
    }
}
/// Keep the same release labels in the catalog, on the pills and in the
/// version:<TitleKey> preferences written by the Windows application.
pub(crate) fn version_label(items: &[MediaItem], index: usize, versions: &[usize]) -> String {
    let stem = |i: usize| {
        let name = items[i].path.rsplit(['/', '\\']).next().unwrap_or_default();
        name.rsplit_once('.').map_or(name, |(s, _)| s)
    };
    let tokens = |i: usize, file_only: bool| {
        let path = &items[i].path;
        let text = if file_only {
            stem(i)
        } else {
            path.rsplit_once('.').map_or(path.as_str(), |(s, _)| s)
        };
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
    };
    let unique = |file_only: bool| {
        let mut used: HashSet<_> = versions
            .iter()
            .filter(|&&i| i != index)
            .flat_map(|&i| tokens(i, file_only))
            .map(str::to_lowercase)
            .collect();
        tokens(index, file_only)
            .filter(|s| used.insert(s.to_lowercase()))
            .take(3)
            .collect::<Vec<_>>()
            .join(" ")
    };
    if items[index].series.is_none() {
        let name = unique(true);
        if !name.is_empty() {
            return name;
        }
    }
    let label = unique(false);
    if label.is_empty() {
        stem(index).to_owned()
    } else {
        label
    }
}

fn film_order(m: &MediaItem) -> (bool, bool, bool, std::cmp::Reverse<i64>, String) {
    (
        m.is_virtual,
        !m.available,
        m.preferred_version.as_ref() != Some(&m.id),
        std::cmp::Reverse(m.last_played),
        m.path.to_lowercase(),
    )
}

fn preferred(items: &[MediaItem], members: &[usize]) -> Vec<usize> {
    preferred_for_playback(items, members, None)
}

pub(crate) fn preferred_for_playback(
    items: &[MediaItem],
    members: &[usize],
    selected: Option<&str>,
) -> Vec<usize> {
    let mut preferred = HashSet::new();
    if let Some(&first) = members.first() {
        let title = &items[first];
        if title.series.is_none() {
            let mut files = members.to_vec();
            files.sort_by_cached_key(|&i| film_order(&items[i]));
            return files;
        }
        if let Some(label) = title.preferred_version.as_deref().filter(|s| !s.is_empty())
            && !title.is_music()
        {
            let mut versions = HashMap::<_, Vec<_>>::new();
            for &i in members {
                let m = &items[i];
                if !m.is_virtual
                    && m.episode.is_some()
                    && m.season.is_some()
                    && m.numbering_conflict.is_none()
                {
                    versions
                        .entry((m.season, m.episode, m.episode_end))
                        .or_default()
                        .push(i);
                }
            }
            for group in versions.values().filter(|g| g.len() > 1) {
                for &i in group {
                    if version_label(items, i, group).eq_ignore_ascii_case(label) {
                        preferred.insert(i);
                    }
                }
            }
        }
    }
    let mut files = members.to_vec();
    files.sort_by_cached_key(|i| {
        let m = &items[*i];
        (
            m.is_virtual,
            !m.available,
            selected != Some(m.id.as_str()),
            !preferred.contains(i),
            std::cmp::Reverse(
                m.episode_end
                    .unwrap_or_default()
                    .saturating_sub(m.episode.unwrap_or_default())
                    .max(0),
            ),
            m.path.to_lowercase(),
        )
    });
    let mut covered = HashSet::new();
    files.retain(|i| {
        let m = &items[*i];
        if let (Some(s), Some(e)) = (m.season, m.episode)
            && !m.is_music()
            && m.numbering_conflict.is_none()
        {
            let end = m.episode_end.unwrap_or(e).clamp(e, e.saturating_add(1000));
            let mut keep = false;
            for ep in e..=end {
                keep |= covered.insert((s, ep));
            }
            return keep;
        }
        true
    });
    files.sort_by_key(|i| {
        let m = &items[*i];
        let order = match m.bonus_kind.as_deref() {
            Some("special") => 1,
            Some("opening") => 2,
            Some("ending") => 3,
            Some("trailer") => 4,
            _ if m.is_bonus => 5,
            _ => 0,
        };
        (
            m.season.unwrap_or(i32::MAX),
            m.episode.unwrap_or(i32::MAX),
            order,
        )
    });
    files
}
// First viewings take priority. A completed show only comes back if a
// rewatch is its most recent viewing. Resume that exact copy, or advance
// past the full episode range after watching it to the end.
fn next_rewatch(items: &[MediaItem], members: &[usize], considered: &[usize]) -> Option<usize> {
    let regular_only = considered.iter().any(|&i| regular(&items[i]));
    let latest = members
        .iter()
        .copied()
        .filter(|&i| {
            let m = &items[i];
            !m.is_virtual && (!regular_only || regular(m))
        })
        .max_by_key(|&i| {
            let m = &items[i];
            (
                m.last_played,
                m.available && m.watched && (m.can_resume() || m.rewatch_finished),
            )
        })?;
    let last = &items[latest];
    if !last.available || !last.watched {
        return None;
    }
    if last.can_resume() {
        return Some(latest);
    }
    if !last.rewatch_finished {
        return None;
    }
    let order = |m: &MediaItem| (m.season.unwrap_or(i32::MAX), m.episode.unwrap_or(i32::MAX));
    let (season, episode) = order(last);
    let end = (season, last.episode_end.unwrap_or(episode));
    considered.iter().copied().find(|&i| order(&items[i]) > end)
}

pub(crate) fn regular(m: &MediaItem) -> bool {
    m.season != Some(0) && !m.is_bonus
}
pub(crate) fn episode_art(m: &MediaItem) -> Option<&str> {
    let local = matches!(m.poster_source.as_deref(), None | Some("Local artwork"))
        && m.poster != m.series_poster
        && m.poster != m.season_poster;
    if local && let Some(p) = m.poster.as_deref() {
        return Some(p);
    }
    [
        &m.episode_poster,
        &m.generated_episode_poster,
        &m.season_poster,
        &m.series_poster,
        &m.poster,
    ]
    .into_iter()
    .find_map(|s| s.as_deref())
}
fn title_art(items: &[MediaItem], members: &[usize], level: Level) -> Option<String> {
    let m = &items[members[0]];
    let poster = || members.iter().find_map(|&i| items[i].poster.as_deref());
    let series = || {
        members
            .iter()
            .find_map(|&i| items[i].series_poster.as_deref())
    };
    let season = || {
        members
            .iter()
            .find_map(|&i| items[i].season_poster.as_deref())
    };
    match level {
        Level::File => episode_art(m),
        Level::Season(_) => season().or_else(series).or_else(poster),
        Level::Title if m.series.is_none() => poster().or_else(series),
        Level::Title => series().or_else(poster).or_else(season),
    }
    .map(String::from)
}
pub(crate) fn episode_meta(m: &MediaItem) -> String {
    if m.is_music() {
        return m.caption();
    }
    let mut parts = Vec::new();
    if let Some(n) = m.season {
        parts.push(format!("S{n:02}"));
    }
    if let Some(n) = m.episode {
        parts.push(if let Some(end) = m.episode_end.filter(|&end| end > n) {
            format!("E{n:02}–E{end:02}")
        } else {
            format!("E{n:02}")
        });
    }
    if runtime(m) > 0 {
        parts.push(format!("{} min", runtime(m)));
    }
    if parts.is_empty() {
        m.caption()
    } else {
        join(parts)
    }
}

impl Catalog {
    pub fn new(items: Vec<MediaItem>) -> Self {
        let mut db = Self {
            items,
            ..Default::default()
        };
        let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        let mut sets: [BTreeSet<String>; 4] = Default::default();
        for (i, m) in db.items.iter().enumerate() {
            db.by_id.insert(m.id.clone(), i);
            if m.is_extra {
                continue;
            }
            if let Some(id) = &m.extra_of {
                db.extras.entry(id.clone()).or_default().push(i);
                continue;
            }
            groups
                .entry(m.title_key().to_lowercase())
                .or_default()
                .push(i);
            sets[0].extend(m.audio_languages.iter().cloned());
            sets[1].extend(m.subtitle_languages.iter().cloned());
            sets[2].extend(m.genres.iter().cloned());
            if let Some(y) = m.year {
                sets[3].insert(format!("{}s", y / 10 * 10));
            }
        }
        for (i, set) in sets.into_iter().enumerate() {
            db.filters[i] = set.into_iter().filter(|s| !s.trim().is_empty()).collect();
        }
        db.filters[1].insert(0, "No subtitles".into());
        db.filters[3].reverse();
        db.filters[4] = [
            "Under 30 min",
            "30 min to 1 hour",
            "1 to 2 hours",
            "Over 2 hours",
        ]
        .map(String::from)
        .into();
        db.filters[5] = ["6 and up", "7 and up", "8 and up"]
            .map(String::from)
            .into();
        db.filters[6] = [
            "Needs artwork",
            "Continue watching",
            "Unwatched",
            "Watched",
            "Missing",
            "Upcoming",
        ]
        .map(String::from)
        .into();
        for (_, mut members) in groups {
            members.sort_by_key(|&i| {
                let m = &db.items[i];
                (m.is_virtual, !m.available)
            });
            let card = db.title_card(members);
            if !db.items[card.main].is_music() {
                db.unavailable += usize::from(
                    card.members
                        .iter()
                        .any(|&i| !db.items[i].available && !db.items[i].is_virtual),
                );
                db.missing += usize::from(card.members.iter().any(|&i| db.items[i].is_virtual));
                db.unmatched += usize::from(card.unmatched);
            }
            db.titles.push(card);
        }
        db.titles.sort_by_cached_key(|c| c.title.to_lowercase());
        for (index, card) in db.titles.iter().enumerate() {
            for &i in &card.members {
                db.title_for.insert(i, index);
            }
        }
        db
    }
    fn title_card(&self, mut members: Vec<usize>) -> Card {
        // A film's most recently played copy leads unless the user pinned
        // another version. Keep incremental updates in sync with a fresh load.
        if members.len() > 1 && self.items[members[0]].series.is_none() {
            members.sort_by_cached_key(|&i| film_order(&self.items[i]));
        }
        self.card(members, Level::Title)
    }

    /// A progress tick changes neither title membership nor its stable slot.
    /// Return the old card so the view can detect changes to filtered lists.
    pub fn update_progress(
        &mut self,
        progress: &crate::phone::PhoneProgress,
    ) -> Option<(usize, Card)> {
        let index = *self.by_id.get(&progress.id)?;
        if !progress.apply(&mut self.items[index]) {
            return None;
        }
        let title = *self.title_for.get(&index)?;
        let card = self.title_card(self.titles[title].members.clone());
        Some((index, std::mem::replace(&mut self.titles[title], card)))
    }

    pub fn title(&self, id: &str) -> Option<&Card> {
        self.by_id
            .get(id)
            .and_then(|i| self.title_for.get(i))
            .and_then(|i| self.titles.get(*i))
    }
    pub fn extras(&self, c: &Card) -> Vec<usize> {
        let mut extras: Vec<_> = c
            .members
            .iter()
            .filter_map(|&i| self.extras.get(&self.items[i].id))
            .flatten()
            .copied()
            .collect();
        extras.sort_by_cached_key(|&i| self.items[i].title.to_lowercase());
        extras
    }
    pub fn versions(&self, index: usize) -> Vec<usize> {
        let m = &self.items[index];
        let Some(&title) = self.title_for.get(&index) else {
            return vec![index];
        };
        if m.is_music()
            || m.is_virtual
            || m.is_bonus
            || (m.series.is_some() && (m.episode.is_none() || m.numbering_conflict.is_some()))
        {
            return vec![index];
        }
        self.titles[title]
            .members
            .iter()
            .copied()
            .filter(|&i| {
                let other = &self.items[i];
                !other.is_virtual
                    && other.season == m.season
                    && other.episode == m.episode
                    && other.episode_end == m.episode_end
                    && other.numbering_conflict.is_none()
            })
            .collect()
    }

    pub(crate) fn card(&self, members: Vec<usize>, level: Level) -> Card {
        let items = &self.items;
        let main = members[0];
        let m = &items[main];
        let all = || members.iter().map(|&i| &items[i]);
        let files = preferred(items, &members);
        let playable: Vec<_> = files
            .iter()
            .copied()
            .filter(|&i| items[i].available && !items[i].is_virtual)
            .collect();
        let mut considered = playable.clone();
        if m.series.is_none() {
            considered.truncate(1);
        }
        if considered.iter().any(|&i| regular(&items[i])) {
            considered.retain(|&i| regular(&items[i]));
        }
        let watched_files: HashSet<_> = all()
            .filter(|v| v.watched)
            .map(|v| (v.season, v.episode, v.episode_end))
            .collect();
        let completed = |i: usize| {
            let item = &items[i];
            item.watched
                || (m.series.is_none() && !watched_files.is_empty())
                || (!m.is_music()
                    && item.episode.is_some()
                    && watched_files.contains(&(item.season, item.episode, item.episode_end)))
        };
        let started = all().any(|v| v.watched || v.position_ms >= 10_000);
        let watched_count = considered.iter().filter(|&&i| completed(i)).count();
        let watched = !considered.is_empty() && watched_count == considered.len();
        let last_played = all().map(|v| v.last_played).max().unwrap_or(0);
        let hidden = all().any(|v| v.hidden_at > 0 && v.hidden_at >= last_played);
        let added = all()
            .filter(|v| v.available)
            .map(|v| v.added_at)
            .max()
            .unwrap_or(0);
        let resume = playable
            .iter()
            .copied()
            .filter(|&i| items[i].can_resume() && (m.series.is_none() || !items[i].watched))
            .max_by_key(|&i| items[i].last_played);
        let mut next = resume.or_else(|| considered.iter().copied().find(|&i| !completed(i)));
        if next.is_none() && watched && m.series.is_some() && !m.is_music() {
            next = next_rewatch(items, &members, &considered);
        }
        let mut total = 0f64;
        let mut seen = 0f64;
        for &i in &considered {
            let v = &items[i];
            let duration = if v.duration_ms > 0 {
                v.duration_ms
            } else {
                runtime(v).max(1) as i64 * 60_000
            };
            total += duration as f64;
            seen += if completed(i) {
                duration
            } else {
                v.position_ms.clamp(0, duration)
            } as f64;
        }
        let progress = if total > 0.0 {
            (seen / total) as f32
        } else {
            0.0
        };
        let progress_label = if watched {
            "Watched".into()
        } else if started && considered.len() > 1 {
            format!(
                "{}% · {watched_count} of {} episodes",
                (progress * 100.0).round() as i32,
                considered.len()
            )
        } else if let Some(i) = resume {
            format!("Resume · {}", clock(items[i].position_ms / 1000))
        } else {
            String::new()
        };
        let unmatched = all().any(|v| v.available && !v.is_bonus && !v.is_virtual && !v.is_music())
            && all()
                .filter(|v| v.available && !v.is_virtual && !v.is_bonus)
                .all(|v| {
                    !v.matched
                        && !v.metadata_locked
                        && v.metadata_id.is_none()
                        && v.provider_ids.is_empty()
                        && v.episode_source.is_none()
                });
        let status = if all().any(|v| v.available && !v.is_virtual) {
            ""
        } else if all().any(|v| file_status(v) == "Missing") {
            "Missing"
        } else {
            file_status(m)
        };
        let art = title_art(items, &members, level);
        let title = match level {
            Level::Title => m.shown_title().to_string(),
            Level::Season(s) => season_name(s, all().all(|v| v.is_bonus)),
            Level::File => m.episode_display_title(),
        };
        let mut caption = Vec::new();
        match level {
            Level::Title if m.is_music() => {
                let artists = all()
                    .filter_map(|v| v.artist.as_deref())
                    .collect::<BTreeSet<_>>();
                if artists.len() > 1 {
                    caption.push("Various artists".into())
                } else if let Some(a) = artists.first() {
                    caption.push(a.to_string());
                }
                if let Some(y) = m.year {
                    caption.push(y.to_string());
                }
                caption.push(count(all().filter(|v| !v.is_virtual).count(), "track"));
            }
            Level::Title if m.series.is_none() => {
                caption.push(m.caption());
                let extras = all()
                    .filter_map(|v| self.extras.get(&v.id))
                    .map(Vec::len)
                    .sum();
                if extras > 0 {
                    caption.push(count(extras, "extra"));
                }
                if members.len() > 1 {
                    caption.push(count(members.len(), "version"));
                }
            }
            Level::Title | Level::Season(_) => {
                if level == Level::Title {
                    if let Some(y) = m.year {
                        caption.push(y.to_string());
                    }
                    caption.push(count(
                        all().map(|v| v.season).collect::<HashSet<_>>().len(),
                        "season",
                    ));
                }
                let episodes: usize = files
                    .iter()
                    .map(|&i| {
                        let v = &items[i];
                        v.episode_end.zip(v.episode).map_or(1, |(end, start)| {
                            end.saturating_sub(start).clamp(0, 1000) as usize + 1
                        })
                    })
                    .sum();
                caption.push(count(episodes, "episode"));
                let missing = all().filter(|v| v.is_virtual).count();
                if missing > 0 {
                    caption.push(format!("{missing} missing/upcoming"));
                }
            }
            Level::File if m.is_music() => {
                if let Some(a) = &m.artist {
                    caption.push(a.clone());
                }
                if let Some(s) = m.duration_seconds {
                    caption.push(clock(s as i64));
                }
                if let Some(t) = self.title(&m.id)
                    && t.members.iter().any(|&i| items[i].season != m.season)
                    && let Some(disc) = m.season
                {
                    caption.push(format!("Disc {disc}"));
                }
            }
            Level::File => {
                caption.push(episode_meta(m));
                let versions = self.versions(main);
                if versions.len() > 1 {
                    caption.push(version_label(items, main, &versions));
                    caption.push(count(versions.len(), "version"));
                }
            }
        }
        caption.push(status.to_string());
        Card {
            main,
            members,
            files,
            level,
            title,
            caption: join(caption),
            art,
            status,
            watched,
            started,
            progress,
            progress_label,
            unmatched,
            added,
            last_played,
            hidden,
            next,
        }
    }

    pub fn playable(&self, card: &Card) -> Vec<usize> {
        let m = &self.items[card.main];
        if m.series.is_none() && !m.is_music() {
            return card
                .files
                .iter()
                .copied()
                .filter(|&i| self.items[i].available && !self.items[i].is_virtual)
                .take(1)
                .collect();
        }
        card.files
            .iter()
            .copied()
            .filter(|&i| self.items[i].available && !self.items[i].is_virtual)
            .collect()
    }
    /// Build the item's location even when opened straight from Home or
    /// Search. Back still returns to the previous page and scroll offset.
    pub fn trail(&self, loc: &Location) -> Vec<(String, Location)> {
        let detail = loc
            .detail
            .as_ref()
            .and_then(|id| self.by_id.get(id))
            .map(|&i| &self.items[i]);
        let mut at = Location::new(loc.page);
        at.search = loc.search.clone();
        at.category = loc.category;
        if let Some(m) = detail {
            at.page = if m.is_music() {
                BrowsePage::Music
            } else {
                BrowsePage::Library
            };
            at.category = if m.is_virtual && loc.category == Category::Missing {
                Category::Missing
            } else if !m.is_virtual && !m.available {
                Category::Unavailable
            } else {
                Category::for_kind(&m.kind)
            };
        }
        let label = if at.page == BrowsePage::Library {
            at.category.label()
        } else {
            at.page.label()
        };
        let mut levels = vec![(label.to_owned(), at.clone())];
        let id = match detail {
            Some(m) => m.series.as_ref().map(|_| &m.id),
            None => loc.series.as_ref(),
        };
        if let Some((id, card)) = id.and_then(|id| self.title(id).map(|c| (id, c))) {
            at.series = Some(id.clone());
            levels.push((card.title.clone(), at.clone()));
            let season = detail.map(|m| m.season.unwrap_or(-1)).or(loc.season);
            if let Some(s) = season.filter(|_| !self.items[card.main].is_music()) {
                at.season = Some(s);
                let extras = card
                    .members
                    .iter()
                    .map(|&i| &self.items[i])
                    .filter(|m| m.season.unwrap_or(-1) == s)
                    .all(|m| m.is_bonus);
                levels.push((season_name(s, extras), at));
            }
        }
        if let Some(m) = detail {
            levels.push((m.episode_display_title(), loc.clone()));
        }
        levels
    }
    pub fn browse(&self, loc: &Location) -> Vec<Card> {
        if let Some(series) = loc.series.as_deref().and_then(|s| self.title(s)) {
            if self.items[series.main].is_music() {
                return series
                    .files
                    .iter()
                    .map(|&i| self.card(vec![i], Level::File))
                    .collect();
            }
            if let Some(s) = loc.season {
                let mut files: Vec<_> = series
                    .files
                    .iter()
                    .copied()
                    .filter(|&i| {
                        let m = &self.items[i];
                        m.season.unwrap_or(-1) == s
                            || (s > 0
                                && m.season == Some(0)
                                && m.is_bonus
                                && m.airs_after_season == Some(s))
                    })
                    .collect();
                files.sort_by_key(|&i| self.items[i].season == Some(0) && s > 0);
                return files
                    .into_iter()
                    .map(|i| self.card(vec![i], Level::File))
                    .collect();
            }
            let mut seasons: BTreeMap<(bool, bool, i32), Vec<usize>> = BTreeMap::new();
            for &i in &series.members {
                let s = self.items[i].season.unwrap_or(-1);
                seasons.entry((s < 0, s == 0, s)).or_default().push(i);
            }
            return seasons
                .into_iter()
                .map(|((_, _, s), members)| self.card(members, Level::Season(s)))
                .collect();
        }
        let query = loc.search.query.trim().to_lowercase();
        self.titles
            .iter()
            .filter_map(|c| {
                let m = &self.items[c.main];
                match loc.page {
                    BrowsePage::Music => m.is_music().then(|| c.clone()),
                    BrowsePage::Search => self.search(c, &loc.search, &query),
                    _ if m.is_music() => None,
                    _ => {
                        let all = || c.members.iter().map(|&i| &self.items[i]);
                        let matches = match loc.category {
                            Category::Unavailable => all().any(|v| !v.available && !v.is_virtual),
                            Category::Missing => all().any(|v| v.is_virtual),
                            Category::Unmatched => c.unmatched,
                            Category::All => all().any(|v| v.available || v.is_virtual),
                            cat => {
                                !c.unmatched
                                    && cat == Category::for_kind(&m.kind)
                                    && all().any(|v| v.available || v.is_virtual)
                            }
                        };
                        matches.then(|| c.clone())
                    }
                }
            })
            .collect()
    }
    pub(super) fn search(&self, card: &Card, search: &Search, query: &str) -> Option<Card> {
        let m = &self.items[card.main];
        if search.category == Category::All && m.is_music()
            || search.category != Category::All && search.category != Category::for_kind(&m.kind)
        {
            return None;
        }
        let all = || card.members.iter().map(|&i| &self.items[i]);
        let [audio, subs, genre, year, length, rating, status] = &search.filters;
        if !genre.is_empty() && !all().any(|v| v.genres.contains(genre)) {
            return None;
        }
        if !year.is_empty()
            && !m
                .year
                .or_else(|| all().filter_map(|v| v.year).min())
                .is_some_and(|y| format!("{}s", y / 10 * 10) == *year)
        {
            return None;
        }
        if let Some(min) = rating
            .split_whitespace()
            .next()
            .and_then(|x| x.parse::<f64>().ok())
            && !all()
                .filter_map(|v| v.rating)
                .find(|&r| r > 0.0)
                .is_some_and(|r| r >= min)
        {
            return None;
        }
        match status.as_str() {
            "Needs artwork" if card.art.is_some() => return None,
            "Continue watching" if !card.started || card.next.is_none() || card.hidden => {
                return None;
            }
            "Unwatched" if card.started && (!card.hidden || card.watched) => return None,
            "Watched" if !card.watched => return None,
            "Missing" | "Upcoming" if !all().any(|v| file_status(v) == status) => return None,
            _ => (),
        }
        let mut result = card.clone();
        let contains = |s: &str| s.to_lowercase().contains(query);
        if !query.is_empty()
            && ![&card.title, &card.caption, &m.title, &m.path]
                .into_iter()
                .any(|v| contains(v))
            && !m.original_title.as_deref().is_some_and(contains)
            && !m.provider_title.as_deref().is_some_and(contains)
        {
            let n = all()
                .filter(|v| {
                    !v.is_virtual
                        && if m.is_music() {
                            contains(&v.title)
                        } else {
                            v.episode_title.as_deref().is_some_and(contains)
                        }
                })
                .count();
            if n == 0 {
                return None;
            }
            result.caption.push_str(&format!(
                " · {} {}",
                count(n, if m.is_music() { "track" } else { "episode" }),
                if n == 1 { "matches" } else { "match" }
            ));
        }
        if !m.is_music() && (!audio.is_empty() || !subs.is_empty() || !length.is_empty()) {
            let mut total = 0;
            let mut n = 0;
            for v in all().filter(|v| v.available && !v.is_virtual && !v.is_bonus) {
                total += 1;
                if !audio.is_empty() && !v.audio_languages.contains(audio) {
                    continue;
                }
                if subs == "No subtitles" {
                    if !v.tracks_known || v.has_subtitles || !v.subtitle_languages.is_empty() {
                        continue;
                    }
                } else if !subs.is_empty() && !v.subtitle_languages.contains(subs) {
                    continue;
                }
                if match length.as_str() {
                    "Under 30 min" => matches!(runtime(v), 1..=30),
                    "30 min to 1 hour" => matches!(runtime(v), 31..=60),
                    "1 to 2 hours" => matches!(runtime(v), 61..=120),
                    "Over 2 hours" => runtime(v) > 120,
                    _ => true,
                } {
                    n += 1;
                }
            }
            if n == 0 {
                return None;
            }
            if n < total && m.series.is_some() {
                result
                    .caption
                    .push_str(&format!(" · {n} of {} match", count(total, "file")));
            }
        }
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ep(id: &str, series: &str, s: i32, e: i32) -> MediaItem {
        MediaItem {
            id: id.to_owned(),
            path: format!("{id}.mkv"),
            title: id.to_owned(),
            kind: "Show".into(),
            series: Some(series.into()),
            season: Some(s),
            episode: Some(e),
            available: true,
            matched: true,
            ..Default::default()
        }
    }
    #[test]
    fn detail_trail_uses_the_media_hierarchy_even_when_opened_from_home() {
        let mut film = ep("film", "", 1, 1);
        film.kind = "Movie".into();
        film.series = None;
        film.episode = None;
        film.season = None;
        let mut missing = ep("missing", "Next", 2, 1);
        missing.is_virtual = true;
        let db = Catalog::new(vec![film, ep("pilot", "Harbour", 1, 1), missing]);
        let mut loc = Location::new(BrowsePage::Home);
        loc.detail = Some("film".into());
        let trail = db.trail(&loc);
        assert_eq!(trail[0].0, "Movies");
        assert_eq!(trail[0].1.page, BrowsePage::Library);
        assert_eq!(db.browse(&trail[0].1).len(), 1);
        loc.detail = Some("pilot".into());
        let trail = db.trail(&loc);
        assert_eq!(trail[0].0, "Shows");
        assert_eq!(trail[1].0, "Harbour");
        assert_eq!(trail[2].0, "Season 1");
        assert_eq!(db.browse(&trail[2].1)[0].level, Level::File);
        loc.detail = Some("missing".into());
        loc.category = Category::Missing;
        assert_eq!(db.trail(&loc)[0].0, "Missing");
    }
    #[test]
    fn search_requires_one_matching_file_and_preserves_episode_counts() {
        let mut pilot = ep("first", "Series", 1, 1);
        pilot.episode_title = Some("Into the Glass".into());
        pilot.audio_languages = vec!["fr".into()];
        pilot.runtime_minutes = Some(55);
        pilot.file_runtime_minutes = Some(21);
        let mut finale = ep("second", "Series", 1, 2);
        finale.subtitle_languages = vec!["en".into()];
        finale.audio_languages = vec!["it".into()];
        let mut loc = Location::new(BrowsePage::Search);
        loc.search.query = "glass".into();
        loc.search.filters[0] = "fr".into();
        loc.search.filters[4] = "Under 30 min".into();
        let db = Catalog::new(vec![pilot, finale]);
        let results = db.browse(&loc);
        assert_eq!(results.len(), 1);
        assert!(results[0].caption.contains("1 episode matches"));
        assert!(results[0].caption.contains("1 of 2 files match"));
        loc.search.filters[1] = "en".into();
        assert!(
            db.browse(&loc).is_empty(),
            "different audio and subtitle files cannot satisfy both"
        );
        loc.search.filters[1] = "No subtitles".into();
        assert!(
            db.browse(&loc).is_empty(),
            "unknown tracks are not absence of subtitles"
        );
    }
    #[test]
    fn seasons_keep_specials_after_the_last_numbered_season() {
        let mut bonus = ep("bonus", "Series", 0, 1);
        bonus.is_bonus = true;
        bonus.airs_after_season = Some(1);
        let mut longer = ep("long", "Series", 1, 1);
        longer.episode_end = Some(2);
        let mut missing = ep("missing", "Series", 1, 3);
        missing.is_virtual = true;
        missing.available = false;
        let db = Catalog::new(vec![
            bonus,
            ep("short", "Series", 1, 1),
            longer,
            ep("last", "Series", 2, 1),
            missing,
        ]);
        let mut loc = Location::new(BrowsePage::Library);
        loc.series = Some("long".into());
        assert_eq!(
            db.browse(&loc)
                .iter()
                .map(|c| c.title.as_str())
                .collect::<Vec<_>>(),
            ["Season 1", "Season 2", "Extras"]
        );
        loc.season = Some(1);
        let cards = db.browse(&loc);
        assert_eq!(
            cards
                .iter()
                .map(|c| db.items[c.main].id.as_str())
                .collect::<Vec<_>>(),
            ["long", "missing", "bonus"]
        );
        assert_eq!(db.missing, 1);
        assert_eq!(db.unavailable, 0);
        assert!(db.playable(&cards[1]).is_empty());
    }
    #[test]
    fn two_tracks_can_share_a_track_number_without_becoming_versions() {
        let songs = ["intro", "reprise"].map(|id| {
            let mut song = ep(id, "Album", 1, 1);
            song.kind = "Music".into();
            song.artist = Some("Artist".into());
            song
        });
        let db = Catalog::new(songs.into());
        let mut loc = Location::new(BrowsePage::Music);
        assert_eq!(db.browse(&loc)[0].caption, "Artist · 2 tracks");
        loc.series = Some("intro".into());
        assert_eq!(db.browse(&loc).len(), 2);
        assert_eq!(db.versions(0), [0]);
        assert!(db.browse(&Location::new(BrowsePage::Library)).is_empty());
    }
    #[test]
    fn watched_films_offer_resume_and_start_over_until_the_place_is_cleared() -> anyhow::Result<()>
    {
        let temp = tempfile::tempdir()?;
        let db = crate::library::Library::open(temp.path())?;
        let film = MediaItem {
            id: "film".into(),
            title: "Film".into(),
            path: "Film.mp4".into(),
            kind: "Movie".into(),
            available: true,
            ..Default::default()
        };
        db.save(&film)?;
        db.save_progress("film", 90_000, 90_000, true)?;
        let watched = db.all()?.remove(0);
        assert!(watched.watched && !watched.rewatch_finished && !watched.can_resume());
        db.save_progress("film", 34_000, 90_000, false)?;
        let catalog = Catalog::new(db.all()?);
        assert!(catalog.items[0].can_resume() && catalog.titles[0].watched);
        assert_eq!(catalog.titles[0].next, Some(0));
        db.restart_video("film")?;
        db.save_progress("film", 3_000, 90_000, false)?;
        let catalog = Catalog::new(db.all()?);
        assert!(catalog.items[0].watched && !catalog.items[0].can_resume());
        assert_eq!(catalog.titles[0].next, None);
        assert!(db.setting("rewatch:film")?.is_none());
        Ok(())
    }

    #[test]
    fn home_resumes_the_exact_rewatch_even_if_another_episode_copy_is_preferred() {
        let mut hd = ep("hd", "Series", 1, 1);
        hd.watched = true;
        let mut uhd = ep("uhd", "Series", 1, 1);
        uhd.watched = true;
        uhd.position_ms = 60000;
        uhd.last_played = 2000;
        let db = Catalog::new(vec![hd, uhd]);
        let title = &db.titles[0];
        assert_eq!(title.files, [0]);
        assert_eq!(title.next, Some(1));
        assert_eq!(db.home_pick(title), 1);
    }

    #[test]
    fn a_show_continues_the_latest_rewatch_only_after_the_first_viewing() {
        let mut first = ep("one", "Series", 1, 1);
        first.watched = true;
        first.position_ms = 34_000;
        first.last_played = 30;
        first.episode_end = Some(2);
        let mut next = ep("three", "Series", 1, 3);
        let continuing = |first: &MediaItem, next: &MediaItem| {
            Catalog::new(vec![first.clone(), next.clone()]).titles[0].next
        };
        assert_eq!(continuing(&first, &next), Some(1));
        next.watched = true;
        next.last_played = 40;
        assert_eq!(continuing(&first, &next), None);
        first.last_played = 50;
        assert_eq!(continuing(&first, &next), Some(0));
        first.position_ms = 0;
        first.rewatch_finished = true;
        assert_eq!(continuing(&first, &next), Some(1));
        next.rewatch_finished = true;
        next.last_played = 60;
        assert_eq!(continuing(&first, &next), None);
    }

    #[test]
    fn a_hidden_unfinished_title_returns_after_later_playback() {
        let mut first = ep("one", "Series", 1, 1);
        first.watched = true;
        first.last_played = 10;
        let mut next = ep("two", "Series", 1, 2);
        next.hidden_at = 10;
        let mut loc = Location::new(BrowsePage::Search);
        loc.search.filters[6] = "Unwatched".into();
        let db = Catalog::new(vec![first.clone(), next.clone()]);
        assert_eq!(db.browse(&loc).len(), 1);
        loc.search.filters[6] = "Continue watching".into();
        assert!(db.browse(&loc).is_empty());
        next.last_played = 11;
        next.position_ms = 15_000;
        let db = Catalog::new(vec![first, next]);
        assert_eq!(db.browse(&loc)[0].next, Some(1));
    }
}

#[cfg(test)]
mod release_tests {
    use super::*;
    #[test]
    fn chosen_episode_release_applies_across_the_show() {
        let mut files = vec![];
        for n in 1..=2 {
            for variant in ["BW", "Color"] {
                let path = format!("/Series/{variant}/Episode {n}.mkv");
                files.push(MediaItem {
                    id: path.clone(),
                    path,
                    title: format!("Episode {n}"),
                    series: Some("Series".into()),
                    season: Some(1),
                    episode: Some(n),
                    kind: "Show".into(),
                    available: true,
                    preferred_version: Some("Color".into()),
                    ..Default::default()
                });
            }
        }
        let db = Catalog::new(files);
        assert_eq!(db.titles.len(), 1);
        assert_eq!(db.titles[0].files, vec![1, 3]);
        assert_eq!(version_label(&db.items, 1, &db.versions(1)), "Color");
    }
    #[test]
    fn chosen_film_copy_takes_precedence_over_last_played() {
        let movie = |id: &str, played| MediaItem {
            id: id.into(),
            path: format!("Film - {id}.mkv"),
            title: "Film".into(),
            kind: "Movie".into(),
            available: true,
            provider_ids: HashMap::from([("tmdb".into(), "123".into())]),
            preferred_version: Some("UHD".into()),
            last_played: played,
            ..Default::default()
        };
        let mut hd = movie("HD", 1200);
        hd.position_ms = 60000;
        let db = Catalog::new(vec![hd, movie("UHD", 2)]);
        assert_eq!(db.titles.len(), 1);
        assert_eq!(db.titles[0].main, 1);
        assert_eq!(db.playable(&db.titles[0]), vec![1]);
        assert_eq!(db.titles[0].next, Some(0));
        assert_eq!(db.home_pick(&db.titles[0]), 0);
    }
}
