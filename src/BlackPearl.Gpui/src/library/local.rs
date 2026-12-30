//! Directory listings, sidecars and embedded album covers are scoped to one
//! scan. No poster lookup or media tag read occurs while loading the catalog.
use super::names::{audio, extension, name, stem};
use super::*;
use lofty::{
    file::{AudioFile, TaggedFileExt},
    picture::PictureType,
    prelude::{Accessor, ItemKey},
};
use quick_xml::{Reader, events::Event};
use std::{
    fs,
    io::{Read, Write},
};

#[derive(Default)]
pub(crate) struct Files {
    folders: HashMap<PathBuf, Directory>,
    sidecars: HashMap<PathBuf, Option<Nfo>>,
}

#[derive(Default)]
struct Directory {
    alignment: std::sync::OnceLock<names::model::Alignment>,
    listing: Listing,
    by_name: HashMap<String, usize>,
    audio_position: HashMap<PathBuf, i32>,
    numbered: bool,
    sequences: std::collections::HashSet<String>,
}

// Keep child directories separate from regular files. Subtitle discovery
// needs their actual spelling on case-sensitive drives. Never follow links.
#[derive(Default)]
pub(super) struct Listing {
    pub files: Vec<PathBuf>,
    pub folders: Vec<PathBuf>,
}

impl Listing {
    pub fn read(path: &Path) -> Self {
        let path = if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        };
        let mut listing = Self::default();
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_file() {
                listing.files.push(entry.path());
            } else if kind.is_dir() {
                listing.folders.push(entry.path());
            }
        }
        listing
    }
}

impl Files {
    pub(super) fn listing(&mut self, folder: &Path) -> &Listing {
        &self.directory(folder).listing
    }

    fn directory(&mut self, path: &Path) -> &Directory {
        self.folders.entry(path.to_owned()).or_insert_with(|| {
            let mut dir = Directory {
                listing: Listing::read(path),
                ..Directory::default()
            };
            dir.listing
                .files
                .sort_by_cached_key(|path| name(path).to_lowercase());
            let mut numbers = std::collections::HashSet::new();
            let mut runs = HashMap::<String, std::collections::HashSet<i32>>::new();
            for (index, path) in dir.listing.files.iter().enumerate() {
                dir.by_name.insert(name(path).to_lowercase(), index);
                if audio(path) {
                    dir.audio_position
                        .insert(path.clone(), dir.audio_position.len() as i32 + 1);
                }
                if names::video(path) {
                    if let Some((key, n)) = names::run_name(&names::prepare(stem(path))) {
                        runs.entry(key).or_default().insert(n);
                    }
                    let prefix = stem(path)
                        .split(|c: char| !c.is_ascii_digit())
                        .next()
                        .unwrap_or_default();
                    if prefix.len() <= 3
                        && let Ok(n) = prefix.parse::<usize>()
                    {
                        numbers.insert(n);
                    }
                }
            }
            for (key, ns) in runs {
                if ns
                    .iter()
                    .any(|n| ns.contains(&(n + 1)) && ns.contains(&(n + 2)))
                {
                    dir.sequences.insert(key);
                }
            }
            dir.numbered = numbers.iter().any(|n| numbers.contains(&(n + 1)));
            dir
        })
    }

    pub(super) fn alignment(&mut self, folder: &Path) -> &names::model::Alignment {
        let dir = self.directory(folder);
        dir.alignment
            .get_or_init(|| names::model::Alignment::collect(&dir.listing.files))
    }
    pub(super) fn entries(&mut self, folder: &Path) -> &[PathBuf] {
        &self.listing(folder).files
    }
    pub(super) fn has_sequence(&mut self, folder: &Path, key: &str) -> bool {
        self.directory(folder).sequences.contains(key)
    }
    pub(super) fn numbered(&mut self, folder: &Path) -> bool {
        self.directory(folder).numbered
    }

    pub(super) fn other_episodes(&mut self, folder: &Path) -> bool {
        if self.entries(folder).iter().any(|p| names::video(p)) {
            return true;
        }
        fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| {
                let dir = entry.path();
                entry.file_type().is_ok_and(|kind| kind.is_dir())
                    && !matches!(
                        name(&dir).to_ascii_lowercase().as_str(),
                        "ova" | "ovas" | "oad" | "oads"
                    )
                    && self.entries(&dir).iter().any(|p| names::video(p))
            })
    }

    pub(super) fn find(&mut self, folder: &Path, file: &str) -> Option<PathBuf> {
        let dir = self.directory(folder);
        dir.by_name
            .get(&file.to_lowercase())
            .map(|&i| dir.listing.files[i].clone())
    }

    pub(super) fn art(&mut self, folder: &Path, stems: &[&str]) -> Option<String> {
        for stem in stems {
            for ext in ["jpg", "jpeg", "png", "webp"] {
                if let Some(path) = self.find(folder, &format!("{stem}.{ext}")) {
                    return Some(path.to_string_lossy().into_owned());
                }
            }
        }
        None
    }

    fn cover(&mut self, folder: &Path) -> Option<String> {
        self.art(
            folder,
            &[
                "cover",
                "folder",
                "front",
                "album",
                "albumart",
                "albumartsmall",
            ],
        )
        .or_else(|| {
            self.entries(folder)
                .iter()
                .find(|p| {
                    stem(p).to_ascii_lowercase().starts_with("albumart_")
                        && matches!(extension(p).as_str(), "jpeg" | "jpg" | "png")
                })
                .map(|p| p.to_string_lossy().into_owned())
        })
    }

    pub(super) fn music(
        &mut self,
        path: &Path,
        root: Option<&Path>,
        library: &Path,
        unchanged: Option<&MediaItem>,
    ) -> MediaItem {
        static DISC: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)^(?:cd|dis[ck])[ ._-]*(\d{1,2})\b").unwrap());
        static TRACK: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^(?:(\d)[-.](\d{2})(?:\s*[-._)]\s*|\s+)|(\d{1,3})\s*[-._)]\s*|(0\d{1,2})\s+)(.+)$").unwrap()
        });
        let folder = path.parent().unwrap_or(Path::new(""));
        let folder_disc = DISC
            .captures(name(folder))
            .and_then(|c| c[1].parse::<i32>().ok())
            .filter(|_| Some(folder) != root);
        let album_dir = folder_disc.and_then(|_| folder.parent()).unwrap_or(folder);
        let cover = self.cover(album_dir).or_else(|| self.cover(folder));
        if let Some(old) =
            unchanged.filter(|item| item.poster.as_ref().is_none_or(|p| Path::new(p).is_file()))
        {
            let mut item = old.clone();
            if cover.is_some() && !item.locked("Poster") {
                item.poster = cover.clone();
                item.series_poster = cover;
                item.poster_source = Some("Local artwork".into());
            }
            item.available = true;
            return item;
        }
        let stem = stem(path);
        let numbered = TRACK.captures(stem);
        let value = |n| numbered.as_ref()?.get(n)?.as_str().parse::<i32>().ok();
        let mut artist = None;
        let mut title = None;
        let mut album = None;
        let mut year = None;
        let mut duration_seconds = None;
        let mut track = None;
        let mut disc = None;
        let mut genres = Vec::new();
        let tagged = lofty::read_from_path(path).ok();
        let mut embedded = None;
        if let Some(file) = &tagged {
            let seconds = file.properties().duration().as_secs_f64();
            if seconds >= 1. {
                duration_seconds = Some(seconds.round() as i32);
            }
            if let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) {
                let clean = |s: &str| present(Some(s.trim())).map(str::to_owned);
                artist = tag
                    .artist()
                    .as_deref()
                    .and_then(clean)
                    .or_else(|| tag.get_string(&ItemKey::AlbumArtist).and_then(clean));
                title = tag.title().as_deref().and_then(clean);
                album = tag.album().as_deref().and_then(clean);
                year = tag
                    .year()
                    .filter(|n| (1000..=9999).contains(n))
                    .map(|n| n as i32);
                track = tag
                    .track()
                    .filter(|n| (1..1000).contains(n))
                    .map(|n| n as i32);
                disc = tag
                    .disk()
                    .filter(|n| (1..100).contains(n))
                    .map(|n| n as i32);
                for genre in tag.get_strings(&ItemKey::Genre).filter_map(clean) {
                    if !genres
                        .iter()
                        .any(|g: &String| g.eq_ignore_ascii_case(&genre))
                    {
                        genres.push(genre);
                    }
                }
                embedded = tag
                    .pictures()
                    .iter()
                    .filter(|p| !p.data().is_empty())
                    .max_by_key(|p| p.pic_type() == PictureType::CoverFront)
                    .map(|p| p.data());
            }
        }
        let title = title.unwrap_or_else(|| {
            numbered
                .as_ref()
                .map(|c| c[5].trim())
                .unwrap_or(stem)
                .to_owned()
        });
        let episode = track
            .or_else(|| value(2))
            .or_else(|| value(3))
            .or_else(|| value(4))
            .or_else(|| self.directory(folder).audio_position.get(path).copied());
        let season = disc.or_else(|| value(1)).or(folder_disc).or(Some(1));
        if Some(album_dir) != root {
            if album.is_none() {
                album = present(Some(name(album_dir))).map(str::to_owned);
            }
            if let Some(parent) = album_dir
                .parent()
                .filter(|&p| Some(p) != root && root.is_none_or(|r| p.starts_with(r)))
                && artist.is_none()
            {
                artist = present(Some(name(parent))).map(str::to_owned);
            }
        }
        let series = album.unwrap_or_else(|| {
            artist
                .as_ref()
                .map(|a| format!("{a} · Singles"))
                .unwrap_or_else(|| "Unknown album".into())
        });
        let folder_text = album_dir.to_string_lossy().into_owned();
        let show_id = format!(
            "album-{}",
            hash(&format!(
                "{}:{}",
                normalized(&series),
                path_key(&folder_text)
            ))
        );
        let cover = cover.or_else(|| save_cover(embedded?, library, &show_id).ok());
        let path = path.to_string_lossy().into_owned();
        let mut item = MediaItem {
            id: hash(&path_key(&path)),
            path,
            title,
            kind: "Music".into(),
            year,
            artist,
            genres,
            duration_seconds,
            series: Some(series),
            season,
            episode,
            series_path: Some(folder_text),
            show_id: Some(show_id),
            poster: cover.clone(),
            series_poster: cover.clone(),
            poster_source: cover.map(|_| "Local artwork".into()),
            source_library_kind: Some("Music".into()),
            ..MediaItem::default()
        };
        item.ensure_identity();
        item
    }

    pub(super) fn says_film(&mut self, path: &Path) -> bool {
        let Some(folder) = path.parent() else {
            return false;
        };
        if self.find(folder, "movie.nfo").is_some() {
            return true;
        }
        let Some(sidecar) = self.find(folder, &format!("{}.nfo", stem(path))) else {
            return false;
        };
        self.sidecars
            .entry(sidecar.clone())
            .or_insert_with(|| Nfo::read(&sidecar).ok())
            .as_ref()
            .is_some_and(|v| v.root == "movie" || v.root.is_empty() && !v.providers.is_empty())
    }

    pub(super) fn nfo(&mut self, item: &mut MediaItem, folder: &Path) -> bool {
        let mut readable = true;
        let mut paths = Vec::new();
        if item.series.is_some() {
            let series = item.series_path.as_deref().map(Path::new).unwrap_or(folder);
            paths.push(self.find(series, "tvshow.nfo"));
            paths.push(self.find(folder, "season.nfo"));
        } else {
            paths.push(self.find(folder, "movie.nfo"));
        }
        paths.push(self.find(folder, &format!("{}.nfo", stem(Path::new(&item.path)))));
        for path in paths.into_iter().flatten() {
            let Some(nfo) = self
                .sidecars
                .entry(path.clone())
                .or_insert_with(|| Nfo::read(&path).ok())
            else {
                readable = false;
                continue;
            };
            nfo.apply(item, &path);
        }
        readable
    }
}

fn save_cover(data: &[u8], library: &Path, id: &str) -> Result<String> {
    let ext = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if data.starts_with(b"\xff\xd8\xff") {
        "jpg"
    } else {
        anyhow::bail!("Unsupported cover format")
    };
    let directory = library.join("music-artwork");
    fs::create_dir_all(&directory)?;
    let target = directory.join(format!("{id}.{ext}"));
    // Never replace a cover another scanner is still writing.
    if let Ok(mut file) = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        && let Err(err) = file.write_all(data)
    {
        drop(file);
        let _ = fs::remove_file(&target);
        return Err(err.into());
    }
    ensure!(target.is_file(), "Could not cache cover");
    Ok(target.to_string_lossy().into_owned())
}

#[derive(Default)]
struct Nfo {
    root: String,
    fields: HashMap<String, Vec<String>>,
    providers: HashMap<String, String>,
}

impl Nfo {
    fn read(path: &Path) -> Result<Self> {
        let mut text = String::new();
        fs::File::open(path)?
            .take(2_000_001)
            .read_to_string(&mut text)?;
        ensure!(text.len() <= 2_000_000, "NFO too large");
        let mut nfo = Nfo::default();
        static LINK: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"(?i)themoviedb\.org/(?:tv|movie)/(?P<tmdb>\d+)|imdb\.com/title/(?P<imdb>tt\d+)|thetvdb\.com/series/[^\s]+\?id=(?P<tvdb>\d+)").unwrap()
        });
        for c in LINK.captures_iter(&text) {
            for id in ["tmdb", "imdb", "tvdb"] {
                if let Some(v) = c.name(id) {
                    nfo.providers.insert(id.to_owned(), v.as_str().to_owned());
                }
            }
        }
        let mut xml = Reader::from_str(text.trim_start_matches('\u{feff}'));
        let mut stack = Vec::<String>::new();
        let mut content = String::new();
        loop {
            match xml.read_event()? {
                Event::Start(e) => {
                    ensure!(stack.len() < 64, "NFO too deeply nested");
                    let mut key = String::from_utf8_lossy(e.local_name().as_ref()).to_lowercase();
                    if stack.is_empty() {
                        nfo.root = key.clone();
                    }
                    if key == "uniqueid" || key == "thumb" {
                        for attr in e.attributes() {
                            let attr = attr?;
                            let value = attr
                                .decode_and_unescape_value(xml.decoder())?
                                .to_lowercase();
                            if attr.key.as_ref() == b"type" && key == "uniqueid" {
                                key = format!("{value}id");
                            }
                            if attr.key.as_ref() == b"aspect" && key == "thumb" && value != "poster"
                            {
                                key = "discard".into();
                            }
                        }
                    }
                    stack.push(key);
                    content.clear();
                }
                Event::DocType(_) => anyhow::bail!("NFO document types are unsupported"),
                Event::Text(e) => content.push_str(&e.xml_content()?),
                Event::CData(e) => content.push_str(&e.xml_content()?),
                Event::GeneralRef(e) => {
                    if let Some(ch) = e.resolve_char_ref()? {
                        content.push(ch);
                    } else if let Some(value) =
                        quick_xml::escape::resolve_predefined_entity(&e.decode()?)
                    {
                        content.push_str(value);
                    }
                }
                Event::End(_) => {
                    let key = stack.pop().context("Malformed NFO")?;
                    let value = content.trim();
                    if !value.is_empty() {
                        if stack.len() == 1 {
                            nfo.fields.entry(key).or_default().push(value.to_owned());
                        } else if stack.len() == 2 && stack[1] == "actor" && key == "name" {
                            nfo.fields
                                .entry("cast".into())
                                .or_default()
                                .push(value.to_owned());
                        }
                    }
                    content.clear();
                }
                Event::Eof => break,
                _ => {}
            }
        }
        ensure!(stack.is_empty(), "Incomplete NFO");
        Ok(nfo)
    }

    fn value(&self, key: &str) -> Option<&str> {
        self.fields.get(key)?.last().map(String::as_str)
    }

    fn apply(&self, item: &mut MediaItem, path: &Path) {
        let show = self.root == "tvshow";
        let episode = self.root == "episodedetails";
        let season = self.root == "season";
        let film = self.root == "movie";
        if !episode
            && !season
            && (show
                || item.series.is_none()
                || film
                || name(path).eq_ignore_ascii_case("tvshow.nfo"))
        {
            item.provider_ids.extend(self.providers.clone());
            for provider in ["tmdb", "tvdb", "imdb", "tvmaze", "anidb", "anilist"] {
                if let Some(id) = self
                    .value(&format!("{provider}id"))
                    .or_else(|| self.value(&format!("{provider}_id")))
                {
                    item.provider_ids.insert(provider.to_owned(), id.to_owned());
                }
            }
        }
        if !show && !season && !episode && !film {
            return;
        }
        let mut local = |name: &str| {
            if !item.local_metadata_fields.iter().any(|s| s == name) {
                item.local_metadata_fields.push(name.to_owned());
            }
        };
        if let Some(name) = self.value("title").or_else(|| self.value("name")) {
            if episode {
                item.episode_title = Some(name.into());
                local("EpisodeTitle");
            } else if season {
                item.season_title = Some(name.into());
                local("SeasonTitle");
            } else {
                item.title = name.into();
                local("Title");
                if show {
                    item.series = Some(name.into());
                }
            }
        }
        if let Some(plot) = self.value("plot").or_else(|| self.value("review")) {
            if episode {
                item.episode_overview = Some(plot.into());
                local("EpisodeOverview");
            } else if season {
                item.season_overview = Some(plot.into());
                local("SeasonOverview");
            } else {
                item.overview = Some(plot.into());
                local("Overview");
            }
        }
        let number = |key| self.value(key).and_then(|s| s.parse::<i32>().ok());
        if episode {
            if let Some(series) = self.value("showtitle") {
                item.series = Some(series.into());
            }
            if let Some(n) = number("season") {
                item.season = Some(n);
                local("Season");
            }
            if let Some(n) = number("episode") {
                item.episode = Some(n);
                local("Episode");
                item.is_bonus = false;
            }
            if let Some(date) = self.value("aired") {
                item.air_date = Some(date.into());
                local("AirDate");
            }
            item.episode_end = number("episodeend").or(item.episode_end);
            item.absolute_episode = number("absoluteepisode").or(item.absolute_episode);
            item.absolute_episode_end = number("absoluteepisodeend").or(item.absolute_episode_end);
        } else if season {
            if let Some(n) = number("seasonnumber") {
                item.season = Some(n);
                local("Season");
            }
        } else {
            if let Some(y) = number("year") {
                item.year = Some(y);
                local("Year");
            }
            if film {
                item.metadata_type = Some("movie".into());
                item.series = None;
                item.season = None;
                item.episode = None;
                item.episode_end = None;
                item.series_path = None;
                if item.kind == "Show" {
                    item.kind = "Movie".into();
                }
            } else if show {
                item.metadata_type = Some("tv".into());
                if let Some(order) = self.value("displayorder") {
                    item.numbering_order = order.into();
                    local("NumberingOrder");
                }
            }
        }
        if let Some(title) = self.value("originaltitle") {
            item.original_title = Some(title.into());
            local("OriginalTitle");
        }
        if let Some(n) = number("runtime") {
            item.runtime_minutes = Some(n);
            local("RuntimeMinutes");
        }
        item.airs_before_season = number("airsbefore_season").or(item.airs_before_season);
        item.airs_before_episode = number("airsbefore_episode").or(item.airs_before_episode);
        item.airs_after_season = number("airsafter_season").or(item.airs_after_season);
        item.metadata_locked |= self
            .value("lockdata")
            .is_some_and(|s| s.eq_ignore_ascii_case("true"));
        for field in self
            .value("lockedfields")
            .unwrap_or_default()
            .split('|')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let field = match field.to_ascii_lowercase().as_str() {
                "name" => "Title",
                "runtime" => "RuntimeMinutes",
                _ => field,
            };
            if !item
                .locked_fields
                .iter()
                .any(|s| s.eq_ignore_ascii_case(field))
            {
                item.locked_fields.push(field.into());
            }
        }
        if let Some(genres) = self.fields.get("genre") {
            item.genres = genres.clone();
            local("Genres");
        }
        if let Some(cast) = self.fields.get("cast") {
            item.cast = cast.clone();
            local("Cast");
        }
        if let Some(rating) = self
            .value("rating")
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|r| r.is_finite())
        {
            item.rating = Some(rating);
            local("Rating");
        }
        if let Some(thumb) = self.fields.get("thumb").and_then(|v| v.first()) {
            let remote = thumb.starts_with("https://");
            let path = path.parent().unwrap_or(Path::new("")).join(thumb);
            let (field, media, url) = if episode {
                (
                    "EpisodePoster",
                    &mut item.episode_poster,
                    &mut item.local_episode_poster_url,
                )
            } else if season {
                (
                    "SeasonPoster",
                    &mut item.season_poster,
                    &mut item.local_season_poster_url,
                )
            } else {
                ("Poster", &mut item.poster, &mut item.local_poster_url)
            };
            if remote {
                *url = Some(thumb.to_owned());
                local(field);
            } else if path.is_file() {
                *url = None;
                *media = Some(path.to_string_lossy().into_owned());
                local(field);
                if show {
                    item.series_poster = item.poster.clone();
                }
                if show || film {
                    item.poster_source = Some("Local artwork".into());
                }
            }
        }
    }
}
