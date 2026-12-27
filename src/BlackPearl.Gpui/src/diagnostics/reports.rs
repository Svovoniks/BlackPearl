//! Consent applies to all processes and to previously queued events. Build
//! reports from known fields only, never from arbitrary error text or log files.
use super::*;
use reqwest::blocking::{Body, Client};
use std::{collections::VecDeque, io::Read, sync::Mutex};
use uuid::Uuid;

const CACHE: &str = "crash-reports-cache/gpui";
const MAX_REPORT: usize = 256 * 1024;
const MAX_WAITING: usize = 30;
const OFF: &str = "crash-reports-off";
const NO_LOG: &str = "crash-reports-log-off";
const NAMES: &str = "crash-reports-file-names";

#[derive(Default, Clone, Copy)]
pub struct Policy {
    pub enabled: bool,
    pub trail: bool,
    pub names: bool,
}

pub enum Preference {
    Reports,
    Log,
    FileNames,
}

impl Policy {
    pub fn read(root: &Path) -> Self {
        Self {
            enabled: matches!(root.join(OFF).try_exists(), Ok(false)),
            trail: matches!(root.join(NO_LOG).try_exists(), Ok(false)),
            names: root.join(NAMES).is_file(),
        }
    }
    pub fn change(root: &Path, preference: Preference, checked: bool) -> io::Result<Self> {
        let (name, create) = match preference {
            Preference::Reports => (OFF, !checked),
            Preference::Log => (NO_LOG, !checked),
            Preference::FileNames => (NAMES, checked),
        };
        let marker = root.join(name);
        if create {
            fs::create_dir_all(root)?;
            fs::write(marker, b"BlackPearl diagnostics preference\n")?;
        } else if let Err(error) = fs::remove_file(marker)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
        let policy = Self::read(root);
        if !checked {
            for path in waiting(root) {
                if !policy.permits(&path) {
                    let _ = fs::remove_file(path);
                }
            }
            if name == NAMES || name == OFF {
                let _ = fs::remove_file(root.join(CACHE).join("reported"));
            }
            if name == NO_LOG || name == OFF {
                clear_trail();
            }
        }
        Ok(policy)
    }
    fn permits(self, path: &Path) -> bool {
        // The flags are present even if access to the envelope fails.
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        self.enabled
            && (self.trail || !name.contains(".trail."))
            && (self.names || !name.contains(".names."))
    }
}

struct Source {
    endpoint: url::Url,
    key: String,
    environment: String,
}
impl Source {
    fn configured() -> Option<Self> {
        let value = crate::profile::setting("SENTRY_DSN")
            .and_then(|v| v.into_string().ok())
            .filter(|v| !v.trim().is_empty());
        if let Some(value) = value {
            return Self::parse(value.trim(), "development");
        }
        if cfg!(debug_assertions) || std::env::var_os("BLACKPEARL_DEV_LAUNCH").is_some() {
            return None;
        }
        Self::parse(
            option_env!("BLACKPEARL_DESKTOP_SENTRY_DSN")?.trim(),
            "production",
        )
    }
    fn parse(dsn: &str, environment: &'static str) -> Option<Self> {
        let mut endpoint = url::Url::parse(dsn).ok()?;
        let local = matches!(endpoint.host(),Some(url::Host::Ipv4(ip)) if ip.is_loopback())
            || matches!(endpoint.host(),Some(url::Host::Ipv6(ip)) if ip.is_loopback());
        if !(endpoint.scheme() == "https"
            || (environment == "development" && local && endpoint.scheme() == "http"))
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return None;
        }
        let key = endpoint.username().to_owned();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        endpoint.set_username("").ok()?;
        let (prefix, id) = endpoint.path().trim_end_matches('/').rsplit_once('/')?;
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        endpoint.set_path(&format!("{prefix}/api/{id}/envelope/"));
        Some(Self {
            endpoint,
            key,
            environment: crate::profile::setting("SENTRY_ENVIRONMENT")
                .and_then(|v| v.into_string().ok())
                .unwrap_or_else(|| environment.into()),
        })
    }
}

struct Reporter {
    root: PathBuf,
    source: Source,
    wake: SyncSender<()>,
    trail: Mutex<VecDeque<Value>>,
}
static REPORTER: OnceLock<Reporter> = OnceLock::new();
pub fn available() -> bool {
    REPORTER.get().is_some()
}
pub(super) fn start(root: &Path) {
    let Some(source) = Source::configured() else {
        return;
    };
    let (wake, rx) = mpsc::sync_channel(1);
    if REPORTER
        .set(Reporter {
            root: root.to_owned(),
            source,
            wake,
            trail: Mutex::default(),
        })
        .is_err()
    {
        return;
    }
    let old = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // A panic payload may include arbitrary file names, media URLs or user data.
        let line = info.location().map(|l| l.line()).unwrap_or(0);
        let _ = capture("Application panic", "fatal", json!({"line":line}), None);
        old(info);
    }));
    let _ = std::thread::Builder::new()
        .name("report-delivery".into())
        .spawn(move || {
            let Some(reporter) = REPORTER.get() else {
                return;
            };
            let Ok(client) = Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(8))
                .build()
            else {
                return;
            };
            loop {
                let mut pause = Duration::from_secs(60);
                for path in waiting(&reporter.root) {
                    if !Policy::read(&reporter.root).permits(&path) {
                        let _ = fs::remove_file(path);
                        continue;
                    }
                    let Ok(bytes) = read_cached(&path) else {
                        let _ = fs::remove_file(path);
                        continue;
                    };
                    match deliver(&client, &reporter.source, &reporter.root, &path, bytes) {
                        Ok(None) => {
                            let _ = fs::remove_file(path);
                        }
                        retry => {
                            pause = retry.ok().flatten().unwrap_or(Duration::from_secs(60));
                            std::thread::sleep(pause);
                            break;
                        }
                    }
                }
                let _ = rx.recv_timeout(pause);
            }
        });
}
fn waiting(root: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(root.join(CACHE))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry.file_type().is_ok_and(|t| t.is_file())
                && entry
                    .path()
                    .extension()
                    .is_some_and(|ext| ext == "envelope")
        })
        .map(|entry| entry.path())
        .collect();
    files.sort_unstable();
    files
}
fn read_cached(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_REPORT as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() > MAX_REPORT {
        return Err(io::Error::other("Invalid report length"));
    }
    Ok(bytes)
}
struct ConsentReader {
    root: PathBuf,
    path: PathBuf,
    bytes: io::Cursor<Vec<u8>>,
}
impl Read for ConsentReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if !Policy::read(&self.root).permits(&self.path) || !self.path.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Reporting disabled",
            ));
        }
        self.bytes.read(out)
    }
}
fn deliver(
    client: &Client,
    source: &Source,
    root: &Path,
    path: &Path,
    bytes: Vec<u8>,
) -> reqwest::Result<Option<Duration>> {
    if !Policy::read(root).permits(path) {
        return Ok(None);
    }
    let size = bytes.len() as u64;
    let body = ConsentReader {
        root: root.to_owned(),
        path: path.to_owned(),
        bytes: io::Cursor::new(bytes),
    };
    let response = client
        .post(source.endpoint.clone())
        .header("Content-Type", "application/x-sentry-envelope")
        .header(
            "X-Sentry-Auth",
            format!("Sentry sentry_version=7, sentry_key={}", source.key),
        )
        .body(Body::sized(body, size))
        .send()?;
    let status = response.status().as_u16();
    if status == 429 || status == 408 || status >= 500 {
        let delay = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(60);
        return Ok(Some(Duration::from_secs(delay.clamp(1, 3600))));
    }
    Ok(None)
}

pub(super) fn breadcrumb(line: &Value) {
    let Some(reporter) = REPORTER.get() else {
        return;
    };
    let policy = Policy::read(&reporter.root);
    if !policy.enabled || !policy.trail {
        return;
    }
    if let Ok(mut trail) = reporter.trail.try_lock() {
        if trail.len() >= 100 {
            trail.pop_front();
        }
        trail.push_back(json!({"timestamp":line["utcMs"].as_i64().unwrap_or(0) as f64/1000., "category":"app","message":line["kind"],"data":line["data"]}));
    }
}
fn clear_trail() {
    if let Some(reporter) = REPORTER.get()
        && let Ok(mut trail) = reporter.trail.lock()
    {
        trail.clear();
    }
}

pub(super) fn capture(
    message: &'static str,
    level: &'static str,
    extra: Value,
    names: Option<&[String]>,
) -> io::Result<()> {
    let Some(reporter) = REPORTER.get() else {
        return Ok(());
    };
    reporter.queue(message, level, extra, names)
}
impl Reporter {
    fn queue(
        &self,
        message: &'static str,
        level: &'static str,
        extra: Value,
        names: Option<&[String]>,
    ) -> io::Result<()> {
        let policy = Policy::read(&self.root);
        if !policy.enabled {
            return Ok(());
        }
        let id = Uuid::new_v4().simple().to_string();
        let stamp = chrono::Utc::now();
        let mut event = json!({
            "event_id":id, "timestamp":stamp.to_rfc3339(), "platform":"native", "level":level,
            "release":format!("blackpearl-gpui@{}",crate::VERSION), "environment":self.source.environment,
            "message":message, "extra":extra, "tags":{"os":std::env::consts::OS,"arch":std::env::consts::ARCH}
        });
        let mut suffix = String::new();
        if policy.trail
            && let Ok(trail) = self.trail.try_lock()
            && !trail.is_empty()
        {
            event["breadcrumbs"] = json!({"values":&*trail});
            suffix.push_str(".trail");
        }
        if policy.names
            && let Some(names) = names
            && !names.is_empty()
        {
            event["extra"]["metadata-unmatched-files"] = json!(names);
            suffix.push_str(".names");
        }
        let bytes = serde_json::to_vec(&event)?;
        let mut envelope = format!(
            "{}\n{}\n",
            json!({"event_id":id}),
            json!({"type":"event","length":bytes.len()})
        )
        .into_bytes();
        envelope.extend(bytes);
        envelope.push(b'\n');
        if envelope.len() > MAX_REPORT {
            return Ok(());
        }
        let dir = self.root.join(CACHE);
        let path = dir.join(format!(
            "{}-{id}{suffix}.envelope",
            stamp.timestamp_millis()
        ));
        fs::create_dir_all(&dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
        tmp.write_all(&envelope)?;
        tmp.persist(&path)?;
        if !Policy::read(&self.root).permits(&path) {
            let _ = fs::remove_file(path);
            return Ok(());
        }
        let files = waiting(&self.root);
        for old in files.iter().take(files.len().saturating_sub(MAX_WAITING)) {
            let _ = fs::remove_file(old);
        }
        let _ = self.wake.try_send(());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn local(root: &Path, port: u16) -> Reporter {
        Reporter {
            root: root.to_owned(),
            source: Source::parse(
                &format!("http://test@127.0.0.1:{port}/example/123"),
                "development",
            )
            .unwrap(),
            wake: mpsc::sync_channel(1).0,
            trail: Mutex::new(VecDeque::from([json!({"message":"queue.changed"})])),
        }
    }
    #[test]
    fn saved_choices_are_independent_and_revoke_waiting_reports() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let r = local(root, 1234);
        let names = vec!["Sample.mkv".to_string()];
        r.queue("test", "info", json!({}), Some(&names))?;
        let default = waiting(root).pop().unwrap();
        let bytes = fs::read_to_string(&default)?;
        assert!(!bytes.contains("Sample.mkv") && bytes.contains("queue.changed"));
        Policy::change(root, Preference::FileNames, true)?;
        r.queue("test", "info", json!({}), Some(&names))?;
        let allowed = waiting(root).into_iter().find(|p| *p != default).unwrap();
        assert!(fs::read_to_string(&allowed)?.contains("Sample.mkv"));
        let mut buffered = ConsentReader {
            root: root.to_owned(),
            path: allowed.clone(),
            bytes: io::Cursor::new(fs::read(&allowed)?),
        };
        Policy::change(root, Preference::FileNames, false)?;
        assert!(buffered.read(&mut [0; 64]).is_err());
        assert!(!allowed.exists() && default.exists());
        Policy::change(root, Preference::Log, false)?;
        assert!(!default.exists());
        Policy::change(root, Preference::FileNames, true)?;
        r.queue("test", "info", json!({}), Some(&names))?;
        assert!(!fs::read_to_string(waiting(root).pop().unwrap())?.contains("breadcrumbs"));
        Policy::change(root, Preference::Reports, false)?;
        r.queue("test", "info", json!({}), Some(&names))?;
        assert!(waiting(root).is_empty());
        let restored = Policy::change(root, Preference::Reports, true)?;
        assert!(restored.enabled && restored.names && !restored.trail);
        Ok(())
    }
    #[test]
    fn endpoint_requires_a_public_key_and_secure_transport() {
        for source in [
            "http://test@example.invalid/80",
            "https://test:password@example.invalid/123",
            "https://test@example.invalid/no-id",
            "https://example.invalid/5",
            "https://test@example.invalid/5?redirect=1",
        ] {
            assert!(Source::parse(source, "development").is_none());
        }
    }
    #[test]
    fn sends_one_framed_event_to_a_local_receiver() -> anyhow::Result<()> {
        use std::io::{BufRead, BufReader};
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let reporter = local(root, listener.local_addr()?.port());
        let server = std::thread::spawn(move || -> io::Result<_> {
            let (mut stream, _) = listener.accept()?;
            stream.set_read_timeout(Some(Duration::from_secs(4)))?;
            let mut reader = BufReader::new(&stream);
            let mut headers = String::new();
            while reader.read_line(&mut headers)? > 0 && !headers.ends_with("\r\n\r\n") {}
            let len = headers
                .to_ascii_lowercase()
                .lines()
                .find_map(|h| h.strip_prefix("content-length: "))
                .unwrap()
                .parse::<usize>()
                .unwrap();
            let mut data = vec![0; len];
            reader.read_exact(&mut data)?;
            stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
            )?;
            Ok((headers, data))
        });
        reporter.queue("Playback failed", "error", json!({"elapsedMs":10}), None)?;
        let path = waiting(root).pop().unwrap();
        let data = read_cached(&path)?;
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()?;
        assert!(deliver(&client, &reporter.source, root, &path, data)?.is_none());
        let (headers, body) = server.join().unwrap()?;
        assert!(headers.starts_with("POST /example/api/123/envelope/ HTTP/1.1"));
        let parts: Vec<_> = body.split(|b| *b == b'\n').collect();
        let typed = |i: usize| serde_json::from_slice::<Value>(parts[i]).unwrap();
        assert_eq!(typed(0)["event_id"], typed(2)["event_id"]);
        assert_eq!(typed(1)["length"], parts[2].len());
        assert_eq!(typed(2)["message"], "Playback failed");
        Ok(())
    }
}
