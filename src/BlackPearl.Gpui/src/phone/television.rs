//! Samsung TV discovery and control (PHONE-REMOTE.md). A TV is a separate
//! credential role. Its controller is a paired phone on a direct home route.
use super::*;
use protocol::Paired;
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr},
};

const PRESENCE: Duration = Duration::from_secs(12);
const LIFETIME: Duration = Duration::from_secs(120);

#[derive(Default)]
pub(super) struct Televisions {
    pub registry: Mutex<Registry>,
}

#[derive(Default)]
pub(super) struct Registry {
    listener: Option<Value>,
    changes: u64,
    invitation: Option<Invitation>,
    devices: HashMap<String, Device>,
    pending: HashMap<String, Pending>,
}

struct Invitation {
    code: String,
    owner: Option<String>,
    until: Instant,
}

pub(super) struct Endpoint {
    pub session: String,
    pub address: Option<IpAddr>,
    pub relayed: bool,
    pub out: mpsc::Sender<Value>,
}

struct Device {
    endpoint: Endpoint,
    secret: String,
    television: bool,
    control_tv: bool,
    report: Option<Report>,
}

struct Report {
    revision: i64,
    seen: Instant,
    state: Value,
}

struct Pending {
    sender: String,
    sender_session: String,
    target: String,
    target_session: String,
    request: i64,
    until: Instant,
}

impl Phone {
    pub fn tv_address(&self) -> Option<String> {
        let host = &self.running.as_ref()?.host;
        let registry = host.tv.registry.lock().unwrap();
        let listener = registry.listener.as_ref()?;
        let port = listener["port"].as_u64()?;
        let address = listener["addresses"]
            .as_array()?
            .iter()
            .filter_map(|s| s.as_str()?.parse::<Ipv4Addr>().ok())
            .find(Ipv4Addr::is_private)?;
        Some(format!("{address}:{port}"))
    }

    pub fn lan_loopback_only(&self) -> bool {
        self.running.as_ref().is_some_and(|w| {
            w.host
                .tv
                .registry
                .lock()
                .unwrap()
                .listener
                .as_ref()
                .is_some_and(|lan| lan["addresses"][0] == "127.0.0.1")
        })
    }

    pub fn enroll_tv(&self, code: &str) -> bool {
        self.running.as_ref().is_some_and(|w| {
            w.host
                .tv
                .registry
                .lock()
                .unwrap()
                .invite(&code.replace([' ', '-'], ""), None)
        })
    }

    pub fn connected(&self, id: &str) -> Option<bool> {
        let host = &self.running.as_ref()?.host;
        host.tv
            .registry
            .lock()
            .unwrap()
            .devices
            .get(id)
            .map(|d| d.endpoint.relayed)
    }

    pub fn has_player_state_recipients(&self) -> bool {
        self.running.as_ref().is_some_and(|w| {
            w.host
                .tv
                .registry
                .lock()
                .unwrap()
                .devices
                .values()
                .any(|d| !d.television)
        })
    }

    pub fn allow_tv_control(&self, id: &str, enabled: bool) -> Result<()> {
        self.change_pairing(id, Some(enabled))
    }

    pub fn forget(&self, id: &str) -> Result<()> {
        self.change_pairing(id, None)
    }

    // Like greet_device, commit and update the live grant under the same lock
    // used by invite. A concurrent lastSeen write cannot resurrect a grant.
    fn change_pairing(&self, id: &str, allowed: Option<bool>) -> Result<()> {
        let mut db = self.library.connect()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut devices: Vec<Paired> = store::get_json(&tx, "phoneRemotePhones")?;
        let index = devices
            .iter()
            .position(|d| d.id == id)
            .ok_or_else(|| anyhow::anyhow!("This device is no longer paired."))?;
        let removed_tv = allowed.is_none() && devices[index].television;
        if let Some(enabled) = allowed {
            devices[index].control_tv = enabled;
        } else {
            devices.remove(index);
        }
        store::put(&tx, "phoneRemotePhones", &serde_json::to_string(&devices)?)?;
        if let Some(worker) = &self.running {
            let host = &worker.host;
            let mut registry = host.tv.registry.lock().unwrap();
            tx.commit()?;
            registry.change(id, allowed);
            drop(registry);
            if allowed.is_none() {
                host.media.stop(id);
            }
            host.event(PhoneEvent::Changed);
        } else {
            tx.commit()?;
        }
        if removed_tv {
            if let Some(worker) = &self.running {
                worker.host.updates.forget(id);
            }
            tv_updates::local::remove(id);
        }
        Ok(())
    }
}

impl Registry {
    fn invite(&mut self, code: &str, owner: Option<&str>) -> bool {
        if self.listener.is_none() || !protocol::valid_hex(code, 32) {
            return false;
        }
        self.invitation = Some(Invitation {
            code: code.to_ascii_lowercase(),
            owner: owner.map(str::to_owned),
            until: Instant::now() + LIFETIME,
        });
        true
    }

    pub fn accepts(&self, code: &str, phones: &[Paired]) -> bool {
        self.invitation.as_ref().is_some_and(|i| {
            i.until > Instant::now()
                && i.code == code
                && i.owner.as_ref().is_none_or(|id| {
                    phones
                        .iter()
                        .any(|p| p.id == *id && !p.television && p.control_tv)
                })
        })
    }

    pub fn consume(&mut self) {
        self.invitation = None;
    }

    pub fn connect(&mut self, paired: &Paired, endpoint: Endpoint) {
        self.changes += 1;
        self.disconnect(&paired.id);
        self.devices.insert(
            paired.id.clone(),
            Device {
                endpoint,
                secret: paired.secret.clone(),
                television: paired.television,
                control_tv: paired.control_tv,
                report: None,
            },
        );
    }

    fn change(&mut self, id: &str, allowed: Option<bool>) {
        self.changes += 1;
        if allowed != Some(true) {
            if self.invitation.as_ref().and_then(|i| i.owner.as_deref()) == Some(id) {
                self.consume();
            }
            self.pending.retain(|_, p| p.sender != id);
        }
        if let Some(enabled) = allowed {
            if let Some(d) = self.devices.get_mut(id) {
                d.control_tv = enabled;
            }
        } else {
            self.disconnect(id);
        }
    }

    fn disconnect(&mut self, id: &str) {
        // Dropping the sole sender wakes the session loop, which closes its
        // RTC channels. A controller disconnect never stops TV playback.
        self.devices.remove(id);
        self.pending.retain(|_, p| p.sender != id && p.target != id);
    }

    fn home(&self, id: &str, session: &str) -> Option<&Device> {
        self.devices.get(id).filter(|d| {
            let e = &d.endpoint;
            e.session == session && !e.relayed && e.address.is_some() && !e.out.is_closed()
        })
    }

    fn controller(&self, id: &str, session: &str) -> Option<&Device> {
        self.home(id, session)
            .filter(|d| !d.television && d.control_tv)
    }

    fn active(&self, id: &str) -> Option<(&Endpoint, &Report)> {
        let d = self.devices.get(id)?;
        let report = d.report.as_ref()?;
        (d.television
            && report.seen.elapsed() < PRESENCE
            && self.home(id, &d.endpoint.session).is_some())
        .then_some((&d.endpoint, report))
    }

    fn targets(&self, paired: &[Paired], request: i64) -> Value {
        let mut remaining = 53_000_usize;
        // Reserve room for the IDs, session handles, names and envelope before
        // filling the optional state fields. Count UTF-8 bytes on the wire.
        let mut space = 65_536
            - json!({"type":"done","request":request,"targets":[]})
                .to_string()
                .len();
        let mut targets = vec![];
        for tv in paired.iter().filter(|p| p.television).take(32) {
            let mut target = json!({"id":tv.id,"name":tv.name});
            if let Some((endpoint, _)) = self.active(&tv.id) {
                target["session"] = json!(endpoint.session);
            }
            space = space.saturating_sub(target.to_string().len() + 1);
            targets.push(target);
        }
        for target in &mut targets {
            let Some((_, report)) = target["id"].as_str().and_then(|id| self.active(id)) else {
                continue;
            };
            let size = report.state.to_string().len();
            let cost = size + r#","state":"#.len();
            if size > remaining || cost > space {
                break;
            }
            remaining -= size;
            space -= cost;
            target["state"] = report.state.clone();
        }
        json!({"type":"done","request":request,"targets":targets})
    }

    fn command(&mut self, sender: &str, session: &str, msg: &Value, request: i64) -> Option<Value> {
        let target = msg["id"].as_str().unwrap_or_default();
        let Some((endpoint, _)) = self
            .active(target)
            .filter(|(e, _)| msg["session"] == e.session)
        else {
            return Some(tv_error(request, "TV disconnected. Select it again."));
        };
        if msg.to_string().len() > 4096
            || !matches!(
                msg["action"].as_str(),
                Some(
                    "play"
                        | "toggle"
                        | "seek"
                        | "skip"
                        | "previous"
                        | "next"
                        | "stop"
                        | "loop"
                        | "audio"
                        | "subtitle"
                        | "key"
                        | "search"
                )
            )
        {
            return Some(tv_error(request, "Unsupported TV action."));
        }
        let token = protocol::random_hex::<16>();
        let forwarded = json!({"type":"tv-command","controller":token,"request":request,
            "action":msg["action"],"value":msg["value"]});
        let target_session = endpoint.session.clone();
        let out = endpoint.out.clone();
        let now = Instant::now();
        self.pending.retain(|_, p| p.until > now);
        if self.pending.len() >= 128 || out.try_send(forwarded).is_err() {
            return Some(tv_error(request, "Wait for the TV to respond."));
        }
        self.pending.insert(
            token,
            Pending {
                sender: sender.into(),
                sender_session: session.into(),
                target: target.into(),
                target_session,
                request,
                until: now + LIFETIME,
            },
        );
        None
    }

    fn result(&mut self, id: &str, session: &str, msg: &Value, request: i64) {
        let token = msg["controller"].as_str().unwrap_or_default();
        if !self.pending.get(token).is_some_and(|p| {
            p.target == id
                && p.target_session == session
                && p.request == request
                && p.until > Instant::now()
        }) {
            return;
        }
        let pending = self.pending.remove(token).unwrap();
        let Some(sender) = self.controller(&pending.sender, &pending.sender_session) else {
            return;
        };
        let mut response = if let Some(error) = msg["error"].as_str() {
            tv_error(request, error)
        } else {
            json!({"type":"done","code":"tv","request":request})
        };
        response["target"] = json!(session);
        if response.to_string().len() > 65_536 {
            response["message"] = json!("TV could not complete this action.");
        }
        let _ = sender.endpoint.out.try_send(response);
    }
}

fn tv_error(request: i64, message: &str) -> Value {
    json!({"type":"error","request":request,"code":"tv","message":message})
}

impl Televisions {
    pub fn listen(&self, listener: Option<Value>) {
        self.registry.lock().unwrap().listener = listener;
    }

    pub fn advertised(&self) -> Option<Value> {
        self.registry.lock().unwrap().listener.clone()
    }

    pub fn online(&self, id: &str, session: &str) -> bool {
        self.registry
            .lock()
            .unwrap()
            .devices
            .get(id)
            .is_some_and(|d| d.endpoint.session == session)
    }

    pub fn stop(&self) {
        *self.registry.lock().unwrap() = Registry::default();
    }

    pub fn code(&self) -> Option<String> {
        self.registry
            .lock()
            .unwrap()
            .invitation
            .as_ref()
            .filter(|i| i.until > Instant::now())
            .map(|i| i.code.clone())
    }

    pub fn address(&self, id: &str, session: Option<&str>) -> Option<IpAddr> {
        let registry = self.registry.lock().unwrap();
        let session = session.unwrap_or(&registry.devices.get(id)?.endpoint.session);
        let device = registry.home(id, session)?;
        device.television.then_some(device.endpoint.address?)
    }

    pub fn paired_at(&self, address: IpAddr) -> Option<String> {
        let registry = self.registry.lock().unwrap();
        registry.devices.iter().find_map(|(id, d)| {
            (d.television
                && d.endpoint.address == Some(address)
                && registry.home(id, &d.endpoint.session).is_some())
            .then(|| id.clone())
        })
    }

    pub fn current(&self, id: &str, session: &str) -> bool {
        self.registry
            .lock()
            .unwrap()
            .home(id, session)
            .is_some_and(|d| d.television)
    }

    pub fn send(&self, id: &str, session: &str, msg: Value) -> bool {
        self.registry
            .lock()
            .unwrap()
            .home(id, session)
            .is_some_and(|d| d.television && d.endpoint.out.try_send(msg).is_ok())
    }

    pub fn disconnect(&self, id: &str, session: &str) -> bool {
        let mut registry = self.registry.lock().unwrap();
        if let Some(d) = registry.devices.get(id)
            && d.endpoint.session != session
        {
            return false;
        }
        registry.disconnect(id);
        true
    }

    pub fn route(&self, id: &str, session: &str, address: Option<IpAddr>, relayed: bool) {
        let mut registry = self.registry.lock().unwrap();
        if let Some(d) = registry.devices.get_mut(id)
            && !d.television
            && d.endpoint.session == session
        {
            d.endpoint.address = address;
            d.endpoint.relayed = relayed;
        }
    }

    pub fn allowed(&self, id: &str, session: &str, msg: &Value) -> bool {
        let registry = self.registry.lock().unwrap();
        let Some(d) = registry.home(id, session).filter(|d| d.television) else {
            return false;
        };
        match msg["type"].as_str() {
            Some("watch" | "prepare-stream") => msg.get("takeOver").is_none_or(|t| t == false),
            Some(
                "camera" | "browse" | "queues" | "progress" | "stream-stop" | "discard-stream"
                | "tv-state" | "tv-result" | "tv-ready" | "tv-subtitle-cancel",
            ) => true,
            Some(
                "mark-watched" | "hide-continue" | "tv-subtitle-search" | "tv-subtitle-download",
            ) => d.control_tv,
            _ => false,
        }
    }
}

impl Host {
    // A second window can change a grant. Do the SQLite read outside the
    // registry lock and never apply a stale snapshot over a newer local edit.
    pub(super) fn refresh_devices(&self) -> Result<Vec<Paired>> {
        let changes = self.tv.registry.lock().unwrap().changes;
        let paired = self.current_phones()?;
        let mut registry = self.tv.registry.lock().unwrap();
        if registry.changes == changes {
            let now = Instant::now();
            registry.pending.retain(|_, p| p.until > now);
            if registry
                .invitation
                .as_ref()
                .is_some_and(|i| !registry.accepts(&i.code, &paired))
            {
                registry.consume();
            }
            let mut updates = Vec::new();
            for (id, d) in &registry.devices {
                let access = paired
                    .iter()
                    .find(|p| p.id == *id && p.television == d.television && p.secret == d.secret)
                    .map(|p| p.control_tv);
                if access != Some(d.control_tv) {
                    updates.push((id.clone(), access));
                }
            }
            for (id, access) in updates {
                registry.change(&id, access);
                if access.is_none() {
                    self.media.stop(&id);
                }
                self.event(PhoneEvent::Changed);
            }
        }
        Ok(paired)
    }

    pub(super) fn is_tv(&self, id: &str) -> bool {
        self.tv
            .registry
            .lock()
            .unwrap()
            .devices
            .get(id)
            .is_some_and(|d| d.television)
    }

    pub(super) fn allow_resource(&self, id: &str, resource: &str) -> bool {
        if resource.starts_with("camera/") {
            return self.is_tv(id);
        }
        !self.is_tv(id)
            || ["art/", "stream/", "subtitle/"]
                .iter()
                .any(|p| resource.starts_with(p))
    }

    pub(super) fn tv_request(
        self: &Arc<Self>,
        id: &str,
        session: &str,
        msg: &Value,
    ) -> Option<Value> {
        let request = msg["request"].as_i64().unwrap_or_default();
        let kind = msg["type"].as_str()?;
        let mut registry = self.tv.registry.lock().unwrap();
        let Some(d) = registry.home(id, session) else {
            return Some(tv_error(
                request,
                "Connect directly on your PC’s home network.",
            ));
        };
        if d.television {
            let address = d.endpoint.address?;
            match kind {
                "tv-state" => {
                    let revision = msg["revision"].as_i64()?;
                    let device = registry.devices.get_mut(id)?;
                    if revision <= device.report.as_ref().map_or(-1, |r| r.revision)
                        || !msg["state"].is_object()
                        || msg["state"].to_string().len() > 12_000
                    {
                        return None;
                    }
                    device.report = Some(Report {
                        revision,
                        seen: Instant::now(),
                        state: msg["state"].clone(),
                    });
                    drop(registry);
                    self.updates.on_state(self, id, session, address, msg);
                }
                "tv-result" => registry.result(id, session, msg, request),
                "tv-ready" => {
                    drop(registry);
                    self.updates.on_ready(id, session, msg["nonce"].as_str()?);
                }
                _ => (),
            }
            return None;
        }
        if !d.control_tv {
            return Some(tv_error(
                request,
                "Allow TV control for this phone in PC Settings → Profile.",
            ));
        }
        match kind {
            "tv-enroll" => {
                if registry.invite(msg["code"].as_str().unwrap_or_default(), Some(id)) {
                    Some(json!({"type":"done","request":request}))
                } else {
                    Some(tv_error(
                        request,
                        "Check the TV code and the PC’s home-network listener.",
                    ))
                }
            }
            "tv-targets" => {
                drop(registry);
                let Ok(phones) = self.current_phones() else {
                    return Some(tv_error(request, "Cannot read paired devices."));
                };
                let registry = self.tv.registry.lock().unwrap();
                registry.controller(id, session)?;
                Some(registry.targets(&phones, request))
            }
            "tv-command" => registry.command(id, session, msg, request),
            _ => None,
        }
    }
}

// webrtc 0.14 keeps both candidates private. Its Display implementation for
// the selected pair is "(local) udp host IP:port <-> (remote) udp host IP:port".
// Treat unknown formats, relays and hostnames as ineligible for home access.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Route {
    pub relayed: bool,
    peer: Option<IpAddr>,
}

impl Route {
    pub fn selected(pair: &str) -> Self {
        fn candidate(s: &str) -> Option<(bool, IpAddr)> {
            let mut fields = s.split_ascii_whitespace();
            if !matches!(fields.next(), Some("udp" | "tcp")) {
                return None;
            }
            let relayed = match fields.next()? {
                "host" | "srflx" | "prflx" => false,
                "relay" => true,
                _ => return None,
            };
            let (addr, port) = fields.next()?.rsplit_once(':')?;
            if fields.next().is_some() || port.parse::<u16>().ok()? == 0 {
                return None;
            }
            Some((relayed, addr.parse::<IpAddr>().ok()?.to_canonical()))
        }

        let Some(((local, _), (remote, peer))) = pair
            .strip_prefix("(local) ")
            .and_then(|s| s.split_once(" <-> (remote) "))
            .and_then(|(local, remote)| candidate(local).zip(candidate(remote)))
        else {
            return Self::default();
        };
        Self {
            relayed: local || remote,
            peer: Some(peer),
        }
    }

    pub fn home(self, loopback_only: bool) -> Option<IpAddr> {
        let peer = self.peer.filter(|_| !self.relayed)?;
        if loopback_only && peer.is_loopback() {
            return Some(peer);
        }
        let interfaces = if_addrs::get_if_addrs().ok()?;
        if loopback_only {
            // Local diagnostic runs can also select the machine's own LAN IP.
            return interfaces
                .iter()
                .any(|nic| nic.ip() == peer)
                .then_some(peer);
        }
        let IpAddr::V4(ip) = peer else { return None };
        interfaces
            .iter()
            .any(|nic| {
                matches!(&nic.addr, if_addrs::IfAddr::V4(local)
                if same_home_network(ip, local.ip, local.prefixlen) && home_interface(nic))
            })
            .then_some(peer)
    }
}

fn same_home_network(peer: Ipv4Addr, local: Ipv4Addr, prefix: u8) -> bool {
    peer.is_private()
        && (1..=32).contains(&prefix)
        && (peer.to_bits() ^ local.to_bits()).leading_zeros() >= u32::from(prefix)
}

#[cfg(windows)]
fn home_interface(nic: &if_addrs::Interface) -> bool {
    use windows::Win32::NetworkManagement::{
        IpHelper::{GetIfEntry2, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211, MIB_IF_ROW2},
        Ndis::IfOperStatusUp,
    };
    let Some(index) = nic.index else { return false };
    let mut row = MIB_IF_ROW2 {
        InterfaceIndex: index,
        ..Default::default()
    };
    // SAFETY: row is a fully initialized, writable MIB_IF_ROW2 for this call.
    unsafe { GetIfEntry2(&mut row) }.is_ok()
        && row.OperStatus == IfOperStatusUp
        && matches!(row.Type, IF_TYPE_ETHERNET_CSMACD | IF_TYPE_IEEE80211)
}

#[cfg(target_os = "linux")]
fn home_interface(nic: &if_addrs::Interface) -> bool {
    // Wi-Fi and wired LAN both use ARPHRD_ETHER. Exclude loopback and
    // point-to-point tunnel devices, and require an operational link.
    let base = std::path::Path::new("/sys/class/net").join(&nic.name);
    let matches = |file: &str, value: &str| {
        std::fs::read_to_string(base.join(file)).is_ok_and(|text| text.trim() == value)
    };
    matches("type", "1") && (matches("operstate", "up") || matches("carrier", "1"))
}

#[cfg(not(any(target_os = "linux", windows)))]
fn home_interface(_: &if_addrs::Interface) -> bool {
    false
}

// Enforce byte limits on the original JSON before parsing erases whitespace
// and escapes. Unsupported actions still receive their numbered error.
pub(super) fn decode(bytes: &[u8]) -> Option<Value> {
    let mut msg: Value = serde_json::from_slice(bytes).ok()?;
    if msg["type"] == "tv-command" && bytes.len() > 4096 {
        msg["action"] = Value::Null;
    }
    if msg["type"] == "tv-state" && bytes.len() > 12_000 {
        #[derive(serde::Deserialize)]
        struct ReportBytes<'a> {
            #[serde(borrow)]
            state: &'a serde_json::value::RawValue,
        }
        if serde_json::from_slice::<ReportBytes>(bytes)
            .ok()?
            .state
            .get()
            .len()
            > 12_000
        {
            return None;
        }
    }
    Some(msg)
}

#[cfg(test)]
impl Host {
    pub(super) fn test_tv(&self, id: &str, session: &str) -> mpsc::Receiver<Value> {
        let (out, rx) = mpsc::channel(256);
        self.tv.registry.lock().unwrap().connect(
            &Paired {
                id: id.into(),
                secret: protocol::random_hex::<32>(),
                name: "Display".into(),
                television: true,
                control_tv: false,
                paired_at: 0,
                last_seen: 0,
            },
            Endpoint {
                session: session.into(),
                address: Some(Ipv4Addr::LOCALHOST.into()),
                relayed: false,
                out,
            },
        );
        rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio::time::timeout;
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    use webrtc::{
        api::{APIBuilder, setting_engine::SettingEngine},
        data_channel::RTCDataChannel,
        ice_transport::ice_candidate::RTCIceCandidateInit,
        peer_connection::{RTCPeerConnection, sdp::session_description::RTCSessionDescription},
    };

    fn fixture() -> Result<(tempfile::TempDir, Phone, Arc<Host>)> {
        let root = tempfile::tempdir()?;
        let db = Library::open(root.path())?;
        db.set_setting("phoneRemote", "on")?;
        let (tx, events) = ui::sync_channel(64);
        let host = Arc::new(Host::load(db.clone(), root.path().to_owned(), tx)?);
        let phone = Phone {
            library: db,
            root: root.path().to_owned(),
            running: Some(Worker {
                host: host.clone(),
                events,
                stop: oneshot::channel().0,
            }),
            status: String::new(),
            window: None,
            background: false,
        };
        Ok((root, phone, host))
    }

    // Real LAN signaling and remote-v1 on loopback. No room server or external ICE.
    struct Client {
        pc: RTCPeerConnection,
        channel: Arc<RTCDataChannel>,
        messages: mpsc::Receiver<Value>,
        session: String,
    }

    impl Client {
        async fn connect(
            url: &str,
            target: &str,
            phone: &str,
            key: &str,
            tv: bool,
        ) -> Result<Self> {
            let (mut socket, _) = connect_async(url).await?;
            let intro = json!({"type":if tv {"remote-tv"} else {"remote-phone"}, "target":target, "number":1});
            socket.send(Message::text(intro.to_string())).await?;
            let welcome: Value = serde_json::from_str(socket.next().await.unwrap()?.to_text()?)?;
            assert_eq!(welcome["type"], "remote-welcome");
            let ice: Value = serde_json::from_str(welcome["data"].as_str().unwrap())?;
            let session = ice["session"].as_str().unwrap().to_owned();
            let mut settings = SettingEngine::default();
            settings.set_include_loopback_candidate(true);
            settings.set_ip_filter(Box::new(|ip| ip == Ipv4Addr::LOCALHOST));
            let pc = APIBuilder::new()
                .with_setting_engine(settings)
                .build()
                .new_peer_connection(Default::default())
                .await?;
            let channel = pc.create_data_channel("remote-v1", None).await?;
            let (tx, messages) = mpsc::channel(32);
            channel.on_message(Box::new(move |msg| {
                let _ = tx.try_send(serde_json::from_slice(&msg.data).unwrap());
                Box::pin(async {})
            }));
            let (tx, mut opened) = oneshot::channel();
            channel.on_open(Box::new(move || {
                Box::pin(async move {
                    let _ = tx.send(());
                })
            }));
            let mut gathered = pc.gathering_complete_promise().await;
            pc.set_local_description(pc.create_offer(None).await?)
                .await?;
            let _ = gathered.recv().await;
            let mut offer = protocol::Signal {
                phone: phone.into(),
                session: session.clone(),
                kind: "sdp".into(),
                payload: serde_json::to_string(&pc.local_description().await.unwrap())?,
                auth: String::new(),
            };
            offer.sign_lan_offer(key);
            let signal = json!({"type":"signal","data":serde_json::to_string(&offer)?});
            socket.send(Message::text(signal.to_string())).await?;
            loop {
                let message = tokio::select! {
                    result = &mut opened => { result?; break },
                    message = socket.next() => message.unwrap()?,
                };
                let wire: Value = serde_json::from_str(message.to_text()?)?;
                if wire["type"] == "remote-online" {
                    continue;
                }
                let response: protocol::Signal =
                    serde_json::from_str(wire["data"].as_str().unwrap())?;
                let body: Value = serde_json::from_str(&response.payload)?;
                if response.kind == "sdp" {
                    pc.set_remote_description(RTCSessionDescription::answer(
                        body["sdp"].as_str().unwrap().to_owned(),
                    )?)
                    .await?;
                } else {
                    pc.add_ice_candidate(RTCIceCandidateInit {
                        candidate: body["candidate"].as_str().unwrap().to_owned(),
                        ..Default::default()
                    })
                    .await?;
                }
            }
            let mut client = Self {
                pc,
                channel,
                messages,
                session,
            };
            client
                .send(json!({"type":"hello","protocol":1,"television":!tv}))
                .await?;
            let hello = client.next("welcome").await?;
            assert_eq!(hello["app"], crate::VERSION);
            assert_eq!(
                hello["subtitleLanguages"]
                    .as_array()
                    .is_some_and(|codes| codes.contains(&json!("en"))),
                tv
            );
            assert_eq!(
                hello["features"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("tv-subtitles-v1")),
                tv
            );
            assert!(
                hello["features"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|f| f == "tv-targets-v1")
            );
            Ok(client)
        }

        async fn send(&self, message: Value) -> Result<()> {
            self.channel.send_text(message.to_string()).await?;
            Ok(())
        }

        async fn next(&mut self, kind: &str) -> Result<Value> {
            let message = timeout(Duration::from_secs(5), self.messages.recv())
                .await?
                .ok_or_else(|| anyhow::anyhow!("Closed while waiting for {kind}"))?;
            assert_eq!(message["type"], kind);
            Ok(message)
        }
    }

    #[tokio::test]
    async fn lan_invitation_and_signed_webrtc_sessions_keep_roles_separate() -> Result<()> {
        let (_root, phone, host) = fixture()?;
        let (url, listener) = transport::test_home(host.clone()).await?;
        host.pair();
        let saved = host.greet("pair", &host.code().unwrap(), "Phone")?;
        let mut controller = timeout(
            Duration::from_secs(15),
            Client::connect(&url, &host.id, &saved.id, &saved.secret, false),
        )
        .await??;
        controller.next("state").await?;
        assert!(
            host.tv.registry.lock().unwrap().devices[&saved.id]
                .endpoint
                .address
                .is_none()
        );
        let code = protocol::random_hex::<16>();
        let enroll = json!({"type":"tv-enroll","code": code, "request":1});
        controller.send(enroll.clone()).await?;
        assert_eq!(controller.next("error").await?["code"], "tv");
        phone.allow_tv_control(&saved.id, true)?;
        controller.send(enroll).await?;
        assert_eq!(controller.next("done").await?["request"], 1);
        let mut tv = timeout(
            Duration::from_secs(15),
            Client::connect(&url, "", "pair", &code, true),
        )
        .await??;
        tv.send(json!({"type":"pair","name":"Den"})).await?;
        let paired = tv.next("paired").await?;
        let id = paired["phoneId"].as_str().unwrap();
        assert!(host.tv.current(id, &tv.session));
        assert!(phone.has_player_state_recipients());
        assert_eq!(phone.connected(id), Some(false));
        assert!(host.tv.code().is_none());
        assert!(host.device_secret(id, false).is_none());
        assert_eq!(
            host.device_secret(id, true).as_deref(),
            paired["secret"].as_str()
        );
        tv.send(json!({"type":"tv-state","revision":1,"state":{"title":"Test"}}))
            .await?;
        for denied in [
            json!({"type":"watch","takeOver":true,"request":2}),
            json!({"type":"command","action":"mute"}),
            json!({"type":"play"}),
            json!({"type":"media-link"}),
            json!({"type":"listen"}),
            json!({"type":"tv-enroll"}),
            json!({"type":"tv-targets"}),
            json!({"type":"mark-watched"}),
            json!({"type":"tv-subtitle-search"}),
            json!({"type":"tv-subtitle-download"}),
        ] {
            tv.send(denied).await?;
            assert_eq!(tv.next("error").await?["code"], "not-allowed");
        }
        let search = json!({"type":"tv-subtitle-search","id":"missing","request":10});
        controller.send(search.clone()).await?;
        assert_eq!(controller.next("error").await?["code"], "not-allowed");
        phone.allow_tv_control(id, true)?;
        tv.send(search).await?;
        let missing = tv.next("error").await?;
        assert_eq!(missing["request"], 10);
        assert_eq!(missing["code"], "subtitles");
        assert!(
            missing["message"]
                .as_str()
                .unwrap()
                .contains("no longer available")
        );
        controller
            .send(json!({"type":"tv-targets","request":3}))
            .await?;
        let display = controller.next("done").await?["targets"][0].clone();
        assert_eq!(display["session"], tv.session);
        assert_eq!(display["state"]["title"], "Test");
        let value = json!({"id":"movie","positionMs":1234,"queue":{"id":"q","index":2}});
        controller.send(json!({"type":"tv-command","action":"play","id":id,"session":tv.session,"value":value,"request":4})).await?;
        let forwarded = tv.next("tv-command").await?;
        assert_eq!(forwarded["value"], value);
        tv.send(json!({"type":"tv-result","controller":forwarded["controller"],"request":4}))
            .await?;
        let reply = controller.next("done").await?;
        assert_eq!(reply["target"], tv.session);
        assert_eq!(reply["request"], 4);
        phone.forget(&saved.id)?;
        assert!(!phone.has_player_state_recipients());
        assert!(host.tv.current(id, &tv.session));
        controller.pc.close().await?;
        tv.pc.close().await?;
        listener.abort();
        Ok(())
    }

    fn home(session: &str) -> (Endpoint, mpsc::Receiver<Value>) {
        let (out, rx) = mpsc::channel(256);
        (
            Endpoint {
                session: session.into(),
                address: Some(Ipv4Addr::LOCALHOST.into()),
                relayed: false,
                out,
            },
            rx,
        )
    }

    #[test]
    fn old_phone_records_and_separate_expiring_invitations() -> Result<()> {
        let (_root, phone, host) = fixture()?;
        let id = protocol::random_hex::<16>();
        let secret = protocol::random_hex::<32>();
        host.db.set_setting(
            "phoneRemotePhones",
            &json!([{
                "id":id,"name":"Old","pairedAt":0,"lastSeen":0,"secret":secret
            }])
            .to_string(),
        )?;
        let (endpoint, _rx) = home("phone");
        let old = host.greet_device(&id, &secret, "", false, Some(endpoint))?;
        assert!(!old.television && !old.control_tv);
        assert!(host.device_secret(&id, true).is_none());
        assert!(host.greet_device(&id, &secret, "", true, None).is_err());
        host.pair();
        let qr = host.code().unwrap();
        let code = "abcdef1234567890".repeat(2);
        assert!(!phone.enroll_tv(&code));
        host.tv.listen(Some(
            json!({"port":47830,"addresses":["192.0.2.9","192.168.1.5"]}),
        ));
        assert_eq!(phone.tv_address().as_deref(), Some("192.168.1.5:47830"));
        assert!(!phone.enroll_tv(&"x".repeat(32)));
        assert!(phone.enroll_tv("ABCD-EF12 3456-7890 ABCD-EF12 3456-7890"));
        assert_eq!(host.device_secret("pair", true), Some(code.clone()));
        assert!(host.greet("pair", &code, "TV").is_err());
        assert!(host.greet_device("pair", &qr, "Phone", true, None).is_err());
        phone.allow_tv_control(&id, false)?;
        let (display, _receiver) = home("tv");
        let tv = host.greet_device("pair", &code, "Screen", true, Some(display))?;
        assert!(tv.television && !tv.control_tv);
        assert_eq!(host.code().as_deref(), Some(qr.as_str()));
        assert!(
            host.greet_device("pair", &code, "Screen", true, None)
                .is_err()
        );
        assert!(host.greet(&tv.id, &tv.secret, "").is_err());
        let saved: Value = serde_json::from_str(&host.db.setting("phoneRemotePhones")?.unwrap())?;
        assert_eq!(saved[1]["television"], true);
        assert_eq!(saved[1]["controlTv"], false);
        let invite = json!({"type":"tv-enroll","code":code});
        for revoke in [false, true] {
            phone.allow_tv_control(&id, true)?;
            assert_eq!(
                host.tv_request(&id, "phone", &invite).unwrap()["type"],
                "done"
            );
            if revoke {
                phone.forget(&id)?;
            } else {
                phone.allow_tv_control(&id, false)?;
            }
            assert_eq!(
                host.tv_request(&id, "phone", &invite).unwrap()["code"],
                "tv"
            );
            assert!(host.tv.code().is_none());
            assert!(
                host.greet_device("pair", &code, "Screen", true, None)
                    .is_err()
            );
        }
        assert!(phone.enroll_tv(&code));
        host.tv
            .registry
            .lock()
            .unwrap()
            .invitation
            .as_mut()
            .unwrap()
            .until = Instant::now();
        assert!(host.tv.code().is_none());
        assert!(
            host.greet_device("pair", &code, "Screen", true, None)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn camera_requires_a_current_tv_and_only_returns_selected_folder_contents() -> Result<()> {
        let (_root, _phone, host) = fixture()?;
        let _tv = host.test_tv("tv", "active");
        let data = tempfile::tempdir()?;
        let dir = data.path().join("Photos");
        std::fs::create_dir_all(dir.join("Trip"))?;
        std::fs::write(dir.join("clip.mov"), "")?;
        std::fs::write(dir.join("picture.jpg"), "")?;
        // The same Trip is both a subfolder and a separate camera root.
        // A slideshow of Photos must still include it exactly once.
        host.db
            .set_folders(&[dir.clone(), dir.join("Trip")].map(|root| {
                crate::library::LibraryFolder {
                    path: root.to_str().unwrap().into(),
                    kind: "Camera".into(),
                }
            }))?;
        let request = |msg: Value| catalog::request_for(&host, "tv", &msg, Some("active")).unwrap();
        let msg = json!({"type":"camera"});
        assert_eq!(
            catalog::request(&host, "phone", &msg).unwrap()["type"],
            "error"
        );
        assert_eq!(
            catalog::request_for(&host, "tv", &msg, Some("expired")).unwrap()["type"],
            "error"
        );
        let roots = request(msg);
        assert_eq!(roots["entries"][0]["title"], "Photos");
        assert!(
            !roots
                .to_string()
                .contains(data.path().file_name().unwrap().to_str().unwrap())
        );
        assert_eq!(
            request(json!({"type":"camera","folder":"unknown"}))["type"],
            "error"
        );
        let folder = &roots["entries"][0]["id"];
        let page = request(json!({"type":"camera","folder":folder}));
        assert_eq!(page["total"], 3);
        assert_eq!(page["entries"][0]["level"], "folder");
        assert_eq!(page["entries"][1]["level"], "video");
        assert_eq!(page["entries"][2]["level"], "photo");
        assert_eq!(
            request(json!({"type":"camera","folder":folder,"offset":2}))["entries"][0],
            page["entries"][2]
        );
        let id = page["entries"][1]["id"].as_str().unwrap();
        assert!(host.media.cameras.video(&host.db, "phone", id).is_none());
        assert!(host.media.cameras.video(&host.db, "tv", id).is_some());
        assert!(!host.allow_resource("phone", "camera/token/photo"));
        assert!(host.allow_resource("tv", "camera/token/photo"));
        let trip = &page["entries"][0]["id"];
        std::fs::write(dir.join("Trip/another.mov"), "")?;
        request(json!({"type":"camera","folder":trip, "keep":[folder]}));
        std::fs::create_dir_all(dir.join("Trip/Day 1/Evening"))?;
        std::fs::write(dir.join("Trip/Day 1/Evening/sunset.jpg"), "")?;
        let selected = request(json!({"type":"camera","folders":[trip]}));
        assert_eq!(selected["total"], 2);
        assert_eq!(selected["entries"][1]["title"], "sunset.jpg");
        let recursive = request(json!({"type":"camera","folders":[folder]}));
        assert_eq!(recursive["total"], 4);
        let multi = json!({"type":"camera","folders":[trip,folder,trip]});
        let slides = request(multi.clone());
        assert_eq!(slides, recursive);
        assert_eq!(slides["entries"][0]["title"], "another.mov");
        assert_eq!(slides["entries"][1]["id"], id);
        assert!(host.media.cameras.video(&host.db, "tv", id).is_some());
        assert_eq!(
            request(json!({"type":"camera","folders":[trip,folder,trip],"offset":2}))["entries"][0]
                ["title"],
            "picture.jpg"
        );
        assert_eq!(
            request(json!({"type":"camera","folders":[id]}))["type"],
            "error"
        );
        assert_eq!(
            request(json!({"type":"camera","folders":["unknown"]}))["type"],
            "error"
        );
        host.db.set_folders(&[])?;
        assert_eq!(request(multi)["type"], "error");
        assert!(host.media.cameras.video(&host.db, "tv", id).is_none());
        Ok(())
    }

    #[test]
    fn tv_role_is_an_allowlist_and_edit_permission_does_not_grant_pc_control() -> Result<()> {
        let (_root, _phone, host) = fixture()?;
        let _tv = host.test_tv("tv", "active");
        let allowed = |msg: Value| host.tv.allowed("tv", "active", &msg);
        for kind in [
            "browse",
            "queues",
            "watch",
            "stream-stop",
            "progress",
            "tv-state",
            "tv-ready",
            "tv-result",
        ] {
            assert!(allowed(json!({"type":kind})));
        }
        for edits in [false, true] {
            host.tv.registry.lock().unwrap().change("tv", Some(edits));
            for kind in [
                "mark-watched",
                "hide-continue",
                "tv-subtitle-search",
                "tv-subtitle-download",
            ] {
                assert_eq!(allowed(json!({"type":kind})), edits);
            }
            for kind in [
                "command",
                "clock",
                "listen",
                "play",
                "media-link",
                "versions",
                "choose-version",
                "title-search",
                "title-details",
                "title-add",
                "acquire-browse",
                "acquire-options",
                "acquire-start",
                "tv-command",
                "tv-enroll",
                "tv-targets",
                "new-action",
            ] {
                assert!(!allowed(json!({"type": kind})), "{kind}");
            }
            for bad in [json!(true), json!(null), json!(0), json!("false")] {
                assert!(!allowed(json!({"type":"watch","takeOver":bad})));
            }
            assert!(allowed(json!({"type":"watch","takeOver":false})));
            for resource in ["art/token/64", "stream/id/0", "subtitle/id/2"] {
                assert!(host.allow_resource("tv", resource));
            }
            for resource in ["file/id", "sound/id/0", "music/id/0"] {
                assert!(!host.allow_resource("tv", resource));
            }
        }
        assert!(!host.tv.allowed("tv", "old", &json!({"type":"browse"})));
        host.tv.disconnect("tv", "active");
        assert!(!allowed(json!({"type":"browse"})));
        Ok(())
    }

    #[test]
    fn only_direct_selected_ice_pairs_match_the_private_subnet() -> Result<()> {
        let normal = "(local) udp host 127.0.0.1:2411 <-> (remote) udp host ::ffff:127.0.0.1:5223";
        let direct = Route::selected(normal);
        assert_eq!(direct.home(true), Some(Ipv4Addr::LOCALHOST.into()));
        assert_eq!(direct.home(false), None);
        for malformed in ["", "127.0.0.1", "udp host 127.0.0.1", "udp relay"] {
            assert_eq!(Route::selected(malformed).home(true), None);
        }
        for which in ["(local)", "(remote)"] {
            let relay = Route::selected(
                &normal.replace(&format!("{which} udp host"), &format!("{which} udp relay")),
            );
            assert!(relay.relayed && relay.home(true).is_none());
        }
        let local = "172.17.9.2".parse()?;
        assert!(same_home_network("172.17.10.5".parse()?, local, 16));
        assert!(!same_home_network("172.17.10.5".parse()?, local, 24));
        assert!(!same_home_network("172.17.10.5".parse()?, local, 0));
        assert!(!same_home_network("172.32.5.2".parse()?, local, 8));
        Ok(())
    }

    #[test]
    fn stale_state_targets_and_results_cannot_cross_session_boundaries() -> Result<()> {
        let (_root, phone, host) = fixture()?;
        let (endpoint, mut replies) = home("controller");
        host.pair();
        let sender = host.greet_device(
            "pair",
            &host.code().unwrap(),
            "Phone",
            false,
            Some(endpoint),
        )?;
        phone.allow_tv_control(&sender.id, true)?;
        let mut screen = host.test_tv("tv", "session");
        let _other = host.test_tv("other", "s2");
        let command = json!({"type":"tv-command","session":"session","id":"tv","action":"seek","value":17,"request":5});
        let send = |msg: &Value| host.tv_request(&sender.id, "controller", msg);
        assert_eq!(send(&command).unwrap()["code"], "tv");
        let report = |revision| {
            host.tv_request(
                "tv",
                "session",
                &json!({"type":"tv-state","revision":revision,"state":{"n":revision}}),
            )
        };
        report(2);
        report(1);
        {
            let mut registry = host.tv.registry.lock().unwrap();
            assert_eq!(registry.active("tv").unwrap().1.state["n"], 2);
            registry
                .devices
                .get_mut("tv")
                .unwrap()
                .report
                .as_mut()
                .unwrap()
                .seen = Instant::now() - PRESENCE;
        }
        report(2);
        assert_eq!(send(&command).unwrap()["code"], "tv");
        report(3);
        let mut bad = command.clone();
        bad["session"] = json!("stale");
        assert_eq!(send(&bad).unwrap()["type"], "error");
        let padded = format!("{}{}", command, " ".repeat(4096));
        assert_eq!(
            send(&decode(padded.as_bytes()).unwrap()).unwrap()["type"],
            "error"
        );
        let padded = format!(
            r#"{{"type":"tv-state","revision":4,"state":{{{}}}}}"#,
            " ".repeat(12_000)
        );
        assert!(decode(padded.as_bytes()).is_none());
        assert!(send(&command).is_none());
        let mut result = json!({"type":"tv-result","controller":screen.try_recv()?["controller"],"request":5,"error":"Playback failed"});
        host.tv_request("other", "s2", &result);
        host.tv_request("tv", "old", &result);
        result["request"] = json!(6);
        host.tv_request("tv", "session", &result);
        assert!(replies.try_recv().is_err());
        result["request"] = json!(5);
        host.tv_request("tv", "session", &result);
        host.tv_request("tv", "session", &result);
        let failure = replies.try_recv()?;
        assert_eq!(failure["target"], "session");
        assert_eq!(failure["message"], "Playback failed");
        assert_eq!(failure["type"], "error");
        assert!(replies.try_recv().is_err());
        for expired in [true, false] {
            assert!(send(&command).is_none());
            result["controller"] = screen.try_recv()?["controller"].clone();
            if expired {
                host.tv
                    .registry
                    .lock()
                    .unwrap()
                    .pending
                    .values_mut()
                    .next()
                    .unwrap()
                    .until = Instant::now();
            } else {
                phone.allow_tv_control(&sender.id, false)?;
                phone.allow_tv_control(&sender.id, true)?;
            }
            host.tv_request("tv", "session", &result);
            assert!(replies.try_recv().is_err());
        }
        assert!(send(&command).is_none());
        result["controller"] = screen.try_recv()?["controller"].clone();
        let (replacement, mut fresh) = home("new");
        host.greet_device(&sender.id, &sender.secret, "", false, Some(replacement))?;
        host.tv_request("tv", "session", &result);
        assert!(fresh.try_recv().is_err() && replies.try_recv().is_err());
        Ok(())
    }
}
