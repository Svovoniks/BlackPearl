//! All I/O runs on background workers. No request headers are shared between
//! API and file requests, including when the API offers a download redirect.
use anyhow::{Result, bail, ensure};
use reqwest::{
    blocking::{Client, Response},
    redirect::Policy,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;
use url::Url;

#[derive(Clone, Default)]
pub(crate) struct Stop(Arc<AtomicBool>);
impl Stop {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn stopped(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
    pub fn check(&self) -> Result<()> {
        ensure!(!self.stopped(), "Cancelled");
        Ok(())
    }
    pub fn wait(&self, duration: Duration) -> Result<()> {
        let until = Instant::now() + duration;
        while Instant::now() < until {
            self.check()?;
            std::thread::sleep(
                until
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(80)),
            );
        }
        self.check()
    }
}

pub(super) fn client(subtitles: bool) -> Result<Client> {
    let agent = if subtitles {
        concat!("BlackPearl v", env!("CARGO_PKG_VERSION"))
    } else {
        concat!(
            "BlackPearl/",
            env!("CARGO_PKG_VERSION"),
            " (+https://github.com/Svovoniks/BlackPearl; metadata)"
        )
    };
    Ok(Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .user_agent(agent)
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(if subtitles { 30 } else { 20 }))
        .build()?)
}

pub(super) fn hash(input: &str) -> String {
    format!("{:X}", Sha256::digest(input.as_bytes()))[..32].to_owned()
}

fn https(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
}
pub(super) fn artwork_host(url: &Url) -> bool {
    https(url)
        && url.host_str().is_some_and(|h| {
            matches!(h, "image.tmdb.org" | "upload.wikimedia.org") || h.ends_with(".tvmaze.com")
        })
}
pub(super) fn limited(mut response: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    response
        .by_ref()
        .take(limit + 1)
        .read_to_end(&mut data)
        .map_err(|_| anyhow::anyhow!("The download was interrupted."))?;
    ensure!(data.len() as u64 <= limit, "The download is too large.");
    Ok(data)
}
pub(super) fn retry_after(response: &Response) -> Option<u64> {
    response
        .headers()
        .get("Retry-After")?
        .to_str()
        .ok()?
        .parse()
        .ok()
}
pub(super) fn redirect(source: &Url, response: &Response) -> Result<Url> {
    let target = response
        .headers()
        .get("Location")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| source.join(s).ok());
    target
        .filter(https)
        .ok_or_else(|| anyhow::anyhow!("Unsupported download redirect."))
}

struct Gate {
    next: Mutex<Option<Instant>>,
    millis: u64,
}
impl Gate {
    const fn new(millis: u64) -> Self {
        Self {
            next: Mutex::new(None),
            millis,
        }
    }
    fn enter(&self, stop: &Stop) -> Result<()> {
        loop {
            let wait = {
                let mut next = self.next.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                if let Some(at) = *next
                    && now < at
                {
                    at - now
                } else {
                    *next = Some(now + Duration::from_millis(self.millis));
                    return Ok(());
                }
            };
            stop.wait(wait)?;
        }
    }
    fn backoff(&self, seconds: u64) {
        let mut next = self.next.lock().unwrap_or_else(|e| e.into_inner());
        let until = Instant::now() + Duration::from_secs(seconds.min(3600));
        if next.is_none_or(|n| n < until) {
            *next = Some(until)
        }
    }
}
static TMDB: Gate = Gate::new(100);
static TVMAZE: Gate = Gate::new(550);
static WIKI: Gate = Gate::new(350);

fn normalize_key(value: &str) -> Option<&str> {
    let mut s = value.trim().trim_matches('\u{feff}').trim();
    if s.get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("bearer "))
    {
        s = s[7..].trim();
    }
    (!s.is_empty()
        && !s.eq_ignore_ascii_case("bearer")
        && s.len() <= 8192
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
    .then_some(s)
}

pub(crate) struct Network {
    pub root: PathBuf,
    pub stop: Stop,
    http: Client,
    key: Option<String>,
    fresh: bool,
    scope: String,
    #[cfg(test)]
    fixtures: Option<std::collections::HashMap<String, Value>>,
}

impl Network {
    pub fn new(root: PathBuf, stop: Stop, key: String, fresh: bool, scope: String) -> Result<Self> {
        let key = if key.trim().is_empty() {
            normalize_key(option_env!("BLACKPEARL_TMDB_API_KEY").unwrap_or(""))
        } else {
            Some(normalize_key(&key).ok_or_else(|| anyhow::anyhow!("Check the saved TMDB key."))?)
        }
        .map(str::to_owned);
        Ok(Self {
            root,
            stop,
            key,
            http: client(false)?,
            fresh,
            scope,
            #[cfg(test)]
            fixtures: None,
        })
    }
    #[cfg(test)]
    pub fn offline(
        &mut self,
        has_key: bool,
        fixtures: impl IntoIterator<Item = (&'static str, Value)>,
    ) {
        self.key = has_key.then(|| "fixture".into());
        self.fixtures = Some(
            fixtures
                .into_iter()
                .map(|(path, value)| (path.to_owned(), value))
                .collect(),
        );
    }
    pub fn has_tmdb(&self) -> bool {
        self.key.is_some()
    }
    pub fn retry_scope(&self) -> String {
        hash(&format!(
            "{}|{}",
            self.scope,
            self.key.as_deref().unwrap_or_default()
        ))
    }
    fn fetch(&self, mut url: Url, art: bool) -> Result<Vec<u8>> {
        #[cfg(test)]
        if let Some(fixtures) = &self.fixtures {
            let value = fixtures
                .get(url.path())
                .ok_or_else(|| anyhow::anyhow!("No offline response for this path."))?;
            return Ok(serde_json::to_vec(value)?);
        }
        let origin = url.origin();
        let mut hops = 0;
        let mut attempts = 0;
        loop {
            self.stop.check()?;
            ensure!(https(&url), "Unsupported metadata URL.");
            let mut request = self.http.get(url.clone());
            let gate = if art {
                ensure!(artwork_host(&url), "Unsupported artwork host.");
                None
            } else {
                ensure!(url.origin() == origin, "Unsupported provider redirect.");
                Some(match url.host_str() {
                    Some("api.themoviedb.org") => {
                        let key = self
                            .key
                            .as_ref()
                            .ok_or_else(|| anyhow::anyhow!("TMDB needs a saved key."))?;
                        request = if key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()) {
                            request.query(&[("api_key", key)])
                        } else {
                            request.bearer_auth(key)
                        };
                        &TMDB
                    }
                    Some("api.tvmaze.com") => &TVMAZE,
                    Some("en.wikipedia.org" | "ru.wikipedia.org") => &WIKI,
                    _ => bail!("Unsupported metadata provider."),
                })
            };
            if let Some(gate) = gate {
                gate.enter(&self.stop)?
            }
            self.stop.check()?;
            let response = request.send().map_err(|error| {
                if error.is_timeout() {
                    anyhow::anyhow!("The provider took too long to answer.")
                } else {
                    anyhow::anyhow!("Could not reach the provider.")
                }
            })?;
            let status = response.status();
            if status.is_redirection() {
                ensure!(hops < 5, "Too many redirects.");
                hops += 1;
                url = redirect(&url, &response)?;
                continue;
            }
            if status.as_u16() == 429 || status.is_server_error() {
                let delay = retry_after(&response).unwrap_or(1 + attempts);
                if status.as_u16() == 429
                    && let Some(gate) = gate
                {
                    gate.backoff(delay);
                }
                if attempts < 2 && delay <= 10 {
                    attempts += 1;
                    self.stop.wait(Duration::from_secs(delay))?;
                    continue;
                }
            }
            ensure!(status.is_success(), "Provider returned {status}.");
            return limited(response, if art { 20 << 20 } else { 10 << 20 });
        }
    }

    pub fn json(&self, url: Url) -> Result<Value> {
        self.stop.check()?;
        let aliases = url.path().ends_with("/akas") || url.path().ends_with("/alternative_titles");
        let name = hash(&format!(
            "{}|{}|{}",
            url,
            self.scope,
            self.key.as_deref().unwrap_or_default()
        ));
        let cache = self
            .root
            .join("metadata-http-cache")
            .join(format!("gpui-{name}.json"));
        if !self.fresh
            && recent(&cache, if aliases { 7 * 86400 } else { 3600 })
            && let Ok(file) = fs::File::open(&cache)
            && let Ok(data) = limited(file, 10 << 20)
            && let Ok(json) = serde_json::from_slice::<Value>(&data)
            && cacheable(&json)
        {
            return Ok(json);
        }
        let data = self.fetch(url, false)?;
        let json: Value = serde_json::from_slice(&data)
            .map_err(|_| anyhow::anyhow!("Unreadable provider response."))?;
        ensure!(
            json.get("error").is_none() && json["success"] != false,
            "Provider reported an error."
        );
        if cacheable(&json) {
            let _ = atomic(&cache, &data);
        }
        Ok(json)
    }

    pub fn artwork(&self, source: &str, replace: bool) -> Result<PathBuf> {
        self.stop.check()?;
        let url = Url::parse(source)?;
        ensure!(artwork_host(&url), "Unsupported artwork host.");
        let dir = self.root.join("posters");
        let key = hash(source);
        // A content digest in the path invalidates the UI's decoded image
        // when replacing an image that kept the same URL.
        let index = dir.join(format!("gpui-{key}.ref"));
        if !replace
            && recent(&index, 175 * 86400)
            && let Ok(name) = fs::read_to_string(&index)
            && name.len() == 36
            && name.as_bytes()[..32].iter().all(u8::is_ascii_hexdigit)
            && (name.ends_with(".jpg") || name.ends_with(".png"))
        {
            let path = dir.join(format!("gpui-{name}"));
            if recent(&path, 175 * 86400) {
                return Ok(path);
            }
        }
        let data = self.fetch(url, true)?;
        self.stop.check()?;
        let (data, ext) = check_image(data)?;
        let name = format!("{}.{ext}", &format!("{:X}", Sha256::digest(&data))[..32]);
        let path = dir.join(format!("gpui-{name}"));
        atomic(&path, &data)?;
        let _ = atomic(&index, name.as_bytes());
        Ok(path)
    }
}

fn cacheable(value: &Value) -> bool {
    match value {
        Value::Array(rows) => !rows.is_empty(),
        Value::Object(obj) => {
            !obj.is_empty()
                && !obj.contains_key("error")
                && !obj.contains_key("errors")
                && value["success"] != false
                && !value["results"].as_array().is_some_and(Vec::is_empty)
                && !value["query"]["pages"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
                && value
                    .get("batchcomplete")
                    .is_none_or(|_| value["query"]["pages"].is_array())
        }
        _ => false,
    }
}
fn recent(path: &Path, secs: u64) -> bool {
    path.metadata().is_ok_and(|m| {
        m.is_file()
            && m.len() > 0
            && m.modified()
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|d| d.as_secs() < secs)
    })
}
fn atomic(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(data)?;
    file.persist(path)?;
    Ok(())
}
fn check_image(data: Vec<u8>) -> Result<(Vec<u8>, &'static str)> {
    use image::{ImageFormat::*, ImageReader};
    let format = image::guess_format(&data)?;
    ensure!(
        matches!(format, Jpeg | Png | WebP),
        "Unsupported artwork format."
    );
    let (w, h) = ImageReader::with_format(Cursor::new(&data), format).into_dimensions()?;
    ensure!(
        w > 0 && h > 0 && w <= 8192 && h <= 8192 && w * h <= 32_000_000,
        "Artwork dimensions are too large."
    );
    let mut reader = ImageReader::with_format(Cursor::new(&data), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(192 << 20);
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    reader.limits(limits);
    let decoded = reader.decode()?;
    if format == WebP {
        let mut png = Cursor::new(Vec::new());
        decoded.write_to(&mut png, Png)?;
        Ok((png.into_inner(), "png"))
    } else {
        Ok((data, if format == Jpeg { "jpg" } else { "png" }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_every_artwork_destination() {
        for host in [
            "https://image.tmdb.org/a",
            "https://static.tvmaze.com/a",
            "https://upload.wikimedia.org/a",
        ] {
            assert!(artwork_host(&Url::parse(host).unwrap()));
        }
        for host in [
            "http://image.tmdb.org/a",
            "https://static.tvmaze.com.example/a",
            "https://other@upload.wikimedia.org/a",
            "https://localhost/a",
        ] {
            assert!(!artwork_host(&Url::parse(host).unwrap()));
        }
        assert!(limited(&[1, 2, 3][..], 2).is_err());
        assert!(!cacheable(&serde_json::json!({"results":[]})));
    }
    #[test]
    fn verifies_pixels_converts_webp_and_rejects_oversized_images() {
        for width in [32, 8193] {
            let mut data = Cursor::new(Vec::new());
            image::DynamicImage::new_rgb8(width, 1)
                .write_to(&mut data, image::ImageFormat::WebP)
                .unwrap();
            let result = check_image(data.into_inner());
            if width == 32 {
                assert!(result.unwrap().0.starts_with(b"\x89PNG"))
            } else {
                assert!(result.is_err())
            }
        }
        assert!(check_image(b"\x89PNG\r\n\x1a\n".to_vec()).is_err());
    }
}
