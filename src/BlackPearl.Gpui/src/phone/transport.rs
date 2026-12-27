//! Signalling only. Both paths carry authenticated offers and ICE, never
//! commands, library entries or media data.
use super::{protocol::Signal, *};
use futures_util::{SinkExt, StreamExt};
use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, Ipv4Addr, SocketAddr},
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    accept_hdr_async_with_config, connect_async_with_config,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
        protocol::WebSocketConfig,
    },
};

#[cfg(test)]
mod tests;

fn limits() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(65536))
        .max_frame_size(Some(65536))
}

fn text(value: Value) -> Message {
    Message::Text(value.to_string().into())
}

#[derive(Clone)]
pub(super) struct Route {
    pub target: String,
    pub issued: Option<String>,
    pub television: bool,
    pub ice: Value,
    pub lan: Option<Value>,
    out: mpsc::Sender<Message>,
}
impl Route {
    pub fn send(&self, signal: &Signal) {
        let mut wire = json!({"type":"signal","data":serde_json::to_string(signal).unwrap()});
        if self.issued.is_none() {
            wire["target"] = json!(self.target)
        }
        if wire.to_string().len() <= 65536 {
            let _ = self.out.try_send(text(wire));
        }
    }
}

struct Link {
    phone: Arc<Mutex<String>>,
    signed_as: String,
    television: bool,
    key: String,
    target: String,
    candidates: mpsc::Sender<Value>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Link {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
struct Router {
    links: HashMap<String, Link>,
    seen: HashMap<String, VecDeque<String>>,
    rejected: VecDeque<String>,
}

impl Router {
    fn first_offer(&mut self, phone: &str, session: &str) -> bool {
        let seen = self.seen.entry(phone.to_ascii_lowercase()).or_default();
        if seen.iter().any(|id| id.eq_ignore_ascii_case(session)) {
            return false;
        }
        if seen.len() >= 64 {
            seen.pop_front();
        }
        seen.push_back(session.to_owned());
        true
    }

    fn receive(&mut self, host: &Arc<Host>, route: Route, data: &Value) -> bool {
        let Some(signal) = data
            .as_str()
            .and_then(|s| serde_json::from_str::<Signal>(s).ok())
        else {
            return false;
        };
        let lan = route.issued.is_some();
        if (route.television && !lan) || !signal.appropriate(&host.key, route.issued.as_deref()) {
            return false;
        }
        let session = signal.session.to_ascii_lowercase();
        let phone = signal.phone.to_ascii_lowercase();
        let existing = self.links.get(&session);
        let key = if let Some(link) = existing {
            if link.television != route.television
                || link.signed_as != phone
                || route.target != link.target
            {
                return false;
            }
            Some(link.key.clone())
        } else if signal.kind == "sdp" {
            host.device_secret(&phone, route.television)
        } else {
            return false;
        };
        if !key.as_ref().is_some_and(|k| signal.verify(k, lan)) {
            if !lan
                && signal.kind == "sdp"
                && (key.is_none() || phone == "pair")
                && !self.rejected.contains(&session)
            {
                if self.rejected.len() >= 128 {
                    self.rejected.pop_front();
                }
                self.rejected.push_back(session);
                route.send(&Signal {
                    kind: "rejected".into(),
                    payload: if phone == "pair" {
                        "pairing-expired"
                    } else {
                        "unknown-phone"
                    }
                    .into(),
                    auth: String::new(),
                    ..signal
                });
            }
            return false;
        }
        let Ok(payload) = serde_json::from_str::<Value>(&signal.payload) else {
            return false;
        };
        if let Some(link) = existing {
            if signal.kind == "ice" {
                let _ = link.candidates.try_send(payload);
            }
            return true;
        }
        if payload["type"] != "offer"
            || payload["sdp"].as_str().is_none_or(str::is_empty)
            || !self.first_offer(&phone, &session)
        {
            return false;
        }
        self.links.retain(|_, l| {
            !l.task.is_finished()
                && (phone == "pair" || !l.phone.lock().unwrap().eq_ignore_ascii_case(&phone))
        });
        if self.links.len() >= 16 {
            return false;
        }
        let key = key.unwrap();
        let identity = Arc::new(Mutex::new(phone.clone()));
        let (candidates, rx) = mpsc::channel(64);
        let target = route.target.clone();
        let television = route.television;
        let task = tokio::spawn(peer::serve(
            host.clone(),
            identity.clone(),
            route,
            signal,
            key.clone(),
            payload,
            rx,
        ));
        self.links.insert(
            session,
            Link {
                phone: identity,
                signed_as: phone,
                television,
                key,
                target,
                candidates,
                task,
            },
        );
        true
    }
}

type Routes = Arc<Mutex<Router>>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum LanState {
    Off,
    #[default]
    Starting,
    Waiting,
    Busy,
    Listening {
        port: u16,
        loopback: bool,
        addresses: Vec<String>,
    },
}

impl Phone {
    pub(crate) fn lan_state(&self) -> LanState {
        match &self.running {
            Some(worker) if self.active() => worker.host.lan.lock().unwrap().clone(),
            _ => LanState::Off,
        }
    }
}

impl Host {
    pub(super) fn wait_for_lan(&self) {
        self.set_lan(if bind_address().is_some() {
            LanState::Waiting
        } else {
            LanState::Off
        });
    }

    fn set_lan(&self, next: LanState) {
        let mut state = self.lan.lock().unwrap();
        if *state == next {
            return;
        }
        // Keep an open port visible in Settings while disconnected. Omit
        // unusable addresses from welcomes so phones retain the last good ones.
        self.tv.listen(match &next {
            LanState::Listening {
                port, addresses, ..
            } if !addresses.is_empty() => Some(json!({ "port": port, "addresses": addresses })),
            _ => None,
        });
        #[cfg(windows)]
        if self.background
            && let LanState::Listening {
                port,
                addresses,
                loopback: false,
            } = &next
        {
            // There is no Settings window to perform the initial read in tray mode.
            // Never delay the phone worker or window handoff for a COM call.
            let (port, address) = (*port, addresses.first().cloned());
            let _ = std::thread::Builder::new()
                .name("phone-firewall".into())
                .spawn(move || {
                    super::firewall::read(port, address.as_deref()).record(port);
                });
        }
        *state = next;
        self.event(PhoneEvent::Changed);
    }
}

pub(super) async fn run(host: Arc<Host>) {
    let routes = Routes::default();
    // Host::run holds the per-library lock. Own the listener here so dropping
    // this future closes its port before the next window can acquire the lock.
    tokio::select! {
        _ = lan(host.clone(), routes.clone()) => (),
        _ = server(host.clone(), routes.clone()) => (),
        _ = maintain(&host, &routes) => (),
    }
}

async fn maintain(host: &Host, routes: &Routes) {
    loop {
        sleep(Duration::from_secs(2)).await;
        host.expire();
        let Ok(phones) = host.refresh_devices() else {
            break;
        };
        routes.lock().unwrap().links.retain(|_, link| {
            if link.task.is_finished() {
                return false;
            }
            let id = link.phone.lock().unwrap();
            // A code is consumed before "paired" is delivered. Never
            // drop that in-flight reply. greet() rechecks expiration
            // atomically and ungreeted sessions have their own timeout.
            if *id == "pair" {
                return true;
            }
            let known = phones.iter().any(|p| {
                p.id.eq_ignore_ascii_case(&id)
                    && p.television == link.television
                    && (link.signed_as == "pair" || p.secret == link.key)
            }) || (link.signed_as == "pair"
                && host.device_secret(&id, link.television).is_some());
            if !known {
                host.media.stop(&id);
            }
            known
        });
        host.media.expire();
    }
}

async fn server(host: Arc<Host>, routes: Routes) {
    let mut delay = 1;
    let mut replaced = 60;
    let socket = format!("{}/remote", host.server.replacen("http", "ws", 1));
    loop {
        let began = Instant::now();
        let result = connect(&host, &socket, &routes, &mut delay).await;
        let wait = match result.as_deref() {
            Ok("closed") => {
                if began.elapsed() > Duration::from_secs(3600) {
                    replaced = 60
                }
                let wait = replaced;
                replaced = (replaced * 2).min(1800);
                host.status("Another BlackPearl with this library is using the phone remote. Retrying later.");
                wait
            }
            Ok("error") => {
                host.status("The room server refused phone access. Check that the server supports BlackPearl Mobile.");
                120
            }
            _ => {
                host.status("Can't reach the room server. Retrying.");
                let wait = delay;
                delay = (delay * 2).min(60);
                wait
            }
        };
        sleep(Duration::from_secs(wait)).await;
    }
}

async fn connect(host: &Arc<Host>, url: &str, routes: &Routes, delay: &mut u64) -> Result<String> {
    let (mut socket, _) = timeout(
        Duration::from_secs(15),
        connect_async_with_config(url, Some(limits()), true),
    )
    .await??;
    socket
        .send(text(json!({"type":"remote-pc","data":host.key,"number":1})))
        .await?;
    let (out, mut outgoing) = mpsc::channel::<Message>(128);
    let mut welcome = None;
    let mut ping = tokio::time::interval(Duration::from_secs(20));
    ping.tick().await;
    let mut heard = Instant::now();
    loop {
        let msg = tokio::select! {
            Some(answer)=outgoing.recv()=>{socket.send(answer).await?;continue;}
            _=ping.tick()=>{
                ensure!(welcome.is_some() && heard.elapsed()<Duration::from_secs(60),"Server timed out");
                socket.send(text(json!({"type":"ping","number":1}))).await?;
                continue
            }
            msg=socket.next()=>msg,
        };
        let Some(msg) = msg else { break };
        heard = Instant::now();
        let Message::Text(body) = msg? else { continue };
        let Ok(wire) = serde_json::from_str::<Value>(&body) else {
            continue;
        };
        match wire["type"].as_str() {
            Some("remote-welcome") if welcome.is_none() => {
                ensure!(
                    wire["target"]
                        .as_str()
                        .is_some_and(|id| id.eq_ignore_ascii_case(&host.id)),
                    "Wrong PC"
                );
                welcome = Some(serde_json::from_str::<Value>(
                    wire["data"].as_str().unwrap_or("{}"),
                )?);
                *delay = 1;
                let domain = url::Url::parse(url)?;
                host.status(&format!(
                    "Ready. Phones reach this PC through {}.",
                    domain.host_str().unwrap_or("the room server")
                ));
            }
            Some("signal") => {
                if let (Some(target), Some(ice)) = (
                    wire["sender"]
                        .as_str()
                        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.starts_with("lan:")),
                    welcome.as_ref(),
                ) {
                    let route = Route {
                        target: target.into(),
                        issued: None,
                        television: false,
                        ice: ice.clone(),
                        lan: None,
                        out: out.clone(),
                    };
                    routes.lock().unwrap().receive(host, route, &wire["data"]);
                }
            }
            Some(kind @ ("closed" | "error")) => return Ok(kind.to_owned()),
            _ => (),
        }
    }
    Ok(String::new())
}

fn addresses() -> Vec<String> {
    // Ask the OS which address it would use for an outbound packet. UDP
    // connect selects a route without sending a packet.
    let primary = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .ok()
        .and_then(|socket| {
            socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
            Some(socket.local_addr().ok()?.ip())
        });
    let mut list = Vec::new();
    for iface in if_addrs::get_if_addrs().unwrap_or_default() {
        if let IpAddr::V4(addr) = iface.ip()
            && !addr.is_loopback()
            && !addr.is_link_local()
            && !addr.is_unspecified()
            && !list.contains(&addr)
        {
            list.push(addr);
        }
    }
    list.sort_by_key(|a| (primary != Some((*a).into()), !a.is_private()));
    list.into_iter().take(8).map(|a| a.to_string()).collect()
}

fn bind_address() -> Option<Ipv4Addr> {
    let value = crate::profile::setting("PHONE_LAN").unwrap_or_default();
    mode_address(&value.to_string_lossy(), cfg!(debug_assertions))
}

fn mode_address(mode: &str, debug: bool) -> Option<Ipv4Addr> {
    let mode = mode.trim();
    if mode.eq_ignore_ascii_case("off") {
        None
    } else if mode.eq_ignore_ascii_case("loopback") || (debug && mode.is_empty()) {
        Some(Ipv4Addr::LOCALHOST)
    } else {
        Some(Ipv4Addr::UNSPECIFIED)
    }
}

async fn lan(host: Arc<Host>, routes: Routes) {
    let Some(ip) = bind_address() else {
        host.set_lan(LanState::Off);
        return std::future::pending().await;
    };
    host.set_lan(LanState::Starting);
    let (listener, port) = listen(&host, ip, 47830..=47839, Duration::from_secs(30)).await;
    tokio::select! {
        _ = refresh_addresses(&host, port), if !ip.is_loopback() => (),
        _ = home(host.clone(), routes, listener) => (),
    }
}

async fn listen(
    host: &Host,
    ip: Ipv4Addr,
    ports: impl Iterator<Item = u16> + Clone,
    retry: Duration,
) -> (TcpListener, u16) {
    let saved = host
        .db
        .setting("phoneRemoteLanPort")
        .ok()
        .flatten()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|p| ports.clone().any(|port| port == *p))
        .or_else(|| ports.clone().next());
    let choices = saved.into_iter().chain(ports.filter(|p| Some(*p) != saved));
    loop {
        for port in choices.clone() {
            if let Ok(listener) = TcpListener::bind((ip, port)).await {
                if Some(port) != saved {
                    let _ = host.db.set_setting("phoneRemoteLanPort", &port.to_string());
                }
                if ip.is_loopback() {
                    host.set_lan(LanState::Listening {
                        port,
                        loopback: true,
                        addresses: vec![ip.to_string()],
                    });
                }
                return (listener, port);
            }
        }
        host.set_lan(LanState::Busy);
        sleep(retry).await;
    }
}

async fn refresh_addresses(host: &Host, port: u16) {
    loop {
        let addresses = tokio::task::spawn_blocking(addresses)
            .await
            .unwrap_or_default();
        host.set_lan(LanState::Listening {
            port,
            loopback: false,
            addresses,
        });
        sleep(Duration::from_secs(15)).await;
    }
}

#[cfg(test)]
pub(super) async fn test_home(host: Arc<Host>) -> Result<(String, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    host.set_lan(LanState::Listening {
        port: address.port(),
        loopback: true,
        addresses: vec![address.ip().to_string()],
    });
    let task = tokio::spawn(home(host, Routes::default(), listener));
    Ok((format!("ws://{address}/remote"), task))
}

async fn accept<F>(mut next: impl FnMut() -> F) -> (TcpStream, SocketAddr)
where
    F: Future<Output = std::io::Result<(TcpStream, SocketAddr)>>,
{
    loop {
        if let Ok(client) = next().await {
            return client;
        }
        // A connection abort or temporary resource shortage must not
        // stop the listener or the independent room-server link.
        sleep(Duration::from_millis(100)).await;
    }
}

async fn home(host: Arc<Host>, routes: Routes, listener: TcpListener) {
    struct Client {
        ip: IpAddr,
        proven: Arc<AtomicBool>,
        handle: tokio::task::AbortHandle,
    }
    let mut clients: Vec<Client> = vec![];
    let mut tasks = JoinSet::new();
    loop {
        let (socket, address) = accept(|| listener.accept()).await;
        while tasks.try_join_next().is_some() {}
        clients.retain(|c| !c.handle.is_finished());
        let mut pending = HashMap::new();
        for c in &clients {
            if !c.proven.load(Ordering::Acquire) {
                *pending.entry(c.ip).or_insert(0) += 1;
            }
        }
        let ip = address.ip();
        if pending.get(&ip).copied().unwrap_or(0) >= 4 {
            continue;
        }
        if clients.len() >= 8 {
            let Some((&worst, _)) = pending.iter().max_by_key(|(_, n)| **n) else {
                continue;
            };
            let Some(index) = clients
                .iter()
                .position(|c| c.ip == worst && !c.proven.load(Ordering::Acquire))
            else {
                continue;
            };
            clients.remove(index).handle.abort();
        }
        let proven = Arc::new(AtomicBool::new(false));
        let handle = tasks.spawn(timeout(
            Duration::from_secs(21600),
            local_socket(host.clone(), routes.clone(), socket, proven.clone()),
        ));
        clients.push(Client { ip, proven, handle });
    }
}

async fn local_socket(
    host: Arc<Host>,
    routes: Routes,
    socket: TcpStream,
    proven: Arc<AtomicBool>,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let (mut ws, hello) = timeout(Duration::from_secs(10), async {
        let mut buf = [0; 8192];
        loop {
            let n = socket.peek(&mut buf).await?;
            if buf[..n].windows(4).any(|s| s == b"\r\n\r\n") {
                break;
            }
            ensure!(n != 0 && n < buf.len(), "Invalid request");
            sleep(Duration::from_millis(10)).await;
        }
        let mut ws = accept_hdr_async_with_config(
            socket,
            |req: &Request, res: Response| {
                if req.uri().path_and_query().map(|path| path.as_str()) == Some("/remote") {
                    Ok(res)
                } else {
                    Err(tokio_tungstenite::tungstenite::http::Response::builder()
                        .status(404)
                        .body(None)
                        .unwrap())
                }
            },
            Some(limits()),
        )
        .await?;
        let Some(Ok(Message::Text(body))) = ws.next().await else {
            anyhow::bail!("Missing introduction")
        };
        let hello = serde_json::from_str::<Value>(&body)?;
        Ok::<_, anyhow::Error>((ws, hello))
    })
    .await??;
    let television = hello["type"] == "remote-tv";
    let target_ok = hello["target"]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case(&host.id))
        || (television && (hello["target"].is_null() || hello["target"] == ""));
    if (!television && hello["type"] != "remote-phone") || hello["number"] != 1 || !target_ok {
        let reason = if hello["number"] != 1 {
            "Update BlackPearl and BlackPearl Mobile."
        } else {
            "This is another PC."
        };
        ws.send(text(json!({"type":"error","text":reason}))).await?;
        return Ok(());
    }
    let session = protocol::lan_session(&host.key);
    let target = protocol::random_hex::<16>();
    let ice = json!({"iceServers":[],"forceRelay":false,"session":session});
    ws.send(text(
        json!({"type":"remote-welcome","target":target,"data":ice.to_string()}),
    ))
    .await?;
    ws.send(text(json!({"type":"remote-online"}))).await?;
    let (out, mut outgoing) = mpsc::channel(128);
    let route = Route {
        target: format!("lan:{target}"),
        issued: Some(session.clone()),
        television,
        ice,
        lan: host.tv.advertised(),
        out,
    };
    let mut budget = 120f64;
    let mut last = Instant::now();
    let mut check = tokio::time::interval(Duration::from_secs(2));
    loop {
        let msg = tokio::select! {
            _=tokio::time::sleep_until(deadline),if !proven.load(Ordering::Acquire)=>break,
            _=check.tick()=>{if proven.load(Ordering::Acquire) && !routes.lock().unwrap().links.contains_key(&session){break} continue}
            Some(answer)=outgoing.recv()=>{ws.send(answer).await?;continue}
            msg=ws.next()=>msg,
        };
        budget = (budget + last.elapsed().as_secs_f64() * 60.).min(120.) - 1.;
        last = Instant::now();
        let Some(Ok(Message::Text(body))) = msg else {
            break;
        };
        if budget < 0. {
            break;
        }
        let wire: Value = serde_json::from_str(&body)?;
        if wire["type"] == "ping" {
            ws.send(text(json!({"type":"pong","number":wire["number"].as_i64().unwrap_or(0),"data":chrono::Utc::now().timestamp_millis().to_string()}))).await?;
        } else if wire["type"] == "signal"
            && routes
                .lock()
                .unwrap()
                .receive(&host, route.clone(), &wire["data"])
        {
            proven.store(true, Ordering::Release);
        }
    }
    Ok(())
}
