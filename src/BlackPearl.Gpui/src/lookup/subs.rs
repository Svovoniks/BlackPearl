use super::http::{Stop, client, hash, limited, redirect, retry_after};
use crate::{
    library::{Library, MediaItem, language, store},
    settings::{SubtitleAccount, track_languages},
};
use anyhow::{Result, bail, ensure};
use regex::Regex;
use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, SystemTime},
};
use url::Url;

pub(crate) fn languages() -> impl Iterator<Item = (&'static str, &'static str)> {
    track_languages().filter(|(code, _)| code.len() == 2)
}
pub(crate) fn preferred_languages(library: &Library) -> Result<Vec<String>> {
    let preferences = library.setting("subtitleLanguages")?.unwrap_or_default();
    let rules: serde_json::Value = serde_json::from_str(
        &library
            .setting("subtitleLanguageRules")?
            .unwrap_or_default(),
    )
    .unwrap_or_default();
    let codes =
        preferences
            .split([',', ';', ' '])
            .chain(rules.as_array().into_iter().flatten().flat_map(|rule| {
                rule["languages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str())
            }));
    let mut mine = Vec::new();
    for code in codes {
        if let Some(code) = crate::library::language(code)
            && code.len() == 2
            && !mine.iter().any(|v| v == code)
        {
            mine.push(code.to_owned());
        }
    }
    if mine.is_empty() {
        let fallback = std::env::var("LANG").unwrap_or_default();
        let code = fallback.split(['_', '-', '.']).next().unwrap_or("");
        mine.push(
            if languages().any(|(c, _)| c == code) {
                code
            } else {
                "en"
            }
            .into(),
        );
    }
    Ok(mine)
}

pub(crate) fn language_name(code: &str) -> String {
    match code {
        "pt-BR" => "Portuguese (Brazil)".into(),
        "pt-PT" => "Portuguese (Portugal)".into(),
        "zh-CN" => "Chinese (China)".into(),
        "zh-TW" => "Chinese (Taiwan)".into(),
        _ => track_languages()
            .find(|(c, _)| c.eq_ignore_ascii_case(code))
            .map_or_else(|| code.to_owned(), |(_, name)| name.to_owned()),
    }
}

fn file_stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = path.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    Some((meta.len(), meta.modified().ok()?))
}

#[derive(Clone)]
pub(crate) struct Search {
    pub path: PathBuf,
    pub default_query: String,
    stamp: Option<(u64, SystemTime)>,
    item_id: Option<String>,
    title: String,
    year: Option<i32>,
    episode: Option<(i32, i32)>,
    id: Option<(&'static str, u64)>,
}
type Params = BTreeMap<&'static str, String>;
impl Search {
    pub fn new(path: PathBuf, item: Option<&MediaItem>) -> Self {
        let episode =
            item.and_then(|i| Some((i.season.unwrap_or(1), i.series.as_ref().and(i.episode)?)));
        let title = item
            .map(|i| {
                if episode.is_some() {
                    i.series.as_ref().unwrap()
                } else {
                    i.provider_title.as_ref().unwrap_or(&i.title)
                }
            })
            .cloned()
            .unwrap_or_else(|| {
                path.file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            });
        let year = item.and_then(|i| i.year);
        let id = item.and_then(|i| {
            ["tmdb", "imdb"].into_iter().find_map(|provider| {
                let value = i.provider_id(provider)?.to_lowercase();
                let digits = if provider == "imdb" {
                    value.strip_prefix("tt").unwrap_or(&value)
                } else {
                    &value
                };
                if digits.len() > 10 || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let id = digits.parse::<u64>().ok()?;
                let key = match (episode.is_some(), provider) {
                    (true, "tmdb") => "parent_tmdb_id",
                    (true, _) => "parent_imdb_id",
                    (false, "tmdb") => "tmdb_id",
                    _ => "imdb_id",
                };
                (id > 0).then_some((key, id))
            })
        });
        let default_query = if let Some((s, e)) = episode {
            format!("{title} S{s:02}E{e:02}")
        } else if let Some(y) = year {
            format!("{title} ({y})")
        } else {
            title.clone()
        };
        Self {
            stamp: file_stamp(&path),
            item_id: item.map(|i| i.id.clone()),
            path,
            default_query,
            title,
            year,
            episode,
            id,
        }
    }
    pub fn check(&self) -> Result<()> {
        ensure!(
            self.stamp.is_some(),
            "This video's file is unavailable, so subtitles can't be saved beside it."
        );
        ensure!(
            self.stamp == file_stamp(&self.path),
            "The video changed. Open subtitle search again."
        );
        Ok(())
    }
    fn record_sidecar(&self, library: &Library, row: &Row) -> Result<()> {
        let Some(id) = &self.item_id else {
            return Ok(());
        };
        let mut db = library.connect()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(item) = store::raw_item(&tx, id)?
            && Path::new(&item.path) == self.path
        {
            self.check()?;
            let key = format!("sidecars:{id}");
            let current = store::setting(&tx, &key)?.unwrap_or_default();
            let code = language(&row.variant).unwrap_or("und");
            let mut list = current
                .split(';')
                .filter(|v| !v.is_empty())
                .collect::<Vec<_>>();
            if !list.contains(&code) {
                list.push(code);
                store::put(&tx, &key, &list.join(";"))?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn queries(&self, text: &str, languages: &[String]) -> Vec<Params> {
        static EPISODE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)(?:^|[^\pL\pN])(s([0-9]{1,3})\s*e([0-9]{1,4}))(?:$|[^\pL\pN])")
                .unwrap()
        });
        static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(([0-9]{4})\)$").unwrap());
        let mut common = Params::new();
        let mut codes = Vec::new();
        for lang in languages {
            match lang.as_str() {
                "pt" => codes.extend(["pt-br", "pt-pt"]),
                "zh" => codes.extend(["zh-cn", "zh-tw"]),
                "off" => {}
                _ => codes.push(lang),
            }
        }
        codes.sort_unstable();
        codes.dedup();
        if !codes.is_empty() {
            common.insert("languages", codes.join(","));
        }
        if let Some(hash) = movie_hash(&self.path) {
            common.insert("moviehash", hash);
        }
        let mut queries = Vec::new();
        let text = text.trim();
        let custom = !text.is_empty() && text != self.default_query;
        let mut query = if custom { text } else { &self.title }.to_owned();
        let mut episode = self.episode;
        if custom {
            episode = None;
            if let Some(c) = EPISODE.captures(&query) {
                episode = Some((c[2].parse().unwrap(), c[3].parse().unwrap()));
                query.replace_range(c.get(1).unwrap().range(), "");
            } else if let Some(c) = YEAR.captures(&query) {
                common.insert("year", c[1].into());
                query.truncate(c.get(0).unwrap().start());
            }
        }
        if let Some((s, e)) = episode {
            common.insert("type", "episode".into());
            common.insert("season_number", s.to_string());
            common.insert("episode_number", e.to_string());
        } else if !custom {
            common.insert("type", "movie".into());
        }
        if !custom && let Some((key, id)) = self.id {
            let mut identified = common.clone();
            identified.insert(key, id.to_string());
            queries.push(identified);
        }
        if !custom
            && episode.is_none()
            && let Some(y) = self.year
        {
            common.insert("year", y.to_string());
        }
        if !query.trim().is_empty() {
            common.insert("query", query.trim().to_lowercase());
        }
        queries.push(common);
        queries
    }
}

fn movie_hash(path: &Path) -> Option<String> {
    const SIZE: u64 = 65536;
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len < SIZE * 2 {
        return None;
    }
    let mut result = len;
    let mut chunk = vec![0; SIZE as usize];
    for offset in [0, len - SIZE] {
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut chunk).ok()?;
        for word in chunk.as_chunks::<8>().0 {
            result = result.wrapping_add(u64::from_le_bytes(*word));
        }
    }
    Some(format!("{result:016x}"))
}

#[derive(Clone)]
pub(crate) struct Row {
    pub variant: String,
    pub release: String,
    pub detail: String,
    pub matches: bool,
    id: u64,
    forced: bool,
    sdh: bool,
    trusted: bool,
    machine: bool,
    downloads: u64,
}
fn parse(entry: &Value) -> Option<Row> {
    let a = &entry["attributes"];
    let [file] = a["files"].as_array()?.as_slice() else {
        return None;
    };
    let id = file["file_id"]
        .as_u64()
        .or_else(|| file["file_id"].as_str()?.parse().ok())
        .filter(|i| *i > 0)?;
    let variant = a["language"].as_str()?.to_ascii_lowercase();
    let (code, region) = variant
        .split_once('-')
        .map_or((variant.as_str(), None), |(lang, region)| {
            (lang, Some(region))
        });
    if language(code).is_none()
        || code.len() != 2
        || !code.bytes().all(|b| b.is_ascii_lowercase())
        || region.is_some_and(|r| r.len() != 2 || !r.bytes().all(|b| b.is_ascii_lowercase()))
    {
        return None;
    }
    let variant = region.map_or_else(
        || code.to_owned(),
        |r| format!("{code}-{}", r.to_uppercase()),
    );
    let matches = a["moviehash_match"] == true;
    let forced = a["foreign_parts_only"] == true;
    let sdh = a["hearing_impaired"] == true;
    let machine = a["machine_translated"] == true || a["ai_translated"] == true;
    let trusted = a["from_trusted"] == true;
    let downloads = a["download_count"].as_u64().unwrap_or_default();
    let f = &a["feature_details"];
    let release = [&a["release"], &file["file_name"]]
        .into_iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if let (Some(show), Some(s), Some(e)) = (
                f["parent_title"].as_str(),
                f["season_number"].as_u64(),
                f["episode_number"].as_u64(),
            ) {
                format!("{show} S{s:02}E{e:02}")
            } else {
                let title = f["title"].as_str().unwrap_or("Untitled");
                f["year"]
                    .as_u64()
                    .map_or_else(|| title.to_owned(), |year| format!("{title} ({year})"))
            }
        });
    let mut notes = Vec::new();
    for (flag, label) in [
        (matches, "Made for this file"),
        (forced, "Foreign parts only"),
        (sdh, "For the hard of hearing"),
        (machine, "Machine translated"),
        (trusted, "Trusted uploader"),
    ] {
        if flag {
            notes.push(label.to_owned())
        }
    }
    notes.push(format!(
        "{downloads} download{}",
        if downloads == 1 { "" } else { "s" }
    ));
    if let Some(rate) = a["fps"].as_f64().filter(|r| *r > 0.) {
        notes.push(format!("{rate} fps"));
    }
    if let Some(year) = a["upload_date"]
        .as_str()
        .and_then(|s| s.get(..4))
        .filter(|y| y.parse::<u32>().is_ok())
    {
        notes.push(year.into());
    }
    Some(Row {
        variant,
        release,
        detail: notes.join(" · "),
        matches,
        id,
        forced,
        sdh,
        machine,
        trusted,
        downloads,
    })
}

fn rank(rows: &mut Vec<Row>, languages: &[String], video: &Path) {
    fn words(s: &str) -> HashSet<String> {
        s.split(|ch: char| !ch.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect()
    }
    let name = words(&video.file_stem().unwrap_or_default().to_string_lossy());
    let mut seen = HashSet::new();
    rows.retain(|r| seen.insert(r.id));
    rows.sort_by_cached_key(|r| {
        let lang = languages
            .iter()
            .position(|l| l == &r.variant[..2])
            .unwrap_or(usize::MAX);
        let release = words(&r.release);
        let score = (release.intersection(&name).count() as f64 * 10.
            / release.union(&name).count().max(1) as f64)
            .round_ties_even() as usize;
        (
            lang,
            !r.matches,
            r.machine,
            r.forced,
            Reverse(score),
            !r.trusted,
            Reverse(r.downloads),
        )
    })
}

// Scoped to this lookup entity. Credentials stay in the OS keychain and a
// changed account cannot reuse the previous account's token.
#[derive(Default, Clone)]
pub(crate) struct Session(Arc<Mutex<Option<Login>>>);
struct Login {
    account: String,
    host: String,
    token: String,
}
impl Session {
    fn restore(&self, service: &mut Service) {
        if let Ok(login) = self.0.lock()
            && let Some(l) = login.as_ref()
            && l.account == service.account_id()
        {
            service.token = Some(l.token.clone());
            service.host = l.host.clone();
        }
    }
    fn remember(&self, service: &Service) {
        if let Ok(mut login) = self.0.lock() {
            *login = service.token.clone().map(|token| Login {
                account: service.account_id(),
                host: service.host.clone(),
                token,
            });
        }
    }
}
struct Service {
    http: Client,
    account: SubtitleAccount,
    host: String,
    token: Option<String>,
    stop: Stop,
}

const DEFAULT_HOST: &str = "api.opensubtitles.com";
fn account_host(host: &str) -> bool {
    (host == "opensubtitles.com" || host.ends_with(".opensubtitles.com"))
        && host.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}
impl Service {
    fn new(mut account: SubtitleAccount, stop: Stop) -> Result<Self> {
        let personal = std::mem::take(&mut account.key);
        account.key=[personal.as_str(),crate::bundled_subtitles().unwrap_or("")].into_iter().map(|s|s.trim().trim_matches('\u{feff}').trim()).find(|s|!s.is_empty() && s.len()<=128 && s.bytes().all(|b|b.is_ascii_alphanumeric() || b"_-".contains(&b))).ok_or_else(||anyhow::anyhow!("This build has no OpenSubtitles key. Add your own in Settings › Playback › Online subtitles."))?.into();
        Ok(Self {
            http: client(true)?,
            account,
            host: DEFAULT_HOST.into(),
            token: None,
            stop,
        })
    }

    fn account_id(&self) -> String {
        hash(&json!([self.account.key, self.account.user, self.account.password]).to_string())
    }
    fn request(&mut self, endpoint: &str, query: &Params, body: Option<Value>) -> Result<Value> {
        for attempt in 0..2 {
            self.stop.check()?;
            let url = format!("https://{}/api/v1/{endpoint}", self.host);
            let mut request = if let Some(json) = &body {
                self.http.post(url).json(json)
            } else {
                self.http.get(url).query(query)
            };
            request = request
                .header("Api-Key", &self.account.key)
                .header("Accept", "application/json");
            if let Some(token) = &self.token {
                request = request.bearer_auth(token)
            }
            let response = request.send().map_err(|_| {
                anyhow::anyhow!(
                    "OpenSubtitles.com could not be reached. Check your connection and try again."
                )
            })?;
            let status = response.status().as_u16();
            if status == 429
                && attempt == 0
                && let seconds = retry_after(&response).unwrap_or(1)
                && seconds <= 5
            {
                self.stop.wait(Duration::from_secs(seconds))?;
                continue;
            }
            let bytes = limited(response, 10 << 20)?;
            let result = serde_json::from_slice::<Value>(&bytes);
            match status {
                200..=299 => {
                    return result.map_err(|_| {
                        anyhow::anyhow!("OpenSubtitles sent an unreadable answer. Try again later.")
                    });
                }
                401 if endpoint == "login" => {
                    bail!("OpenSubtitles didn't accept that username and password.")
                }
                401 if self.token.is_some() && attempt == 0 => {
                    self.sign_in()?;
                    continue;
                }
                401 | 403 => bail!("OpenSubtitles didn't accept BlackPearl's key."),
                406 => {
                    let reset = result
                        .ok()
                        .and_then(|v| {
                            v["reset_time"]
                                .as_str()
                                .map(|s| format!("They renew in {s}."))
                        })
                        .unwrap_or_else(|| {
                            "Sign in to an OpenSubtitles.com account in Settings for more.".into()
                        });
                    bail!("You've used today's OpenSubtitles downloads. {reset}")
                }
                429 => bail!("OpenSubtitles is busy. Wait a moment and try again."),
                _ => bail!("OpenSubtitles couldn't answer ({status}). Try again later."),
            }
        }
        bail!("OpenSubtitles could not complete the request.")
    }
    fn sign_in(&mut self) -> Result<()> {
        self.host = DEFAULT_HOST.into();
        self.token = None;
        if self.account.user.is_empty() || self.account.password.is_empty() {
            return Ok(());
        }
        let result = self.request(
            "login",
            &Params::new(),
            Some(json!({"username":self.account.user.trim(),"password":self.account.password})),
        )?;
        self.token = Some(
            result["token"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!("OpenSubtitles didn't sign you in. Try again later.")
                })?
                .into(),
        );
        if let Some(host) = result["base_url"]
            .as_str()
            .map(str::to_ascii_lowercase)
            .filter(|h| account_host(h))
        {
            self.host = host;
        }
        Ok(())
    }
    fn file(&self, mut url: Url) -> Result<Vec<u8>> {
        for _ in 0..=5 {
            self.stop.check()?;
            ensure!(
                url.scheme() == "https"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.port().is_none(),
                "Unsupported subtitle download link."
            );
            let response = self
                .http
                .get(url.clone())
                .send()
                .map_err(|_| anyhow::anyhow!("The download was interrupted. Try again."))?;
            if response.status().is_redirection() {
                url = redirect(&url, &response)?;
                continue;
            }
            ensure!(
                response.status().is_success(),
                "OpenSubtitles couldn't send this file."
            );
            let data = limited(response, 16 << 20)?;
            let prefix = String::from_utf8_lossy(&data[..data.len().min(512)])
                .trim_start()
                .to_lowercase();
            ensure!(
                !data.is_empty()
                    && !prefix.starts_with("<!doctype html")
                    && !prefix.starts_with("<html"),
                "OpenSubtitles returned an invalid file."
            );
            return Ok(data);
        }
        bail!("Too many redirects.")
    }
}

pub(crate) fn search(
    session: &Session,
    account: SubtitleAccount,
    search: &Search,
    text: &str,
    languages: &[String],
    stop: Stop,
) -> Result<Vec<Row>> {
    search.check()?;
    let mut service = Service::new(account, stop)?;
    session.restore(&mut service);
    let mut rows = Vec::new();
    for query in search.queries(text, languages) {
        let result = service.request("subtitles", &query, None)?;
        let data = result["data"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("OpenSubtitles sent an unreadable answer."))?;
        rows.extend(data.iter().filter_map(parse));
        if !rows.is_empty() {
            break;
        }
    }
    service.stop.check()?;
    session.remember(&service);
    rank(&mut rows, languages, &search.path);
    Ok(rows)
}

pub(crate) fn download(
    session: &Session,
    account: SubtitleAccount,
    row: &Row,
    search: &Search,
    library: &Library,
    stop: Stop,
    can_save: impl Fn() -> bool,
) -> Result<(PathBuf, String)> {
    search.check()?;
    let path = &search.path;
    let mut service = Service::new(account, stop)?;
    session.restore(&mut service);
    if service.token.is_none() {
        service.sign_in()?;
    }
    let result = service.request("download", &Params::new(), Some(json!({"file_id":row.id})))?;
    service.stop.check()?;
    session.remember(&service);
    let link = result["link"]
        .as_str()
        .and_then(|s| Url::parse(s).ok())
        .ok_or_else(|| anyhow::anyhow!("OpenSubtitles didn't offer this file. Try another one."))?;
    let data = service.file(link)?;
    service.stop.check()?;
    let name = result["file_name"].as_str().unwrap_or_default();
    search.check()?;
    ensure!(can_save(), "This TV no longer has permission.");
    let (saved, beside) = save(path, row, name, &data, &library.root, &service.stop)?;
    let mut status = if beside {
        format!(
            "Saved as {} beside the video.",
            saved.file_name().unwrap_or_default().to_string_lossy()
        )
    } else {
        "The video folder was read-only. Subtitles saved in BlackPearl.".to_owned()
    };
    if beside && search.record_sidecar(library, row).is_err() {
        status.push_str(" Rescan to update the language list.");
    }
    if let Some(left) = result["remaining"].as_u64() {
        status += &format!(
            " {left} OpenSubtitles download{} left today.",
            if left == 1 { "" } else { "s" }
        );
    }
    Ok((saved, status))
}

pub(crate) fn fallback_dir(root: &Path, absolute_video: &Path) -> PathBuf {
    root.join("subtitles/online")
        .join(hash(&absolute_video.to_string_lossy().to_uppercase()))
}

fn save(
    path: &Path,
    row: &Row,
    name: &str,
    data: &[u8],
    root: &Path,
    stop: &Stop,
) -> Result<(PathBuf, bool)> {
    stop.check()?;
    let extension = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ext = match extension.as_str() {
        "srt" | "ass" | "ssa" | "vtt" | "sub" | "smi" | "txt" | "sbv" | "ttml" | "mpl" | "scc" => {
            extension.as_str()
        }
        _ => "srt",
    };
    let stem = path
        .file_stem()
        .ok_or_else(|| anyhow::anyhow!("Missing video file name."))?
        .to_string_lossy();
    let prefix = format!("{stem}.{}", row.variant);
    let suffix = if row.forced {
        ".forced"
    } else if row.sdh {
        ".sdh"
    } else {
        ""
    };
    let write = |dir: &Path| -> Result<PathBuf> {
        for entry in fs::read_dir(dir)?.flatten() {
            stop.check()?;
            let file = entry.path();
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(&format!("{prefix}."))
                && entry.file_type().is_ok_and(|t| t.is_file())
                && entry.metadata().is_ok_and(|m| m.len() == data.len() as u64)
                && let Some(bytes) = File::open(&file)
                    .ok()
                    .and_then(|f| limited(f, data.len() as u64).ok())
                && bytes == data
            {
                return Ok(file);
            }
        }
        // Keep the temporary side of the rename out of the media scan too.
        let mut temp = tempfile::Builder::new().suffix(".tmp").tempfile_in(dir)?;
        temp.write_all(data)?;
        for number in 1..=10000 {
            let count = if number == 1 {
                String::new()
            } else {
                format!(".{number}")
            };
            let target = dir.join(format!("{prefix}{suffix}{count}.{ext}"));
            stop.check()?;
            match temp.persist_noclobber(&target) {
                Ok(_) => return Ok(target),
                Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => {
                    temp = err.file
                }
                Err(err) => return Err(err.error.into()),
            }
        }
        bail!("No free subtitle filename.")
    };
    let full = std::path::absolute(path)?;
    if let Some(dir) = full.parent()
        && let Ok(file) = write(dir)
    {
        return Ok((file, true));
    }
    stop.check()?;
    let fallback = fallback_dir(root, &full);
    fs::create_dir_all(&fallback)?;
    Ok((write(&fallback)?, false))
}

#[cfg(test)]
pub(crate) fn sample_row() -> Row {
    parse(&sample(12001, "pt-br", true)).unwrap()
}

#[cfg(test)]
fn sample(id: u64, lang: &str, matched: bool) -> Value {
    json!({"attributes":{"language":lang,"moviehash_match":matched,"files":[{"file_id":id}],"release":"Film.2025.HD"}})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_hash_identity_and_custom_queries() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("test.mp4");
        let mut data = vec![0u8; 131072];
        data[0] = 5;
        data[65536] = 4;
        fs::write(&path, data).unwrap();
        assert_eq!(movie_hash(&path).as_deref(), Some("0000000000020009"));
        let item = MediaItem {
            series: Some("An Example".into()),
            season: Some(2),
            episode: Some(7),
            metadata_provider: Some("tmdb".into()),
            metadata_id: Some(81),
            ..Default::default()
        };
        let s = Search::new(path, Some(&item));
        let params = s.queries(&s.default_query, &["zh".into(), "pt".into(), "off".into()]);
        assert_eq!(params[0]["parent_tmdb_id"], "81");
        assert_eq!(params[0]["languages"], "pt-br,pt-pt,zh-cn,zh-tw");
        assert_eq!(params[1]["query"], "an example");
        let custom = s.queries("Other S03E08", &[]);
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0]["episode_number"], "8");
        assert_eq!(custom[0]["query"], "other");
        assert_eq!(s.queries("Other (2001)", &[])[0]["year"], "2001");
    }
    #[test]
    fn ranks_and_deduplicates_files() {
        let mut rows = [
            sample(1, "fr", true),
            sample(2, "en", false),
            sample(3, "en", true),
            sample(2, "en", true),
            sample(4, "../../en", false),
        ]
        .iter()
        .filter_map(parse)
        .collect();
        rank(
            &mut rows,
            &["en".into(), "fr".into()],
            Path::new("Film.2025.HD.mp4"),
        );
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), [3, 2, 1]);
        assert!(!account_host("vip.opensubtitles.com.example"));
        assert!(!account_host("attacker@vip.opensubtitles.com"));
        assert!(account_host("vip.opensubtitles.com"));
    }
    #[test]
    fn no_overwrites_duplicate_subtitles_or_unsafe_names() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("Film.mp4");
        let mut row = parse(&sample(1, "pt-br", true)).unwrap();
        row.sdh = true;
        let first = save(
            &video,
            &row,
            "../../other.exe",
            b"subtitle",
            dir.path(),
            &Stop::default(),
        )
        .unwrap();
        assert!(first.1);
        assert_eq!(first.0.file_name().unwrap(), "Film.pt-BR.sdh.srt");
        assert_eq!(
            first,
            save(
                &video,
                &row,
                "sub.srt",
                b"subtitle",
                dir.path(),
                &Stop::default()
            )
            .unwrap()
        );
        let next = save(
            &video,
            &row,
            "sub.srt",
            b"new",
            dir.path(),
            &Stop::default(),
        )
        .unwrap();
        assert_eq!(next.0.file_name().unwrap(), "Film.pt-BR.sdh.2.srt");
        assert_eq!(fs::read(first.0).unwrap(), b"subtitle");
        let fallback = save(
            &dir.path().join("absent/Film.mp4"),
            &row,
            "x.ass",
            b"other",
            dir.path(),
            &Stop::default(),
        )
        .unwrap();
        assert!(!fallback.1 && fallback.0.starts_with(dir.path().join("subtitles/online")));
    }

    #[test]
    fn only_language_entries_and_single_files_are_offered() {
        let codes = languages().map(|(code, _)| code).collect::<Vec<_>>();
        assert_eq!(codes.len(), codes.iter().collect::<HashSet<_>>().len());
        assert!(codes.contains(&"en") && codes.contains(&"ru"));
        assert!(
            codes
                .iter()
                .all(|s| s.bytes().all(|b| b.is_ascii_lowercase()))
        );
        assert_eq!(language_name("pt-BR"), "Portuguese (Brazil)");
        let mut v = sample(1, "en", false);
        v["attributes"]["files"] = json!([{"file_id":1},{"file_id":2}]);
        assert!(parse(&v).is_none());
        assert!(parse(&sample(1, "xx", true)).is_none());
    }
    #[test]
    fn late_or_cancelled_save_cannot_change_a_different_video() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let library = Library::open(dir.path())?;
        let video = dir.path().join("Film.mp4");
        fs::write(&video, b"video")?;
        let item = MediaItem {
            id: "movie".into(),
            path: video.display().to_string(),
            title: "Film".into(),
            ..Default::default()
        };
        library.save(&item)?;
        library.set_setting("sidecars:movie", "en")?;
        let search = Search::new(video.clone(), Some(&item));
        let row = parse(&sample(1, "pt-br", true)).unwrap();
        search.check()?;
        search.record_sidecar(&library, &row)?;
        search.record_sidecar(&library, &row)?;
        assert_eq!(library.setting("sidecars:movie")?.as_deref(), Some("en;pt"));
        assert!(library.all()?[0].subtitle_languages.contains(&"pt".into()));
        let stop = Stop::default();
        stop.cancel();
        assert!(save(&video, &row, "test.srt", b"text", dir.path(), &stop).is_err());
        assert!(!dir.path().join("Film.pt-BR.srt").exists());
        fs::write(&video, b"new contents")?;
        assert!(search.check().is_err());
        fs::remove_file(&video)?;
        assert!(Search::new(video, None).check().is_err());
        Ok(())
    }
    #[test]
    fn subtitle_token_is_scoped_to_the_configured_account() -> Result<()> {
        let session = Session::default();
        let mut account = SubtitleAccount {
            key: "fixture".into(),
            user: "reader".into(),
            password: "fixture".into(),
        };
        let mut initial = Service::new(account.clone(), Stop::default())?;
        initial.token = Some("short-lived".to_owned());
        initial.host = "vip.opensubtitles.com".into();
        session.remember(&initial);
        let mut again = Service::new(account.clone(), Stop::default())?;
        session.restore(&mut again);
        assert_eq!(again.token, initial.token);
        assert_eq!(again.host, initial.host);
        account.user = "different".into();
        let mut other = Service::new(account, Stop::default())?;
        session.restore(&mut other);
        assert!(other.token.is_none());
        assert_eq!(other.host, DEFAULT_HOST);
        Ok(())
    }
}
