//! A session has one serialized control loop. WebSocket messages establish
//! identity and the roster. No file bytes, paths or playback go to discovery.
use super::catalog::{Catalog, Offers};
use super::{cache, conversion, queues};
use super::{
    media::{Bridge, Local, Switch, SwitchLead},
    peer::{self, Peer},
    protocol::*,
    voice::{Audio, Devices},
};
use anyhow::{Result, anyhow, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    net::TcpStream,
    sync::mpsc,
    time::{interval, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
#[derive(Clone)]
pub(super) struct Entry {
    pub cache_dir: std::path::PathBuf,
    pub address: String,
    pub name: String,
    pub room: Option<String>,
    pub key: Option<String>,
    pub room_name: Option<String>,
    pub quality: &'static str,
    pub controls: bool,
    pub last: Option<LastSession>,
}
impl Entry {
    fn enter(&self) -> Wire {
        Wire::new("enter").with_text(self.name.trim()).with(&json!({
            "protocol":2,"room":self.room,"key":self.key,"roomName":self.room_name,"temporary":false
        }))
    }
}

#[derive(Deserialize, Clone)]
pub(super) struct Presence {
    pub name: Option<String>,
    pub people: Vec<String>,
}

fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?)
}
async fn body(mut response: reqwest::Response) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= 262144,
            "Room server response too large."
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
pub(super) async fn presence(saved: Vec<(String, String)>) -> HashMap<String, Presence> {
    let mut result = HashMap::new();
    let Ok(client) = http() else { return result };
    let mut groups: HashMap<String, Vec<String>> = HashMap::new();
    for (address, code) in saved {
        if let Ok(server) = server(&address)
            && hex(&code, 24)
        {
            groups.entry(server).or_default().push(code);
        }
    }
    for (address, codes) in groups {
        for chunk in codes.chunks(32) {
            if let Ok(response) = client
                .post(format!("{address}/presence"))
                .json(chunk)
                .send()
                .await
                && response.status().is_success()
                && let Ok(data) = body(response).await
                && let Ok(found) = serde_json::from_slice::<HashMap<String, Presence>>(&data)
            {
                for (code, presence) in found {
                    if chunk.contains(&code)
                        && presence.people.len() <= 8
                        && presence.people.iter().all(|p| valid_name(p, 40))
                    {
                        result.insert(format!("{address}#{code}"), presence);
                    }
                }
            }
        }
    }
    result
}

#[derive(Debug)]
struct Rejected(String);
impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Rejected {}

async fn connect(entry: &Entry) -> Result<(Socket, Welcome)> {
    let address = server(&entry.address)?;
    ensure!(
        valid_name(&entry.name, 40),
        "Enter a display name between 1 and 40 characters in Settings."
    );
    ensure!(
        entry
            .room_name
            .as_deref()
            .is_none_or(|n| valid_name(n, 100)),
        "Enter a room name between 1 and 100 characters."
    );
    ensure!(
        entry.room.as_deref().is_none_or(|s| hex(s, 24)),
        "Invalid room code."
    );
    let response = http()?
        .get(format!("{address}/health"))
        .send()
        .await
        .map_err(|_| anyhow!("Could not reach the room server. Check the address in Settings."))?;
    let content = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    ensure!(
        !response.status().is_redirection() && !content.starts_with("text/html"),
        "This address is a web page. Check the room server address in Settings."
    );
    if response.status().is_success() && content.starts_with("application/json") {
        let health: Value = serde_json::from_slice(&body(response).await?)?;
        match health["protocol"].as_i64() {
            Some(1) => bail!("This room server hasn't been updated for the new rooms yet."),
            Some(n) if n > 2 => {
                bail!("This room server needs a newer BlackPearl. Update the app to use rooms.")
            }
            _ => {}
        }
    }
    let url = format!("ws{}/room", &address[4..]);
    let config = WebSocketConfig::default()
        .max_frame_size(Some(65536))
        .max_message_size(Some(65536));
    let (mut socket, _) = connect_async_with_config(url, Some(config), true)
        .await
        .map_err(|_| anyhow!("Could not open the connection to the room service."))?;
    send(&mut socket, &entry.enter()).await?;
    let first = receive(&mut socket).await?;
    if first.kind != "welcome" {
        let reason = first
            .text
            .unwrap_or_else(|| "Could not enter this room.".into());
        if matches!(first.kind.as_str(), "error" | "closed") {
            return Err(Rejected(reason).into());
        }
        bail!("{reason}")
    }
    let welcome: Welcome = first.read()?;
    ensure!(
        hex(&welcome.room, 24)
            && entry.room.as_ref().is_none_or(|code| *code == welcome.room)
            && hex(&welcome.peer, 32)
            && welcome.ice_servers.len() <= 64,
        "Invalid room identity."
    );
    Ok((socket, welcome))
}

async fn receive(socket: &mut Socket) -> Result<Wire> {
    loop {
        match socket.next().await {
            Some(Ok(Message::Text(text))) => return Ok(serde_json::from_str(&text)?),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            _ => bail!("The room service disconnected. Rejoin the room to reconnect."),
        }
    }
}
async fn send(socket: &mut Socket, msg: &Wire) -> Result<()> {
    timeout(
        Duration::from_secs(5),
        socket.send(Message::Text(msg.encode()?.into())),
    )
    .await??;
    Ok(())
}

// Do not retire a working peer connection on a failed health check, an
// incomplete handshake or a slow room server. Only a fresh roster authorizes
// replacing it. Dropping this future on Leave cancels sleep and socket I/O.
type Recovery = futures_util::future::BoxFuture<'static, Result<(Socket, Welcome, Wire)>>;
async fn recover(
    entry: Entry,
    tx: async_channel::Sender<Update>,
) -> Result<(Socket, Welcome, Wire)> {
    let mut delay = 2;
    loop {
        tokio::time::sleep(Duration::from_secs(delay)).await;
        let attempt = async {
            let (mut socket, me) = connect(&entry).await?;
            loop {
                let msg = receive(&mut socket).await?;
                match msg.kind.as_str() {
                    "snapshot" => {
                        let roster: Snapshot = msg.read()?;
                        ensure!(
                            roster.valid() && roster.permitted(&me.peer),
                            "Invalid room membership."
                        );
                        return Ok((socket, me, msg));
                    }
                    "closed" => {
                        return Err(Rejected(
                            msg.text.unwrap_or_else(|| "This room is closed.".into()),
                        )
                        .into());
                    }
                    _ => {}
                }
            }
        };
        match timeout(Duration::from_secs(20), attempt).await {
            Ok(Ok(connection)) => return Ok(connection),
            Ok(Err(e)) if e.is::<Rejected>() => return Err(e),
            _ => {
                delay = (delay * 2).min(30);
                let _ = tx.try_send(Update::Status(format!(
                    "Reconnecting to the room service in {delay} seconds…"
                )));
            }
        }
    }
}

pub(super) enum Command {
    Subtitle(String, std::path::PathBuf),
    Quality(&'static str),
    Queues(queues::Request),
    Share(Option<Arc<Offers>>),
    EndLibrarySession,
    Catalog(String, Wire),
    Send(Wire),
    Start(String, String, i64),
    Voice(Option<Devices>),
    Mute(bool),
}
pub(super) enum Update {
    Buffer(Arc<cache::Progress>),
    ReceiveRate(Option<(String, i64)>, Option<(String, i64)>),
    GuestRate(Option<i64>),
    Assets(Vec<(String, String, String)>),
    Quality(u32, Option<String>, bool),
    Queues(Value),
    QueueEdit(String, String, Value),
    QueueRefused(String),
    Browser(Option<super::catalog::Visitor>),
    Pointer(String, Option<super::catalog::Pointer>),
    Sharing(String, bool),
    CatalogEnded(String),
    Catalog(String, Wire),
    Joined(Welcome),
    State(Box<Snapshot>, Box<Snapshot>, i64),
    Open {
        source: String,
        media: Media,
        position_ms: i64,
        playing: bool,
        prepared: Option<SwitchLead>,
        streaming: bool,
        converted: bool,
    },
    Stop,
    Status(String),
    Voice(bool, bool),
    Ended(String),
}
pub(super) fn start(entry: Entry, tx: async_channel::Sender<Update>) -> mpsc::Sender<Command> {
    let (request, mut commands) = mpsc::channel(128);
    std::thread::spawn(move || {
        let result = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(anyhow::Error::from)
            .and_then(|runtime| runtime.block_on(run(entry, &mut commands, tx.clone())));
        if let Err(error) = result {
            let _ = tx.send_blocking(Update::Ended(error.to_string()));
        }
    });
    request
}

pub(super) async fn run(
    entry: Entry,
    commands: &mut mpsc::Receiver<Command>,
    tx: async_channel::Sender<Update>,
) -> Result<()> {
    let (socket, me) = tokio::select! {
        result=timeout(Duration::from_secs(20),connect(&entry))=>result.map_err(|_|anyhow!("Room connection timed out. Rejoin to reconnect."))??,
        _=tx.closed()=>return Ok(()),
    };
    tx.send(Update::Joined(me.clone()))
        .await
        .map_err(|_| anyhow!("Room closed"))?;
    let (events, mut peers) = mpsc::channel(512);
    let (microphone, mut frames) = mpsc::channel(32);
    let mut session = Session {
        queues: Default::default(),
        catalog: Default::default(),
        conversion: None,
        prepare_until: Instant::now(),
        recovery: None,
        last_discovery: Instant::now(),
        restore: None,
        entry,
        socket,
        me,
        tx,
        events,
        peers: HashMap::new(),
        attempts: HashMap::new(),
        next: now_ms(),
        roster: Snapshot::default(),
        host: Coordinator::default(),
        state: Snapshot::default(),
        clock: Clock::new(now_ms()),
        sequence: 0,
        received: 0,
        host_features: 0,
        local: None,
        pending: None,
        bridge: None,
        switch: None,
        lead: Default::default(),
        buffers: Default::default(),
        microphone,
        audio: None,
        muted: false,
        spoken: None,
    };
    let mut timer = interval(Duration::from_secs(2));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut tick = 0;
    loop {
        session.catalog.advance();
        tokio::select! {
            result=async {session.catalog.running.as_mut().unwrap().await}, if session.catalog.running.is_some()=>{
                session.catalog.running=None;
                if let Ok(done)=result {session.catalog_ready(done).await;}
            }
            _=session.tx.closed()=>break,
            command=commands.recv()=>match command{
                None =>break,
                Some(command)=>if let Err(e)=session.command(command).await{session.status(e.to_string());}
            },
            packet=receive(&mut session.socket),if session.recovery.is_none()=>match packet{
                Ok(message)=>{session.last_discovery=Instant::now(); session.discovery(message).await?;},
                Err(_)=>session.discovery_lost(),
            },
            result=async {session.recovery.as_mut().unwrap().await}, if session.recovery.is_some()=>{
                let (socket, me, roster)=result?;
                session.reconnected(socket, me, roster).await?;
            },
            // Let guests start on the file if the encoder or subtitle extraction
            // is slow. The same job can still offer a smooth switch later.
            _=tokio::time::sleep_until(session.prepare_until.into()),
                if session.me.host && session.host.state.stream.as_ref().is_some_and(|s| s.preparing)=>{
                session.host.state.stream = None;
                session.publish().await?;
            },
            result=async {session.conversion.as_mut().unwrap().task.as_mut().unwrap().await},
                if session.me.host && session.conversion.as_ref().is_some_and(|job|job.task.is_some())=>{
                session.conversion.as_mut().unwrap().task=None;
                let prepared=result?;
                if let Some(local)=session.local.as_mut(){
                    session.host.state.stream=prepared.offer.as_ref().map(|offer|offer.stream.clone());
                    Arc::make_mut(local).converter=prepared.offer;
                    session.update(Update::Quality(prepared.class,prepared.notice,prepared.failed)).await?;
                    session.publish().await?;
                }
            },
            start=async {
                session.switch.as_mut().unwrap().wait(
                    session.bridge.as_ref().unwrap(),
                    session.state.playback.as_ref().unwrap(),
                    &session.clock,
                    &session.lead,
                ).await
            }, if session.switch.as_ref().is_some_and(|s| s.matches_tracks(session.state.tracks.as_ref()))=>{
                session.bridge = Some(session.switch.take().unwrap().bridge);
                let playback = session.state.playback.as_ref().unwrap();
                session.open_media(
                    session.state.media.as_ref().unwrap(),
                    start.unwrap_or_else(|| playback.target(session.clock.now())),
                    playback.playing,
                    start.map(|_| session.lead.clone()),
                ).await?;
            },
            Some(event)=peers.recv()=>{
                let id=event.peer.clone();
                if session.peer(event).await.is_err(){session.disconnect(&id).await?;}
            }
            Some(data)=frames.recv()=>session.transmit(data).await,
            _=timer.tick()=>{tick+=1; session.tick(tick).await?;}
        }
    }
    for peer in session.peers.values().filter(|p| p.negotiated) {
        let _ = peer.send(&Wire::new("bye")).await;
    }
    let _ = timeout(Duration::from_secs(1), session.socket.close(None)).await;
    Ok(())
}

struct Restore {
    source: Arc<Local>,
    playback: Playback,
    state: Snapshot,
    claimed: bool,
}

pub(super) struct Session {
    pub(super) queues: queues::Queues,
    pub(super) catalog: Catalog,
    conversion: Option<conversion::Job>,
    prepare_until: Instant,
    recovery: Option<Recovery>,
    last_discovery: Instant,
    restore: Option<Restore>,
    entry: Entry,
    socket: Socket,
    pub(super) me: Welcome,
    pub(super) tx: async_channel::Sender<Update>,
    events: mpsc::Sender<peer::Event>,
    pub(super) peers: HashMap<String, Peer>,
    attempts: HashMap<String, (i64, Instant)>,
    next: i64,
    pub(super) roster: Snapshot,
    host: Coordinator,
    state: Snapshot,
    clock: Clock,
    sequence: i64,
    received: i64,
    host_features: i32,
    local: Option<Arc<Local>>,
    pending: Option<(Arc<Local>, i64, Instant)>,
    bridge: Option<Bridge>,
    switch: Option<Switch>,
    lead: SwitchLead,
    buffers: cache::Buffers,
    microphone: mpsc::Sender<Vec<u8>>,
    audio: Option<Audio>,
    muted: bool,
    spoken: Option<(i64, Instant)>,
}
impl Session {
    pub(super) fn artwork_busy(&self) -> bool {
        self.me.host && self.host.state.media.is_some() && self.host.waiting()
    }

    // A service rejection is final, but a lost signaling socket does not
    // interrupt the already established control, media or voice channels.
    fn discovery_lost(&mut self) {
        if self.recovery.is_some() {
            return;
        }
        self.pending = None;
        let mut entry = self.entry.clone();
        entry.room = Some(self.me.room.clone());
        entry.key = self
            .me
            .host_key
            .clone()
            .or_else(|| self.me.guest_key.clone())
            .or(entry.key);
        entry.room_name = if self.me.owner {
            self.roster.name.clone().or(entry.room_name)
        } else {
            None
        };
        self.recovery = Some(Box::pin(recover(entry, self.tx.clone())));
        self.status("Room service is offline. Reconnecting…");
    }
    async fn reconnected(&mut self, socket: Socket, me: Welcome, roster: Wire) -> Result<()> {
        self.recovery = None;
        self.last_discovery = Instant::now();
        self.socket = socket;
        if let (Some(source), Some(playback)) = (self.local.take(), self.state.playback.clone()) {
            let mut playback = playback;
            playback.position_ms = playback.target(self.clock.now());
            self.restore = Some(Restore {
                source,
                playback,
                state: self.state.clone(),
                claimed: false,
            });
        }
        self.switch = None;
        self.me = me;
        self.entry.key = self
            .me
            .host_key
            .clone()
            .or_else(|| self.me.guest_key.clone())
            .or(self.entry.key.take());
        self.peers.clear();
        self.attempts.clear();
        self.roster = Snapshot::default();
        self.catalog.release();
        self.catalog.viewing = None;
        if let Some(bridge) = &self.bridge {
            bridge.pipe.send_replace(None);
        }
        self.update(Update::Joined(self.me.clone())).await?;
        self.discovery(roster).await?;
        self.status("Room connection restored.");
        Ok(())
    }
    async fn signal(&mut self, msg: &Wire) -> Result<()> {
        ensure!(
            self.recovery.is_none(),
            "The room service is offline. Reconnecting…"
        );
        if let Err(e) = send(&mut self.socket, msg).await {
            self.discovery_lost();
            return Err(e);
        }
        Ok(())
    }
    fn status(&self, text: impl Into<String>) {
        let _ = self.tx.try_send(Update::Status(text.into()));
    }
    async fn update(&self, value: Update) -> Result<()> {
        self.tx
            .send(value)
            .await
            .map_err(|_| anyhow!("Room closed"))
    }
    fn stream(&self) -> Option<&Peer> {
        self.roster
            .host()
            .and_then(|host| self.peers.get(host))
            .filter(|p| p.negotiated)
    }
    pub(super) async fn command(&mut self, cmd: Command) -> Result<()> {
        match cmd {
            Command::Subtitle(media_id, path) => {
                let mut local = self
                    .local
                    .as_deref()
                    .filter(|f| self.me.host && f.media.id == media_id)
                    .cloned()
                    .ok_or_else(|| anyhow!("This video is no longer playing."))?;
                let (local, id) = tokio::task::spawn_blocking(move || {
                    let id = local.attach(&path)?;
                    Ok::<_, anyhow::Error>((local, id))
                })
                .await??;
                self.host.state.media = Some(local.media.clone());
                self.local = Some(Arc::new(local));
                self.local_command(Wire::new("tracks").with(&Tracks {
                    media_id,
                    subtitles: Some(Track {
                        index: 0,
                        asset_id: Some(id),
                    }),
                    ..Default::default()
                }))
                .await?;
            }
            Command::Quality(quality) => {
                // Selecting a conversion that failed is an explicit retry.
                // Keep the saved preference for later videos in the meantime.
                if self.me.host
                    && quality != "original"
                    && self.host.state.stream.is_none()
                    && self
                        .conversion
                        .as_ref()
                        .is_some_and(|job| job.task.is_none())
                {
                    self.conversion = None;
                }
                self.entry.quality = quality;
                if self.me.host {
                    self.publish().await?;
                }
            }
            Command::Queues(request @ queues::Request::Edit(..)) => {
                if let Err(e) = self.queue_command(request).await {
                    self.update(Update::QueueRefused(e.to_string())).await?;
                }
            }
            Command::Queues(request) => {
                if self.me.host {
                    self.queue_command(request).await?;
                }
            }
            Command::Share(offered) => {
                if offered.as_ref().is_some_and(|o| !o.current()) {
                    return Ok(());
                }
                self.catalog.offers = offered;
                self.catalog.release();
                self.publish_catalog().await;
            }
            Command::EndLibrarySession => {
                self.catalog.release();
                self.publish_catalog().await;
            }
            Command::Catalog(target, msg) => {
                if msg.kind == "catalog-pointer"
                    && (!self.catalog.pointers.contains(&target)
                        || self.catalog.viewing.as_ref() != Some(&target))
                {
                    return Ok(());
                }
                if msg.kind == "catalog-release" {
                    self.catalog.viewing_active = false;
                    self.catalog.viewing = None;
                    if !self.peers.contains_key(&target) {
                        return Ok(());
                    }
                }
                let peer = self
                    .peers
                    .get(&target)
                    .filter(|p| p.negotiated)
                    .ok_or_else(|| anyhow!("They are no longer connected."))?;
                self.catalog.viewing = (msg.kind != "catalog-release").then_some(target);
                peer.send(&msg).await?;
            }
            Command::Send(msg) if matches!(msg.kind.as_str(), "remove" | "restore" | "rename") => {
                ensure!(self.me.owner, "Only the room's creator can do this.");
                self.signal(&msg).await?;
            }
            Command::Send(msg) => {
                if msg.kind == "controls" {
                    self.entry.controls = msg.number == 1;
                    if !self.me.host {
                        return Ok(());
                    }
                }
                self.local_command(msg).await?;
            }
            Command::Start(path, title, position) => {
                ensure!(
                    self.me.host || self.recovery.is_none(),
                    "The room service is offline. Rejoin before starting another stream."
                );
                let file = tokio::task::spawn_blocking(move || Local::open(path, title)).await??;
                self.restore = None;
                self.pending = Some((Arc::new(file), position, Instant::now()));
                if self.me.host && self.roster.host() == Some(&self.me.peer) {
                    self.select();
                    self.publish().await?;
                } else {
                    self.signal(&Wire::new("claim")).await?;
                }
            }
            Command::Voice(devices) => {
                self.audio = None;
                self.muted = false;
                if let Some(devices) = devices {
                    match Audio::open(devices, self.microphone.clone()) {
                        Ok(audio) => {
                            self.muted = audio.muted();
                            self.audio = Some(audio);
                        }
                        Err(e) => {
                            self.update(Update::Voice(false, false)).await?;
                            self.sync_voice().await?;
                            return Err(e);
                        }
                    }
                }
                self.update(Update::Voice(self.audio.is_some(), self.muted))
                    .await?;
                self.sync_voice().await?;
            }
            Command::Mute(muted) => {
                if let Some(audio) = &self.audio {
                    if let Some(reason) = audio.microphone_problem() {
                        self.status(reason.to_owned());
                        return Ok(());
                    }
                    self.muted = muted;
                    audio.mute(muted);
                    self.update(Update::Voice(true, muted)).await?;
                    self.sync_voice().await?;
                }
            }
        }
        Ok(())
    }
    async fn local_command(&mut self, msg: Wire) -> Result<()> {
        if self.me.host {
            ensure!(
                self.host.apply(&self.me.peer, &msg, self.clock.now()),
                "The room command is no longer valid."
            );
            if self.host.state != self.state {
                self.publish().await?;
            }
        } else if let Some(host) = self.stream() {
            ensure!(
                !matches!(msg.kind.as_str(), "playback" | "tracks") || self.state.shared_controls,
                "Only the person streaming can control playback."
            );
            host.send(&msg).await?;
        } else {
            bail!("Still connecting to whoever is streaming. Try again in a moment.")
        }
        Ok(())
    }
    fn select(&mut self) {
        if let Some((file, position, _)) = self.pending.take() {
            self.host
                .selected(file.media.clone(), position, self.clock.now());
            // Only a new video can ask viewers to wait. Legacy guests stop
            // the decoder and report buffering on a preparing offer.
            self.host.state.stream =
                conversion::Selection::new(&file, self.entry.quality, None).preparing();
            self.prepare_until = Instant::now() + Duration::from_secs(5);
            self.local = Some(file);
        }
    }
    async fn discovery(&mut self, msg: Wire) -> Result<()> {
        match msg.kind.as_str() {
            "closed" => bail!(
                "{}",
                msg.text
                    .unwrap_or_else(|| "The room service closed this connection.".into())
            ),
            "error" => self.status(msg.text.unwrap_or_else(|| "Room service error".into())),
            "snapshot" => {
                let roster: Snapshot = msg.read()?;
                ensure!(
                    roster.valid() && roster.permitted(&self.me.peer),
                    "Invalid room membership."
                );
                if roster.epoch < self.roster.epoch {
                    return Ok(());
                }
                let was_rejoining = self.roster.host().is_none() && self.roster.people.is_empty();
                let role_changed =
                    roster.epoch != self.roster.epoch || roster.host() != self.roster.host();
                if role_changed && (!self.me.host || roster.host() != Some(self.me.peer.as_str())) {
                    self.queues = Default::default();
                }
                self.me.host = roster.host() == Some(self.me.peer.as_str());
                self.roster = roster;
                if self
                    .catalog
                    .lease
                    .as_ref()
                    .is_some_and(|(id, _, _)| !self.roster.permitted(id))
                {
                    self.catalog.release();
                    self.publish_catalog().await;
                }
                self.peers.retain(|id, _| {
                    let allowed = self.roster.permitted(id);
                    if !allowed {
                        self.catalog.forget(id);
                    }
                    allowed
                });
                self.attempts.retain(|id, _| self.roster.permitted(id));
                if role_changed {
                    self.switch = None;
                    self.local = None;
                    if self.restore.is_none() {
                        self.conversion = None;
                    }
                    self.received = 0;
                    self.host_features = 0;
                    self.spoken = None;
                    self.clock = Clock::new(now_ms());
                    for p in self.peers.values_mut() {
                        p.receive_rate = None;
                        if let Some(pipe) = &p.media {
                            pipe.share(None);
                        }
                    }
                    self.host = Coordinator::default();
                    self.host.state.shared_controls = self.entry.controls;
                    self.host.state.voice = self.state.voice.clone();
                    self.host.state.last_session = self
                        .state
                        .last_session
                        .clone()
                        .or_else(|| self.entry.last.clone())
                        .map(|mut s| {
                            s.library_id = None;
                            s
                        });
                    self.host.linked = self
                        .peers
                        .iter()
                        .filter(|(_, p)| p.negotiated)
                        .map(|(id, _)| id.clone())
                        .collect();
                }
                if self.me.host {
                    self.host.discover(&self.roster, self.clock.now());
                    if let Some(saved) = self.restore.take() {
                        self.host.selected(
                            saved.source.media.clone(),
                            saved.playback.position_ms,
                            self.clock.now(),
                        );
                        self.host.state.tracks = saved.state.tracks;
                        self.host.state.stream = saved.state.stream;
                        self.host.state.queue = saved.state.queue;
                        if !saved.playback.wants_playback() {
                            self.host.apply(
                                &self.me.peer,
                                &Wire::new("playback").with(&saved.playback),
                                self.clock.now(),
                            );
                        }
                        if let Some(ready) =
                            self.host.state.playback.as_ref().map(|p| p.ready(true))
                        {
                            self.host.apply(&self.me.peer, &ready, self.clock.now());
                        }
                        self.local = Some(saved.source);
                    }
                    self.select();
                    self.publish().await?;
                } else {
                    if role_changed {
                        if self.restore.is_none() && (!was_rejoining || self.bridge.is_none()) {
                            self.apply(Snapshot::default()).await?;
                        } else {
                            self.report().await?;
                        }
                        if let Some(peer) = self.stream() {
                            let _ = peer.send(&Wire::new("state-request")).await;
                        }
                    } else {
                        self.report().await?;
                    }
                }
                self.reconcile().await?;
            }
            "peer-left" => {
                if let Some(id) = msg.sender {
                    self.roster.people.retain(|p| p.id != id);
                    self.disconnect(&id).await?;
                }
            }
            "connect" => {
                if let Some(id) = msg.target
                    && self.roster.permitted(&id)
                    && self.me.peer < id
                    && self
                        .peers
                        .get(&id)
                        .is_none_or(|p| p.negotiated || p.created.elapsed().as_secs() >= 5)
                {
                    self.offer(&id).await?;
                }
            }
            "signal" => {
                let Some(id) = msg
                    .sender
                    .clone()
                    .filter(|id| self.roster.permitted(id) && id != &self.me.peer)
                else {
                    return Ok(());
                };
                let generation = self.attempts.get(&id).map_or(0, |a| a.0);
                if self.me.peer > id && msg.number > generation {
                    self.replace(&id, msg.number).await?;
                }
                if let Some(peer) = self.peers.get_mut(&id)
                    && peer.generation == msg.number
                    && peer.signal(&msg, &self.me).await.is_err()
                {
                    self.disconnect(&id).await?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    async fn offer(&mut self, id: &str) -> Result<()> {
        self.next += 1;
        self.replace(id, self.next).await
    }
    async fn replace(&mut self, id: &str, generation: i64) -> Result<()> {
        if self.peers.contains_key(id) {
            self.disconnect(id).await?;
        }
        self.attempts
            .insert(id.into(), (generation, Instant::now()));
        match Peer::create(id.to_owned(), generation, self.events.clone(), &self.me).await {
            Ok(peer) => {
                self.peers.insert(id.to_owned(), peer);
            }
            Err(_) => self.status("Could not establish a peer connection. Retrying…"),
        }
        Ok(())
    }
    async fn reconcile(&mut self) -> Result<()> {
        if self.recovery.is_some() {
            return Ok(());
        }
        let missing: Vec<_> = self
            .roster
            .people
            .iter()
            .filter(|p| p.approved && p.id != self.me.peer && !self.peers.contains_key(&p.id))
            .map(|p| p.id.clone())
            .collect();
        for id in missing {
            let known = self.attempts.get(&id);
            if known.is_some_and(|a| a.1.elapsed().as_secs() < 10) {
                continue;
            }
            if self.me.peer < id {
                self.offer(&id).await?;
            } else {
                if known.is_some() && self.signal(&Wire::new("reconnect").to(&id)).await.is_err() {
                    break;
                }
                self.attempts.entry(id).or_insert((0, Instant::now())).1 = Instant::now();
            }
        }
        Ok(())
    }
    async fn disconnect(&mut self, id: &str) -> Result<()> {
        if self.peers.remove(id).is_none() {
            return Ok(());
        }
        self.catalog.forget(id);
        if self
            .catalog
            .lease
            .as_ref()
            .is_some_and(|(owner, _, _)| owner == id)
        {
            self.catalog.release();
            self.publish_catalog().await;
        }
        let _ = self.tx.try_send(Update::Sharing(id.into(), false));
        if self.roster.host() == Some(id) {
            self.switch = None;
            if let Some(bridge) = &self.bridge {
                bridge.pipe.send_replace(None);
            }
            self.status("Reconnecting to the stream…");
        }
        if self.me.host {
            self.host.linked.remove(id);
            self.host.try_resume(self.clock.now());
            if self.host.state != self.state {
                self.publish().await?;
            }
        }
        Ok(())
    }
    async fn peer(&mut self, event: peer::Event) -> Result<()> {
        use peer::Message as P;
        let id = event.peer;
        let Some(peer) = self
            .peers
            .get_mut(&id)
            .filter(|p| p.generation == event.generation)
        else {
            return Ok(());
        };
        match event.message {
            P::Closed => self.disconnect(&id).await?,
            P::Signal(msg) if msg.kind == "signal" => {
                let _ = self.signal(&msg).await;
            }
            P::Signal(msg) => peer.send(&msg).await?,
            P::Open(channel) => peer.opened(channel).await?,
            P::Media(pipe, isolated) => {
                if !peer.upgraded {
                    if let Some(old) = peer.media.replace(pipe.clone()) {
                        old.close();
                    }
                    peer.upgraded = isolated;
                    if peer.negotiated {
                        if self.me.host {
                            pipe.share(self.local.clone());
                        } else if self.roster.host() == Some(&id)
                            && let Some(bridge) = &self.bridge
                        {
                            bridge.pipe.send_replace(Some(pipe));
                        }
                    }
                }
            }
            P::Voice(data) => {
                if let Some(audio) = &self.audio
                    && peer.negotiated
                    && peer.admit_voice()
                    && let Some(talker) = self
                        .state
                        .voice
                        .as_ref()
                        .and_then(|v| v.iter().find(|v| v.peer == id && v.joined && !v.muted))
                {
                    audio.receive(talker.slot, &data);
                }
            }
            P::Control(msg) => {
                peer.heard = Instant::now();
                match msg.kind.as_str() {
                    "media-upgrade" if msg.number == 2 => peer.signal(&msg, &self.me).await?,
                    "media-signal" => peer.signal(&msg, &self.me).await?,
                    "control-hello" => {
                        ensure!(msg.number == 3, "Different room protocol");
                        peer.negotiated = true;
                        peer.send(&self.catalog.share()).await?;
                        if self.me.host {
                            self.queues.publish(peer).await?;
                            self.host.linked.insert(id);
                            self.publish().await?;
                        } else if self.roster.host() == Some(&id) {
                            if let Some(bridge) = &self.bridge {
                                bridge.pipe.send_replace(peer.media.clone());
                            }
                            peer.send(&Wire::new("state-request")).await?;
                        }
                    }
                    _ if !peer.negotiated => {}
                    "bye" => self.disconnect(&id).await?,
                    "clock-ping" => {
                        let mut pong = Wire::new("clock-pong").number(msg.number);
                        pong.data = Some(self.clock.now().to_string());
                        peer.send(&pong).await?;
                    }
                    "clock-pong" => {
                        if self.roster.host() == Some(&id)
                            && let Some(time) = msg.data.and_then(|s| s.parse().ok())
                        {
                            self.clock.receive(msg.number, time);
                        }
                    }
                    name if name.starts_with("library-") => {
                        self.queue_message(&id, msg, self.me.host).await?
                    }
                    name if name.starts_with("catalog-") || name == "artwork-ack" => {
                        self.catalog_message(&id, msg).await?
                    }
                    "receive-rate" if self.me.host && (1..=10_000_000).contains(&msg.number) => {
                        peer.receive_rate = Some((msg.number, Instant::now()));
                    }
                    "state-request" if self.me.host => self.publish().await?,
                    "host-state" if !self.me.host && self.roster.host() == Some(&id) => {
                        let state: HostState = msg.read()?;
                        if state.current(&self.roster, &id, self.received) {
                            // Earlier streamers advertised their library only in the snapshot.
                            if state.features & 4 == 0 {
                                if state.snapshot.guest_pointers {
                                    self.catalog.pointers.insert(id.clone());
                                } else {
                                    self.catalog.pointers.remove(&id);
                                }
                                if self.received == 0
                                    || self.state.library_browsing
                                        != state.snapshot.library_browsing
                                {
                                    self.update(Update::Sharing(
                                        id.clone(),
                                        state.snapshot.library_browsing,
                                    ))
                                    .await?;
                                }
                            }
                            if self.received == 0 {
                                self.clock = Clock::new(state.host_now_ms);
                            }
                            self.received = state.sequence;
                            self.host_features = state.features;
                            // Wait for the newly appointed streamer before reclaiming
                            // the role. Never replace a video started during the outage.
                            if state.snapshot.media.is_some() {
                                self.restore = None;
                                self.conversion = None;
                            }
                            if let Some(saved) = self.restore.as_mut() {
                                if !saved.claimed {
                                    saved.claimed = true;
                                    let _ = self.signal(&Wire::new("claim")).await;
                                }
                            } else {
                                self.apply(state.snapshot).await?;
                            }
                            self.sync_voice().await?;
                        }
                    }
                    "ready" | "buffering" | "voice" | "playback" | "tracks" if self.me.host => {
                        if !self.host.apply(&id, &msg, self.clock.now()) {
                            peer.send(&Wire::new("error").with_text("Whoever is playing the video controls this, or the command is no longer valid.")).await?;
                        } else if self.host.state != self.state {
                            self.publish().await?;
                        }
                    }
                    "notice" | "error" if self.roster.host() == Some(&id) => {
                        if let Some(text) = msg.text {
                            self.status(text);
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
    async fn publish(&mut self) -> Result<()> {
        if let Some(local) = self.local.as_mut() {
            let wanted = conversion::Selection::new(
                local,
                self.entry.quality,
                self.host.state.tracks.as_ref(),
            );
            if !self
                .conversion
                .as_ref()
                .is_some_and(|job| job.selection == wanted)
            {
                // Keep serving the current source while preparing a new
                // quality or track mix. A track change never extends startup.
                let preparing = wanted.preparing();
                let note = preparing
                    .as_ref()
                    .map(|_| "Preparing the converted video…".to_owned());
                if preparing.is_none() {
                    Arc::make_mut(local).converter = None;
                    self.host.state.stream = None;
                } else if self.host.state.stream.as_ref().is_some_and(|s| s.preparing) {
                    self.host.state.stream = preparing;
                }
                self.conversion = Some(conversion::Job::start(wanted, local.clone()));
                self.update(Update::Quality(u32::MAX, note, false)).await?;
            }
        }
        for peer in self.peers.values().filter(|peer| peer.negotiated) {
            if let Some(pipe) = &peer.media {
                pipe.share(self.local.clone());
            }
        }
        self.broadcast_state().await;
        self.apply(self.host.state.clone()).await
    }

    pub(super) async fn broadcast_state(&mut self) {
        // A departing browser can trigger publication while a new roster
        // is being installed. Wait for discover() before sending that epoch.
        if self.host.state.epoch != self.roster.epoch
            || self.host.state.host() != Some(&self.me.peer)
        {
            return;
        }
        let mut snapshot = self.host.state.clone();
        snapshot.library_browsing = self.catalog.shared();
        snapshot.library_activity = self.catalog.activity();
        snapshot.guest_pointers = true;
        self.sequence += 1;
        let wire = Wire::new("host-state").with(&HostState {
            sequence: self.sequence,
            host_now_ms: self.clock.now(),
            snapshot,
            epoch: self.roster.epoch,
            features: 1 | 2 | 4, // receive-rate, catalog-draw and per-member sharing
        });
        for peer in self.peers.values().filter(|peer| peer.negotiated) {
            let _ = peer.send(&wire).await;
        }
    }
    async fn apply(&mut self, state: Snapshot) -> Result<()> {
        let before = self.state.media.as_ref().map(|m| &m.id);
        let video_changed = state.media.as_ref().map(|m| &m.id) != before;
        if let Some(media) = &state.media {
            let stream = state.stream.as_ref();
            let preparing = !self.me.host && stream.is_some_and(|s| s.preparing);
            // Compare with the source actually playing. A preparing offer or a
            // withdrawn switch should never reopen an unchanged original.
            if self.me.host
                || state.playback.is_none()
                || self
                    .switch
                    .as_ref()
                    .is_some_and(|s| !s.bridge.matches(media, stream))
            {
                self.switch = None;
            }
            let mut open = if self.me.host {
                video_changed || self.bridge.is_some()
            } else {
                !preparing
                    && self.switch.is_none()
                    && self
                        .bridge
                        .as_ref()
                        .is_none_or(|b| !b.matches(media, stream))
            };
            if open {
                if self.me.host {
                    self.bridge = None;
                } else {
                    // Share the live peer link across both bridges, including
                    // upgrades to an isolated media channel during preparation.
                    let pipe = self
                        .bridge
                        .as_ref()
                        .map(|b| b.pipe.clone())
                        .unwrap_or_else(|| {
                            tokio::sync::watch::channel(self.stream().and_then(|p| p.media.clone()))
                                .0
                        });
                    let store = self
                        .buffers
                        .open(&self.entry.cache_dir, media, stream)
                        .await;
                    let bridge =
                        Bridge::new(media.clone(), state.stream.clone(), pipe, store).await?;
                    if stream.is_some()
                        && state.playback.is_some()
                        && self
                            .bridge
                            .as_ref()
                            .is_some_and(|b| b.matches(media, None) && b.ready())
                    {
                        self.switch = Some(Switch::new(bridge, state.tracks.clone()));
                        open = false;
                    } else {
                        self.bridge = Some(bridge);
                    }
                }
            }
            if open {
                let playback = state.playback.as_ref();
                self.open_media(
                    media,
                    playback.map_or(0, |p| p.target(self.clock.now())),
                    playback.is_some_and(|p| p.playing),
                    None,
                )
                .await?;
            } else if !preparing && self.state.media != state.media {
                self.update_assets(media).await?;
            }
        } else if before.is_some() {
            self.switch = None;
            self.bridge = None;
            self.update(Update::Stop).await?;
        }
        self.state = state;
        self.report().await
    }
    async fn open_media(
        &self,
        media: &Media,
        position: i64,
        playing: bool,
        prepared: Option<SwitchLead>,
    ) -> Result<()> {
        let source = if let Some(bridge) = &self.bridge {
            self.update(Update::Buffer(bridge.progress())).await?;
            bridge.source.clone()
        } else {
            self.local
                .as_ref()
                .ok_or_else(|| anyhow!("No local video selected."))?
                .path
                .clone()
        };
        self.update_assets(media).await?;
        self.update(Update::Open {
            source,
            media: media.clone(),
            position_ms: position,
            playing,
            prepared,
            streaming: self.me.host,
            converted: self.bridge.as_ref().is_some_and(Bridge::converted),
        })
        .await
    }
    async fn update_assets(&self, media: &Media) -> Result<()> {
        if let Some(bridge) = &self.bridge {
            bridge
                .assets
                .send_replace(media.subtitles.clone().unwrap_or_default());
        }
        let assets = media
            .subtitles
            .iter()
            .flatten()
            .enumerate()
            .filter_map(|(i, sub)| {
                if !matches!(
                    sub.extension.to_ascii_lowercase().as_str(),
                    ".srt" | ".ass" | ".ssa" | ".sub"
                ) {
                    return None;
                }
                let path = if let Some(bridge) = &self.bridge {
                    bridge.subtitle_url(i, sub)
                } else {
                    self.local.as_ref()?.subtitles.get(&sub.id)?.clone()
                };
                Some((sub.id.clone(), sub.title.clone(), path))
            })
            .collect();
        self.update(Update::Assets(assets)).await
    }
    async fn report(&self) -> Result<()> {
        self.update(Update::State(
            Box::new(self.roster.clone()),
            Box::new(self.state.clone()),
            self.clock.now(),
        ))
        .await
    }
    async fn sync_voice(&mut self) -> Result<()> {
        let flags = if self.audio.is_some() {
            if self.muted { 3 } else { 1 }
        } else {
            0
        };
        let Some(members) = self.state.voice.as_ref() else {
            return Ok(());
        };
        if members.iter().any(|m| {
            m.peer == self.me.peer && i64::from(m.joined) + 2 * i64::from(m.muted) == flags
        }) {
            self.spoken = None;
            return Ok(());
        }
        if self
            .spoken
            .is_some_and(|(sent, at)| sent == flags && at.elapsed().as_millis() < 1000)
        {
            return Ok(());
        }
        if self.me.host || self.stream().is_some() {
            self.spoken = Some((flags, Instant::now()));
            self.local_command(Wire::new("voice").number(flags)).await?;
        }
        Ok(())
    }
    async fn transmit(&self, mut data: Vec<u8>) {
        if self.muted || self.audio.is_none() || data.len() < 6 {
            return;
        }
        let Some(members) = self.state.voice.as_ref() else {
            return;
        };
        let Some(me) = members
            .iter()
            .find(|m| m.peer == self.me.peer && m.joined && !m.muted)
        else {
            return;
        };
        data[1] = me.slot;
        for listener in members.iter().filter(|v| v.joined && v.peer != me.peer) {
            if let Some(peer) = self.peers.get(&listener.peer).filter(|p| p.negotiated) {
                peer.talk(&data).await;
            }
        }
    }
    async fn tick(&mut self, tick: i64) -> Result<()> {
        self.buffers.expire(self.recovery.is_some());
        if self.state.media.is_some() {
            if self.me.host {
                let slowest = |age| {
                    self.roster
                        .people
                        .iter()
                        .filter(|p| p.approved)
                        .filter_map(|p| {
                            let (kbps, at) = self.peers.get(&p.id)?.receive_rate?;
                            (at.elapsed() < Duration::from_secs(age))
                                .then(|| (p.name.clone(), kbps))
                        })
                        .min_by_key(|(_, kbps)| *kbps)
                };
                let _ = self
                    .tx
                    .try_send(Update::ReceiveRate(slowest(60), slowest(10)));
            } else {
                let host = self.stream();
                let pipe = host.and_then(|host| host.media.as_ref());
                if self.state.stream.is_some() {
                    let own = pipe.and_then(|p| p.receive_rate(Duration::from_secs(60)));
                    let _ = self.tx.try_send(Update::GuestRate(own));
                }
                if self.host_features & 1 != 0
                    && let Some(host) = host
                    && let Some(kbps) = pipe.and_then(|p| p.receive_rate(Duration::from_secs(3)))
                {
                    let _ = host.send(&Wire::new("receive-rate").number(kbps)).await;
                }
            }
        }
        if let Some(local) = self.local.as_mut()
            && local.converter.as_ref().is_some_and(|c| c.failed())
        {
            Arc::make_mut(local).converter = None;
            self.host.state.stream = None;
            let warning = "Conversion failed. Streaming the original file.";
            self.update(Update::Quality(u32::MAX, Some(warning.into()), true))
                .await?;
            self.status(warning);
            self.publish().await?;
        }
        if self.audio.as_ref().is_some_and(Audio::failed) {
            self.audio = None;
            self.muted = false;
            self.update(Update::Voice(false, false)).await?;
            self.status("Voice device disconnected. Check your voice settings.");
        }
        self.catalog.expire_uploads();
        if self.catalog.lease.as_ref().is_some_and(|(id, _, at)| {
            at.elapsed().as_secs() >= 45
                || !self.peers.contains_key(id)
                || !self.roster.permitted(id)
        }) {
            self.catalog.release();
            self.publish_catalog().await;
        }
        if tick % 5 == 1
            && let Some(id) = &self.catalog.viewing
            && let Some(peer) = self.peers.get(id)
        {
            let _ = peer.send(&Wire::new("catalog-renew")).await;
        }
        if self.recovery.is_none() {
            if self.last_discovery.elapsed() >= Duration::from_secs(35) {
                self.discovery_lost();
            } else if tick % 5 == 1 {
                let _ = self.signal(&Wire::new("ping").number(tick)).await;
            }
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, _, at)| at.elapsed().as_secs() >= 10)
        {
            self.pending = None;
            self.status("The room service didn't answer. Try again.");
        }
        let mut dead = vec![];
        for (id, peer) in &self.peers {
            if !peer.negotiated {
                if peer.created.elapsed().as_secs() >= 25 {
                    dead.push(id.clone());
                }
                continue;
            }
            let host = self.roster.host() == Some(id);
            if host {
                self.clock.sent(tick);
            }
            if peer.heard.elapsed().as_secs() >= if host { 6 } else { 14 }
                || peer
                    .send(&Wire::new("clock-ping").number(tick))
                    .await
                    .is_err()
            {
                dead.push(id.clone());
            }
        }
        for id in dead {
            self.disconnect(&id).await?;
        }
        self.reconcile().await?;
        self.sync_voice().await?;
        if self.bridge.is_some() || self.state.playback.as_ref().is_some_and(|p| p.playing) {
            self.report().await?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "fixture.rs"]
mod fixture;
