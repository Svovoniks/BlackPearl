//! Library navigation uses indices into a single snapshot. Never keep a row
//! number across a scan: navigation and playback use stable media ids.
use super::{BrowsePage, watch::ShowProgress};
use crate::library::MediaItem;
use chrono::{NaiveDate, Utc};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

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
    fn includes(self, m: &MediaItem) -> bool {
        match self {
            Self::Unavailable => !m.available && !m.is_virtual,
            _ => m.available || m.is_virtual,
        }
    }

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
    // Search and Home can retain the last Library tab for a later return.
    pub(super) fn library_filter(&self) -> Option<Category> {
        (self.page == BrowsePage::Library
            && matches!(self.category, Category::Missing | Category::Unavailable))
        .then_some(self.category)
    }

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

    pub(super) fn open(&self, m: &MediaItem, level: Level) -> Self {
        let mut loc = self.clone();
        match level {
            Level::Title if m.series.is_some() => {
                loc.series = Some(m.id.clone());
                loc.season = None;
                if loc.page == BrowsePage::Home {
                    loc.page = BrowsePage::Library;
                    loc.category = Category::All;
                }
            }
            Level::Season(s) => loc.season = Some(s),
            _ => loc.detail = Some(m.id.clone()),
        }
        loc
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
    pub home_unwatched: bool,
    pub next: Option<usize>,
    show_progress: Option<Arc<ShowProgress>>,
}
#[derive(Default)]
pub(crate) struct Catalog {
    pub items: Vec<MediaItem>,
    pub by_id: HashMap<String, usize>,
    pub titles: Vec<Card>,
    pub title_for: HashMap<usize, usize>,
    history_only: HashMap<String, Vec<usize>>,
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
fn air_date(m: &MediaItem) -> Option<NaiveDate> {
    m.air_date
        .as_deref()
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
}

pub(crate) fn file_status(m: &MediaItem) -> &'static str {
    if m.is_virtual {
        if air_date(m).is_some_and(|d| d > Utc::now().date_naive()) {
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

fn ranked_files(items: &[MediaItem], members: &[usize], selected: Option<&str>) -> Vec<usize> {
    let mut preferred = HashSet::new();
    if let Some(&first) = members.first() {
        let title = &items[first];
        if !title.is_music() && (selected.is_some() || title.preferred_version.is_some()) {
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
            // An explicitly opened release takes priority for the whole run.
            // When this episode has only one copy the saved preference applies.
            let current = selected.and_then(|id| {
                let i = *members.iter().find(|&&i| items[i].id == id)?;
                let m = &items[i];
                let group = versions.get(&(m.season, m.episode, m.episode_end))?;
                (group.len() > 1 && group.contains(&i)).then(|| version_label(items, i, group))
            });
            if let Some(label) = current
                .as_deref()
                .filter(|s| !s.is_empty())
                .or(title.preferred_version.as_deref())
                .filter(|s| !s.is_empty())
            {
                for group in versions.values().filter(|g| g.len() > 1) {
                    for &i in group {
                        if version_label(items, i, group).eq_ignore_ascii_case(label) {
                            preferred.insert(i);
                        }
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
    files
}

// Rank copies within each episode before deciding which episodes a file covers.
// E1–2 must not hide E2 when watching E1, or hide E1 when going back from E2.
// Keep all copies in each slot so a phone can try another file on disk.
pub(crate) fn playback_candidates(
    items: &[MediaItem],
    members: &[usize],
    current: &MediaItem,
) -> Vec<usize> {
    let mut files = ranked_files(items, members, Some(&current.id));
    files.retain(|&i| {
        let m = &items[i];
        if m.id == current.id {
            return true;
        }
        if !m.available || m.is_virtual || m.path.is_empty() {
            return false;
        }
        current.is_music()
            || m.season != current.season
            || m.episode_end.max(m.episode) < current.episode
            || m.episode > current.episode_end.max(current.episode)
    });
    files.sort_by_key(|&i| {
        let m = &items[i];
        (m.season.unwrap_or(i32::MAX), m.episode.unwrap_or(i32::MAX))
    });
    files
}

// In playback order a file competes only with files starting at or before it.
// Later overlapping ranges must not replay an episode in the same run.
pub(crate) fn playback_order(items: &[MediaItem], mut files: Vec<usize>) -> Vec<usize> {
    let mut through = None;
    files.retain(|&i| {
        let m = &items[i];
        if m.is_music() {
            return true;
        }
        let (Some(season), Some(episode)) = (m.season, m.episode) else {
            return true;
        };
        if through.is_some_and(|last| (season, episode) <= last) {
            return false;
        }
        through = Some((season, m.episode_end.unwrap_or(episode).max(episode)));
        true
    });
    files
}

fn bonus_order(m: &MediaItem) -> u8 {
    match m.bonus_kind.as_deref() {
        _ if !m.is_bonus => 0,
        Some("special") => 1,
        Some("opening") => 2,
        Some("ending") => 3,
        Some("trailer") => 4,
        _ => 5,
    }
}

fn placed_in(m: &MediaItem, season: i32) -> bool {
    season > 0
        && m.season == Some(0)
        && (m.airs_before_season == Some(season) || m.airs_after_season == Some(season))
}

// Leave a slot before each episode for specials. An after-season special
// follows even unnumbered episodes. The Specials page uses original numbers.
fn episode_slot(m: &MediaItem, placement: Option<i32>) -> i64 {
    if m.season == Some(0) && placement.is_some() {
        if m.airs_before_season == placement {
            return 2 * i64::from(m.airs_before_episode.unwrap_or(1)) - 1;
        }
        return i64::MAX;
    }
    2 * i64::from(m.episode.unwrap_or(i32::MAX))
}

fn preferred(items: &[MediaItem], members: &[usize]) -> Vec<usize> {
    if members.first().is_some_and(|&i| items[i].series.is_none()) {
        let mut files = members.to_vec();
        files.sort_by_cached_key(|&i| film_order(&items[i]));
        return files;
    }
    let mut files = ranked_files(items, members, None);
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
        (
            m.season.unwrap_or(i32::MAX),
            m.episode.unwrap_or(i32::MAX),
            bonus_order(m),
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

fn language_source(file: &MediaItem) -> bool {
    file.available && !file.is_virtual && !file.is_bonus && !file.is_music()
}

impl Catalog {
    // Use the same files as the language predicates. History-only copies
    // and disconnected episodes still contribute to watch history.
    pub(super) fn refresh_language_choices(&mut self) {
        let mut audio = BTreeSet::new();
        let mut subtitles = BTreeSet::new();
        for &index in self.by_id.values() {
            let file = &self.items[index];
            if file.is_extra || file.extra_of.is_some() || !language_source(file) {
                continue;
            }
            audio.extend(file.audio_languages.iter());
            subtitles.extend(file.subtitle_languages.iter());
        }
        let choices = |values: BTreeSet<&String>| {
            values
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .cloned()
                .collect::<Vec<_>>()
        };
        self.filters[0] = choices(audio);
        self.filters[1] = choices(subtitles);
        self.filters[1].insert(0, "No subtitles".into());
    }

    pub fn new(items: Vec<MediaItem>) -> Self {
        Self::for_listing(items, |_| true)
    }

    // A phone lists only available files. Keep the other copies out of
    // navigation, search, version labels and counts, but retain their history.
    pub(crate) fn for_listing(items: Vec<MediaItem>, listed: impl Fn(&MediaItem) -> bool) -> Self {
        let mut db = Self {
            items,
            ..Default::default()
        };
        let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        let mut genres = BTreeSet::new();
        let mut decades = BTreeSet::new();
        for (i, m) in db.items.iter().enumerate() {
            if !listed(m) {
                if !m.is_extra && m.extra_of.is_none() && !m.is_virtual && !m.is_music() {
                    db.history_only
                        .entry(m.title_key().to_lowercase())
                        .or_default()
                        .push(i);
                }
                continue;
            }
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
            if (m.available || m.is_virtual) && !m.is_music() {
                genres.extend(m.genres.iter().filter(|s| !s.trim().is_empty()).cloned());
                if let Some(y) = m.year.filter(|y| *y > 1800) {
                    decades.insert(y / 10 * 10);
                }
            }
        }
        db.refresh_language_choices();
        db.filters[2] = genres.into_iter().collect();
        db.filters[3] = decades.into_iter().rev().map(|y| format!("{y}s")).collect();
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
            db.unavailable +=
                usize::from(db.in_category(&card.members, Category::Unavailable, Level::Title));
            if !db.items[card.main].is_music() {
                db.missing +=
                    usize::from(db.in_category(&card.members, Category::Missing, Level::Title));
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

    // Library tabs classify a whole title, even when a breadcrumb starts
    // from a single episode or one of several copies.
    fn title_category(&self, item: &MediaItem) -> Category {
        if self.title(&item.id).is_some_and(|title| title.unmatched) {
            Category::Unmatched
        } else {
            Category::for_kind(&item.kind)
        }
    }

    pub(super) fn title_location(&self, id: &str) -> Option<Location> {
        // Add can find an offline episode first. Use the same list of
        // visible versions and seasons as opening the title from Library.
        let title = self.title(id)?;
        let mut library = Location::new(BrowsePage::Library);
        let card = if let Some(visible) = self.visible_title(title, Category::All) {
            library.category = self.title_category(&self.items[visible.main]);
            visible
        } else {
            library.category = Category::Unavailable;
            self.visible_title(title, Category::Unavailable)?
        };
        Some(library.open(&self.items[card.main], Level::Title))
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
    /// Playback selects one copy. Clearing a mark must also clear the other
    /// copies whose completion would immediately restore it on the card.
    pub(crate) fn marked(&self, index: usize, level: Level, watched: bool) -> Vec<usize> {
        let item = &self.items[index];
        let Some(title) = self.title(&item.id) else {
            return vec![index];
        };
        let mut affected = vec![index];
        for &i in &title.members {
            let other = &self.items[i];
            if i == index || other.is_virtual || other.is_extra {
                continue;
            }
            let include = match level {
                _ if item.series.is_none() => !watched,
                Level::Title => true,
                Level::Season(season) => other.season.unwrap_or(-1) == season,
                Level::File => !watched && super::watch::episode_overlap(item, other),
            };
            if include {
                affected.push(i);
            }
        }
        affected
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
        self.listed_card(members, level, None)
    }

    pub(super) fn listed_card(
        &self,
        members: Vec<usize>,
        level: Level,
        filter: Option<Category>,
    ) -> Card {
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
        // Title and season badges require even the disconnected episodes.
        // A file only needs its own keys against the full title's coverage.
        let history = if level == Level::File {
            None
        } else if filter.is_some() && self.history_only.is_empty() {
            // A filtered desktop card lists only the visible files, but the
            // watched mark still covers the entire title or season.
            self.title(&m.id).map(|title| {
                title
                    .members
                    .iter()
                    .copied()
                    .filter(|&i| match level {
                        Level::Season(s) => items[i].season.unwrap_or(-1) == s,
                        _ => true,
                    })
                    .collect()
            })
        } else if self.history_only.is_empty() {
            None
        } else {
            self.history_only
                .get(&m.title_key().to_lowercase())
                .map(|other| {
                    let mut history = members.clone();
                    history.extend(other.iter().copied().filter(|&i| match level {
                        Level::Season(s) => items[i].season.unwrap_or(-1) == s,
                        _ => true,
                    }));
                    history
                })
        };
        let required = history.as_deref().unwrap_or(&members);
        // Compute coverage once per title. Season and episode badges use
        // every release, including combined files hidden by the preferred cut.
        let show = (m.series.is_some() && !m.is_music()).then(|| {
            if level != Level::Title
                && let Some(coverage) = self.title(&m.id).and_then(|c| c.show_progress.as_ref())
            {
                return ShowProgress::with_coverage(items, required, coverage);
            }
            ShowProgress::new(items, required, required)
        });
        let started = all().any(|v| v.watched || v.position_ms >= 10_000);
        let watched = match &show {
            Some(show) => show.watched,
            None if m.series.is_none() => {
                m.watched || (!m.can_resume() && required.iter().any(|&i| items[i].watched))
            }
            None => !considered.is_empty() && considered.iter().all(|&i| items[i].watched),
        };
        let completed = |i: usize| match &show {
            Some(show) => show.completed(&items[i]),
            None if m.series.is_none() => watched,
            None => items[i].watched,
        };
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
            .filter(|&i| items[i].can_resume() && (m.series.is_none() || !completed(i)))
            .max_by_key(|&i| items[i].last_played);
        // A film can continue only on a playable copy with a saved place.
        // An offline partial copy must not start another cut at the beginning.
        let mut next = if m.series.is_none() {
            resume
        } else {
            resume.or_else(|| considered.iter().copied().find(|&i| !completed(i)))
        };
        // Specials count toward the badge, but a show with only specials
        // left still advances through the regular episodes of a rewatch.
        if next.is_none() && show.is_some() {
            next = next_rewatch(items, &members, &considered);
        }
        // Home returns a hidden continuation to Unwatched only if the title
        // was never finished. The poster's watched mark has stricter rules.
        let home_unwatched = if !started {
            true
        } else if !hidden || next.is_none() {
            false
        } else if m.series.is_none() {
            !all().any(|v| v.watched)
        } else {
            // Specials count here only when there are no regular episodes.
            considered.iter().any(|&i| !completed(i))
        };
        let progress = if watched {
            1.0
        } else if level != Level::File
            && let Some(show) = &show
        {
            show.progress
        } else {
            super::grid::file_progress(m)
        };
        let progress_label = if watched {
            "Watched".into()
        } else if started
            && level != Level::File
            && let Some(show) = &show
            && show.episodes > 1
        {
            format!(
                "{}% · {} of {} episodes",
                (progress * 100.0).round() as i32,
                show.watched_count,
                show.episodes
            )
        } else if let Some(i) = resume.filter(|&i| m.series.is_some() || i == main) {
            format!("Resume · {}", clock(items[i].position_ms / 1000))
        } else {
            String::new()
        };
        let show_progress = show.filter(|_| level == Level::Title).map(Arc::new);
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
                    && t.members.iter().any(|&i| {
                        items[i].season != m.season
                            && filter.is_none_or(|cat| cat.includes(&items[i]))
                    })
                    && let Some(disc) = m.season
                {
                    caption.push(format!("Disc {disc}"));
                }
            }
            Level::File => {
                caption.push(episode_meta(m));
                // Details can switch between all copies. The grid counts
                // only the versions in the current listing.
                let mut versions = self.versions(main);
                if let Some(category) = filter {
                    versions.retain(|&i| category.includes(&items[i]));
                }
                if versions.len() > 1 {
                    caption.push(version_label(items, main, &versions));
                    caption.push(count(versions.len(), "version"));
                }
            }
        }
        caption.push(status.to_string());
        Card {
            show_progress,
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
            home_unwatched,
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
    pub(super) fn action_ids<'a>(
        &self,
        cards: impl IntoIterator<Item = &'a Card>,
        display_specials: bool,
        filter: Option<Category>,
    ) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        for card in cards {
            let m = &self.items[card.main];
            let mut files = self.playable(card);
            if m.series.is_some() && !m.is_music() && card.level != Level::File {
                if display_specials
                    && filter != Some(Category::Unavailable)
                    && let Level::Season(s) = card.level
                    && s > 0
                    && let Some(title) = self.title(&m.id)
                {
                    // Metadata may place just one release of a special.
                    // Match the season before choosing a preferred copy.
                    let specials: Vec<_> = title
                        .members
                        .iter()
                        .copied()
                        .filter(|&i| {
                            let file = &self.items[i];
                            file.available && !file.is_virtual && placed_in(file, s)
                        })
                        .collect();
                    files.extend(preferred(&self.items, &specials));
                }
                files.sort_by_key(|&i| {
                    let file = &self.items[i];
                    let placement = if display_specials && file.season == Some(0) {
                        file.airs_before_season.or(file.airs_after_season)
                    } else {
                        None
                    };
                    (
                        placement.or(file.season).unwrap_or(i32::MAX),
                        episode_slot(file, placement),
                        &file.path,
                    )
                });
            }
            // A selection can include both a numbered season and Specials.
            ids.extend(
                files
                    .into_iter()
                    .filter(|&i| seen.insert(i))
                    .map(|i| self.items[i].id.clone()),
            );
        }
        ids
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
            at.page = if m.is_music() && m.available {
                BrowsePage::Music
            } else {
                BrowsePage::Library
            };
            at.category = if m.is_virtual && loc.category == Category::Missing {
                Category::Missing
            } else if !m.is_virtual && !m.available {
                Category::Unavailable
            } else {
                self.title_category(m)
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
    // LibraryCatalog.TitleStatus: a mixed group needs a dated, aired gap.
    // An entirely virtual season can be upcoming. A title without playable
    // files also needs a wanted entry to keep old placeholders out.
    pub(super) fn in_category(&self, members: &[usize], category: Category, level: Level) -> bool {
        let mut all = members.iter().map(|&i| &self.items[i]);
        if category == Category::Unavailable {
            return all.any(|m| category.includes(m));
        }
        let playable = all.clone().any(|m| !m.is_virtual && m.available);
        if category != Category::Missing {
            return playable || all.any(|m| m.is_virtual && m.wanted);
        }
        all.any(|m| {
            m.is_virtual
                && if playable {
                    air_date(m).is_some_and(|date| date <= Utc::now().date_naive())
                } else {
                    level != Level::Title || m.wanted
                }
        })
    }

    // The snapshot retains every release for progress, but the grid and
    // search match only the files in the current view.
    pub(super) fn visible_title<'a>(
        &self,
        title: &'a Card,
        category: Category,
    ) -> Option<Cow<'a, Card>> {
        if !self.in_category(&title.members, category, Level::Title) {
            return None;
        }
        let visible = |&i: &usize| category.includes(&self.items[i]);
        if title.members.iter().all(visible) {
            return Some(Cow::Borrowed(title));
        }
        let members = title.members.iter().copied().filter(visible).collect();
        let mut card = self.listed_card(members, Level::Title, Some(category));
        if category != Category::Unavailable {
            card.started = title.started;
            card.hidden = title.hidden;
            card.home_unwatched = title.home_unwatched;
            card.next = title.next;
        }
        Some(Cow::Owned(card))
    }

    pub fn browse(&self, loc: &Location) -> Vec<Card> {
        self.browse_with_specials(loc, false)
    }

    pub(super) fn browse_with_specials(&self, loc: &Location, display_specials: bool) -> Vec<Card> {
        let filter = loc.library_filter();
        let category = filter.unwrap_or(Category::All);
        let visible = |&i: &usize| category.includes(&self.items[i]);
        if let Some(series) = loc.series.as_deref().and_then(|s| self.title(s)) {
            if !self.in_category(&series.members, category, Level::Title) {
                return Vec::new();
            }
            if self.items[series.main].is_music() {
                return series
                    .files
                    .iter()
                    .filter(|&i| visible(i))
                    .map(|&i| self.listed_card(vec![i], Level::File, Some(category)))
                    .collect();
            }
            if let Some(s) = loc.season {
                // Pick releases after filtering. An online cut must not hide
                // another copy of the episode in Unavailable.
                let members: Vec<_> = series
                    .members
                    .iter()
                    .copied()
                    .filter(visible)
                    .filter(|&i| {
                        let m = &self.items[i];
                        m.season.unwrap_or(-1) == s
                            || (display_specials && placed_in(m, s))
                            || (s > 0
                                && m.season == Some(0)
                                && m.is_bonus
                                && m.airs_after_season == Some(s))
                    })
                    .collect();
                let mut files = preferred(&self.items, &members);
                if filter == Some(Category::Missing) {
                    files.retain(|&i| self.items[i].is_virtual);
                    if files
                        .iter()
                        .any(|&i| file_status(&self.items[i]) == "Missing")
                    {
                        files.retain(|&i| file_status(&self.items[i]) == "Missing");
                    }
                }
                files.sort_by_key(|&i| {
                    let m = &self.items[i];
                    (
                        episode_slot(m, (s > 0).then_some(s)),
                        bonus_order(m),
                        &m.path,
                    )
                });
                return files
                    .into_iter()
                    .map(|i| self.listed_card(vec![i], Level::File, Some(category)))
                    .collect();
            }
            let mut seasons: BTreeMap<(bool, bool, i32), Vec<usize>> = BTreeMap::new();
            for i in series.members.iter().copied().filter(visible) {
                let s = self.items[i].season.unwrap_or(-1);
                seasons.entry((s < 0, s == 0, s)).or_default().push(i);
            }
            return seasons
                .into_iter()
                .filter_map(|((_, _, s), members)| {
                    let level = Level::Season(s);
                    filter
                        .is_none_or(|cat| self.in_category(&members, cat, level))
                        .then(|| self.listed_card(members, level, Some(category)))
                })
                .collect();
        }
        let query = loc.search.query.trim().to_lowercase();
        self.titles
            .iter()
            .filter_map(|c| {
                let m = &self.items[c.main];
                match loc.page {
                    BrowsePage::Music if m.is_music() => {
                        self.visible_title(c, Category::All).map(Cow::into_owned)
                    }
                    BrowsePage::Music => None,
                    BrowsePage::Search => self.search(c, &loc.search, &query),
                    _ if m.is_music() && loc.category != Category::Unavailable => None,
                    _ => {
                        let category = loc.category;
                        let matches = match category {
                            Category::Unavailable | Category::Missing | Category::All => true,
                            Category::Unmatched => c.unmatched,
                            cat => !c.unmatched && cat == Category::for_kind(&m.kind),
                        };
                        if matches {
                            self.visible_title(c, category).map(Cow::into_owned)
                        } else {
                            None
                        }
                    }
                }
            })
            .collect()
    }
    pub(super) fn search(&self, card: &Card, search: &Search, query: &str) -> Option<Card> {
        let card = self.visible_title(card, Category::All)?;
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
            "Unwatched" if !card.home_unwatched => return None,
            "Watched" if !card.watched => return None,
            "Missing" | "Upcoming" if !all().any(|v| file_status(v) == status) => return None,
            _ => (),
        }
        let mut result = card.as_ref().clone();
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
            for v in all().filter(|v| language_source(v)) {
                total += 1;
                if !audio.is_empty() && !v.audio_languages.contains(audio) {
                    continue;
                }
                if subs == "No subtitles" {
                    if !v.sidecars_checked || v.has_subtitles || !v.subtitle_languages.is_empty() {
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
    fn placeholder(id: &str, show: &str, season: i32, episode: i32, date: &str) -> MediaItem {
        MediaItem {
            is_virtual: true,
            available: false,
            air_date: Some(date.into()),
            ..ep(id, show, season, episode)
        }
    }

    fn check_category(category: Category, expected: &str) {
        let mut offline = ep("offline", "Example", 1, 4);
        offline.available = false;
        let db = Catalog::new(vec![
            ep("first", "Example", 1, 1),
            placeholder("aired", "Example", 1, 2, "2020-01-01"),
            placeholder("future", "Example", 1, 3, "2999-01-01"),
            offline,
            ep("other", "Example", 2, 1),
        ]);
        let mut loc = Location::new(BrowsePage::Library);
        loc.category = category;
        for level in [Level::Title, Level::Season(1), Level::File] {
            let cards = db.browse(&loc);
            assert_eq!(cards.len(), 1, "expected one {level:?} in {category:?}");
            let card = &cards[0];
            assert_eq!(card.level, level);
            loc = loc.open(&db.items[card.main], card.level);
            assert_eq!(loc.category, category);
        }
        assert_eq!(loc.detail.as_deref(), Some(expected));
        let trail = db.trail(&loc);
        for (_, parent) in &trail[..3] {
            assert_eq!(parent.category, category);
            assert_eq!(db.browse(parent).len(), 1);
        }
        assert_eq!(db.title(expected).unwrap().members.len(), 5);
        // The Library tab is remembered when switching to Search. It must
        // not constrain the title opened from the search results.
        let mut search = Location::new(BrowsePage::Search);
        search.category = category;
        let result = &db.browse(&search)[0];
        let from_search = search.open(&db.items[result.main], result.level);
        assert_eq!(db.browse(&from_search).len(), 2);
    }

    #[test]
    fn library_category_missing_keeps_only_aired_gaps_after_opening_a_show() {
        check_category(Category::Missing, "aired");
    }

    #[test]
    fn library_category_unavailable_keeps_only_offline_files_after_opening_a_show() {
        check_category(Category::Unavailable, "offline");
    }

    #[test]
    fn library_category_missing_counts_tracked_titles_and_handles_upcoming_seasons() {
        let mut wanted = placeholder("wanted", "Tracked", 1, 1, "2999-01-01");
        wanted.wanted = true;
        let mut offline = ep("away", "Offline", 1, 1);
        offline.available = false;
        let db = Catalog::new(vec![
            ep("first", "Example", 1, 1),
            placeholder("aired", "Example", 1, 2, "2020-01-01"),
            placeholder("next", "Example", 2, 1, "2999-01-01"),
            ep("current", "Up to date", 1, 1),
            placeholder("future", "Up to date", 1, 2, "2999-01-01"),
            placeholder("undated", "Up to date", 1, 3, ""),
            placeholder("orphan", "Orphan", 1, 1, "2020-01-01"),
            offline,
            placeholder("gone", "Offline", 1, 2, "2020-01-01"),
            wanted,
        ]);
        let mut loc = Location::new(BrowsePage::Library);
        loc.category = Category::Missing;
        assert_eq!(db.missing, 2);
        assert_eq!(db.unavailable, 1);
        assert_eq!(
            db.browse(&loc)
                .iter()
                .map(|c| c.title.as_str())
                .collect::<Vec<_>>(),
            ["Example", "Tracked"]
        );
        loc.series = Some("first".into());
        let seasons = db.browse(&loc);
        assert_eq!(seasons.len(), 2);
        assert_eq!(seasons[1].status, "Upcoming");
        loc.season = Some(2);
        assert_eq!(db.items[db.browse(&loc)[0].main].id, "next");
        loc.series = Some("orphan".into());
        loc.season = None;
        assert!(db.browse(&loc).is_empty());
    }

    #[test]
    fn library_category_all_and_search_reject_untracked_placeholders_without_a_file() {
        let mut wanted = placeholder("wanted", "Tracked", 1, 1, "2999-01-01");
        wanted.wanted = true;
        let mut offline = ep("away", "Offline", 1, 1);
        offline.available = false;
        let db = Catalog::new(vec![
            ep("first", "Example", 1, 1),
            placeholder("aired", "Example", 1, 2, "2020-01-01"),
            placeholder("orphan", "Orphan", 1, 1, "2020-01-01"),
            offline,
            placeholder("gone", "Offline", 1, 2, "2020-01-01"),
            wanted,
        ]);
        for (page, category) in [
            (BrowsePage::Library, Category::All),
            (BrowsePage::Library, Category::Shows),
            (BrowsePage::Search, Category::All),
        ] {
            let mut loc = Location::new(page);
            loc.category = category;
            let cards = db.browse(&loc);
            assert_eq!(
                cards.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(),
                ["Example", "Tracked"]
            );
            let season = loc.open(&db.items[cards[1].main], Level::Title);
            assert_eq!(db.browse(&season).len(), 1);
            for id in ["orphan", "gone"] {
                loc.series = Some(id.into());
                assert!(db.browse(&loc).is_empty());
            }
        }
    }

    #[test]
    fn picker_opens_visible_seasons_even_if_the_first_match_is_offline() {
        let mut offline = ep("disconnected", "Example", 1, 1);
        offline.available = false;
        let online = ep("playable", "Example", 2, 1);
        let mut missing = placeholder("tracked", "Example", 3, 1, "2020-01-01");
        missing.wanted = true;
        for active in [online, missing] {
            let mut items = vec![offline.clone(), active.clone()];
            for _ in 0..2 {
                let db = Catalog::new(items.clone());
                for id in [&offline.id, &active.id] {
                    let route = db.title_location(id).unwrap();
                    assert_eq!(route.category, Category::Shows);
                    let seasons = db.browse(&route);
                    assert_eq!(seasons.len(), 1);
                    assert_eq!(seasons[0].level, Level::Season(active.season.unwrap()));
                }
                items.reverse();
            }
        }
        let db = Catalog::new(vec![offline]);
        let route = db.title_location("disconnected").unwrap();
        assert_eq!(route.category, Category::Unavailable);
        assert_eq!(db.browse(&route)[0].level, Level::Season(1));
    }

    #[test]
    fn picker_opens_the_available_movie_copy() {
        let film = |id: &str, available| MediaItem {
            id: id.into(),
            title: "Same film".into(),
            kind: "Movie".into(),
            path: format!("{id}.mkv"),
            available,
            metadata_provider: Some("tmdb".into()),
            metadata_id: Some(22),
            ..Default::default()
        };
        let db = Catalog::new(vec![film("offline", false), film("online", true)]);
        let route = db.title_location("offline").unwrap();
        assert_eq!(route.category, Category::Movies);
        assert_eq!(route.detail.as_deref(), Some("online"));
    }

    #[test]
    fn library_category_unavailable_selects_the_offline_copy_before_deduplication() {
        let mut online = ep("online", "Example", 1, 1);
        online.watched = true;
        let mut offline = ep("offline", "Example", 1, 1);
        offline.available = false;
        let db = Catalog::new(vec![online, offline]);
        let mut loc = Location::new(BrowsePage::Library);
        loc.category = Category::Unavailable;
        for _ in 0..3 {
            let cards = db.browse(&loc);
            assert_eq!(cards.len(), 1);
            let card = &cards[0];
            assert_eq!(db.items[card.main].id, "offline");
            assert!(card.watched && db.playable(card).is_empty());
            assert!(!card.caption.contains("versions"), "{}", card.caption);
            loc = loc.open(&db.items[card.main], card.level);
        }
    }

    #[test]
    fn unmatched_titles_open_and_return_to_their_actual_library_category() {
        let film = MediaItem {
            id: "film".into(),
            title: "Film".into(),
            kind: "Movie".into(),
            available: true,
            matched: false,
            ..Default::default()
        };
        let mut pilot = ep("pilot", "Unidentified", 1, 1);
        pilot.matched = false;
        let mut other = ep("other", "Identified", 1, 1);
        other.matched = false;
        let db = Catalog::new(vec![film, pilot, other, ep("next", "Identified", 1, 2)]);
        for id in ["film", "pilot"] {
            let mut detail = Location::new(BrowsePage::Search);
            detail.detail = Some(id.into());
            let trail = db.trail(&detail);
            assert_eq!(trail[0].0, "Unmatched");
            let results = db.browse(&trail[0].1);
            assert_eq!(results.len(), 2);
            assert!(results.iter().any(|c| db.items[c.main].id == id));
            assert_eq!(db.title_location(id).unwrap().category, Category::Unmatched);
        }
        // One unmatched episode does not make an identified series unmatched.
        let mut detail = Location::new(BrowsePage::Home);
        detail.detail = Some("other".into());
        assert_eq!(db.trail(&detail)[0].0, "Shows");
        assert_eq!(
            db.title_location("other").unwrap().category,
            Category::Shows
        );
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
    fn no_subtitles_uses_completed_file_checks_even_without_a_track_reader() -> anyhow::Result<()> {
        use crate::library::{HeaderBackfill, Library};
        let dir = tempfile::tempdir()?;
        let library = Library::open(dir.path())?;
        let path = dir.path().join("Film.avi");
        let subtitle = path.with_extension("fr.srt");
        std::fs::write(&path, b"video")?;
        library.save(&MediaItem {
            id: "film".into(),
            path: path.to_string_lossy().into_owned(),
            title: "Film".into(),
            available: true,
            ..Default::default()
        })?;
        let mut search = Location::new(BrowsePage::Search);
        search.search.filters[1] = "No subtitles".into();
        let mut catalog = Catalog::new(library.all()?);
        assert!(catalog.browse(&search).is_empty(), "not indexed yet");
        let mut check = |expected: usize| -> anyhow::Result<()> {
            let mut pass = HeaderBackfill::default();
            let probe = catalog.items[0].search_headers().unwrap();
            assert_eq!(pass.batch(&library, &[probe])?, 1);
            assert!(pass.take_changes(&library)?[0].apply_to(&mut catalog.items[0]));
            assert_eq!(catalog.browse(&search).len(), expected);
            let reopened = Library::open(dir.path())?;
            assert_eq!(
                Catalog::new(reopened.all()?).browse(&search).len(),
                expected
            );
            Ok(())
        };
        check(1)?;
        std::fs::write(&subtitle, b"subtitles")?;
        check(0)?;
        std::fs::remove_file(&subtitle)?;
        check(1)?;
        std::fs::remove_file(&path)?;
        check(0)?;
        std::fs::write(&path, b"back")?;
        check(1)?;
        Ok(())
    }

    #[test]
    fn search_can_match_an_early_batch_while_later_files_are_unread() -> anyhow::Result<()> {
        use crate::library::{HeaderBackfill, Library};
        let dir = tempfile::tempdir()?;
        let library = Library::open(dir.path())?;
        for (name, code) in [("first", "fr"), ("second", "it")] {
            let file = dir.path().join(format!("{name}.avi"));
            std::fs::write(&file, b"video")?;
            std::fs::write(dir.path().join(format!("{name}.{code}.srt")), b"caption")?;
            library.save(&MediaItem {
                id: name.into(),
                path: file.to_string_lossy().into_owned(),
                title: name.into(),
                available: true,
                ..Default::default()
            })?;
        }
        let mut catalog = Catalog::new(library.all()?);
        let mut search = Location::new(BrowsePage::Search);
        search.search.filters[1] = "fr".into();
        assert!(catalog.browse(&search).is_empty());
        let mut pass = HeaderBackfill::default();
        for (id, expected) in [
            ("first", vec!["No subtitles", "fr"]),
            ("second", vec!["No subtitles", "fr", "it"]),
        ] {
            let file = &catalog.items[catalog.by_id[id]];
            pass.batch(&library, &[file.search_headers().unwrap()])?;
            let updates = pass.take_changes(&library)?;
            assert_eq!(updates.len(), 1);
            assert!(updates[0].apply_to(&mut catalog.items[catalog.by_id[id]]));
            catalog.refresh_language_choices();
            assert_eq!(catalog.filters[1], expected);
            let matches = catalog.browse(&search);
            assert_eq!(matches.len(), 1);
            assert_eq!(catalog.items[matches[0].main].id, "first");
        }
        Ok(())
    }

    #[test]
    fn search_offers_only_languages_that_can_match_and_drops_stale_results() {
        let mut file = ep("first", "Series", 1, 1);
        file.audio_languages = vec!["de".into()];
        file.subtitle_languages = vec!["pt".into(), "it".into()];
        let mut other = ep("offline", "Series", 1, 2);
        other.available = false;
        other.audio_languages = vec!["fr".into()];
        other.subtitle_languages = vec!["es".into()];
        let mut bonus = ep("bonus", "Series", 0, 1);
        bonus.is_bonus = true;
        bonus.audio_languages = vec!["en".into()];
        let mut db = Catalog::new(vec![file, other, bonus]);
        let mut loc = Location::new(BrowsePage::Search);
        loc.search.filters[0] = "de".into();
        assert_eq!(db.browse(&loc).len(), 1);
        assert_eq!(db.filters[0], ["de"]);
        assert_eq!(db.filters[1], ["No subtitles", "it", "pt"]);
        db.items[0].audio_languages.clear();
        db.items[0].subtitle_languages.clear();
        db.refresh_language_choices();
        assert!(db.browse(&loc).is_empty());
        assert!(db.filters[0].is_empty());
        assert_eq!(db.filters[1], ["No subtitles"]);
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
    fn desktop_listing_hides_disconnected_episodes_without_forgetting_their_marks() {
        let first = ep("first", "Example", 1, 1);
        let offline = |id: &str, season, episode| MediaItem {
            available: false,
            episode_title: Some("Hidden episode".into()),
            ..ep(id, "Example", season, episode)
        };
        let mut alternate = offline("copy", 1, 1);
        alternate.watched = true;
        let db = Catalog::new(vec![
            first,
            alternate,
            offline("away", 1, 2),
            offline("other", 2, 1),
        ]);
        for page in [BrowsePage::Library, BrowsePage::Search] {
            let mut loc = Location::new(page);
            let cards = db.browse(&loc);
            assert_eq!(cards[0].members, [0]);
            assert!(!cards[0].watched);
            loc.series = Some("first".into());
            let seasons = db.browse(&loc);
            assert_eq!(seasons.len(), 1);
            assert_eq!(seasons[0].members, [0]);
            assert!(!seasons[0].watched);
            loc.season = Some(1);
            let files = db.browse(&loc);
            assert_eq!(files.len(), 1);
            assert!(files[0].watched);
            assert!(
                !files[0].caption.contains("versions"),
                "{}",
                files[0].caption
            );
            // Details still offers both copies.
            assert_eq!(db.versions(files[0].main).len(), 2);
        }
        let mut search = Location::new(BrowsePage::Search);
        search.search.query = "Hidden episode".into();
        assert!(db.browse(&search).is_empty());
    }

    #[test]
    fn desktop_listing_routes_disconnected_albums_and_tracks_to_unavailable() {
        let track = |id: &str, album, available| MediaItem {
            kind: "Music".into(),
            available,
            ..ep(id, album, 1, 1)
        };
        let db = Catalog::new(vec![
            track("here", "Album", true),
            MediaItem {
                season: Some(2),
                ..track("lost", "Album", false)
            },
            track("gone", "Offline", false),
        ]);
        let music = Location::new(BrowsePage::Music);
        let albums = db.browse(&music);
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].members, [0]);
        let here = db.browse(&music.open(&db.items[0], Level::Title));
        assert_eq!(here.len(), 1);
        assert!(!here[0].caption.contains("Disc "), "{}", here[0].caption);
        let mut loc = Location::new(BrowsePage::Library);
        loc.category = Category::Unavailable;
        assert_eq!(db.unavailable, 2);
        let albums = db.browse(&loc);
        assert_eq!(albums.len(), 2);
        for album in albums {
            let tracks = db.browse(&loc.open(&db.items[album.main], Level::Title));
            assert_eq!(tracks.len(), 1);
            assert!(!db.items[tracks[0].main].available);
            assert!(
                !tracks[0].caption.contains("Disc "),
                "{}",
                tracks[0].caption
            );
        }
    }

    fn placed_specials() -> Catalog {
        let before = |id: &str, number, episode| MediaItem {
            airs_before_season: Some(1),
            airs_before_episode: episode,
            ..ep(id, "Example", 0, number)
        };
        let after = MediaItem {
            airs_after_season: Some(1),
            ..ep("end", "Example", 0, 1)
        };
        let bonus = MediaItem {
            is_bonus: true,
            episode: None,
            airs_after_season: Some(1),
            ..ep("opening", "Example", 0, 2)
        };
        Catalog::new(vec![
            ep("one", "Example", 1, 1),
            ep("two", "Example", 1, 2),
            ep("three", "Example", 2, 1),
            after,
            before("middle", 2, Some(2)),
            before("intro", 3, None),
            ep("unknown", "Example", 0, 4),
            bonus,
        ])
    }

    #[test]
    fn specials_within_seasons_follow_the_setting_in_library_and_search() {
        let db = placed_specials();
        for page in [BrowsePage::Library, BrowsePage::Search] {
            let mut loc = Location::new(page);
            loc.series = Some("one".into());
            let rows = |season, enabled| {
                let mut at = loc.clone();
                at.season = Some(season);
                db.browse_with_specials(&at, enabled)
                    .iter()
                    .map(|c| db.items[c.main].id.as_str())
                    .collect::<Vec<_>>()
            };
            assert_eq!(rows(1, false), ["one", "two", "opening"]);
            assert_eq!(
                rows(1, true),
                ["intro", "one", "middle", "two", "end", "opening"]
            );
            assert_eq!(rows(2, true), ["three"]);
            assert_eq!(
                rows(0, true),
                ["end", "middle", "intro", "unknown", "opening"]
            );
            assert_eq!(rows(1, false), ["one", "two", "opening"]);
        }
    }

    #[test]
    fn specials_within_seasons_order_play_and_queue_without_duplicates() {
        let db = placed_specials();
        let mut loc = Location::new(BrowsePage::Library);
        loc.series = Some("one".into());
        let seasons = db.browse_with_specials(&loc, true);
        assert_eq!(seasons.len(), 3);
        assert_eq!(seasons[0].members.len(), 2);
        assert_eq!(db.action_ids([&seasons[0]], false, None), ["one", "two"]);
        assert_eq!(
            db.action_ids([&seasons[0]], true, None),
            ["intro", "one", "middle", "two", "end", "opening"]
        );
        assert_eq!(
            db.action_ids(&db.titles, true, None),
            [
                "unknown", "intro", "one", "middle", "two", "end", "opening", "three"
            ]
        );
        assert_eq!(
            db.action_ids(&seasons, true, None),
            [
                "intro", "one", "middle", "two", "end", "opening", "three", "unknown"
            ]
        );
    }

    #[test]
    fn specials_within_seasons_pick_a_release_after_matching_placement() {
        let episode = ep("one", "Example", 1, 1);
        let plain = ep("a", "Example", 0, 1);
        let placed = MediaItem {
            airs_after_season: Some(1),
            ..ep("b", "Example", 0, 1)
        };
        let db = Catalog::new(vec![episode, plain, placed]);
        let mut loc = Location::new(BrowsePage::Library);
        loc.series = Some("one".into());
        let seasons = db.browse_with_specials(&loc, true);
        assert_eq!(db.action_ids([&seasons[0]], true, None), ["one", "b"]);
        loc.season = Some(1);
        let rows = db.browse_with_specials(&loc, true);
        assert_eq!(db.action_ids(&rows, true, None), ["one", "b"]);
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
        missing.air_date = Some("2020-01-01".into());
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
    fn mark_targets_distinguish_whole_titles_from_playable_copies() {
        let mut alternate = ep("Color", "Series", 1, 1);
        alternate.watched = true;
        let db = Catalog::new(vec![
            ep("BW", "Series", 1, 1),
            alternate,
            ep("next", "Series", 2, 1),
        ]);
        let mut loc = Location::new(BrowsePage::Library);
        loc.series = Some("BW".to_owned());
        loc.season = Some(1);
        let rows = db.browse(&loc);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].watched);
        assert_eq!(db.marked(0, Level::File, true), vec![0]);
        assert_eq!(db.marked(0, Level::File, false), vec![0, 1]);
        assert_eq!(db.marked(0, Level::Season(1), true), vec![0, 1]);
        assert_eq!(db.marked(0, Level::Title, false), vec![0, 1, 2]);
    }

    #[test]
    fn grouped_film_uses_the_current_copys_position_before_another_copys_mark() {
        let film = |id: &str, watched, position_ms| MediaItem {
            id: id.to_string(),
            path: format!("Film - {id}.mkv"),
            title: "Film".into(),
            kind: "Movie".into(),
            available: true,
            provider_ids: HashMap::from([("tmdb".into(), "123".into())]),
            preferred_version: Some("UHD".into()),
            watched,
            position_ms,
            duration_ms: 240000,
            ..Default::default()
        };
        for at in [0, 9999, 10000, 61000] {
            let db = Catalog::new(vec![film("HD", true, 0), film("UHD", false, at)]);
            let card = &db.titles[0];
            assert_eq!(card.main, 1);
            assert_eq!(db.marked(card.main, card.level, true), [1]);
            assert_eq!(db.marked(card.main, card.level, false), [1, 0]);
            assert_eq!(card.watched, at < 10000);
            if at >= 10000 {
                assert_eq!(card.progress, at as f32 / 240000.);
                assert!(card.progress_label.starts_with("Resume"));
            }
        }
    }

    #[test]
    fn an_open_alternate_episode_overrides_the_saved_release_for_siblings() {
        let mut files = Vec::new();
        for n in 1..=2 {
            for variant in ["BW", "Color"] {
                let id = format!("{variant}-{n}");
                let mut item = ep(&id, "Series", 1, n);
                item.path = format!("/Series/{variant}/Episode {n}.mkv");
                item.preferred_version = Some("BW".into());
                files.push(item);
            }
        }
        let order =
            |ids: &[usize]| playback_order(&files, playback_candidates(&files, ids, &files[1]));
        assert_eq!(order(&[0, 1, 2, 3]), vec![1, 3]);
        assert_eq!(order(&[0, 1, 2]), vec![1, 2]);
        assert_eq!(preferred(&files, &[0, 1, 2, 3]), vec![0, 2]);
    }

    #[test]
    fn completion_covers_single_and_double_copies_without_skipping_bonuses() {
        let mut one = ep("one", "Series", 1, 1);
        let mut two = ep("two", "Series", 1, 2);
        one.runtime_minutes = Some(24);
        two.runtime_minutes = Some(24);
        one.watched = true;
        two.watched = true;
        let mut double = ep("double", "Series", 1, 1);
        double.episode_end = Some(2);
        double.runtime_minutes = Some(48);
        let db = Catalog::new(vec![one.clone(), two.clone(), double.clone()]);
        assert!(db.titles[0].watched);
        assert!(db.card(vec![2], Level::File).watched);
        assert_eq!(db.titles[0].next, None);
        let mut opening = ep("opening", "Series", 1, 1);
        opening.is_bonus = true;
        opening.episode = None;
        opening.runtime_minutes = Some(2);
        let db = Catalog::new(vec![one, two, opening]);
        let card = &db.titles[0];
        assert!(!card.watched);
        assert_eq!(card.progress, 0.96);
        assert_eq!(card.next, None);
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
