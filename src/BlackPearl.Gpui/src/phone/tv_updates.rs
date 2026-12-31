//! TV updates use the Windows signing profile saved by Manage TV.
//! The bundled helper verifies the release and signs the app for this TV.
pub(crate) mod local;
use super::*;
use std::{collections::HashMap, net::IpAddr, path::Path};
use tokio::{fs, time::timeout};

const REJECTED: &str = "Invalid TV app version. Check the TV app and Windows installation.";
const INSTALLER: &str = "Check the TV address, certificates and Developer Mode access.";
type Check<T> = std::result::Result<T, &'static str>;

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

#[derive(Default)]
struct Device {
    next: Option<Instant>,
    status: Option<String>,
    version: Option<String>,
    available: Option<String>,
    local_automatic: Option<bool>,
    enrollment_revision: u64,
    manual: bool,
    requested: Option<String>,
}

// Consume a click only when this report actually gets the installer slot.
// A deferred version can be retried, but the idle exemption is one-shot.
#[derive(Default)]
struct CheckRequest {
    manual: bool,
    requested: Option<String>,
    automatic: Option<bool>,
    revision: u64,
}

struct Prepare {
    id: String,
    session: String,
    nonce: String,
    ready: oneshot::Sender<()>,
}

#[derive(Default)]
pub(super) struct Updates {
    runtime: std::sync::OnceLock<tokio::runtime::Handle>,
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
            Some("TV updates require the Windows desktop app.")
        } else if directory().is_none() {
            Some("TV updates are disabled in this build.")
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
        let mut devices = self.devices.lock().unwrap();
        let device = devices.entry(id.to_owned()).or_default();
        device.next = None;
        device.manual = true;
        device.status = Some("Open the BlackPearl library on the TV to check for updates.".into());
    }

    fn reserve(
        &self,
        id: &str,
        report: &Value,
    ) -> Option<(tokio::sync::OwnedMutexGuard<()>, CheckRequest)> {
        let mut devices = self.devices.lock().unwrap();
        let device = devices.entry(id.to_owned()).or_default();
        // With automatic installs off, looking up the offer alone is safe
        // even during playback or with an older TV app.
        let offer_only = device.local_automatic == Some(false) && device.requested.is_none();
        if report["idle"] != true
            && !(device.manual && (report["manualUpdateReady"] == true || offer_only))
        {
            return None;
        }
        let now = Instant::now();
        if device.next.is_some_and(|time| time > now) {
            return None;
        }
        let slot = self.slot.clone().try_lock_owned().ok()?;
        device.next = Some(now + Duration::from_secs(600));
        Some((
            slot,
            CheckRequest {
                manual: std::mem::take(&mut device.manual),
                requested: device.requested.take(),
                automatic: device.local_automatic,
                revision: device.enrollment_revision,
            },
        ))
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
        if !protocol::valid_hex(id, 32) {
            return;
        }
        let Some(folder) = directory() else { return };
        let Some(current) = msg["version"].as_str().filter(|text| version(text).is_ok()) else {
            return;
        };
        if self.report_version(id, current) {
            host.event(PhoneEvent::Changed);
        }
        let Some((slot, request)) = self.reserve(id, msg) else {
            return;
        };
        let check = Update {
            host: host.clone(),
            id: id.to_owned(),
            session: session.to_owned(),
            address,
            request,
        };
        let current = current.to_owned();
        tokio::spawn(async move {
            let _slot = slot;
            if let Err(message) = check.check_enrollment(&folder, &current).await {
                check.status(message.clone());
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
    request: CheckRequest,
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
            json!({"type":"tv-prepare","nonce":nonce,"manual":self.request.manual}),
        ) && matches!(timeout(Duration::from_secs(5), rx).await, Ok(Ok(())));
        self.host.updates.preparing.lock().unwrap().take();
        confirmed && self.current()
    }

    async fn record_install(&self, receipt: &Path, installed: &str) -> Check<()> {
        let temp = receipt.with_extension("installed.tmp");
        fs::write(&temp, installed).await.map_err(|_| INSTALLER)?;
        fs::rename(temp, receipt).await.map_err(|_| INSTALLER)?;
        self.status(format!(
            "Installer reported {installed}. Waiting for the TV to confirm."
        ));
        let mut devices = self.host.updates.devices.lock().unwrap();
        let device = devices.entry(self.id.clone()).or_default();
        device.next = None;
        device.available = None;
        device.requested = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
