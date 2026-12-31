//! Windows local TV signing. Only the bundled helper handles certificate
//! material. The phone host owns the live pairing and the idle handshake.
//! The setup window keeps one helper alive until it is cancelled or closed.
use super::*;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
};
use zeroize::Zeroizing;

const STOPPED: &str = "Phone access is off or has restarted. Reopen TV setup.";
const RECONNECT: &str = "Open this paired TV’s app on your home network first.";
const IN_USE: &str = "This TV is connected. Use Manage TV under Paired phones and TVs.";
const INVALID: &str = "The TV setup helper returned an invalid response.";
const FAILED: &str = "Could not start TV setup. Check your installation.";
const LIMIT: Duration = Duration::from_secs(300);

// A new phone worker may start before a previous one has finished shutting
// down. Serialize profile changes and removal independently of TV downloads.
static WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct TvInfo {
    pub version: Option<String>,
    pub available: Option<String>,
    pub automatic: bool,
    pub local: bool,
    pub address: Option<String>,
}

#[derive(Clone)]
pub(crate) struct TvController(Arc<Host>);

impl PartialEq for TvController {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for TvController {}

impl Phone {
    pub fn tv_controller(&self) -> Option<TvController> {
        directory()?;
        let host = &self.running.as_ref()?.host;
        (host.ready.load(Ordering::Acquire) && !host.stopped.load(Ordering::Acquire))
            .then(|| TvController(host.clone()))
    }
}

impl TvController {
    pub fn info(&self, id: &str) -> TvInfo {
        let address = self.0.tv.address(id, None).map(|ip| ip.to_string());
        let devices = self.0.updates.devices.lock().unwrap();
        let d = devices.get(id);
        let automatic = d.and_then(|d| d.local_automatic);
        TvInfo {
            address,
            version: d.and_then(|d| d.version.clone()),
            available: d.and_then(|d| d.available.clone()),
            local: automatic.is_some(),
            automatic: automatic.unwrap_or(false),
        }
    }

    pub fn paired_at(&self, address: &str) -> Option<String> {
        self.0.tv.paired_at(address.parse().ok()?)
    }

    pub fn install(&self, id: &str, version: &str) {
        let mut devices = self.0.updates.devices.lock().unwrap();
        let Some(device) = devices.get_mut(id) else {
            return;
        };
        if device.local_automatic == Some(false) && device.available.as_deref() == Some(version) {
            device.requested = Some(version.into());
            device.manual = true;
            device.next = None;
            device.status = Some(
                "Return to the TV library to install. Older TV apps need 90 seconds without input."
                    .into(),
            );
            self.0.event(PhoneEvent::Changed);
        }
    }

    pub async fn automatic(&self, id: &str, enabled: bool) -> Result<(), String> {
        let host = self.0.clone();
        let id = id.to_owned();
        self.0
            .updates
            .runtime
            .get()
            .ok_or(STOPPED)?
            .spawn(async move {
                let _write = WRITES.lock().await;
                require_pairing(&host, &id)?;
                let response = single(json!({"op":"automatic", "id":id,"enabled":enabled})).await?;
                host.updates.saved(&host, &id, &response)
            })
            .await
            .map_err(|_| STOPPED)?
    }

    pub fn setup(&self, paired: Option<String>) -> TvSetup {
        let (tx, mut rx) = mpsc::channel::<Request>(1);
        let (cancel, mut cancelled) = watch::channel(false);
        if let Some(runtime) = self.0.updates.runtime.get() {
            let controller = self.clone();
            runtime.spawn(async move {
                let session = async {
                    let mut setup = Session {
                        controller,
                        paired,
                        address: None,
                        installed: false,
                    };
                    let mut helper = None;
                    while let Some((command, reply)) = rx.recv().await {
                        if helper.is_none() {
                            match Helper::start() {
                                Ok(child) => helper = Some(child),
                                Err(error) => {
                                    let _ = reply.send(Err(error));
                                    return;
                                }
                            }
                        }
                        let result =
                            timeout(LIMIT, setup.send(helper.as_mut().unwrap(), command)).await;
                        match result {
                            Ok(result) => {
                                let _ = reply.send(result);
                            }
                            Err(_) => {
                                let _ = reply.send(Err(
                                    "TV setup timed out. Close and reopen it to try again.".into(),
                                ));
                                return;
                            }
                        }
                    }
                };
                tokio::select! {
                    biased;
                    _ = cancelled.changed() => (),
                    _ = session => (),
                }
            });
        }
        TvSetup { tx, cancel }
    }
}

type Request = (Value, oneshot::Sender<Result<Value, String>>);

#[derive(Clone)]
pub(crate) struct TvSetup {
    tx: mpsc::Sender<Request>,
    cancel: watch::Sender<bool>,
}

impl TvSetup {
    pub fn cancel(&self) {
        self.cancel.send_replace(true);
    }

    pub async fn request(&self, mut command: Value) -> Result<Value, String> {
        command["hostVersion"] = json!(crate::VERSION);
        let (tx, rx) = oneshot::channel();
        self.tx.send((command, tx)).await.map_err(|_| STOPPED)?;
        rx.await.map_err(|_| STOPPED)?
    }
}

fn require_pairing(host: &Host, id: &str) -> Result<(), String> {
    if !protocol::valid_hex(id, 32)
        || !host
            .current_phones()
            .map_err(|_| STOPPED)?
            .iter()
            .any(|p| p.television && p.id == id)
    {
        return Err("This TV is no longer paired.".into());
    }
    Ok(())
}

struct Session {
    controller: TvController,
    paired: Option<String>,
    address: Option<String>,
    installed: bool,
}

impl Session {
    // Recheck connectivity immediately before authorizing the device or
    // profile change. A new pairing after install still needs an explicit save.
    fn authorize(&self, op: &str, id: &str, address: &str) -> Result<(), String> {
        let host = &self.controller.0;
        if host.stopped.load(Ordering::Acquire) {
            return Err(STOPPED.into());
        }
        if self.address.as_deref() != Some(address) {
            return Err(RECONNECT.into());
        }
        match op {
            "save"
                if self.paired.as_deref() == Some(id)
                    || (self.paired.is_none() && self.installed) =>
            {
                require_pairing(host, id)?;
                if self.controller.info(id).address.as_deref() != Some(address) {
                    return Err(RECONNECT.into());
                }
            }
            "install" if self.paired.is_none() && !self.installed => {
                if self.controller.paired_at(address).is_some() {
                    return Err(IN_USE.into());
                }
            }
            _ => return Err(INVALID.into()),
        }
        Ok(())
    }

    async fn send(&mut self, helper: &mut Helper, command: Value) -> Result<Value, String> {
        let host = &self.controller.0;
        let op = command["op"].as_str().ok_or(INVALID)?;
        let id = command["id"].as_str().unwrap_or("");
        let address = if op == "install" {
            self.address.as_deref()
        } else {
            command["address"].as_str()
        }
        .unwrap_or("");
        let _slot = if matches!(op, "identify" | "install" | "save") {
            Some(host.updates.slot.lock().await)
        } else {
            None
        };
        let _write = if matches!(op, "install" | "save") {
            Some(WRITES.lock().await)
        } else {
            None
        };
        if host.stopped.load(Ordering::Acquire) {
            return Err(STOPPED.into());
        }
        match op {
            "identify" => {
                if let Some(id) = &self.paired
                    && self.controller.info(id).address.as_deref() != Some(address)
                {
                    return Err(RECONNECT.into());
                }
            }
            "install" | "save" => self.authorize(op, id, address)?,
            "find" | "import" | "backup" => (),
            _ => return Err(INVALID.into()),
        }
        let first = helper.send(&command).await?;
        let result = if matches!(op, "install" | "save") {
            if first["confirm"] != op {
                return Err(INVALID.into());
            }
            let permission = self.authorize(op, id, address);
            let response = helper.allow(permission.is_ok()).await;
            permission?;
            response?
        } else {
            first
        };
        if result["ok"] != true {
            return Err(INVALID.into());
        }
        match op {
            "identify" => {
                self.address = Some(address.into());
                self.installed = false;
            }
            "install" => self.installed = true,
            "save" => host.updates.saved(host, id, &result)?,
            _ => (),
        }
        Ok(result)
    }
}

struct Helper {
    _child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Helper {
    fn start() -> Result<Self, String> {
        directory().ok_or(STOPPED)?;
        let path = std::env::current_exe()
            .map_err(|_| FAILED)?
            .with_file_name("BlackPearl.TvInstall.exe");
        let mut cmd = Command::new(path);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000);
        use std::process::Stdio;
        let mut child = cmd
            .arg("--local")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| FAILED)?;
        Ok(Self {
            input: child.stdin.take().ok_or(FAILED)?,
            output: BufReader::new(child.stdout.take().ok_or(FAILED)?),
            _child: child,
        })
    }

    async fn send(&mut self, command: &Value) -> Result<Value, String> {
        exchange(&mut self.input, &mut self.output, command).await
    }

    async fn allow(&mut self, allow: bool) -> Result<Value, String> {
        self.send(&json!({"allow":allow})).await
    }
}

// No certificate data, paths or passwords on the command line, in diagnostic
// output or in the library. A helper can only prompt on its own private pipe.
async fn exchange(
    input: &mut (impl tokio::io::AsyncWrite + Unpin),
    output: &mut (impl tokio::io::AsyncBufRead + Unpin),
    command: &Value,
) -> Result<Value, String> {
    let mut request = Zeroizing::new(serde_json::to_vec(command).map_err(|_| INVALID)?);
    request.push(b'\n');
    input.write_all(&request).await.map_err(|_| FAILED)?;
    input.flush().await.map_err(|_| FAILED)?;
    drop(request);
    let mut line = Vec::new();
    output
        .take(65536)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|_| INVALID)?;
    if line.last() != Some(&b'\n') {
        return Err(INVALID.into());
    }
    let response: Value = serde_json::from_slice(&line).map_err(|_| INVALID)?;
    if response["ok"] == false {
        return Err(response["error"].as_str().unwrap_or(INVALID).to_owned());
    }
    if response["ok"] != true && !response["confirm"].is_string() {
        return Err(INVALID.into());
    }
    Ok(response)
}

async fn single(mut request: Value) -> Result<Value, String> {
    request["hostVersion"] = json!(crate::VERSION);
    let result = timeout(Duration::from_secs(30), Helper::start()?.send(&request))
        .await
        .map_err(|_| FAILED)??;
    if result["ok"] != true {
        return Err(INVALID.into());
    }
    Ok(result)
}

pub(in crate::phone) fn remove(id: &str) {
    if !protocol::valid_hex(id, 32) {
        return;
    }
    let Some(folder) = directory() else { return };
    // A device can be forgotten even when the remote worker is off. Keep
    // the protected profile so that the owner can pair that TV again.
    let path = folder.join(format!("{id}.local"));
    let _ = std::thread::Builder::new()
        .name("forget-tv".into())
        .spawn(move || {
            let _write = WRITES.blocking_lock();
            let _ = std::fs::remove_file(path);
        });
}

impl Updates {
    pub(in crate::phone) fn start(&self, host: &Arc<Host>, phones: Vec<protocol::Paired>) {
        let Some(folder) = directory() else { return };
        let _ = self.runtime.set(tokio::runtime::Handle::current());
        let host = host.clone();
        tokio::spawn(async move {
            for tv in phones
                .iter()
                .filter(|p| p.television && protocol::valid_hex(&p.id, 32))
            {
                if host.stopped.load(Ordering::Acquire) {
                    return;
                }
                if matches!(
                    fs::try_exists(folder.join(format!("{}.local", tv.id))).await,
                    Ok(false)
                ) {
                    continue;
                }
                let _write = WRITES.lock().await;
                if require_pairing(&host, &tv.id).is_err() {
                    continue;
                }
                let response = single(json!({"op":"info","id":tv.id})).await;
                let mut devices = host.updates.devices.lock().unwrap();
                let device = devices.entry(tv.id.clone()).or_default();
                match response {
                    Ok(info) if info["local"] == true => {
                        device.local_automatic = info["automatic"].as_bool();
                    }
                    Err(_) => {
                        device.status = Some("Could not read the saved TV settings. Check the Windows account and profile.".into());
                    }
                    _ => (),
                }
                host.event(PhoneEvent::Changed);
            }
        });
    }

    pub(in crate::phone) fn forget(&self, id: &str) {
        self.devices.lock().unwrap().remove(id);
    }

    pub(super) fn report_version(&self, id: &str, current: &str) -> bool {
        let mut devices = self.devices.lock().unwrap();
        let device = devices.entry(id.into()).or_default();
        if device.version.as_deref() == Some(current) {
            return false;
        }
        if device.version.is_some() {
            device.available = None;
            device.requested = None;
            if !device.manual {
                device.status = Some(format!("TV confirmed {current}."));
            }
        }
        device.version = Some(current.into());
        true
    }

    fn saved(&self, host: &Host, id: &str, result: &Value) -> Result<(), String> {
        let automatic = result["automatic"].as_bool().ok_or(INVALID)?;
        let mut devices = self.devices.lock().unwrap();
        let device = devices.entry(id.into()).or_default();
        device.local_automatic = Some(automatic);
        device.enrollment_revision = device.enrollment_revision.wrapping_add(1);
        device.available = None;
        device.requested = None;
        device.manual = false;
        device.next = None;
        device.status = Some(
            if automatic {
                "Automatic TV updates on. Waiting for the TV library to be idle."
            } else {
                "Automatic TV updates off."
            }
            .into(),
        );
        host.event(PhoneEvent::Changed);
        Ok(())
    }
}

impl Update {
    pub(super) async fn check_enrollment(
        &self,
        folder: &Path,
        current: &str,
    ) -> Result<(), String> {
        let CheckRequest {
            manual,
            ref requested,
            automatic,
            revision,
        } = self.request;
        if !fs::try_exists(folder.join(format!("{}.local", self.id)))
            .await
            .map_err(|_| INSTALLER)?
        {
            if automatic.is_some() || manual || requested.is_some() {
                let mut devices = self.host.updates.devices.lock().unwrap();
                if let Some(device) = devices.get_mut(&self.id)
                    && device.enrollment_revision == revision
                {
                    device.local_automatic = None;
                    device.available = None;
                    device.requested = None;
                    device.status =
                        Some("Choose Manage TV to set up local signing on this PC first.".into());
                    self.host.event(PhoneEvent::Changed);
                }
            }
            return Ok(());
        }
        let receipt = folder.join(format!("{}.installed", self.id));
        match fs::read_to_string(&receipt).await {
            Ok(last) if version(&last)? > version(current)? => {
                self.status(format!("Installer reported {last} installed. TV still reports {current}. Confirm the version before retrying."));
                return Ok(());
            }
            Ok(last) if last == current => {
                let mut devices = self.host.updates.devices.lock().unwrap();
                let device = devices.entry(self.id.clone()).or_default();
                if device
                    .status
                    .as_deref()
                    .is_some_and(|s| s.starts_with("Installer reported "))
                {
                    device.status = Some(format!("TV confirmed {current}."));
                    self.host.event(PhoneEvent::Changed);
                }
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(INSTALLER.into()),
            _ => (),
        }
        if automatic == Some(false) && !manual && requested.is_none() {
            return Ok(());
        }
        if !self.same_target(current, revision) {
            self.defer_manual(current, revision, requested.clone());
            return Ok(());
        }
        self.status(format!("TV confirmed {current}. Checking for updates…"));
        let mut helper = Helper::start()?;
        timeout(
            LIMIT,
            self.run_local(&receipt, current, (&mut helper.input, &mut helper.output)),
        )
        .await
        .map_err(|_| INSTALLER)?
    }

    fn same_target(&self, current: &str, revision: u64) -> bool {
        self.current()
            && self.host.tv.address(&self.id, Some(&self.session)) == Some(self.address)
            && self
                .host
                .updates
                .devices
                .lock()
                .unwrap()
                .get(&self.id)
                .is_some_and(|d| {
                    d.version.as_deref() == Some(current) && d.enrollment_revision == revision
                })
    }

    // The request belongs to the pairing and displayed offer. Only the
    // permission to install belongs to a particular live session. Let a
    // reconnected TV try again after the cooldown with a fresh handshake.
    fn defer_manual(&self, current: &str, revision: u64, requested: Option<String>) {
        let Some(version) = requested else { return };
        if require_pairing(&self.host, &self.id).is_err() {
            return;
        }
        let mut devices = self.host.updates.devices.lock().unwrap();
        if let Some(device) = devices.get_mut(&self.id)
            && device.enrollment_revision == revision
            && device.version.as_deref() == Some(current)
            && device.local_automatic == Some(false)
            && device.available.as_ref() == Some(&version)
            && device.requested.is_none()
        {
            device.requested = Some(version);
        }
    }

    fn permits(
        &self,
        current: &str,
        revision: u64,
        offered: &str,
        automatic: bool,
        requested: Option<&str>,
    ) -> bool {
        if !self.same_target(current, revision) {
            return false;
        }
        let devices = self.host.updates.devices.lock().unwrap();
        devices.get(&self.id).is_some_and(|d| {
            d.local_automatic.is_none_or(|v| v == automatic)
                && (automatic
                    || (requested == Some(offered) && d.available.as_deref() == Some(offered)))
        })
    }

    async fn run_local(
        &self,
        receipt: &Path,
        current: &str,
        (input, output): (
            &mut (impl tokio::io::AsyncWrite + Unpin),
            &mut (impl tokio::io::AsyncBufRead + Unpin),
        ),
    ) -> Result<(), String> {
        let CheckRequest {
            manual,
            ref requested,
            revision,
            ..
        } = self.request;
        let request = json!({
            "op": "update", "id": self.id, "address": self.address.to_string(),
            "hostVersion": crate::VERSION, "current": current, "manual": manual, "requested": requested
        });
        let mut reply = exchange(input, output, &request).await?;
        let mut authorized = None;
        let mut deferred = None;
        if reply["confirm"] == "install" {
            let offered = reply["version"].as_str().ok_or(INVALID)?;
            let automatic = reply["automatic"].as_bool().ok_or(INVALID)?;
            let permitted =
                self.permits(current, revision, offered, automatic, requested.as_deref());
            let allowed = version(offered)? > version(current)?
                && permitted
                && require_pairing(&self.host, &self.id).is_ok()
                && self.prepare().await
                && self.permits(current, revision, offered, automatic, requested.as_deref())
                && require_pairing(&self.host, &self.id).is_ok();
            if allowed {
                self.status(format!("Installing {offered} on the TV."));
                authorized = Some(offered.to_owned());
            } else if !automatic && requested.as_deref() == Some(offered) {
                deferred = requested.clone();
            }
            reply = exchange(input, output, &json!({"allow":allowed})).await?;
        }
        if reply["ok"] != true {
            return Err(INVALID.into());
        }
        if let Some(installed) = reply["installed"].as_str() {
            if authorized.as_deref() != Some(installed) {
                return Err(INVALID.into());
            }
            return self
                .record_install(receipt, installed)
                .await
                .map_err(String::from);
        }
        let status = reply["status"].as_str().ok_or(INVALID)?;
        let available = reply["available"].as_str();
        if let Some(v) = available
            && version(v)? <= version(current)?
        {
            return Err(INVALID.into());
        }
        let automatic = reply["automatic"].as_bool().ok_or(INVALID)?;
        if !automatic && deferred.as_deref() == available {
            self.defer_manual(current, revision, deferred);
        }
        let mut devices = self.host.updates.devices.lock().unwrap();
        if let Some(device) = devices.get_mut(&self.id)
            && device.version.as_deref() == Some(current)
            && device.enrollment_revision == revision
        {
            device.local_automatic = Some(automatic);
            device.available = available.map(str::to_owned);
            if device.next.is_some() {
                device.status = Some(status.to_owned());
            }
            self.host.event(PhoneEvent::Changed);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::target;
    use std::net::Ipv4Addr;
    const DEFERRED: &str = "Update deferred until the TV is idle.";
    use super::*;

    #[tokio::test]
    async fn helper_messages_are_framed_and_do_not_grant_implicit_consent() {
        let (client, worker) = tokio::io::duplex(8192);
        let (mut reader, mut writer) = tokio::io::split(client);
        let (mut requests, mut replies) = tokio::io::split(worker);
        let request = json!({"op":"identify","address":"line\nbreak","hostVersion":crate::VERSION});
        replies
            .write_all(
                b"{\"confirm\":\"save\"}\n{\"ok\":false,\"error\":\"cancelled\"}\n{\"ok\":true}\n",
            )
            .await
            .unwrap();
        let mut rx = BufReader::new(&mut reader);
        let prompt = exchange(&mut writer, &mut rx, &request).await.unwrap();
        assert_eq!(prompt["confirm"], "save");
        assert!(prompt["ok"].is_null());
        let denied = json!({"allow":false});
        assert_eq!(
            exchange(&mut writer, &mut rx, &denied).await.unwrap_err(),
            "cancelled"
        );
        assert_eq!(
            exchange(&mut writer, &mut rx, &request).await.unwrap(),
            json!({"ok":true})
        );
        writer.shutdown().await.unwrap();
        let mut data = String::new();
        requests.read_to_string(&mut data).await.unwrap();
        let sent: Vec<Value> = data
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(sent, [request.clone(), denied, request]);
        for invalid in [b"{}\n".as_slice(), b"{\"ok\":true}", &vec![b'x'; 65537]] {
            assert_eq!(
                exchange(&mut tokio::io::sink(), &mut &invalid[..], &json!({}))
                    .await
                    .unwrap_err(),
                INVALID
            );
        }
    }

    #[test]
    fn local_update_consent_binds_the_displayed_version_and_current_tv() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut check = target(dir.path())?;
        check.address = Ipv4Addr::LOCALHOST.into();
        let _rx = check.host.test_tv(&check.id, &check.session);
        let controller = TvController(check.host.clone());
        let updates = &check.host.updates;
        let id = &check.id;
        assert!(updates.report_version(id, "1.2.3"));
        assert!(!updates.report_version(id, "1.2.3"));
        let local = json!({"automatic":false});
        updates.saved(&check.host, id, &local).unwrap();
        updates
            .devices
            .lock()
            .unwrap()
            .get_mut(id)
            .unwrap()
            .available = Some("1.2.4".into());
        updates.request(id);
        // A local check can show an offer immediately even on an older
        // client. It carries no consent to install the offered version.
        let legacy = json!({"idle":false});
        let (_, offer) = updates.reserve(id, &legacy).unwrap();
        assert!(offer.manual && offer.requested.is_none());
        assert_eq!(controller.info(id).available.as_deref(), Some("1.2.4"));
        controller.install(id, "1.2.5");
        assert!(updates.devices.lock().unwrap()[id].requested.is_none());
        controller.install(id, "1.2.4");
        assert!(updates.reserve(id, &legacy).is_none());
        let requested = updates.devices.lock().unwrap()[id].requested.clone();
        assert_eq!(requested.as_deref(), Some("1.2.4"));
        let consent = |v: &str| check.permits("1.2.3", 1, v, false, requested.as_deref());
        assert!(consent("1.2.4"));
        assert!(!consent("1.2.5"));
        assert!(!check.permits("1.2.3", 1, "1.2.4", true, None));
        updates
            .saved(&check.host, id, &json!({"automatic":true}))
            .unwrap();
        assert!(!consent("1.2.4"));
        assert!(check.permits("1.2.3", 2, "1.2.5", true, None));
        updates.saved(&check.host, id, &local).unwrap();
        assert!(!check.permits("1.2.3", 2, "1.2.5", true, None));
        check.status("TV confirmed 1.2.3. Checking for updates…");
        updates.report_version(id, "1.2.4");
        assert_eq!(
            updates.devices.lock().unwrap()[id].status.as_deref(),
            Some("TV confirmed 1.2.4.")
        );
        assert!(!check.same_target("1.2.3", 3));
        check.host.tv.disconnect(id, &check.session);
        assert!(!check.same_target("1.2.4", 3));
        Ok(())
    }

    enum Attempt {
        Timeout,
        LostWhileStaging,
        LostDuringPrepare,
        Ready,
    }

    #[tokio::test]
    async fn manual_install_can_finish_on_a_non_idle_library_report() -> Result<()> {
        exercise_install([Attempt::Ready]).await
    }

    #[tokio::test]
    async fn manual_install_retries_after_tv_ready_timeout_without_another_click() -> Result<()> {
        use Attempt::*;
        exercise_install([Timeout, LostWhileStaging, LostDuringPrepare, Ready]).await
    }

    async fn exercise_install(attempts: impl IntoIterator<Item = Attempt>) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut check = target(dir.path())?;
        check.address = Ipv4Addr::LOCALHOST.into();
        let id = &check.id;
        let mut tv = check.host.test_tv(id, &check.session);
        let pairing = json!([{"id":id, "name":"TV", "secret":protocol::random_hex::<32>(),
            "pairedAt":0, "lastSeen":0, "television":true}]);
        check
            .host
            .db
            .set_setting("phoneRemotePhones", &pairing.to_string())?;
        let updates = &check.host.updates;
        updates.report_version(id, "1.2.3");
        updates
            .saved(&check.host, id, &json!({"automatic":false}))
            .unwrap();
        updates
            .devices
            .lock()
            .unwrap()
            .get_mut(id)
            .unwrap()
            .available = Some("1.2.4".into());
        TvController(check.host.clone()).install(id, "1.2.4");
        let receipt = dir.path().join("tv.installed");
        use Attempt::*;
        for (index, attempt) in attempts.into_iter().enumerate() {
            let ready = matches!(attempt, Ready);
            let clicked = index == 0;
            let open = json!({"idle":false,"manualUpdateReady":true});
            if !clicked {
                assert!(updates.reserve(id, &open).is_none());
            }
            let (slot, request) = updates
                .reserve(id, &json!({"idle":!clicked,"manualUpdateReady":true}))
                .unwrap();
            check.request = request;
            if matches!(attempt, LostWhileStaging) {
                assert!(check.host.tv.disconnect(id, &check.session));
            }
            let prompt = json!({"confirm":"install","version":"1.2.4","automatic":false});
            let response = if ready {
                json!({"ok":true,"installed":"1.2.4","automatic":false})
            } else {
                json!({"ok":true,"available":"1.2.4","automatic":false,"status":DEFERRED})
            };
            let replies = format!("{prompt}\n{response}\n");
            let mut commands = Vec::new();
            let mut output = replies.as_bytes();
            let run = check.run_local(&receipt, "1.2.3", (&mut commands, &mut output));
            let respond = async {
                if matches!(attempt, LostWhileStaging) {
                    assert!(tv.try_recv().is_err());
                    return;
                }
                let msg = timeout(Duration::from_secs(2), tv.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(msg["type"], "tv-prepare");
                assert_eq!(msg["manual"], clicked);
                if matches!(attempt, LostDuringPrepare) {
                    assert!(check.host.tv.disconnect(id, &check.session));
                }
                // Even a late reply from the disconnected session must not
                // authorize installation. The new connection must prepare again.
                if matches!(attempt, Ready | LostDuringPrepare) {
                    updates.on_ready(id, &check.session, msg["nonce"].as_str().unwrap());
                }
            };
            let (result, ()) = tokio::join!(run, respond);
            result.unwrap();
            let sent = serde_json::Deserializer::from_slice(&commands)
                .into_iter::<Value>()
                .collect::<serde_json::Result<Vec<_>>>()?;
            assert_eq!(sent[0]["requested"], "1.2.4");
            assert_eq!(sent[1], json!({"allow":ready}));
            drop(slot);
            if matches!(attempt, LostWhileStaging | LostDuringPrepare) {
                check.session = protocol::random_hex::<16>();
                tv = check.host.test_tv(id, &check.session);
            }
            if !ready {
                assert!(!receipt.exists());
                assert!(updates.reserve(id, &json!({"idle":true})).is_none());
                let mut devices = updates.devices.lock().unwrap();
                let device = devices.get_mut(id).unwrap();
                assert_eq!(device.status.as_deref(), Some(DEFERRED));
                assert_eq!(device.requested.as_deref(), Some("1.2.4"));
                device.next = Some(Instant::now());
            }
        }
        assert_eq!(fs::read_to_string(receipt).await?, "1.2.4");
        let devices = updates.devices.lock().unwrap();
        assert!(devices[id].requested.is_none());
        assert!(devices[id].available.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn manage_tv_profile_preserves_receipts_and_never_falls_back_after_removal() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let mut check = target(dir.path())?;
        let id = &check.id;
        let folder = dir.path();
        fs::write(
            folder.join(format!("{id}.json")),
            b"invalid private enrollment",
        )
        .await?;
        fs::write(folder.join(format!("{id}.local")), b"protected by Windows").await?;
        let updates = &check.host.updates;
        updates.report_version(id, "1.2.3");
        updates
            .saved(&check.host, id, &json!({"automatic":false}))
            .unwrap();
        let receipt = folder.join(format!("{id}.installed"));
        check.record_install(&receipt, "1.2.4").await.unwrap();
        check.request = updates.reserve(id, &json!({"idle":true})).unwrap().1;
        check.check_enrollment(folder, "1.2.3").await.unwrap();
        let status = || updates.devices.lock().unwrap()[id].status.clone().unwrap();
        assert!(status().contains("still reports 1.2.3"));
        check.check_enrollment(folder, "1.2.4").await.unwrap();
        assert_eq!(status(), "TV confirmed 1.2.4.");
        fs::remove_file(folder.join(format!("{id}.local"))).await?;
        check.check_enrollment(folder, "1.2.4").await.unwrap();
        assert!(status().contains("Manage TV"));
        assert!(!TvController(check.host.clone()).info(id).local);
        Ok(())
    }

    #[test]
    fn setup_cannot_switch_pairings_or_install_over_a_connected_tv() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let check = target(dir.path())?;
        let address = "127.0.0.1";
        let mut wizard = Session {
            controller: TvController(check.host.clone()),
            paired: None,
            address: Some(address.into()),
            installed: false,
        };
        assert!(wizard.authorize("install", "", address).is_ok());
        let _rx = check.host.test_tv(&check.id, &check.session);
        assert!(wizard.authorize("install", "", address).is_err());
        assert!(wizard.authorize("save", &check.id, address).is_err());
        wizard.installed = true;
        assert!(wizard.authorize("save", &check.id, address).is_err());
        let pairing = json!([{"id":check.id,"name":"TV","secret":protocol::random_hex::<32>(),
            "pairedAt":0,"lastSeen":0,"television":true}]);
        check
            .host
            .db
            .set_setting("phoneRemotePhones", &pairing.to_string())?;
        assert!(wizard.authorize("save", &check.id, address).is_ok());
        wizard.paired = Some("other".into());
        assert!(wizard.authorize("save", &check.id, address).is_err());
        wizard.paired = Some(check.id.clone());
        assert!(wizard.authorize("save", &check.id, "127.0.0.2").is_err());
        assert!(wizard.authorize("save", &check.id, address).is_ok());
        check.host.tv.disconnect(&check.id, &check.session);
        assert!(wizard.authorize("save", &check.id, address).is_err());
        Ok(())
    }
}
