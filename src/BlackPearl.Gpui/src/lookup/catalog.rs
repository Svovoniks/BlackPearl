//! Apply metadata only after the network portion has completed and the current
//! file identities and lock state have been rechecked against the library.
use super::{
    http::{Stop, hash},
    matching,
    providers::{Episode, Options, Providers, Title, day, upcoming},
    snapshot::Snapshot,
};
use crate::library::{Library, MediaItem, store};
use anyhow::{Result, ensure};
use chrono::Utc;
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
};

fn now() -> i64 {
    Utc::now().timestamp_millis()
}
fn usable(path: &Option<String>) -> bool {
    path.as_ref().is_some_and(|s| Path::new(s).is_file())
}
pub(super) fn locked(i: &MediaItem, name: &str) -> bool {
    i.metadata_locked
        || i.locked_fields
            .iter()
            .chain(&i.local_metadata_fields)
            .any(|s| s.eq_ignore_ascii_case(name))
}

#[derive(Clone)]
pub(crate) struct Add {
    pub details: Title,
    pub options: Options,
    pub poster: Option<PathBuf>,
    pub category: &'static str,
    pub tracked: BTreeSet<i32>,
    pub follow: bool,
    pub watched: i32,
    pub seen: bool,
}

impl Add {
    pub fn new(details: Title, poster: Option<PathBuf>, options: Options) -> Self {
        let tracked = details.seasons.keys().copied().filter(|n| *n > 0).collect();
        Self {
            category: details.category(),
            options,
            details,
            poster,
            tracked,
            follow: true,
            watched: 0,
            seen: false,
        }
    }
    pub fn counts(&self) -> (usize, usize) {
        self.details
            .seasons
            .iter()
            .filter(|(n, _)| self.tracked.contains(n))
            .map(|(_, s)| s.counts())
            .fold((0, 0), |(a, b), (all, aired)| (a + aired, b + all - aired))
    }
    fn wanted(&self) -> Value {
        let t = &self.details;
        let seasons = t
            .seasons
            .iter()
            .map(|(n, s)| {
                let (count, aired) = s.counts();
                json!({"number":n,"episodes":count,"aired":aired})
            })
            .collect::<Vec<_>>();
        let time = now();
        json!({"id":t.wanted_id(),"provider":t.provider,"providerId":t.id,"type":t.media_type(),"kind":self.category,
           "title":t.name,"year":t.year,"seasons":self.tracked,"addNewSeasons":self.follow,"addedAt":time,"fetchedAt":time,
           "originalTitle":t.original,"overview":t.text,"poster":self.poster,"releaseDate":t.date,"knownSeasons":t.tv.then_some(seasons),"providerIds":t.ids})
    }
    fn placeholder(&self, root: &Path, number: Option<(i32, i32)>) -> MediaItem {
        let t = &self.details;
        let key = t.wanted_id();
        let id = number.map_or_else(
            || key.clone(),
            |(s, e)| format!("missing-{}", hash(&format!("{key}:{s}:{e}"))),
        );
        let mut item = MediaItem {
            path: root
                .join(".missing")
                .join(&id)
                .to_string_lossy()
                .into_owned(),
            id,
            title: t.name.clone(),
            kind: self.category.into(),
            year: t.year,
            series: t.tv.then(|| t.name.clone()),
            season: number.map(|(s, _)| s),
            episode: number.map(|(_, e)| e),
            available: false,
            matched: true,
            metadata_provider: Some(t.provider.into()),
            metadata_id: Some(t.id),
            metadata_fetched_at: now(),
            metadata_kind: Some(self.category.into()),
            metadata_type: Some(t.media_type().into()),
            show_id: t.tv.then_some(key),
            provider_ids: t.ids.clone(),
            is_virtual: true,
            artwork_fetched_at: now(),
            source_library_kind: Some(self.category.into()),
            ..Default::default()
        };
        let original = item.clone();
        item.poster = self
            .poster
            .as_ref()
            .map(|s| s.to_string_lossy().into_owned());
        if item.poster.is_some() {
            item.poster_source = Some(t.source.clone());
        }
        item.original_title = t.original.clone();
        item.overview = t.text.clone();
        if t.tv {
            item.series_poster = item.poster.clone();
        }
        if let Some((s, e)) = number {
            let season = &t.seasons[&s];
            let ep = &season.episodes[&e];
            item.season_title = season.title.clone();
            item.season_overview = season.overview.clone();
            item.episode_title = ep.title.clone();
            item.episode_overview = ep.overview.clone();
            item.air_date = ep.air_date.clone();
            item.runtime_minutes = ep.runtime;
        } else if !t.tv {
            item.air_date = t.date.clone();
            item.runtime_minutes = t.runtime;
        }
        provenance(&original, &mut item, t.provider);
        item
    }
    fn placeholders(&self, root: &Path) -> Vec<MediaItem> {
        if !self.details.tv {
            return vec![self.placeholder(root, None)];
        }
        let mut result = Vec::new();
        for (&s, season) in &self.details.seasons {
            if !self.tracked.contains(&s) {
                continue;
            }
            for (&e, ep) in &season.episodes {
                if day(ep.air_date.as_deref()).is_some() {
                    result.push(self.placeholder(root, Some((s, e))))
                }
            }
        }
        // An announced show without dated episodes still needs a card.
        if result.is_empty() {
            result.push(self.placeholder(root, None));
        }
        result
    }
    pub fn save(self, library: &Library, root: &Path, stop: &Stop) -> Result<String> {
        ensure!(
            !self.details.tv || !self.tracked.is_empty(),
            "Choose at least one season to track."
        );
        let id = self.details.wanted_id();
        let key = format!("wanted:{id}");
        let entries = self.placeholders(root);
        let mut db = library.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        stop.check()?;
        ensure!(
            Options::read(&tx)? == self.options,
            "Metadata settings changed. Search again."
        );
        let mut catalog = store::read_catalog(&tx)?;
        ensure!(
            store::setting(&tx, &key)?.is_none()
                && matching::existing(&catalog, &self.details).is_none(),
            "This title is already in the library."
        );
        for item in &entries {
            stop.check()?;
            ensure!(
                store::raw_item(&tx, &item.id)?.is_none(),
                "An existing file has this ID. Nothing was added."
            );
            let watched = if self.details.tv {
                item.season.is_some_and(|s| s > 0 && s <= self.watched)
            } else {
                self.seen
            };
            if watched {
                store::put(&tx, &format!("watched:{}", item.id), "true")?;
            }
            store::write(&tx, item.clone(), None)?;
        }
        store::put(&tx, &key, &self.wanted().to_string())?;
        // Resolve files that were on disk before Add. Keep their watch marks,
        // the suggestions, and the new placeholders in the same transaction.
        stop.check()?;
        catalog.extend(entries);
        crate::library::reconcile_added(&tx, root, &id, catalog)?;
        stop.check()?;
        tx.commit()?;
        Ok(format!("Added {} to the library.", self.details.name))
    }
}

fn provenance(before: &MediaItem, item: &mut MediaItem, provider: &str) {
    if provider != "tmdb" && !item.tmdb_fields.is_object() {
        return;
    }
    let (Ok(a), Ok(b)) = (serde_json::to_value(before), serde_json::to_value(&*item)) else {
        return;
    };
    let mut fields = item.tmdb_fields.as_object().cloned().unwrap_or_default();
    let time = now();
    let mut update = |name: &str, old: &Value, value: &Value| {
        if old == value {
            return;
        }
        let prior = fields.remove(name);
        if provider != "tmdb" || value.is_null() {
            return;
        }
        let original = prior
            .filter(|p| {
                p["value"]
                    .as_str()
                    .and_then(|v| serde_json::from_str::<Value>(v).ok())
                    .as_ref()
                    == Some(old)
            })
            .and_then(|p| p["original"].as_str().map(str::to_owned))
            .unwrap_or_else(|| old.to_string());
        fields.insert(
            name.into(),
            json!({"value":value.to_string(),"original":original,"fetchedAt":time}),
        );
    };
    for field in [
        "title",
        "providerTitle",
        "series",
        "seriesPath",
        "kind",
        "year",
        "overview",
        "originalTitle",
        "genres",
        "cast",
        "rating",
        "metadataKind",
        "metadataType",
        "metadataProvider",
        "metadataId",
        "season",
        "episode",
        "episodeEnd",
        "absoluteEpisode",
        "absoluteEpisodeEnd",
        "numberingOrder",
        "numberingSource",
        "airsBeforeSeason",
        "airsBeforeEpisode",
        "airsAfterSeason",
        "episodePosterQualityPath",
        "seasonTitle",
        "seasonOverview",
        "episodeTitle",
        "episodeOverview",
        "airDate",
        "runtimeMinutes",
        "seasonSource",
        "episodeSource",
        "poster",
        "seriesPoster",
        "posterSource",
        "seasonPoster",
        "episodePoster",
    ] {
        update(field, &a[field], &b[field]);
    }
    for key in before
        .provider_ids
        .keys()
        .chain(item.provider_ids.keys())
        .collect::<BTreeSet<_>>()
    {
        update(
            &format!("providerIds.{key}"),
            &a["providerIds"][key],
            &b["providerIds"][key],
        );
    }
    item.tmdb_fields = if fields.is_empty() {
        Value::Null
    } else {
        Value::Object(fields)
    };
    item.tmdb_retention_version = 1;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Fill,
    Text,
    Replace,
    Retry,
    Manual,
}
#[derive(Default)]
struct Pictures {
    index: numbering::Index,
    poster: Option<String>,
    seasons: HashMap<i32, String>,
    episodes: HashMap<(i32, i32), String>,
    failed: usize,
}

mod numbering;

fn load_art(providers: &Providers, t: &Title, entries: &[MediaItem], mode: Mode) -> Pictures {
    let mut pictures = Pictures {
        index: numbering::Index::new(t, entries),
        ..Default::default()
    };
    let replace = mode == Mode::Replace;
    let mut download = |source: &Option<String>| {
        let path = providers.net.artwork(source.as_deref()?, replace);
        if path.is_err() {
            pictures.failed += 1
        }
        path.ok().map(|p| p.to_string_lossy().into_owned())
    };
    if entries.iter().any(|i| {
        !locked(i, "Poster")
            && i.poster_source.as_deref() != Some("Local artwork")
            && (mode == Mode::Manual || replace || !usable(&i.poster) && !usable(&i.series_poster))
    }) {
        pictures.poster = download(&t.poster);
    }
    for item in entries {
        if providers.net.stop.stopped() {
            break;
        }
        let Some((s, e, _)) = pictures.index.resolve(item, mode).numbers else {
            continue;
        };
        let Some(season) = t.seasons.get(&s) else {
            continue;
        };
        if !locked(item, "SeasonPoster")
            && (replace || mode == Mode::Manual || !usable(&item.season_poster))
            && !pictures.seasons.contains_key(&s)
            && let Some(p) = download(&season.poster)
        {
            pictures.seasons.insert(s, p);
        }
        if !locked(item, "EpisodePoster")
            && (replace || mode == Mode::Manual || !usable(&item.episode_poster))
            && let Some(ep) = season.episodes.get(&e)
            && let Some(p) = download(&ep.image)
        {
            pictures.episodes.insert((s, e), p);
        }
    }
    pictures
}

fn apply(item: &MediaItem, t: &Title, art: &Pictures, mode: Mode, tracked: bool) -> MediaItem {
    if item.metadata_locked {
        return item.clone();
    }
    let mut out = item.clone();
    let manual = mode == Mode::Manual;
    let changed = manual
        && (item.metadata_provider.as_deref() != Some(t.provider)
            || item.metadata_id != Some(t.id)
            || item.metadata_type.as_deref() != Some(t.media_type()));
    let fill = mode == Mode::Fill;
    let text = mode != Mode::Retry;
    let art_allowed = |old: &Option<String>| manual || mode == Mode::Replace || !usable(old);
    let can = |name: &str| !locked(item, name);
    macro_rules! assign {
        ($field:ident,$name:literal,$value:expr) => {
            if text
                && can($name)
                && (!fill || item.$field.is_none())
                && let Some(value) = $value
            {
                out.$field = Some(value);
            }
        };
    }
    if text {
        if changed {
            if can("ProviderIds") {
                out.provider_ids.clear();
            }
            if can("Overview") {
                out.overview = None;
            }
            if can("OriginalTitle") {
                out.original_title = None;
            }
            if can("Rating") {
                out.rating = None;
            }
            if can("Genres") {
                out.genres.clear();
            }
            if can("Cast") {
                out.cast.clear();
            }
            if can("Year") {
                out.year = None;
            }
            if can("SeasonTitle") {
                out.season_title = None;
            }
            if can("SeasonOverview") {
                out.season_overview = None;
            }
            if can("EpisodeTitle") {
                out.episode_title = None;
            }
            if can("EpisodeOverview") {
                out.episode_overview = None;
            }
            if can("AirDate") {
                out.air_date = None;
            }
            if can("RuntimeMinutes") {
                out.runtime_minutes = None;
            }
            if can("EpisodePoster") {
                out.episode_poster = None;
            }
            if can("SeasonPoster") && item.season_source.is_some() {
                out.season_poster = None;
            }
            out.season_source = None;
            out.episode_source = None;
            if can("Poster")
                && art_allowed(&item.poster)
                && art_allowed(&item.series_poster)
                && item.poster_source.as_deref() != Some("Local artwork")
            {
                out.poster = None;
                out.series_poster = None;
                out.poster_source = None;
                out.artwork_fetched_at = 0;
            }
        }
        if manual || out.metadata_provider.is_none() || out.metadata_id.is_none() {
            out.metadata_provider = Some(t.provider.into());
            out.metadata_id = Some(t.id);
        }
        if can("ProviderIds") {
            for (provider, id) in &t.ids {
                out.provider_ids
                    .retain(|p, _| !p.eq_ignore_ascii_case(provider));
                out.provider_ids.insert(provider.clone(), id.clone());
            }
        }
        out.metadata_type = Some(t.media_type().into());
        out.metadata_kind = Some(t.category().into());
        if can("Kind") && !item.is_virtual && !tracked {
            out.kind = t.category().into();
        }
        if can("Title") {
            if manual {
                out.title = t.name.clone();
            }
            if t.tv {
                if manual || !fill || item.series.is_none() || item.metadata_provider.is_none() {
                    out.series = Some(t.name.clone());
                }
                out.provider_title = None;
            } else if !fill || item.provider_title.is_none() {
                out.provider_title = Some(t.name.clone());
            }
        } else if t.tv && out.series.is_none() {
            out.series = Some(out.title.clone());
        }
        if !t.tv {
            out.series = None;
            out.show_id = None;
            out.season_id = None;
            out.series_path = None;
            if can("Season") {
                out.season = None;
            }
            if can("Episode") {
                out.episode = None;
                out.episode_end = None;
                out.absolute_episode = None;
                out.absolute_episode_end = None;
                out.source_part = None;
                out.source_part_episode = None;
                out.source_part_episode_end = None;
                out.numbering_source = None;
            }
            assign!(runtime_minutes, "RuntimeMinutes", t.runtime);
            if item.is_virtual {
                assign!(air_date, "AirDate", t.date.clone());
            }
        }
        assign!(year, "Year", t.year);
        assign!(overview, "Overview", t.text.clone());
        assign!(original_title, "OriginalTitle", t.original.clone());
        assign!(rating, "Rating", t.rating);
        if can("Genres") && !t.genres.is_empty() && (!fill || item.genres.is_empty()) {
            out.genres = t.genres.clone();
        }
        if can("Cast") && !t.cast.is_empty() && (!fill || item.cast.is_empty()) {
            out.cast = t.cast.clone();
        }
        if manual {
            out.matched = true
        }
        out.metadata_fetched_at = now();
    }
    if can("Poster")
        && art_allowed(&item.poster)
        && art_allowed(&item.series_poster)
        && item.poster_source.as_deref() != Some("Local artwork")
        && let Some(poster) = &art.poster
    {
        out.poster = Some(poster.clone());
        out.series_poster = t.tv.then(|| poster.clone());
        out.poster_source = Some(t.source.clone());
        out.artwork_fetched_at = now();
    }
    let mapping = art.index.resolve(item, mode);
    if t.tv && !t.seasons.is_empty() && text {
        mapping.apply(&mut out);
    }
    if t.tv
        && let Some((s, e, last)) = mapping.numbers
        && let Some(season) = t.seasons.get(&s)
    {
        if can("SeasonPoster")
            && art_allowed(&item.season_poster)
            && let Some(p) = art.seasons.get(&s)
        {
            out.season_poster = Some(p.clone())
        }
        if can("EpisodePoster")
            && art_allowed(&item.episode_poster)
            && let Some(p) = art.episodes.get(&(s, e))
        {
            out.episode_poster = Some(p.clone());
            out.episode_poster_quality_path = None
        }
        assign!(season_title, "SeasonTitle", season.title.clone());
        assign!(season_overview, "SeasonOverview", season.overview.clone());
        if text {
            out.season_source = Some(t.source.clone());
        }
        if text
            && last >= e
            && last.abs_diff(e) < 100
            && let Some(episodes) = (e..=last)
                .map(|n| season.episodes.get(&n))
                .collect::<Option<Vec<_>>>()
        {
            if can("Season") && can("Episode") {
                out.season = Some(s);
                out.episode = Some(e);
                out.episode_end = (last > e).then_some(last);
            }
            let join = |get: fn(&Episode) -> &Option<String>, sep: &str| {
                let text = episodes
                    .iter()
                    .filter_map(|ep| get(ep).as_deref())
                    .collect::<Vec<_>>()
                    .join(sep);
                (!text.is_empty()).then_some(text)
            };
            assign!(episode_title, "EpisodeTitle", join(|ep| &ep.title, " / "));
            assign!(
                episode_overview,
                "EpisodeOverview",
                join(|ep| &ep.overview, "\n\n")
            );
            assign!(air_date, "AirDate", episodes[0].air_date.clone());
            assign!(
                runtime_minutes,
                "RuntimeMinutes",
                episodes
                    .iter()
                    .filter_map(|ep| ep.runtime)
                    .try_fold(0i32, i32::checked_add)
                    .filter(|&n| n > 0)
            );
            out.episode_source = Some(if t.provider == "tmdb" {
                format!("{}/season/{s}/episode/{e}", t.source)
            } else {
                t.source.clone()
            });
        }
    }
    provenance(item, &mut out, t.provider);
    out
}

mod refresh;
mod shorts;
pub(super) use refresh::{fix, refresh, refresh_numbering, refresh_wanted};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lookup::providers::Season;
    fn series() -> Title {
        let mut t = Title {
            provider: "tvmaze",
            tv: true,
            id: 5,
            name: "Show".into(),
            year: Some(2020),
            source: "https://www.tvmaze.com/shows/5".into(),
            ..Default::default()
        };
        t.ids.insert("tvmaze".into(), "5".into());
        let mut season = Season::default();
        for n in 1..=3 {
            season.episodes.insert(
                n,
                Episode {
                    title: Some(format!("Part {n}")),
                    air_date: Some(format!("2020-01-0{n}")),
                    runtime: Some(20),
                    ..Default::default()
                },
            );
        }
        t.seasons.insert(1, season);
        t
    }
    fn existing_episode(name: &str, year: Option<i32>) -> MediaItem {
        MediaItem {
            id: "episode".into(),
            path: "existing/S01E01.mkv".into(),
            title: name.into(),
            kind: "Show".into(),
            series: Some(name.into()),
            show_id: Some("existing-show".into()),
            year,
            season: Some(1),
            episode: Some(1),
            available: true,
            ..Default::default()
        }
    }

    #[test]
    fn add_suggests_ambiguous_existing_files_without_rescanning() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let library = Library::open(dir.path())?;
        library.save(&existing_episode("Show", None))?;
        let add = Add::new(series(), None, Options::default());
        let id = add.details.wanted_id();
        add.save(&library, dir.path(), &Stop::default())?;
        let (items, tracked) = library.all_with_tracking()?;
        assert_eq!(items.len(), 4);
        assert_eq!(
            tracked[&id].candidate.as_ref().map(|c| c.key.as_str()),
            Some("existing-show")
        );
        Ok(())
    }

    #[test]
    fn add_attaches_original_title_and_moves_watch_mark_to_existing_episode() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let library = Library::open(dir.path())?;
        library.save(&existing_episode("Other name", Some(2020)))?;
        let mut add = Add::new(series(), None, Options::default());
        add.details.original = Some("Other name".into());
        add.watched = 1;
        let id = add.details.wanted_id();
        add.save(&library, dir.path(), &Stop::default())?;
        let (items, tracked) = library.all_with_tracking()?;
        assert_eq!(items.len(), 3);
        assert!(items.iter().all(|m| m.show_key() == id && m.watched));
        let first = items.iter().find(|m| m.episode == Some(1)).unwrap();
        assert!(!first.is_virtual);
        assert_eq!(first.id, "episode");
        assert!(tracked[&id].candidate.is_none());
        Ok(())
    }

    #[test]
    fn add_rolls_back_placeholders_and_marks_on_attachment_error() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let library = Library::open(dir.path())?;
        library.save(&existing_episode("Show", None))?;
        let before = library.all_with_tracking()?;
        let mut add = Add::new(series(), None, Options::default());
        add.watched = 1;
        library.connect()?.execute_batch(
            "CREATE TRIGGER reject_suggestion BEFORE UPDATE ON settings
             WHEN NEW.key GLOB 'wanted:*' BEGIN SELECT RAISE(ABORT,'test failure'); END;",
        )?;
        assert!(add.save(&library, dir.path(), &Stop::default()).is_err());
        assert_eq!(library.all_with_tracking()?, before);
        let marks: i32 = library.connect()?.query_row(
            "SELECT COUNT(*) FROM settings WHERE key GLOB 'watched:*'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(marks, 0);
        Ok(())
    }

    #[test]
    fn wanted_title_and_watch_marks_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let mut add = Add::new(series(), None, Options::default());
        add.watched = 1;
        assert_eq!(add.counts(), (3, 0));
        let id = add.details.wanted_id();
        add.clone()
            .save(&library, dir.path(), &Stop::default())
            .unwrap();
        let items = library.all().unwrap();
        assert_eq!(items.len(), 3);
        assert!(
            items
                .iter()
                .all(|i| i.watched && i.is_virtual && !i.available && i.show_key() == id)
        );
        assert!(add.save(&library, dir.path(), &Stop::default()).is_err());
        assert!(library.setting(&format!("wanted:{id}")).unwrap().is_some());
    }
    #[test]
    fn locked_fields_range_and_retry() {
        let t = series();
        let item = MediaItem {
            title: "My show".into(),
            series: Some("My show".into()),
            season: Some(1),
            episode: Some(1),
            episode_end: Some(2),
            poster: Some("old".into()),
            locked_fields: vec!["Title".into(), "Poster".into()],
            ..Default::default()
        };
        let art = Pictures {
            poster: Some("new".into()),
            ..Default::default()
        };
        let result = apply(&item, &t, &art, Mode::Manual, false);
        assert_eq!(result.shown_title(), "My show");
        assert_eq!(result.poster, item.poster);
        assert_eq!(result.episode_title.as_deref(), Some("Part 1 / Part 2"));
        assert_eq!(result.runtime_minutes, Some(40));
        assert_eq!(item, apply(&item, &t, &art, Mode::Retry, false));
    }
}

#[cfg(test)]
mod persistence;
