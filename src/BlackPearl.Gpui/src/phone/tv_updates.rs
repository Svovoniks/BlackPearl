//! Private Tizen updates run on the Windows host, including the windowless
//! remote. Only a local per-device enrollment supplies a feed, key and SDK.
//! The TV still validates Samsung's author and distributor signatures.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use ring::signature;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use spki::{ObjectIdentifier, SubjectPublicKeyInfoRef};
use std::{
    collections::HashMap,
    io::{Cursor, Read},
    net::{IpAddr, Ipv4Addr},
    path::Path,
};
use tokio::{fs, io::AsyncReadExt, time::timeout};
use url::Url;

const APP_ID: &str = "BPearlTV01.BlackPearl";
const MANIFEST_LIMIT: usize = 65536;
const WIDGET_LIMIT: usize = 32 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(60);

const OFFLINE: &str = "Cannot reach update feed. Check the connection.";
const REJECTED: &str =
    "Update rejected. Check package, signing key, feed and compatible PC version.";
const SDK: &str = "Check the TV address, SDK tools, certificates and Developer Mode.";
#[cfg(windows)]
const TIMED_OUT: &str = "TV or SDK timed out. Check Developer Mode and PC access.";
const DEFERRED: &str = "Update deferred until the TV is idle.";
type Check<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Enrollment {
    #[serde(alias = "Address")]
    address: String,
    #[serde(alias = "Feed")]
    feed: String,
    #[serde(alias = "PublicKey")]
    public_key: String,
    #[serde(alias = "Channel")]
    channel: String,
    #[serde(alias = "Tizen")]
    tizen: PathBuf,
    #[serde(alias = "Sdb")]
    sdb: PathBuf,
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(alias = "Payload")]
    payload: String,
    #[serde(alias = "Signature")]
    signature: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Release {
    #[serde(alias = "AppId")]
    app_id: String,
    #[serde(alias = "Channel")]
    channel: String,
    #[serde(alias = "Version")]
    version: String,
    #[serde(alias = "MinHost")]
    min_host: String,
    #[serde(alias = "Expires")]
    expires: DateTime<Utc>,
    #[serde(alias = "Package")]
    package: String,
    #[serde(alias = "Sha256")]
    sha256: String,
}

fn version(text: &str) -> Check<[i32; 3]> {
    let mut parts = text.split('.');
    let mut parsed = [0; 3];
    for part in &mut parsed {
        let n = parts.next().ok_or(REJECTED)?;
        *part = n.parse().map_err(|_| REJECTED)?;
        if *part < 0 || part.to_string() != n {
            return Err(REJECTED);
        }
    }
    if parts.next().is_some() {
        return Err(REJECTED);
    }
    Ok(parsed)
}

impl Release {
    fn verify(bytes: &[u8], key: &str, channel: &str, host: &str) -> Check<Self> {
        let signed: Envelope = serde_json::from_slice(bytes).map_err(|_| REJECTED)?;
        let payload = STANDARD.decode(signed.payload).map_err(|_| REJECTED)?;
        let signature = STANDARD.decode(signed.signature).map_err(|_| REJECTED)?;
        let pem = pem::parse(key).map_err(|_| REJECTED)?;
        let der = match pem.tag() {
            "RSA PUBLIC KEY" => pem.contents(),
            "PUBLIC KEY" => {
                let info =
                    SubjectPublicKeyInfoRef::try_from(pem.contents()).map_err(|_| REJECTED)?;
                info.algorithm
                    .assert_algorithm_oid(ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1"))
                    .map_err(|_| REJECTED)?;
                info.subject_public_key.as_bytes().ok_or(REJECTED)?
            }
            _ => return Err(REJECTED),
        };
        signature::UnparsedPublicKey::new(&signature::RSA_PKCS1_2048_8192_SHA256, der)
            .verify(&payload, &signature)
            .map_err(|_| REJECTED)?;
        let offer: Release = serde_json::from_slice(&payload).map_err(|_| REJECTED)?;
        offer.validate(channel, host)?;
        Ok(offer)
    }

    fn validate(&self, channel: &str, host: &str) -> Check<()> {
        version(&self.version)?;
        if self.app_id != APP_ID
            || channel.trim().is_empty()
            || self.channel != channel
            || self.expires <= Utc::now()
            || version(&self.min_host)? > version(host)?
            || self.package != format!("BlackPearl-{}.wgt", self.version)
            || !protocol::valid_hex(&self.sha256, 64)
        {
            return Err(REJECTED);
        }
        Ok(())
    }

    fn validate_widget(&self, bytes: &[u8]) -> Result<()> {
        ensure!(format!("{:X}", Sha256::digest(bytes)).eq_ignore_ascii_case(&self.sha256));
        let mut zip = zip::ZipArchive::new(Cursor::new(bytes))?;
        // ZipArchive indexes by name, hiding duplicate config.xml entries.
        // Compare the ZIP directory count with its unique names before use.
        let end = bytes
            .len()
            .checked_sub(22 + zip.comment().len())
            .ok_or_else(|| anyhow::anyhow!("ZIP footer"))?;
        let entries = u16::from_le_bytes([bytes[end + 10], bytes[end + 11]]);
        ensure!(bytes[end..].starts_with(b"PK\x05\x06") && usize::from(entries) == zip.len());
        for name in ["author-signature.xml", "signature1.xml"] {
            ensure!(zip.by_name(name)?.size() > 0);
        }
        let config = zip.by_name("config.xml")?;
        ensure!(config.size() <= MANIFEST_LIMIT as u64);
        let mut xml = String::new();
        config
            .take(MANIFEST_LIMIT as u64 + 1)
            .read_to_string(&mut xml)?;
        ensure!(xml.len() <= MANIFEST_LIMIT);
        // The parser rejects DTDs by default. Only direct children in the
        // Tizen namespace identify the widget.
        let doc = roxmltree::Document::parse(&xml)?;
        let widget = doc.root_element();
        ensure!(
            widget.tag_name().name() == "widget"
                && widget.attribute("version") == Some(self.version.as_str())
        );
        let mut apps = widget
            .children()
            .filter(|node| node.has_tag_name(("http://tizen.org/ns/widgets", "application")));
        let app = apps
            .next()
            .ok_or_else(|| anyhow::anyhow!("Missing application"))?;
        ensure!(
            apps.next().is_none()
                && app.attribute("id") == Some(APP_ID)
                && app.attribute("package") == Some("BPearlTV01")
        );
        Ok(())
    }
}

fn feed_url(text: &str) -> Check<Url> {
    let url = Url::parse(text).map_err(|_| REJECTED)?;
    if url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
        return Err(REJECTED);
    }
    match url.scheme() {
        "https" if url.has_host() => (),
        "file" if !url.has_host() => {
            // The URL parser collapses extra leading slashes on file URLs.
            // A network share is never an enrolled local file.
            let (_, raw) = text.trim().split_once(':').ok_or(REJECTED)?;
            if raw.starts_with("////") || raw.contains('\\') {
                return Err(REJECTED);
            }
            let path = url.to_file_path().map_err(|_| REJECTED)?;
            if !path.is_absolute()
                || path.to_string_lossy().starts_with("//")
                || path.to_string_lossy().starts_with(r"\\")
            {
                return Err(REJECTED);
            }
        }
        _ => return Err(REJECTED),
    }
    Ok(url)
}

async fn read_feed(url: Url, limit: usize) -> Check<Vec<u8>> {
    timeout(TIMEOUT, async {
        let mut bytes = Vec::new();
        if url.scheme() == "file" {
            let path = url.to_file_path().map_err(|_| REJECTED)?;
            fs::File::open(path)
                .await
                .map_err(|_| OFFLINE)?
                .take(limit as u64 + 1)
                .read_to_end(&mut bytes)
                .await
                .map_err(|_| OFFLINE)?;
            if bytes.len() > limit {
                return Err(REJECTED);
            }
        } else {
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .https_only(true)
                .build()
                .map_err(|_| OFFLINE)?;
            let mut response = client.get(url).send().await.map_err(|_| OFFLINE)?;
            if !response.status().is_success() {
                return Err(OFFLINE);
            }
            while let Some(chunk) = response.chunk().await.map_err(|_| OFFLINE)? {
                if chunk.len() > limit - bytes.len() {
                    return Err(REJECTED);
                }
                bytes.extend_from_slice(&chunk);
            }
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| OFFLINE)?
}

#[derive(Default)]
struct Device {
    next: Option<Instant>,
    status: Option<String>,
}

struct Prepare {
    id: String,
    session: String,
    nonce: String,
    ready: oneshot::Sender<()>,
}

#[derive(Default)]
pub(super) struct Updates {
    devices: Mutex<HashMap<String, Device>>,
    preparing: Mutex<Option<Prepare>>,
    slot: Arc<tokio::sync::Mutex<()>>,
}

fn directory() -> Option<PathBuf> {
    if !cfg!(windows) || !crate::profile::production() {
        return None;
    }
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|dir| dir.join("BlackPearlTV"))
}

impl Phone {
    pub fn tv_updates_unavailable(&self) -> Option<&'static str> {
        if !cfg!(windows) {
            Some("Private TV updates require the Windows desktop app and Tizen SDK.")
        } else if directory().is_none() {
            Some("Private TV updates are disabled in this build.")
        } else {
            None
        }
    }

    pub fn check_tv_update(&self, id: &str) {
        if let Some(worker) = &self.running
            && directory().is_some()
        {
            worker.host.updates.request(id);
        }
    }

    pub fn tv_update_status(&self, id: &str) -> Option<String> {
        self.running
            .as_ref()?
            .host
            .updates
            .devices
            .lock()
            .unwrap()
            .get(id)?
            .status
            .clone()
    }
}

impl Updates {
    fn request(&self, id: &str) {
        self.devices.lock().unwrap().insert(
            id.to_owned(),
            Device {
                next: None,
                status: Some("Waiting for BlackPearl to be open and idle on the TV.".into()),
            },
        );
    }

    fn reserve(&self, id: &str) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        let mut devices = self.devices.lock().unwrap();
        let device = devices.entry(id.to_owned()).or_default();
        let now = Instant::now();
        if device.next.is_some_and(|time| time > now) {
            return None;
        }
        let slot = self.slot.clone().try_lock_owned().ok()?;
        device.next = Some(now + Duration::from_secs(600));
        Some(slot)
    }

    pub(super) fn on_ready(&self, id: &str, session: &str, nonce: &str) {
        let mut preparing = self.preparing.lock().unwrap();
        if let Some(p) =
            preparing.take_if(|p| p.id == id && p.session == session && p.nonce == nonce)
        {
            let _ = p.ready.send(());
        }
    }

    pub(super) fn on_state(
        &self,
        host: &Arc<Host>,
        id: &str,
        session: &str,
        address: IpAddr,
        msg: &Value,
    ) {
        if msg["idle"] != true || !protocol::valid_hex(id, 32) {
            return;
        }
        let Some(folder) = directory() else { return };
        let Some(current) = msg["version"].as_str().filter(|text| version(text).is_ok()) else {
            return;
        };
        let Some(slot) = self.reserve(id) else { return };
        let check = Update {
            host: host.clone(),
            id: id.to_owned(),
            session: session.to_owned(),
            address,
        };
        let current = current.to_owned();
        tokio::spawn(async move {
            let _slot = slot;
            if let Err(message) = check.run(&folder, &current).await {
                check.status(message);
                check.host.tv.send(
                    &check.id,
                    &check.session,
                    json!({"type":"tv-update-error","message":message}),
                );
            }
        });
    }
}

struct Update {
    host: Arc<Host>,
    id: String,
    session: String,
    address: IpAddr,
}

impl Update {
    fn status(&self, text: impl Into<String>) {
        self.host
            .updates
            .devices
            .lock()
            .unwrap()
            .entry(self.id.clone())
            .or_default()
            .status = Some(text.into());
        self.host.event(PhoneEvent::Changed);
    }

    fn current(&self) -> bool {
        !self.host.stopped.load(Ordering::Acquire) && self.host.tv.current(&self.id, &self.session)
    }

    async fn prepare(&self) -> bool {
        if !self.current() {
            return false;
        }
        let (ready, rx) = oneshot::channel();
        let nonce = protocol::random_hex::<16>();
        *self.host.updates.preparing.lock().unwrap() = Some(Prepare {
            id: self.id.clone(),
            session: self.session.clone(),
            nonce: nonce.clone(),
            ready,
        });
        let confirmed = self.host.tv.send(
            &self.id,
            &self.session,
            json!({"type":"tv-prepare","nonce":nonce}),
        ) && matches!(timeout(Duration::from_secs(5), rx).await, Ok(Ok(())));
        self.host.updates.preparing.lock().unwrap().take();
        confirmed && self.current()
    }

    async fn run(&self, folder: &Path, current: &str) -> Check<()> {
        let config = folder.join(format!("{}.json", self.id));
        let text = match fs::read_to_string(config).await {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if self
                    .host
                    .updates
                    .devices
                    .lock()
                    .unwrap()
                    .get(&self.id)
                    .is_some_and(|device| device.status.is_some())
                {
                    self.status("Set up private updates on this PC first.");
                }
                return Ok(());
            }
            Err(_) => return Err(SDK),
        };
        let enrollment: Enrollment =
            serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|_| REJECTED)?;
        let IpAddr::V4(ip) = self.address else {
            return Err(REJECTED);
        };
        if !ip.is_private() || enrollment.address != ip.to_string() {
            self.status(
                "The TV address changed. Check its network settings and enroll the new address.",
            );
            return Ok(());
        }
        let feed = feed_url(&enrollment.feed)?;
        let receipt = folder.join(format!("{}.installed", self.id));
        match fs::read_to_string(&receipt).await {
            Ok(last) if version(&last)? > version(current)? => {
                self.status(format!("SDK reported {last} installed. TV still reports {current}. Confirm the version before retrying."));
                return Ok(());
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(SDK),
            _ => (),
        }
        self.status(format!("TV confirmed {current}. Checking for updates…"));
        let metadata = read_feed(feed.clone(), MANIFEST_LIMIT).await?;
        let offer = Release::verify(
            &metadata,
            &enrollment.public_key,
            &enrollment.channel,
            crate::VERSION,
        )?;
        if version(&offer.version)? <= version(current)? {
            self.status(format!("TV confirmed {current}. Up to date."));
            return Ok(());
        }
        self.status(format!("Downloading TV version {}.", offer.version));
        let widget = read_feed(
            feed.join(&offer.package).map_err(|_| REJECTED)?,
            WIDGET_LIMIT,
        )
        .await?;
        let (stage, installed) = tokio::task::spawn_blocking(move || {
            offer.validate_widget(&widget).map_err(|_| REJECTED)?;
            let stage = tempfile::Builder::new()
                .prefix("BlackPearlTV-")
                .tempdir()
                .map_err(|_| SDK)?;
            std::fs::write(stage.path().join("BlackPearl.wgt"), widget).map_err(|_| SDK)?;
            Ok::<_, &'static str>((stage, offer.version))
        })
        .await
        .map_err(|_| REJECTED)??;
        if !self.current() {
            self.status(DEFERRED);
            return Ok(());
        }
        run_sdk(&enrollment.sdb, stage.path(), ip, false).await?;
        if !self.prepare().await {
            self.status(DEFERRED);
            return Ok(());
        }
        // Installation can drop the TV connection. Never uninstall as a fallback.
        self.status(format!("Installing {installed} on the TV."));
        run_sdk(&enrollment.tizen, stage.path(), ip, true).await?;
        let temp = receipt.with_extension("installed.tmp");
        fs::write(&temp, &installed).await.map_err(|_| SDK)?;
        fs::rename(temp, receipt).await.map_err(|_| SDK)?;
        self.status(format!(
            "SDK installed {installed}. Waiting for the TV to confirm."
        ));
        self.host
            .updates
            .devices
            .lock()
            .unwrap()
            .entry(self.id.clone())
            .or_default()
            .next = None;
        Ok(())
    }
}

#[cfg(not(windows))]
async fn run_sdk(_: &Path, _: &Path, _: Ipv4Addr, _: bool) -> Check<()> {
    Err(SDK)
}

#[cfg(any(test, windows))]
fn sdk_result(success: bool, output: &str, install: bool) -> Check<()> {
    let log = output.to_ascii_lowercase();
    if !success
        || log.contains("failed")
        || log.contains("unsuccessfully")
        || (install && !log.contains("successfully") && !log.contains("install completed"))
    {
        return Err(SDK);
    }
    Ok(())
}

#[cfg(windows)]
async fn run_sdk(path: &Path, stage: &Path, ip: Ipv4Addr, install: bool) -> Check<()> {
    use std::{
        io::{Seek, SeekFrom},
        os::windows::process::CommandExt,
        process::Stdio,
    };
    use tokio::process::Command;

    const NO_WINDOW: u32 = 0x08000000;
    let path_text = path.to_str().ok_or(SDK)?;
    if !path.is_absolute() || !path.is_file() || path_text.contains(['"', '%', '\r', '\n', '!']) {
        return Err(SDK);
    }
    // No command, SDK path, package name or argument is supplied by the TV.
    let target = format!("{ip}:26101");
    let args = if install {
        vec!["install", "-s", &target, "-n", "BlackPearl.wgt", "--", "."]
    } else {
        vec!["connect", &target]
    };
    let system = PathBuf::from(std::env::var_os("SystemRoot").ok_or(SDK)?).join("System32");
    if !system.is_absolute() {
        return Err(SDK);
    }
    let mut command = if path_text.to_ascii_lowercase().ends_with(".bat") {
        let mut cmd = Command::new(system.join("cmd.exe"));
        cmd.raw_arg(format!(r#"/d /s /c ""{path_text}" {}""#, args.join(" ")));
        cmd
    } else {
        let mut cmd = Command::new(path);
        cmd.args(args);
        cmd
    };
    // The batch launcher can leave a Java process behind. Terminate its
    // children as well when the remote shuts down or the SDK times out.
    struct Guard(tokio::process::Child, PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Ok(None) = self.0.try_wait()
                && let Some(id) = self.0.id()
            {
                let _ = std::process::Command::new(self.1.join("taskkill.exe"))
                    .creation_flags(NO_WINDOW)
                    .args(["/PID", &id.to_string(), "/T", "/F"])
                    .output();
            }
        }
    }
    let mut output = tempfile::tempfile().map_err(|_| SDK)?;
    let child = command
        .creation_flags(NO_WINDOW)
        .current_dir(stage)
        .stdin(Stdio::null())
        .stdout(output.try_clone().map_err(|_| SDK)?)
        .stderr(output.try_clone().map_err(|_| SDK)?)
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| SDK)?;
    let mut guard = Guard(child, system);
    let status = timeout(TIMEOUT, guard.0.wait())
        .await
        .map_err(|_| TIMED_OUT)?
        .map_err(|_| SDK)?;
    output.seek(SeekFrom::Start(0)).map_err(|_| SDK)?;
    let mut log = Vec::new();
    output
        .take(1024 * 1024)
        .read_to_end(&mut log)
        .map_err(|_| SDK)?;
    sdk_result(status.success(), &String::from_utf8_lossy(&log), install)
}

#[cfg(test)]
mod tests;
