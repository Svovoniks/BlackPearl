//! Version one of the process protocol, shared by the picker and episode checks.
use crate::library::{Library, LibraryFolder, MediaItem};
use anyhow::{Context, Result, ensure};
use chrono::{NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Options {
    pub query: Option<String>,
    pub source_url: Option<String>,
    pub resolution: Option<i32>,
    pub filter: Option<String>,
    pub episode_offset: Option<i32>,
    pub provider_season: Option<i32>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Choice {
    pub id: String,
    pub title: String,
    pub detail: Option<String>,
    #[serde(default)]
    pub matches: bool,
    pub episode: Option<String>,
    #[serde(default, deserialize_with = "super::plugin::wire::integer")]
    pub resolution: Option<i32>,
    #[serde(rename = "suggestedfilter")]
    pub suggested_filter: Option<String>,
    #[serde(default)]
    pub assignable: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Episode {
    pub season: i32,
    pub episode: i32,
    pub title: Option<String>,
    pub air_date: Option<String>,
    pub upcoming: bool,
    pub absolute_episode: Option<i32>,
}

impl Episode {
    fn of(item: &MediaItem) -> Self {
        Self {
            season: item.season.unwrap_or_default(),
            episode: item.episode.unwrap_or_default(),
            title: item.episode_title.clone(),
            air_date: item.air_date.clone(),
            absolute_episode: item.absolute_episode,
            upcoming: date(&item.air_date).is_some_and(|d| d > Utc::now().date_naive()),
        }
    }
}

pub(super) fn date(s: &Option<String>) -> Option<NaiveDate> {
    s.as_deref()?.parse().ok()
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Request {
    version: u32,
    pub scope: &'static str,
    pub content_type: &'static str,
    pub name: String,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<i32>,
    pub target_directory: PathBuf,
    target_exists: bool,
    show_directory: Option<PathBuf>,
    pub season_directory: Option<PathBuf>,
    pub season: Option<i32>,
    pub episodes: Vec<Episode>,
    provider_ids: HashMap<String, String>,
    libraries: Vec<LibraryFolder>,
    pub action: Option<&'static str>,
    pub options: Option<Options>,
    pub selected_releases: Option<Vec<String>>,
}

pub(super) fn content_type(kind: &str) -> &'static str {
    match kind {
        "Anime" => "anime",
        "Movie" => "movie",
        _ => "show",
    }
}

fn root(folders: &[LibraryFolder], kind: &str, movie: bool) -> Result<PathBuf> {
    let order: &[&str] = match (kind, movie) {
        ("Anime", true) => &["Anime", "Movie", "Mixed"],
        ("Anime", false) => &["Anime", "Show", "Mixed"],
        (_, true) => &["Movie", "Mixed"],
        _ => &["Show", "Mixed", "Anime"],
    };
    order
        .iter()
        .find_map(|k| folders.iter().find(|f| f.kind == *k))
        .or_else(|| folders.iter().find(|f| f.video_library()))
        .map(|f| PathBuf::from(&f.path))
        .context(
            "Add a library folder in Settings > Folders first, so downloads have somewhere to go.",
        )
}

fn safe(name: &str) -> String {
    let cleaned = name.replace(|c: char| c.is_control() || r#"<>:"/\|?*"#.contains(c), " ");
    let name = cleaned
        .trim()
        .trim_end_matches('.')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if name.is_empty() {
        "Untitled".into()
    } else {
        name
    }
}

fn path_key(p: &Path) -> String {
    let name = p.to_string_lossy();
    if cfg!(windows) {
        name.to_lowercase()
    } else {
        name.into_owned()
    }
}

fn common<'a>(paths: impl Iterator<Item = &'a Path>) -> Option<PathBuf> {
    let mut groups = HashMap::new();
    for (i, p) in paths.filter(|p| !p.as_os_str().is_empty()).enumerate() {
        let entry = groups
            .entry(path_key(p))
            .or_insert((0usize, p.as_os_str().len(), i, p));
        entry.0 += 1;
    }
    groups
        .values()
        .min_by_key(|(count, len, i, _)| (std::cmp::Reverse(*count), *len, *i))
        .map(|x| x.3.to_owned())
}

pub(super) fn members<'a>(
    items: &'a [MediaItem],
    key: &str,
) -> impl Iterator<Item = &'a MediaItem> {
    items
        .iter()
        .filter(move |x| !x.is_music() && x.series.is_some() && x.show_key() == key)
}

fn folders_for(
    item: &MediaItem,
    season: i32,
    items: &[MediaItem],
    folders: &[LibraryFolder],
) -> Result<(PathBuf, PathBuf)> {
    let files: Vec<_> = members(items, &item.show_key())
        .filter(|x| !x.is_virtual && !x.is_bonus && !x.is_extra)
        .collect();
    let parent = |x: &&MediaItem| Path::new(&x.path).parent().map(Path::to_owned);
    let parents: Vec<_> = files.iter().filter_map(parent).collect();
    let show = match common(
        files
            .iter()
            .filter_map(|x| x.series_path.as_deref().map(Path::new)),
    )
    .or_else(|| common(parents.iter().map(PathBuf::as_path)))
    {
        Some(dir) => dir,
        None => {
            let title = item.series.as_ref().unwrap_or(&item.title);
            let year = item.year.map(|y| format!(" ({y})")).unwrap_or_default();
            root(folders, &item.kind, false)?.join(safe(&format!("{title}{year}")))
        }
    };
    let known = common(
        files
            .iter()
            .filter(|x| x.season == Some(season))
            .filter_map(|x| Path::new(&x.path).parent()),
    );
    let dir = known.unwrap_or_else(|| {
        if !parents.is_empty() && parents.iter().all(|p| path_key(p) == path_key(&show)) {
            show.clone()
        } else if season == 0 {
            show.join("Specials")
        } else {
            show.join(format!("Season {season:02}"))
        }
    });
    Ok((show, dir))
}

impl Request {
    pub fn manual(
        item: &MediaItem,
        season: Option<i32>,
        items: &[MediaItem],
        folders: &[LibraryFolder],
    ) -> Result<Self> {
        ensure!(
            !item.is_music(),
            "Music isn't supported by acquisition plugins."
        );
        if let Some(season) = season {
            let mut missing: Vec<_> = members(items, &item.show_key())
                .filter(|x| x.is_virtual && x.episode.is_some() && x.season == Some(season))
                .collect();
            missing.sort_by_key(|x| x.episode);
            let first = missing
                .first()
                .context("Nothing in this season is missing.")?;
            let mut r = Self::build(
                item,
                Some(season),
                missing.iter().map(|x| Episode::of(x)).collect(),
                true,
                items,
                folders,
            )?;
            r.original_title = first.original_title.clone().or(r.original_title);
            r.year = first.year.or(r.year);
            r.provider_ids = ids(first);
            return Ok(r);
        }
        ensure!(
            item.is_virtual,
            "There's nothing to acquire for this video."
        );
        let episodes = if item.series.is_some() {
            ensure!(
                item.season.is_some() && item.episode.is_some(),
                "The episode needs a season and episode number."
            );
            vec![Episode::of(item)]
        } else {
            vec![]
        };
        Self::build(item, item.season, episodes, false, items, folders)
    }

    pub fn batch(
        item: &MediaItem,
        season: i32,
        mut episodes: Vec<Episode>,
        items: &[MediaItem],
        folders: &[LibraryFolder],
    ) -> Result<Self> {
        episodes.sort_by_key(|x| x.episode);
        let whole = episodes.len() != 1;
        Self::build(item, Some(season), episodes, whole, items, folders)
    }

    fn build(
        item: &MediaItem,
        season: Option<i32>,
        episodes: Vec<Episode>,
        whole: bool,
        items: &[MediaItem],
        folders: &[LibraryFolder],
    ) -> Result<Self> {
        let title = item.series.as_ref().unwrap_or(&item.title).clone();
        let (name, scope, season, show_directory, season_directory, target_directory) =
            if item.series.is_some() {
                let s = season.context("Choose a season.")?;
                let (show, dir) = folders_for(item, s, items, folders)?;
                let name = format!("{} S{s:02}", safe(&title));
                if whole {
                    (
                        name,
                        "season",
                        Some(s),
                        Some(show.clone()),
                        dir.is_dir().then_some(dir),
                        show,
                    )
                } else {
                    (
                        format!("{name}E{:02}", episodes[0].episode),
                        "episode",
                        Some(s),
                        Some(show),
                        Some(dir.clone()),
                        dir,
                    )
                }
            } else {
                ensure!(!whole, "Choose a show.");
                let year = item.year.map(|y| format!(" ({y})")).unwrap_or_default();
                (
                    safe(&title) + &year,
                    "movie",
                    None,
                    None,
                    None,
                    root(folders, &item.kind, true)?,
                )
            };
        let libraries = folders
            .iter()
            .filter(|f| f.video_library())
            .map(|f| LibraryFolder {
                path: f.path.clone(),
                kind: match f.kind.as_str() {
                    "Anime" | "Movie" | "Show" => f.kind.to_lowercase(),
                    _ => "mixed".into(),
                },
            })
            .collect();
        Ok(Self {
            version: 1,
            scope,
            content_type: content_type(&item.kind),
            name,
            title,
            original_title: item.original_title.clone(),
            year: item.year,
            target_exists: target_directory.is_dir(),
            target_directory,
            show_directory,
            season_directory,
            season,
            episodes,
            provider_ids: ids(item),
            libraries,
            action: None,
            options: None,
            selected_releases: None,
        })
    }

    fn key(&self) -> String {
        let num = |v: Option<i32>| v.map(|n| n.to_string()).unwrap_or_default();
        format!(
            "{}:{}:{}:{}",
            self.content_type,
            self.title,
            num(self.year),
            num(self.season)
        )
    }
    pub fn preference(&self, id: &str) -> String {
        format!("acquisition:{id}:{}", self.key())
    }
    pub fn provider(&self) -> String {
        format!("acquisition-provider:{}", self.key())
    }
    pub fn saved(&self, lib: &Library, id: &str) -> Option<Options> {
        serde_json::from_str(&lib.setting(&self.preference(id)).ok()??).ok()
    }
    pub fn existing(&self, items: &[MediaItem]) -> Vec<String> {
        if self.scope == "movie" {
            return Vec::new();
        }
        let title = self.title.to_lowercase();
        let files = items.iter().filter(|x| {
            !x.is_virtual && x.series.as_ref().is_some_and(|s| s.to_lowercase() == title)
        });
        let same = files.clone().any(|x| x.season == self.season);
        let mut seen = HashSet::new();
        files
            .filter(|x| !same || x.season == self.season)
            .filter_map(|x| Some(Path::new(&x.path).file_stem()?.to_str()?.to_owned()))
            .filter(|s| seen.insert(s.to_lowercase()))
            .take(200)
            .collect()
    }
}

fn ids(item: &MediaItem) -> HashMap<String, String> {
    let mut ids = item.provider_ids.clone();
    if let (Some(provider), Some(id)) = (&item.metadata_provider, item.metadata_id)
        && id > 0
        && !ids.keys().any(|k| k.eq_ignore_ascii_case(provider))
    {
        ids.insert(provider.clone(), id.to_string());
    }
    ids
}
