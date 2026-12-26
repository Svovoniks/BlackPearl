//! Provider-specific payloads stop here. The picker and background matcher
//! share the same typed results, title identities, and episode lists.
use super::http::{Network, Stop, hash};
use crate::library::Library;
use anyhow::{Result, bail, ensure};
use chrono::{NaiveDate, Utc};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::LazyLock,
};
use url::Url;

#[derive(Clone, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Options {
    pub providers: Option<Vec<String>>,
    pub language: String,
    pub country: String,
    pub refresh_days: i32,
    pub import_missing: bool,
    pub import_upcoming: bool,
    pub save_nfo: bool,
    pub combine_show_folders: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            providers: None,
            language: "en-US".into(),
            country: "US".into(),
            refresh_days: 7,
            import_missing: false,
            import_upcoming: false,
            save_nfo: false,
            combine_show_folders: true,
        }
    }
}
impl Options {
    pub fn load(library: &Library) -> Result<Self> {
        Self::read(&library.connect()?)
    }
    pub fn read(db: &rusqlite::Connection) -> Result<Self> {
        let options = match crate::library::store::setting(db, "metadata-options")? {
            None => Self::default(),
            Some(value) => serde_json::from_str(&value)
                .map_err(|_| anyhow::anyhow!("Check the metadata settings and try again."))?,
        };
        Ok(options)
    }
    pub fn order(&self) -> Vec<&str> {
        self.providers.as_ref().map_or_else(
            || vec!["tmdb", "tvmaze", "wikipedia"],
            |p| {
                p.iter()
                    .map(String::as_str)
                    .filter(|s| matches!(*s, "tmdb" | "tvmaze" | "wikipedia"))
                    .collect()
            },
        )
    }
}

#[derive(Clone, Default, Debug)]
pub(crate) struct Title {
    pub provider: &'static str,
    pub id: i32,
    pub tv: bool,
    pub name: String,
    pub original: Option<String>,
    pub aliases: Vec<String>,
    pub date: Option<String>,
    pub year: Option<i32>,
    pub ended: Option<i32>,
    pub animated: Option<bool>,
    pub anime: bool,
    pub poster: Option<String>,
    pub source: String,
    pub text: Option<String>,
    pub genres: Vec<String>,
    pub cast: Vec<String>,
    pub rating: Option<f64>,
    pub runtime: Option<i32>,
    pub ids: HashMap<String, String>,
    pub seasons: BTreeMap<i32, Season>,
    pub season_count: Option<i32>,
    pub episode_count: Option<i32>,
}

#[derive(Clone, Default, Debug)]
pub(crate) struct Season {
    pub title: Option<String>,
    pub overview: Option<String>,
    pub poster: Option<String>,
    pub episodes: BTreeMap<i32, Episode>,
}
#[derive(Clone, Default, Debug)]
pub(crate) struct Episode {
    pub title: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub image: Option<String>,
    pub runtime: Option<i32>,
}
pub(super) fn day(date: Option<&str>) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(date?, "%Y-%m-%d").ok()
}
pub(crate) fn upcoming(date: Option<&str>) -> bool {
    day(date).is_some_and(|d| d > Utc::now().date_naive())
}
impl Season {
    pub fn counts(&self) -> (usize, usize) {
        let dates = self
            .episodes
            .values()
            .filter_map(|e| day(e.air_date.as_deref()))
            .collect::<Vec<_>>();
        (
            dates.len(),
            dates
                .iter()
                .filter(|&&d| d <= Utc::now().date_naive())
                .count(),
        )
    }
}
impl Title {
    pub fn category(&self) -> &'static str {
        if self.anime {
            "Anime"
        } else if self.tv {
            "Show"
        } else {
            "Movie"
        }
    }
    pub fn media_type(&self) -> &'static str {
        if self.tv { "tv" } else { "movie" }
    }
    pub fn label(&self) -> &'static str {
        match self.provider {
            "tmdb" => "TMDB",
            "tvmaze" => "TVmaze",
            _ => "Wikipedia",
        }
    }
    pub fn wanted_id(&self) -> String {
        if self.tv {
            format!("show-{}", hash(&format!("{}:{}", self.provider, self.id)))
        } else {
            format!(
                "wanted-{}",
                hash(&format!("{}:movie:{}", self.provider, self.id))
            )
        }
    }
    pub fn description(&self, fix: bool) -> String {
        let mut facts = Vec::new();
        if let Some(year) = self.year {
            facts.push(year.to_string())
        } else if fix {
            facts.push("Unknown year".into())
        }
        let kind = if !fix {
            self.category()
        } else if self.animated == Some(true) {
            "Animation"
        } else if self.tv && self.animated == Some(false) {
            "Live action"
        } else if self.tv {
            "Series"
        } else {
            "Film"
        };
        facts.push(kind.into());
        facts.push(self.label().into());
        facts.join(" · ")
    }
    fn finish(mut self) -> Self {
        self.ids.insert(self.provider.into(), self.id.to_string());
        self.year = self.year.or_else(|| year(self.date.as_deref()));
        self
    }
}
fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
fn int(value: &Value) -> Option<i32> {
    value.as_i64()?.try_into().ok()
}
fn year(s: Option<&str>) -> Option<i32> {
    s?.get(..4)?.parse().ok()
}
fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}
fn html(value: &Value) -> Option<String> {
    static BR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</p>|<br\s*/?>").unwrap());
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
    let s = TAG
        .replace_all(&BR.replace_all(value.as_str()?, "\n"), "")
        .trim()
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&");
    (!s.is_empty()).then_some(s)
}
fn external(value: &Value, keys: &[(&str, &str)]) -> HashMap<String, String> {
    keys.iter()
        .filter_map(|&(key, provider)| {
            let v = &value[key];
            Some((
                provider.into(),
                text(v).or_else(|| v.as_u64().map(|n| n.to_string()))?,
            ))
        })
        .collect()
}
fn maze_image(value: &Value) -> Option<String> {
    text(&value["image"]["medium"]).or_else(|| text(&value["image"]["original"]))
}
fn tvmaze(v: &Value) -> Option<Title> {
    let id = int(&v["id"]).filter(|i| *i > 0)?;
    let animated = v["type"] == "Animation";
    let japanese = v["language"] == "Japanese"
        || ["webChannel", "network"]
            .iter()
            .any(|k| v[k]["country"]["code"] == "JP");
    Some(
        Title {
            provider: "tvmaze",
            id,
            tv: true,
            name: text(&v["name"])?,
            date: text(&v["premiered"]),
            ended: year(v["ended"].as_str()),
            anime: animated && japanese,
            animated: Some(animated),
            poster: maze_image(v),
            source: format!("https://www.tvmaze.com/shows/{id}"),
            text: html(&v["summary"]),
            genres: rows(&v["genres"]).filter_map(text).collect(),
            rating: v["rating"]["average"].as_f64(),
            ids: external(&v["externals"], &[("imdb", "imdb"), ("thetvdb", "tvdb")]),
            ..Default::default()
        }
        .finish(),
    )
}
fn maze_seasons(seasons: &Value, episodes: &Value) -> BTreeMap<i32, Season> {
    let mut map = BTreeMap::new();
    for v in rows(seasons) {
        if let Some(n) = int(&v["number"]).filter(|n| *n >= 0) {
            map.insert(
                n,
                Season {
                    title: text(&v["name"]),
                    overview: html(&v["summary"]),
                    poster: maze_image(v),
                    ..Default::default()
                },
            );
        }
    }
    let mut duplicates = std::collections::HashSet::new();
    for v in rows(episodes) {
        let (s, e) = match (int(&v["season"]), int(&v["number"])) {
            (Some(s), Some(e)) if s >= 0 && e > 0 => (s, e),
            _ => continue,
        };
        let Some(season) = map.get_mut(&s) else {
            continue;
        };
        if !duplicates.insert((s, e)) {
            season.episodes.remove(&e);
            continue;
        }
        season.episodes.insert(
            e,
            Episode {
                title: text(&v["name"]),
                overview: html(&v["summary"]),
                air_date: text(&v["airdate"]),
                runtime: int(&v["runtime"]),
                image: maze_image(v),
            },
        );
    }
    map
}
fn image_path(v: &Value) -> Option<String> {
    let path = v.as_str()?.strip_prefix('/')?;
    (!path.is_empty()
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
    .then(|| format!("https://image.tmdb.org/t/p/w500/{path}"))
}
fn tmdb(v: &Value, tv: bool) -> Option<Title> {
    let id = int(&v["id"]).filter(|n| *n > 0)?;
    let ty = if tv { "tv" } else { "movie" };
    let animated = (v["genres"].is_array() || v["genre_ids"].is_array()).then(|| {
        rows(&v["genres"]).any(|g| g["id"] == 16) || rows(&v["genre_ids"]).any(|g| *g == 16)
    });
    let anime = animated == Some(true)
        && (v["original_language"] == "ja"
            || rows(&v["origin_country"]).any(|s| s == "JP")
            || rows(&v["production_countries"]).any(|c| c["iso_3166_1"] == "JP")
            || ["results", "keywords"]
                .iter()
                .any(|k| rows(&v["keywords"][k]).any(|r| r["name"] == "anime")));
    let mut ids = external(
        &v["external_ids"],
        &[("imdb_id", "imdb"), ("tvdb_id", "tvdb")],
    );
    if let Some(imdb) = text(&v["imdb_id"]) {
        ids.insert("imdb".into(), imdb);
    }
    let seasons = rows(&v["seasons"])
        .filter_map(|s| {
            Some((
                int(&s["season_number"]).filter(|n| *n >= 0)?,
                tmdb_season(s),
            ))
        })
        .collect();
    Some(
        Title {
            provider: "tmdb",
            id,
            tv,
            anime,
            animated,
            ids,
            seasons,
            season_count: int(&v["number_of_seasons"]),
            episode_count: int(&v["number_of_episodes"]),
            name: text(&v[if tv { "name" } else { "title" }])?,
            original: text(
                &v[if tv {
                    "original_name"
                } else {
                    "original_title"
                }],
            ),
            date: text(&v[if tv { "first_air_date" } else { "release_date" }]),
            ended: year(v["last_air_date"].as_str()).filter(|_| v["in_production"] == false),
            poster: image_path(&v["poster_path"]),
            source: format!("https://www.themoviedb.org/{ty}/{id}"),
            text: text(&v["overview"]),
            genres: rows(&v["genres"])
                .filter_map(|g| text(&g["name"]))
                .collect(),
            cast: rows(&v["credits"]["cast"])
                .filter_map(|c| text(&c["name"]))
                .take(20)
                .collect(),
            rating: v["vote_average"].as_f64().filter(|r| *r > 0.),
            runtime: int(&v["runtime"]).filter(|n| *n > 0),
            ..Default::default()
        }
        .finish(),
    )
}
fn tmdb_season(v: &Value) -> Season {
    let episodes = rows(&v["episodes"])
        .filter_map(|e| {
            Some((
                int(&e["episode_number"]).filter(|n| *n > 0)?,
                Episode {
                    title: text(&e["name"]),
                    overview: text(&e["overview"]),
                    air_date: text(&e["air_date"]),
                    runtime: int(&e["runtime"]),
                    image: image_path(&e["still_path"]),
                },
            ))
        })
        .collect();
    Season {
        title: text(&v["name"]),
        overview: text(&v["overview"]),
        poster: image_path(&v["poster_path"]),
        episodes,
    }
}
fn wiki_pages(value: &Value, ru: bool) -> Vec<Title> {
    static FILM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\bfilms\b|Категория:(?:Фильмы|Мультфильмы|Аниме-фильмы)").unwrap()
    });
    static TV: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)television (?:series|shows|characters)|sitcoms|телесериалы|телевизионные сериалы",
        )
        .unwrap()
    });
    static SUFFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\s*\([^)]*(?:film|фильм)[^)]*\)\s*$").unwrap());
    static YEAR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:category:|категория:фильмы )((?:19|20)\d{2})(?: films| года)$")
            .unwrap()
    });
    let edition = if ru { "ru" } else { "en" };
    let provider = if ru { "wikipedia:ru" } else { "wikipedia" };
    let q = &value["query"];
    rows(&q["pages"])
        .filter_map(|p| {
            if p.get("missing").is_some() || p["pageprops"].get("disambiguation").is_some() {
                return None;
            }
            let categories = rows(&p["categories"])
                .filter_map(|v| v["title"].as_str())
                .collect::<Vec<_>>();
            if !categories.iter().any(|s| FILM.is_match(s))
                || categories.iter().any(|s| TV.is_match(s))
            {
                return None;
            }
            let source_title = text(&p["title"])?;
            let id = int(&p["pageid"]).filter(|n| *n > 0)?;
            let overview = text(&p["extract"]);
            let year = crate::library::wikipedia_lead_year(overview.as_deref()).or_else(|| {
                let years = categories
                    .iter()
                    .filter_map(|s| YEAR.captures(s)?[1].parse::<i32>().ok())
                    .collect::<std::collections::HashSet<_>>();
                if years.len() == 1 {
                    years.into_iter().next()
                } else {
                    None
                }
            });
            let cats = categories.join(",").to_lowercase();
            let anime = ["anime films", "japanese animated", "аниме-фильмы"]
                .iter()
                .any(|s| cats.contains(s));
            let animated = (anime || cats.contains("animated") || cats.contains("мультфильмы"))
                .then_some(true);
            let clean = |s: &str| SUFFIX.replace(s, "").into_owned();
            let aliases = rows(&p["langlinks"])
                .filter_map(|v| v["title"].as_str().or(v["*"].as_str()))
                .chain(
                    rows(&q["redirects"])
                        .filter(|v| v["to"] == source_title)
                        .filter_map(|v| v["from"].as_str()),
                )
                .map(clean)
                .collect();
            let mut source = Url::parse(&format!("https://{edition}.wikipedia.org/wiki/")).ok()?;
            source
                .path_segments_mut()
                .ok()?
                .pop_if_empty()
                .push(&source_title.replace(' ', "_"));
            Some(
                Title {
                    provider,
                    id,
                    name: clean(&source_title),
                    year,
                    anime,
                    animated,
                    aliases,
                    text: overview,
                    source: source.into(),
                    poster: text(&p["thumbnail"]["source"]),
                    ids: external(&p["pageprops"], &[("wikibase_item", "wikidata")]),
                    ..Default::default()
                }
                .finish(),
            )
        })
        .collect()
}

pub(crate) struct Providers {
    pub net: Network,
    pub options: Options,
}
impl Providers {
    pub fn new(
        library: &Library,
        root: PathBuf,
        stop: Stop,
        key: String,
        fresh: bool,
    ) -> Result<Self> {
        let options = Options::load(library)?;
        let scope = format!(
            "{}|{}|{:?}",
            options.language,
            options.country,
            options.order()
        );
        Ok(Self {
            net: Network::new(root, stop, key, fresh, scope)?,
            options,
        })
    }
    fn tmdb(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let mut url = Url::parse(&format!("https://api.themoviedb.org/3/{path}"))?;
        url.query_pairs_mut()
            .extend_pairs(query)
            .append_pair("language", &self.options.language);
        self.net.json(url)
    }
    fn maze(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let mut url = Url::parse(&format!("https://api.tvmaze.com/{path}"))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        self.net.json(url)
    }
    fn wiki(&self, ru: bool, query: &[(&str, &str)]) -> Result<Vec<Title>> {
        let edition = if ru { "ru" } else { "en" };
        let mut url = Url::parse(&format!(
            "https://{edition}.wikipedia.org/w/api.php?action=query&format=json&formatversion=2&redirects=1&prop=pageimages%7Ccategories%7Cextracts%7Clanglinks%7Cpageprops&exintro=1&explaintext=1&exlimit=max&piprop=thumbnail&pithumbsize=500&pilicense=any&cllimit=50&lllimit=20"
        ))?;
        url.query_pairs_mut()
            .append_pair("lllang", if ru { "en" } else { "ru" })
            .extend_pairs(query);
        Ok(wiki_pages(&self.net.json(url)?, ru))
    }
    pub fn search(&self, provider: &str, query: &str, tv: Option<bool>) -> Result<Vec<Title>> {
        self.search_year(provider, query, tv, None)
    }
    pub fn search_year(
        &self,
        provider: &str,
        query: &str,
        tv: Option<bool>,
        year: Option<i32>,
    ) -> Result<Vec<Title>> {
        let mut result = Vec::new();
        match provider {
            "tmdb" => {
                for series in [true, false] {
                    if tv.is_some_and(|t| t != series) {
                        continue;
                    }
                    let path = if series { "search/tv" } else { "search/movie" };
                    let mut params = vec![
                        ("query", query),
                        ("include_adult", "false"),
                        ("region", self.options.country.as_str()),
                    ];
                    let date = year.map(|year| year.to_string());
                    if let Some(value) = date.as_deref() {
                        params.push((
                            if series {
                                "first_air_date_year"
                            } else {
                                "year"
                            },
                            value,
                        ));
                    }
                    let json = self.tmdb(path, &params)?;
                    ensure!(json["results"].is_array(), "Unreadable TMDB results.");
                    result.extend(rows(&json["results"]).filter_map(|v| {
                        let mut row = tmdb(v, series)?;
                        if !series && year.is_some() && row.year.is_some() {
                            row.year = year;
                        }
                        Some(row)
                    }));
                }
            }
            "tvmaze" if tv != Some(false) => {
                let json = self.maze("search/shows", &[("q", query)])?;
                ensure!(json.is_array(), "Unreadable TVmaze results.");
                result.extend(rows(&json).filter_map(|v| tvmaze(&v["show"])));
            }
            "wikipedia" if tv != Some(true) => {
                let ru = query
                    .chars()
                    .any(|c| ('\u{0400}'..='\u{04FF}').contains(&c));
                result = self.wiki(
                    ru,
                    &[
                        ("generator", "search"),
                        ("gsrnamespace", "0"),
                        ("gsrlimit", "8"),
                        ("gsrsearch", query),
                    ],
                )?;
            }
            _ => {}
        }
        Ok(result)
    }
    pub fn aliases(&self, title: &Title) -> Result<Vec<String>> {
        Ok(match title.provider {
            "tmdb" => {
                let json = self.tmdb(
                    &format!("{}/{}/alternative_titles", title.media_type(), title.id),
                    &[],
                )?;
                let list = &json[if title.tv { "results" } else { "titles" }];
                ensure!(list.is_array(), "Missing alternative titles.");
                rows(list).filter_map(|v| text(&v["title"])).collect()
            }
            "tvmaze" => {
                let json = self.maze(&format!("shows/{}/akas", title.id), &[])?;
                ensure!(json.is_array(), "Missing alternative titles.");
                rows(&json).filter_map(|v| text(&v["name"])).collect()
            }
            _ => title.aliases.clone(),
        })
    }
    pub fn by_external(
        &self,
        provider: &str,
        key: &str,
        id: &str,
        tv: bool,
    ) -> Result<Option<Title>> {
        if !matches!(key, "tvdb" | "imdb")
            || id.is_empty()
            || !id.bytes().all(|b| b.is_ascii_digit() || b == b't')
        {
            return Ok(None);
        }
        match provider {
            "tmdb" => {
                let v = self.tmdb(
                    &format!("find/{id}"),
                    &[("external_source", &format!("{key}_id"))],
                )?;
                let list = &v[if tv { "tv_results" } else { "movie_results" }];
                Ok(if let Some([entry]) = list.as_array().map(Vec::as_slice) {
                    tmdb(entry, tv)
                } else {
                    None
                })
            }
            "tvmaze" if tv => Ok(tvmaze(&self.maze(
                "lookup/shows",
                &[(if key == "tvdb" { "thetvdb" } else { "imdb" }, id)],
            )?)),
            _ => Ok(None),
        }
    }
    pub fn details(&self, candidate: &Title) -> Result<Title> {
        let id = candidate.id;
        ensure!(id > 0, "Invalid provider ID.");
        let full = match candidate.provider {
            "tmdb" => tmdb(
                &self.tmdb(
                    &format!("{}/{id}", candidate.media_type()),
                    &[("append_to_response", "keywords,external_ids,credits")],
                )?,
                candidate.tv,
            ),
            "tvmaze" => Some(if candidate.name.is_empty() {
                tvmaze(&self.maze(&format!("shows/{id}"), &[])?)
                    .ok_or_else(|| anyhow::anyhow!("Missing TVmaze details."))?
            } else {
                candidate.clone()
            }),
            "wikipedia" | "wikipedia:ru" => {
                let ru = candidate.provider == "wikipedia:ru";
                let mut page = if candidate.name.is_empty() {
                    self.wiki(ru, &[("pageids", &id.to_string())])?
                        .into_iter()
                        .next()
                } else {
                    Some(candidate.clone())
                };
                let target = self.options.language.starts_with("ru");
                if target != ru
                    && let Some(page) = page.as_mut()
                    && let Some(alias) = page.aliases.first()
                    && let Ok(linked) = self.wiki(target, &[("titles", alias)])
                    && let Some(other) = linked.into_iter().find(|t| {
                        t.ids.contains_key("wikidata")
                            && t.ids.get("wikidata") == page.ids.get("wikidata")
                    })
                {
                    page.text = other.text.or(page.text.take());
                    page.poster = page.poster.take().or(other.poster);
                    page.ids.extend(other.ids);
                }
                page
            }
            _ => bail!("Unsupported metadata provider."),
        };
        let mut full = full
            .filter(|m| m.id == id && m.tv == candidate.tv)
            .ok_or_else(|| anyhow::anyhow!("The provider didn't return this title."))?;
        if full.provider == "tmdb"
            && full.text.is_none()
            && self.options.language != "ru-RU"
            && full
                .original
                .as_deref()
                .is_some_and(|s| s.chars().any(|c| ('\u{400}'..='\u{4ff}').contains(&c)))
        {
            let mut url = Url::parse(&format!(
                "https://api.themoviedb.org/3/{}/{id}",
                full.media_type()
            ))?;
            url.query_pairs_mut().append_pair("language", "ru-RU");
            if let Ok(native) = self.net.json(url)
                && native["id"] == id
            {
                full.text = text(&native["overview"]);
            }
        }
        full.text = full.text.or_else(|| candidate.text.clone());
        full.poster = full.poster.or_else(|| candidate.poster.clone());
        full.date = full.date.or_else(|| candidate.date.clone());
        full.year = full.year.or(candidate.year);
        Ok(full)
    }
    pub fn netflix(&self, id: i32) -> Result<bool> {
        let json = self.tmdb(&format!("movie/{id}/watch/providers"), &[])?;
        let Some(countries) = json["results"].as_object() else {
            bail!("Missing streaming providers.");
        };
        let mut found = false;
        for country in countries.values() {
            ensure!(country.is_object(), "Invalid streaming provider region.");
            for key in ["flatrate", "ads", "free"] {
                if let Some(entries) = country.get(key) {
                    ensure!(entries.is_array(), "Invalid streaming provider list.");
                    for row in rows(entries) {
                        let Some(name) = text(&row["provider_name"]) else {
                            bail!("Missing streaming provider name.");
                        };
                        found |= name.to_lowercase().starts_with("netflix");
                    }
                }
            }
        }
        Ok(found)
    }
    pub fn episode_groups(&self, id: i32) -> Result<Vec<String>> {
        let choices = self.tmdb(&format!("tv/{id}/episode_groups"), &[])?;
        ensure!(choices["results"].is_array(), "Missing episode groups.");
        Ok(rows(&choices["results"])
            .filter_map(|g| text(&g["id"]))
            .map(|id| format!("group:{id}"))
            .collect())
    }
    pub fn ordered_episodes(&self, details: &mut Title, order: &str) -> Result<()> {
        if order != "dvd" && !order.starts_with("group:") {
            return self.episodes(details);
        }
        ensure!(
            details.provider == "tmdb",
            "The selected episode order needs TMDB."
        );
        let group = if let Some(id) = order.strip_prefix("group:") {
            id.to_owned()
        } else {
            let choices = self.tmdb(&format!("tv/{}/episode_groups", details.id), &[])?;
            let mut dvd = rows(&choices["results"])
                .filter(|v| v["type"] == 3)
                .filter_map(|v| text(&v["id"]));
            let id = dvd
                .next()
                .ok_or_else(|| anyhow::anyhow!("No DVD order for this show."))?;
            ensure!(dvd.next().is_none(), "Multiple DVD orders for this show.");
            id
        };
        ensure!(
            !group.is_empty()
                && group
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
            "Invalid episode group."
        );
        let groups = self.tmdb(&format!("tv/episode_group/{group}"), &[])?;
        let mut seasons = BTreeMap::new();
        for entry in rows(&groups["groups"]) {
            let mut value = entry.clone();
            let number = int(&value["order"])
                .filter(|&n| n >= 0)
                .ok_or_else(|| anyhow::anyhow!("Invalid episode group."))?;
            let list = value["episodes"]
                .as_array_mut()
                .ok_or_else(|| anyhow::anyhow!("Missing episode group."))?;
            for ep in list {
                let n = int(&ep["order"])
                    .filter(|&n| n >= 0)
                    .and_then(|n| n.checked_add(1))
                    .ok_or_else(|| anyhow::anyhow!("Invalid episode order."))?;
                ep["episode_number"] = Value::from(n);
            }
            let season = tmdb_season(&value);
            ensure!(
                season.episodes.len() == rows(&value["episodes"]).count()
                    && seasons.insert(number, season).is_none(),
                "Ambiguous episode order."
            );
        }
        ensure!(!seasons.is_empty(), "Missing episode group.");
        details.seasons = seasons;
        Ok(())
    }
    pub fn episodes(&self, details: &mut Title) -> Result<()> {
        if !details.tv {
            return Ok(());
        }
        let id = details.id;
        match details.provider {
            "tmdb" => {
                ensure!(details.seasons.len() <= 500, "Too many seasons.");
                for (n, season) in &mut details.seasons {
                    let v = self.tmdb(&format!("tv/{id}/season/{n}"), &[])?;
                    ensure!(
                        v["episodes"].is_array()
                            && int(&v["season_number"]).is_none_or(|i| i == *n),
                        "Missing season details."
                    );
                    let mut fetched = tmdb_season(&v);
                    ensure!(
                        fetched.episodes.len() == rows(&v["episodes"]).count(),
                        "Incomplete or duplicate episode numbers."
                    );
                    fetched.poster = fetched.poster.or_else(|| season.poster.take());
                    fetched.title = fetched.title.or_else(|| season.title.take());
                    fetched.overview = fetched.overview.or_else(|| season.overview.take());
                    *season = fetched;
                }
            }
            "tvmaze" => {
                let seasons = self.maze(&format!("shows/{id}/seasons"), &[])?;
                let episodes = self.maze(&format!("shows/{id}/episodes"), &[("specials", "1")])?;
                ensure!(
                    seasons.is_array() && episodes.is_array(),
                    "Missing episode list."
                );
                details.seasons = maze_seasons(&seasons, &episodes);
            }
            _ => bail!("No episode list for this source."),
        }
        Ok(())
    }
}
