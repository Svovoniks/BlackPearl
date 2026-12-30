//! The desktop library.db format. Opening a library always requires an explicit
//! directory. The data layer never chooses or probes a user's profile.
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::LazyLock,
};

use anyhow::{Context, Result, ensure};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

pub(crate) mod camera;
mod export;
mod grouping;
mod headers;
pub(crate) use headers::{HeaderBackfill, HeaderProbe, LanguageUpdate};
mod import;
pub(crate) use import::import_profile;
pub(crate) mod order;
pub(crate) use grouping::holds_copies;
pub(crate) use grouping::settle as group_shows;
mod local;
pub(crate) use local::Files as Sidecars;
mod names;
pub(crate) use names::audio as audio_path;
pub(crate) use names::{filename_alias, numbered_movie_part};
mod repair;
pub(crate) use repair::wikipedia_lead_year;
mod retention;
mod scan;
pub(crate) use scan::{FolderWatch, Opened, ScanMode, within};
pub(crate) mod store;
mod tracks;
mod unc;
pub(crate) use tracks::{
    container::{Headers as TrackHeaders, read as track_headers},
    language, shareable_subtitles, subtitle_files, subtitle_language,
};
pub(crate) use unc::unc_candidate;
mod wanted;
pub(crate) use wanted::{FolderLink, Wanted, WantedSeason, reconcile_added, restore_cards};

fn null_default<'de, D, T>(de: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(de)?.unwrap_or_default())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFolder {
    pub path: String,
    #[serde(default = "mixed")]
    pub kind: String,
}

impl LibraryFolder {
    pub fn camera(&self) -> bool {
        self.kind == "Camera"
    }
    pub fn video_library(&self) -> bool {
        !self.camera() && self.kind != "Music"
    }
}

fn mixed() -> String {
    "Mixed".to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedQueue {
    pub id: String,
    pub name: String,
    pub media_ids: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ScanReport {
    pub added: usize,
    pub updated: usize,
    pub missing: usize,
    pub removed: usize,
    pub scanned: usize,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Library {
    pub(crate) root: PathBuf,
    // A folder commit revokes snapshots in every clone, including the room
    // worker, without waiting for a scan or the next UI event.
    pub(crate) camera_folders: tokio::sync::watch::Sender<camera::Folders>,
    camera_cache: std::sync::Arc<camera::Cache>,
    retention_checked: std::sync::Arc<std::sync::Mutex<i64>>,
    pub(crate) tmdb_relay: std::sync::Arc<crate::lookup::http::Relay>,
}

// Keep unknown properties when a newer desktop version has written the file.
// Progress and track languages are independent settings, never media metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MediaItem {
    pub id: String,
    pub path: String,
    pub title: String,
    pub kind: String,
    pub year: Option<i32>,
    pub series: Option<String>,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    pub poster: Option<String>,
    pub overview: Option<String>,
    pub available: bool,
    pub matched: bool,
    pub series_poster: Option<String>,
    pub season_poster: Option<String>,
    pub poster_source: Option<String>,
    pub season_title: Option<String>,
    pub season_overview: Option<String>,
    pub episode_title: Option<String>,
    pub episode_overview: Option<String>,
    pub episode_poster: Option<String>,
    pub air_date: Option<String>,
    pub runtime_minutes: Option<i32>,
    pub season_source: Option<String>,
    pub episode_source: Option<String>,
    pub metadata_provider: Option<String>,
    pub metadata_id: Option<i32>,
    pub metadata_fetched_at: i64,
    pub metadata_kind: Option<String>,
    pub metadata_type: Option<String>,
    pub show_id: Option<String>,
    pub season_id: Option<String>,
    pub series_path: Option<String>,
    pub episode_end: Option<i32>,
    pub absolute_episode: Option<i32>,
    pub numbering_order: String,
    #[serde(deserialize_with = "null_default")]
    pub provider_ids: HashMap<String, String>,
    pub metadata_locked: bool,
    #[serde(deserialize_with = "null_default")]
    pub locked_fields: Vec<String>,
    #[serde(deserialize_with = "null_default")]
    pub local_metadata_fields: Vec<String>,
    pub original_title: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub genres: Vec<String>,
    #[serde(deserialize_with = "null_default")]
    pub cast: Vec<String>,
    pub rating: Option<f64>,
    pub is_virtual: bool,
    pub airs_before_season: Option<i32>,
    pub airs_before_episode: Option<i32>,
    pub airs_after_season: Option<i32>,
    pub numbering_conflict: Option<String>,
    pub artwork_fetched_at: i64,
    pub local_poster_url: Option<String>,
    pub local_season_poster_url: Option<String>,
    pub local_episode_poster_url: Option<String>,
    pub absolute_episode_end: Option<i32>,
    pub source_part: Option<i32>,
    pub source_part_episode: Option<i32>,
    pub source_part_episode_end: Option<i32>,
    pub numbering_source: Option<String>,
    pub source_library_kind: Option<String>,
    pub is_extra: bool,
    pub generated_episode_poster: Option<String>,
    pub episode_poster_quality_path: Option<String>,
    pub is_bonus: bool,
    pub tmdb_fields: Value,
    pub tmdb_retention_version: i32,
    pub file_size: Option<i64>,
    pub extra_of: Option<String>,
    pub artist: Option<String>,
    pub duration_seconds: Option<i32>,
    pub file_write_time: Option<i64>,
    pub file_runtime_minutes: Option<i32>,
    pub bonus_kind: Option<String>,
    pub provider_title: Option<String>,
    pub file_video_width: Option<i32>,
    pub file_video_height: Option<i32>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
    #[serde(skip)]
    pub preferred_version: Option<String>,
    /// Belongs to a tracked title, including files that have already arrived.
    #[serde(skip)]
    pub wanted: bool,
    #[serde(skip)]
    pub watched: bool,
    #[serde(skip)]
    pub rewatch_finished: bool,
    #[serde(skip)]
    pub position_ms: i64,
    #[serde(skip)]
    pub duration_ms: i64,
    #[serde(skip)]
    pub last_played: i64,
    #[serde(skip)]
    pub phone_revision: i64,
    #[serde(skip)]
    pub hidden_at: i64,
    #[serde(skip)]
    pub added_at: i64,
    #[serde(skip)]
    pub audio_languages: Vec<String>,
    #[serde(skip)]
    pub subtitle_languages: Vec<String>,
    #[serde(skip)]
    pub has_subtitles: bool,
    #[serde(skip)]
    pub tracks_known: bool,
    #[serde(skip)]
    pub(crate) sidecars_checked: bool,
    #[serde(skip)]
    pub(crate) needs_track_headers: bool,
    #[serde(skip)]
    pub(crate) track_file_missing: bool,
}

impl Default for MediaItem {
    fn default() -> Self {
        Self {
            id: Default::default(),
            path: Default::default(),
            title: Default::default(),
            kind: "Movie".into(),
            year: Default::default(),
            series: Default::default(),
            season: Default::default(),
            episode: Default::default(),
            poster: Default::default(),
            overview: Default::default(),
            available: true,
            matched: Default::default(),
            series_poster: Default::default(),
            season_poster: Default::default(),
            poster_source: Default::default(),
            season_title: Default::default(),
            season_overview: Default::default(),
            episode_title: Default::default(),
            episode_overview: Default::default(),
            episode_poster: Default::default(),
            air_date: Default::default(),
            runtime_minutes: Default::default(),
            season_source: Default::default(),
            episode_source: Default::default(),
            metadata_provider: Default::default(),
            metadata_id: Default::default(),
            metadata_fetched_at: Default::default(),
            metadata_kind: Default::default(),
            metadata_type: Default::default(),
            show_id: Default::default(),
            season_id: Default::default(),
            series_path: Default::default(),
            episode_end: Default::default(),
            absolute_episode: Default::default(),
            numbering_order: "aired".into(),
            provider_ids: Default::default(),
            metadata_locked: Default::default(),
            locked_fields: Default::default(),
            local_metadata_fields: Default::default(),
            original_title: Default::default(),
            genres: Default::default(),
            cast: Default::default(),
            rating: Default::default(),
            is_virtual: Default::default(),
            airs_before_season: Default::default(),
            airs_before_episode: Default::default(),
            airs_after_season: Default::default(),
            numbering_conflict: Default::default(),
            artwork_fetched_at: Default::default(),
            local_poster_url: Default::default(),
            local_season_poster_url: Default::default(),
            local_episode_poster_url: Default::default(),
            absolute_episode_end: Default::default(),
            source_part: Default::default(),
            source_part_episode: Default::default(),
            source_part_episode_end: Default::default(),
            numbering_source: Default::default(),
            source_library_kind: Default::default(),
            is_extra: Default::default(),
            generated_episode_poster: Default::default(),
            episode_poster_quality_path: Default::default(),
            is_bonus: Default::default(),
            tmdb_fields: Default::default(),
            tmdb_retention_version: Default::default(),
            file_size: Default::default(),
            extra_of: Default::default(),
            artist: Default::default(),
            duration_seconds: Default::default(),
            file_write_time: Default::default(),
            file_runtime_minutes: Default::default(),
            bonus_kind: Default::default(),
            provider_title: Default::default(),
            file_video_width: Default::default(),
            file_video_height: Default::default(),
            extra: Default::default(),
            preferred_version: None,
            wanted: false,
            watched: Default::default(),
            rewatch_finished: Default::default(),
            position_ms: Default::default(),
            duration_ms: Default::default(),
            last_played: Default::default(),
            phone_revision: Default::default(),
            hidden_at: Default::default(),
            added_at: Default::default(),
            audio_languages: Default::default(),
            subtitle_languages: Default::default(),
            has_subtitles: Default::default(),
            tracks_known: Default::default(),
            sidecars_checked: false,
            needs_track_headers: false,
            track_file_missing: false,
        }
    }
}

fn hash(value: &str) -> String {
    use std::fmt::Write;
    let mut result = String::with_capacity(32);
    for byte in &Sha256::digest(value.as_bytes())[..16] {
        write!(result, "{byte:02X}").unwrap();
    }
    result
}

fn normalized(text: &str) -> String {
    static SEPARATORS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\pL\pN\pM]").unwrap());
    SEPARATORS
        .replace_all(&text.nfc().collect::<String>(), "")
        .to_lowercase()
}

fn path_key(path: &str) -> String {
    if cfg!(windows) {
        path.replace('/', "\\").to_uppercase()
    } else {
        path.to_owned()
    }
}

fn present(value: Option<&str>) -> Option<&str> {
    value.filter(|s| !s.trim().is_empty())
}

impl MediaItem {
    pub fn is_music(&self) -> bool {
        self.kind == "Music"
    }

    fn field_locked(&self, field: &str) -> bool {
        self.locked_fields
            .iter()
            .chain(&self.local_metadata_fields)
            .any(|s| s.eq_ignore_ascii_case(field))
    }

    fn locked(&self, field: &str) -> bool {
        self.metadata_locked || self.field_locked(field)
    }

    pub fn shown_title(&self) -> &str {
        self.series.as_deref().unwrap_or_else(|| self.shown_name())
    }

    pub fn shown_name(&self) -> &str {
        if self.series.is_none()
            && !self.is_music()
            && !self.field_locked("Title")
            && let Some(name) = present(self.provider_title.as_deref())
        {
            return name;
        }
        &self.title
    }

    pub fn detail_overview(&self) -> Option<&str> {
        [
            &self.episode_overview,
            &self.season_overview,
            &self.overview,
        ]
        .into_iter()
        .find_map(|v| present(v.as_deref()))
    }

    pub fn artwork(&self) -> Option<&str> {
        [
            &self.series_poster,
            &self.poster,
            &self.season_poster,
            &self.episode_poster,
            &self.generated_episode_poster,
        ]
        .into_iter()
        .find_map(|v| present(v.as_deref()))
    }

    pub fn bonus_order(&self) -> i32 {
        match self.bonus_kind.as_deref() {
            Some("special") => 0,
            Some("opening") => 1,
            Some("ending") => 2,
            Some("trailer") => 3,
            _ => 4,
        }
    }

    pub fn bonus_label(&self) -> &'static str {
        ["Special", "Opening", "Ending", "Trailer", "Bonus content"][self.bonus_order() as usize]
    }

    pub fn caption(&self) -> String {
        if self.is_music() {
            let duration = self.duration_seconds.filter(|&d| d > 0).map(|s| {
                if s >= 3600 {
                    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
                } else {
                    format!("{}:{:02}", s / 60, s % 60)
                }
            });
            return [
                self.artist.as_deref(),
                self.series.as_deref(),
                duration.as_deref(),
            ]
            .into_iter()
            .filter_map(present)
            .collect::<Vec<_>>()
            .join(" · ");
        }
        if self.is_bonus {
            return match &self.series {
                Some(series) => format!("{series} · {}", self.bonus_label()),
                None => self.bonus_label().to_owned(),
            };
        }
        if let Some(series) = &self.series {
            let season = self
                .season
                .map_or_else(|| "Season unknown".to_owned(), |n| format!("S{n:02}"));
            let episode = self.episode.map_or_else(
                || "Episode unknown".to_owned(),
                |n| match self.episode_end.filter(|&end| end > n) {
                    Some(end) => format!("E{n:02}–E{end:02}"),
                    None => format!("E{n:02}"),
                },
            );
            return format!("{series} · {season} {episode}");
        }
        format!(
            "{} · {}",
            self.kind,
            self.year
                .map_or_else(|| "Local video".to_owned(), |y| y.to_string())
        )
    }

    pub fn queue_title(&self) -> String {
        if self.is_music() {
            return self
                .artist
                .as_ref()
                .map_or_else(|| self.title.clone(), |a| format!("{} · {a}", self.title));
        }
        if self.episode.is_some() {
            self.caption()
        } else {
            self.shown_name().to_owned()
        }
    }

    pub fn episode_display_title(&self) -> String {
        if self.is_music() {
            return self
                .episode
                .map_or_else(|| self.title.clone(), |n| format!("{n}. {}", self.title));
        }
        let title = present(self.episode_title.as_deref());
        if let Some(start) = self.episode {
            let mut display = format!("Episode {start}");
            if let Some(end) = self.episode_end.filter(|&n| n > start) {
                display.push_str(&format!("–{end}"));
            }
            if let Some(title) = title {
                display.push_str(" · ");
                display.push_str(title);
            }
            display
        } else if self.is_bonus {
            title.unwrap_or(self.shown_name()).to_owned()
        } else {
            self.shown_name().to_owned()
        }
    }

    pub fn provider_id(&self, provider: &str) -> Option<String> {
        self.provider_ids
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(provider))
            .map(|(_, id)| id.to_owned())
            .or_else(|| {
                self.metadata_id
                    .filter(|_| self.metadata_provider.as_deref() == Some(provider))
                    .map(|n| n.to_string())
            })
    }

    pub fn show_key(&self) -> String {
        let Some(series) = &self.series else {
            return self.id.clone();
        };
        if let Some(id) = &self.show_id {
            return id.clone();
        }
        for provider in ["tmdb", "tvdb", "imdb", "tvmaze"] {
            if let Some(id) = self.provider_id(provider) {
                return format!("show-{}", hash(&format!("{provider}:{id}")));
            }
        }
        let year = self.year.map(|n| n.to_string()).unwrap_or_default();
        format!("show-{}", hash(&format!("{}:{year}", normalized(series))))
    }

    fn ensure_identity(&mut self) {
        if self.series.is_none() {
            self.show_id = None;
            self.season_id = None;
            return;
        }
        let show = self.show_key();
        let number = self
            .season
            .map_or_else(|| "unknown".to_owned(), |n| n.to_string());
        self.season_id = Some(format!("season-{}", hash(&format!("{show}:{number}"))));
        self.show_id = Some(show);
    }

    fn film_part(&self) -> Option<i32> {
        static PART: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"(?i)(?:^|[^\pL\pN])(?:part|pt|cd|dis[ck]|часть|серия)[\s._-]*(\d{1,2})(?:[^\pN]|$)").unwrap()
        });
        static TRAILING: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?:^|[\s._-])(\d{1,2})$").unwrap());
        static CHANNEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d[._]\d{1,2}$").unwrap());
        let basename = self.path.rsplit(['/', '\\']).next()?;
        let stem = Path::new(basename).file_stem()?.to_str()?;
        let found = PART.captures(stem).or_else(|| {
            if CHANNEL.is_match(stem) {
                None
            } else {
                TRAILING.captures(stem)
            }
        })?;
        let part = found[1]
            .parse::<i32>()
            .ok()
            .filter(|n| (1..=12).contains(n))?;
        for title in [&self.provider_title, &self.original_title]
            .into_iter()
            .flatten()
        {
            if let Some(before) = title.trim_end().strip_suffix(&part.to_string())
                && !before.ends_with(char::is_numeric)
            {
                return None;
            }
        }
        Some(part)
    }

    pub fn title_key(&self) -> String {
        if self.series.is_some() {
            return self.show_key();
        }
        if self.is_virtual
            || self.is_music()
            || self.is_extra
            || self.is_bonus
            || self.extra_of.is_some()
        {
            return self.id.clone();
        }
        let identity = if let Some(id) = self.provider_id("tmdb") {
            format!(
                "tmdb:{}:{id}",
                self.metadata_type.as_deref().unwrap_or("movie")
            )
        } else if let Some(id) = self.provider_id("imdb") {
            format!("imdb:{id}")
        } else {
            return self.id.clone();
        };
        format!(
            "film-{}",
            hash(&format!(
                "{identity}:{}",
                self.film_part().unwrap_or_default()
            ))
        )
    }
}

#[cfg(test)]
mod tests;
