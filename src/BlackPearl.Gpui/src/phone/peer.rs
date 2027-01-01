//! An answerer per signed offer. Only a greeted, paired session can enqueue
//! a player action or resolve a media resource. Extra media links share that
//! identity and close with their parent.
use super::{
    protocol::{Signal, error},
    transport::Route,
    *,
};
use std::collections::HashMap;
use tokio::{task::JoinSet, time::timeout};
use webrtc::{
    api::APIBuilder,
    data_channel::RTCDataChannel,
    ice_transport::ice_candidate::RTCIceCandidateInit,
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        peer_connection_state::RTCPeerConnectionState,
        policy::ice_transport_policy::RTCIceTransportPolicy,
        sdp::session_description::RTCSessionDescription,
    },
};

enum Event {
    Channel(Arc<RTCDataChannel>),
    Message(Value),
    Ice(Value),
    Closed,
    Selected(television::Route),
}
type Events = mpsc::Sender<(u8, u64, Event)>;

struct Connection {
    _relay: Option<crate::turn::Bridge>,
    pc: Arc<RTCPeerConnection>,
    serial: u64,
    media: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(task) = self.media.take() {
            task.abort()
        }
        let pc = self.pc.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = pc.close().await;
            });
        }
    }
}

impl Connection {
    async fn answer(
        ice: &Value,
        sdp: &str,
        link: u8,
        serial: u64,
        events: Events,
        loopback: bool,
    ) -> Result<(Self, String)> {
        let (ice_servers, relay) = crate::turn::servers(
            ice["iceServers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        )
        .await;
        let config = RTCConfiguration {
            ice_servers,
            ice_transport_policy: if ice["forceRelay"] == true {
                RTCIceTransportPolicy::Relay
            } else {
                RTCIceTransportPolicy::All
            },
            ..Default::default()
        };
        let mut settings = webrtc::api::setting_engine::SettingEngine::default();
        settings.set_include_loopback_candidate(loopback);
        let pc = Arc::new(
            APIBuilder::new()
                .with_setting_engine(settings)
                .build()
                .new_peer_connection(config)
                .await?,
        );
        let conn = Self {
            _relay: relay,
            pc: pc.clone(),
            serial,
            media: None,
        };
        let notify = events.clone();
        pc.on_peer_connection_state_change(Box::new(move |state| {
            if matches!(
                state,
                RTCPeerConnectionState::Failed
                    | RTCPeerConnectionState::Disconnected
                    | RTCPeerConnectionState::Closed
            ) {
                let _ = notify.try_send((link, serial, Event::Closed));
            }
            Box::pin(async {})
        }));
        if link == 0 {
            let notify = events.clone();
            pc.sctp()
                .transport()
                .ice_transport()
                .on_selected_candidate_pair_change(Box::new(move |pair| {
                    let route = television::Route::selected(&pair.to_string());
                    let notify = notify.clone();
                    Box::pin(async move {
                        let _ = notify.send((link, serial, Event::Selected(route))).await;
                    })
                }));
        }
        let notify = events.clone();
        pc.on_ice_candidate(Box::new(move |candidate| {
            if let Some(c) = candidate.and_then(|c| c.to_json().ok()) {
                let body = json!({
                    "candidate": c.candidate.trim_start_matches("a="),
                    "mid": c.sdp_mid.unwrap_or_else(|| "0".into())
                });
                let _ = notify.try_send((link, serial, Event::Ice(body)));
            }
            Box::pin(async {})
        }));
        pc.on_data_channel(Box::new(move |channel| {
            let events = events.clone();
            Box::pin(async move {
                match (link, channel.label()) {
                    (0, "remote-v1") => {
                        let notify = events.clone();
                        channel.on_message(Box::new(move |msg| {
                            if msg.is_string
                                && msg.data.len() <= 65536
                                && let Some(value) = television::decode(&msg.data)
                            {
                                let _ = notify.try_send((link, serial, Event::Message(value)));
                            }
                            Box::pin(async {})
                        }));
                    }
                    (_, "media-v1") => (),
                    _ => {
                        let _ = channel.close().await;
                        return;
                    }
                }
                if link != 0 || channel.label() == "remote-v1" {
                    let notify = events.clone();
                    channel.on_close(Box::new(move || {
                        let _ = notify.try_send((link, serial, Event::Closed));
                        Box::pin(async {})
                    }));
                }
                let _ = events.try_send((link, serial, Event::Channel(channel)));
            })
        }));
        pc.set_remote_description(RTCSessionDescription::offer(sdp.to_owned())?)
            .await?;
        let answer = pc.create_answer(None).await?;
        let sdp = answer.sdp.clone();
        pc.set_local_description(answer).await?;
        Ok((conn, sdp))
    }

    async fn candidate(&self, body: &Value) {
        if let Some(line) = body["candidate"].as_str().filter(|s| !s.is_empty()) {
            let _ = self
                .pc
                .add_ice_candidate(RTCIceCandidateInit {
                    candidate: line.trim_start_matches("a=").into(),
                    sdp_mid: Some(body["mid"].as_str().unwrap_or("0").into()),
                    sdp_mline_index: Some(0),
                    ..Default::default()
                })
                .await;
        }
    }
}

type Request = (String, Value, media::Watch);

struct Session {
    host: Arc<Host>,
    identity: Arc<Mutex<String>>,
    authorized: watch::Sender<Option<String>>,
    remote: Option<Arc<RTCDataChannel>>,
    links: HashMap<u8, Connection>,
    events: Events,
    serial: u64,
    greeted: bool,
    device: String,
    session: String,
    television: bool,
    loopback: bool,
    route: television::Route,
    home: Option<std::net::IpAddr>,
    forward: Option<mpsc::Sender<Value>>,
    ping: bool,
    last_state: Option<(Instant, Value)>,
    sound: watch::Sender<Option<Value>>,
    subtitles: subtitles::Worker,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(id) = self.authorized.borrow().as_ref() {
            if self.host.tv.disconnect(id, &self.session) {
                self.host.media.disconnected(id);
                titles::disconnect(&self.host, id);
            }
            self.host.connected.fetch_sub(1, Ordering::AcqRel);
            self.host.event(PhoneEvent::Changed);
        }
    }
}

impl Session {
    fn new(
        host: Arc<Host>,
        identity: Arc<Mutex<String>>,
        events: Events,
        session: String,
        forward: mpsc::Sender<Value>,
    ) -> Self {
        Self {
            host,
            identity,
            authorized: watch::channel(None).0,
            remote: None,
            links: HashMap::new(),
            events,
            serial: 0,
            greeted: false,
            device: String::new(),
            session,
            television: false,
            loopback: false,
            route: Default::default(),
            home: None,
            forward: Some(forward),
            ping: false,
            last_state: None,
            sound: watch::channel(None).0,
            subtitles: Default::default(),
        }
    }
    fn select(&mut self, route: television::Route) -> Result<()> {
        if self.route != route {
            // A TV which moves between peers must reconnect. A phone can keep
            // its desktop controls but must qualify again for TV access.
            ensure!(!self.television || self.home.is_none(), "TV route changed");
            self.route = route;
            self.home = None;
            if let Some(id) = self.authorized.borrow().as_ref() {
                self.host.tv.route(id, &self.session, None, route.relayed);
            }
        }
        Ok(())
    }

    fn live(&self) -> bool {
        self.authorized
            .borrow()
            .as_ref()
            .is_none_or(|id| self.host.tv.online(id, &self.session))
    }

    async fn send(&self, msg: Value) -> Result<()> {
        ensure!(self.live(), "Session ended");
        let text = msg.to_string();
        ensure!(text.len() <= 65536, "Remote message too large");
        if let Some(remote) = &self.remote {
            timeout(Duration::from_secs(8), remote.send_text(text)).await??;
        }
        Ok(())
    }
    async fn state(&mut self, force: bool) -> Result<()> {
        if self.television || self.authorized.borrow().is_none() {
            return Ok(());
        }
        let mut state = self.host.state.borrow().clone();
        if let Some(map) = state.as_object_mut() {
            map.remove("shown");
            map.remove("desktopRewatch");
        }
        if state["media"] != true {
            state = json!({"type":"state","media":false,"room":state["room"],"volume":state["volume"],"phoneSound":state["phoneSound"]});
        } else if let Some(list) = state["subtitleTracks"].as_array_mut()
            && !list.iter().any(|t| t["id"] == -1)
        {
            list.insert(0, json!({"id":-1,"name":"Off"}));
        }
        if !force
            && let Some((sent, old)) = &self.last_state
            && !state_changed(old, &state, sent.elapsed())
        {
            return Ok(());
        }
        self.last_state = Some((Instant::now(), state.clone()));
        self.send(state).await
    }
    async fn activate(&mut self, as_id: &str, key: &str, name: &str) -> Result<()> {
        let endpoint = television::Endpoint {
            session: self.session.clone(),
            address: self.home,
            relayed: self.route.relayed,
            out: self.forward.take().unwrap(),
        };
        let Ok(device) = self
            .host
            .greet_device(as_id, key, name, self.television, Some(endpoint))
        else {
            self.send(error(
                "pairing",
                "That pairing code has expired. Show a new one on the PC.",
            ))
            .await?;
            anyhow::bail!("Not paired")
        };
        *self.identity.lock().unwrap() = device.id.clone();
        self.host.media.connected(&device.id);
        self.host.connected.fetch_add(1, Ordering::AcqRel);
        self.device = device.name.clone();
        self.authorized.send_replace(Some(device.id.clone()));
        if as_id == "pair" {
            self.send(json!({"type":"paired","phoneId":device.id,"secret":device.secret,"pc":self.host.name,"pcId":self.host.id})).await?;
            self.host.event(PhoneEvent::Paired {
                television: self.television,
            });
        }
        self.host.event(PhoneEvent::Changed);
        self.state(true).await
    }
    async fn message(
        &mut self,
        msg: Value,
        offer: &Signal,
        key: &str,
        ice: &Value,
        requests: &mpsc::Sender<Request>,
    ) -> Result<()> {
        ensure!(self.live(), "Session ended");
        let kind = msg["type"].as_str().unwrap_or_default();
        if (self.television || kind.starts_with("tv-")) && self.home.is_none() {
            self.home = self.route.home(self.loopback);
            if let Some(id) = self.authorized.borrow().as_ref() {
                self.host
                    .tv
                    .route(id, &self.session, self.home, self.route.relayed);
            }
        }
        ensure!(
            !self.television || self.home.is_some(),
            "TV needs a direct LAN connection"
        );
        if kind == "hello" && !self.greeted {
            if msg["protocol"] != 1 {
                self.send(error(
                    "protocol",
                    if msg["protocol"].as_i64().unwrap_or_default() > 1 {
                        "Update BlackPearl on the PC."
                    } else {
                        "Update BlackPearl Mobile to control this PC."
                    },
                ))
                .await?;
                anyhow::bail!("Wrong protocol")
            }
            self.ping = msg["features"]
                .as_array()
                .is_some_and(|f| f.iter().any(|k| k == "ping"));
            self.device = msg["device"]
                .as_str()
                .unwrap_or(if self.television { "TV" } else { "Phone" })
                .chars()
                .take(80)
                .collect();
            let mut welcome = json!({"type":"welcome","protocol":1,"app":crate::VERSION,"pc":self.host.name,
                "pcId":self.host.id,"canStart":self.host.can_start,
                "features":["library","watch","queues","unwatched","mark-watched","hide-continue","missing","versions","tv-targets-v1","shuffle","tracks","acquire","add-title","sound","ping","media-links"]});
            if self.television {
                welcome["subtitleLanguages"] = json!(
                    crate::lookup::subs::languages()
                        .map(|(code, _)| code)
                        .collect::<Vec<_>>()
                );
                welcome["features"].as_array_mut().unwrap().extend([
                    json!("tv-stream-v1"),
                    json!("tv-subtitles-v1"),
                    json!("camera-v1"),
                    json!("camera-folders-v1"),
                    json!("camera-warm-v1"),
                ]);
            }
            if self.host.background {
                welcome["features"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|v| v != "sound");
            }
            if let Some(lan) = self.host.tv.advertised() {
                welcome["lan"] = lan;
            }
            self.send(welcome).await?;
            self.greeted = true;
            if offer.phone != "pair" {
                self.activate(&offer.phone, key, "").await?;
            }
            return Ok(());
        }
        if !self.greeted {
            return Ok(());
        }
        let phone = self.authorized.borrow().clone();
        if let Some(id) = phone.as_deref() {
            if self.television
                && !matches!(kind, "hello" | "pair" | "ping" | "pong")
                && !self.host.tv.allowed(id, &self.session, &msg)
            {
                self.send(denied(&msg)).await?;
                return Ok(());
            }
            if matches!(
                kind,
                "tv-state" | "tv-enroll" | "tv-targets" | "tv-command" | "tv-result" | "tv-ready"
            ) {
                if let Some(reply) = self.host.tv_request(id, &self.session, &msg) {
                    self.send(reply).await?;
                }
                return Ok(());
            }
        }
        match kind {
            "ping" => {
                self.send(json!({"type":"pong","number":msg["number"].as_i64().unwrap_or(0)}))
                    .await?
            }
            "pair" if phone.is_none() && offer.phone == "pair" => {
                let name = msg["name"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&self.device)
                    .to_owned();
                self.activate("pair", key, &name).await?;
            }
            "pair" => {
                self.send(error("pairing", "This phone is already paired."))
                    .await?
            }
            _ if phone.is_none() => (),
            "listen" | "clock" | "command" if self.host.background => {
                self.send(error("nothing-playing", "BlackPearl isn't open on the PC. Choose a video in Library to play it on the PC or here.")).await?;
            }
            "listen" | "clock" => {
                if let (Some(phone), Some(req)) = (phone.as_deref(), msg["request"].as_i64()) {
                    let reply = if kind == "listen" {
                        self.host.sound.listen(
                            phone,
                            &self.device,
                            req,
                            msg["on"] == true,
                            &self.sound,
                        )
                    } else {
                        self.host.sound.clock(phone, req)
                    };
                    self.send(reply).await?;
                }
            }
            "command" => {
                let action = protocol::command(&self.host.state.borrow(), &msg);
                match action {
                    Ok(Some(command)) => {
                        self.host.event(command);
                    }
                    Err(err) => self.send(err).await?,
                    _ => (),
                }
                if matches!(
                    msg["action"].as_str(),
                    Some("audio-track" | "subtitle-track")
                ) {
                    self.state(true).await?
                }
            }
            "media-link" => self.media_link(&msg, ice).await?,
            "tv-subtitle-search" | "tv-subtitle-download" | "tv-subtitle-cancel" => {
                if !self.television {
                    self.send(denied(&msg)).await?;
                } else {
                    self.subtitles
                        .submit(&self.host, &phone.unwrap(), &self.session, msg);
                }
            }
            "camera" | "prepare-stream" | "discard-stream" if !self.television => {
                self.send(denied(&msg)).await?
            }
            "camera" | "prepare-stream" | "discard-stream" | "browse" | "versions"
            | "choose-version" | "queues" | "watch" | "play" | "progress" | "mark-watched"
            | "hide-continue" | "stream-stop" | "acquire-options" | "acquire-browse"
            | "acquire-start" | "title-search" | "title-details" | "title-add" => {
                if let Ok(permit) = requests.try_reserve() {
                    let phone = phone.unwrap();
                    // Cancel on receipt. The serial worker can still be waiting
                    // for the previous provider when a new search arrives.
                    titles::supersede(&self.host, &phone, kind);
                    let watch = self.host.media.accept(&phone, kind);
                    permit.send((phone, msg, watch));
                } else {
                    self.send(json!({"type":"error","code":"busy","request":msg["request"],"message":"The PC is busy. Ask again."})).await?;
                }
            }
            _ => (),
        }
        Ok(())
    }
    async fn media_link(&mut self, msg: &Value, ice: &Value) -> Result<()> {
        let Some(link @ 1..=4) = msg["link"].as_u64() else {
            return Ok(());
        };
        let link = link as u8;
        if msg["close"] == true {
            self.links.remove(&link);
        } else if let Some(sdp) = msg["sdp"].as_str() {
            self.links.remove(&link);
            self.serial += 1;
            let response = match timeout(
                Duration::from_secs(10),
                Connection::answer(
                    ice,
                    sdp,
                    link,
                    self.serial,
                    self.events.clone(),
                    self.loopback,
                ),
            )
            .await
            {
                Ok(Ok((pc, answer))) => {
                    self.links.insert(link, pc);
                    json!({"type":"media-link","link":link,"sdp":answer})
                }
                _ => json!({"type":"media-link","link":link,"closed":true}),
            };
            self.send(response).await?;
        } else if let Some(conn) = self.links.get(&link) {
            conn.candidate(msg).await
        }
        Ok(())
    }
}

fn denied(msg: &Value) -> Value {
    let message = if matches!(
        msg["type"].as_str(),
        Some("tv-subtitle-search" | "tv-subtitle-download")
    ) {
        "Allow subtitle downloads for this TV in Settings → Profile on the PC."
    } else {
        "Enable this TV action in PC settings."
    };
    json!({"type":"error","code":"not-allowed","request":msg["request"].as_i64().unwrap_or_default(),
        "message":message})
}

pub(super) fn state_changed(old: &Value, new: &Value, elapsed: Duration) -> bool {
    let playing = new["playing"] == true;
    if playing && elapsed >= Duration::from_secs(5) {
        return true;
    }
    let position = |v: &Value| v["positionMs"].as_i64().unwrap_or(0);
    let expected = position(old).saturating_add(if playing {
        elapsed.as_millis() as i64
    } else {
        0
    });
    if position(new).abs_diff(expected) > 1500 {
        return true;
    }
    match (old.as_object(), new.as_object()) {
        (Some(a), Some(b)) => {
            a.len() != b.len()
                || a.iter()
                    .any(|(key, value)| key != "positionMs" && b.get(key) != Some(value))
        }
        _ => old != new,
    }
}

pub(super) async fn serve(
    host: Arc<Host>,
    identity: Arc<Mutex<String>>,
    route: Route,
    offer: Signal,
    key: String,
    body: Value,
    ice: mpsc::Receiver<Value>,
) {
    let _ = session(host, identity, route, offer, key, body, ice).await;
}

async fn session(
    host: Arc<Host>,
    identity: Arc<Mutex<String>>,
    route: Route,
    offer: Signal,
    key: String,
    body: Value,
    mut ice: mpsc::Receiver<Value>,
) -> Result<()> {
    let (events, mut incoming) = mpsc::channel(256);
    let send = |kind: &str, body| {
        if let Some(reply) = offer.answer(&key, route.issued.is_some(), kind, body) {
            route.send(&reply)
        }
    };
    let loopback = route.issued.is_some()
        && route
            .lan
            .as_ref()
            .is_some_and(|i| i["addresses"][0] == "127.0.0.1");
    let (main, answer) = timeout(
        Duration::from_secs(15),
        Connection::answer(
            &route.ice,
            body["sdp"].as_str().unwrap_or_default(),
            0,
            0,
            events.clone(),
            loopback,
        ),
    )
    .await??;
    send("sdp", json!({"type":"answer","sdp":answer}));
    let (forward, mut forwarded) = mpsc::channel(128);
    let mut session = Session::new(
        host.clone(),
        identity,
        events,
        offer.session.clone(),
        forward,
    );
    session.television = route.television;
    session.loopback = loopback;
    ensure!(
        !session.television || route.issued.is_some(),
        "TV needs LAN signaling"
    );
    let tv_session = session.television.then(|| offer.session.clone());
    session.links.insert(0, main);
    let mut state = host.state.subscribe();
    let mut sound = session.sound.subscribe();
    let mut timer = tokio::time::interval(Duration::from_secs(30));
    timer.tick().await;
    let mut pings = 0;
    let (requests, mut queue) = mpsc::channel::<Request>(32);
    let (responses, mut replies) = mpsc::channel(32);
    let mut jobs = JoinSet::new();
    let job_session = tv_session.clone();
    jobs.spawn(async move {
        while let Some((id, msg, watch)) = queue.recv().await {
            let host = host.clone();
            let tv_session = job_session.clone();
            let response = tokio::task::spawn_blocking(move || {
                if host.stopped.load(Ordering::Acquire) {
                    return None;
                }
                if let Some(session) = tv_session.as_deref()
                    && !host.tv.allowed(&id, session, &msg)
                {
                    return Some(denied(&msg));
                }
                match msg["type"].as_str() {
                    Some(
                        "acquire-options" | "acquire-browse" | "acquire-start" | "title-search"
                        | "title-details" | "title-add",
                    ) => titles::request(&host, &id, &msg),
                    _ => catalog::queued(&host, &id, &msg, tv_session.as_deref(), &watch),
                }
            })
            .await;
            if let Ok(Some(message)) = response
                && responses.send(message).await.is_err()
            {
                break;
            }
        }
    });
    let started = Instant::now();
    loop {
        tokio::select! {
            _=timer.tick()=>{
                if session.authorized.borrow().is_none() && started.elapsed()>Duration::from_secs(45){break}
                if session.ping{pings+=1;session.send(json!({"type":"ping","number":pings})).await?}
            }
            Ok(())=state.changed(),if !session.television=>session.state(false).await?,
            message=forwarded.recv()=>match message {
                Some(message)=>session.send(message).await?,
                None=>break,
            },
            Ok(())=sound.changed()=>{
                let message=sound.borrow_and_update().clone();
                if let Some(message)=message {session.send(message).await?;}
            }
            Some(body)=ice.recv()=>session.links[&0].candidate(&body).await,
            Some(message)=replies.recv()=>session.send(message).await?,
            Some((link,serial,event))=incoming.recv()=>{
                let Some(conn)=session.links.get_mut(&link).filter(|c|c.serial==serial) else{continue};
                match event{
                    Event::Channel(dc) if dc.label()=="media-v1"=>{
                        if conn.media.is_some(){break}
                        conn.media=Some(media::attach(dc,session.host.clone(),session.authorized.subscribe(),tv_session.clone()));
                    }
                    Event::Channel(dc)=>{
                        if session.remote.replace(dc).is_some(){break}
                        if let Some(pair) = conn.pc.sctp().transport().ice_transport().get_selected_candidate_pair().await {
                            session.select(television::Route::selected(&pair.to_string()))?;
                        }
                    }
                    Event::Selected(route)=>session.select(route)?,
                    Event::Closed if link==0=>break,
                    Event::Closed=>{
                        session.links.remove(&link);
                        session.send(json!({"type":"media-link","link":link,"closed":true})).await?;
                    }
                    Event::Ice(body) if link==0=>send("ice",body),
                    Event::Ice(mut body)=>{
                        body["type"]=json!("media-link");body["link"]=json!(link);session.send(body).await?
                    }
                    Event::Message(msg)=>session.message(msg,&offer,&key,&route.ice,&requests).await?,
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn handshake_before_actions_or_library_access() -> Result<()> {
        // Exercise the state machine in memory without a peer or a socket.
        let root = tempfile::tempdir()?;
        let db = Library::open(root.path())?;
        db.set_setting("phoneRemote", "on")?;
        let (events, ui) = ui::sync_channel(32);
        let host = Arc::new(Host::load(db, root.path().to_path_buf(), events)?);
        host.pair();
        let key = host.code().unwrap();
        let offer = Signal {
            phone: "pair".into(),
            session: "0".repeat(32),
            kind: "sdp".into(),
            payload: String::new(),
            auth: String::new(),
        };
        let mut session = Session::new(
            host.clone(),
            Arc::new(Mutex::new("pair".into())),
            mpsc::channel(8).0,
            offer.session.clone(),
            mpsc::channel(8).0,
        );
        let (requests, mut queue) = mpsc::channel(8);
        let ice = Value::Null;
        let command = json!({"type":"command","action":"mute"});
        let browse = json!({"type":"browse","request":2});
        let search = json!({"type":"title-search","request":3,"query":"example"});
        let acquire = json!({"type":"acquire-options","request":4});
        let hello = json!({"type":"hello","protocol":1,"device":"Fixture","features":["ping"]});
        let pair = json!({"type":"pair","name":"Example"});
        for msg in [
            pair.clone(),
            command.clone(),
            browse.clone(),
            search.clone(),
            acquire.clone(),
            hello,
            search.clone(),
            acquire.clone(),
            command.clone(),
            browse.clone(),
        ] {
            session.message(msg, &offer, &key, &ice, &requests).await?;
        }
        assert!(session.greeted && session.ping);
        assert!(session.authorized.borrow().is_none());
        assert!(queue.try_recv().is_err());
        assert!(ui.try_recv().is_err());
        for msg in [pair, command, browse, search, acquire] {
            session.message(msg, &offer, &key, &ice, &requests).await?;
        }
        let id = session.authorized.borrow().clone().unwrap();
        assert_eq!(queue.try_recv()?.0, id);
        for kind in ["title-search", "acquire-options"] {
            let (phone, request, _) = queue.try_recv()?;
            assert_eq!(phone, id);
            assert_eq!(request["type"], kind);
        }
        assert!(
            ui.try_iter()
                .any(|e| matches!(e,PhoneEvent::Command{action,..} if action=="mute"))
        );
        assert!(host.code().is_none());
        assert_eq!(host.connected.load(Ordering::Acquire), 1);
        // Queue both before letting the worker run. Request 50 must still
        // get its numbered response without replacing request 51's file.
        let video = root.path().join("clip.mkv");
        std::fs::write(&video, [1, 2, 3, 4])?;
        let item = MediaItem {
            id: "clip".into(),
            path: video.to_string_lossy().into_owned(),
            title: "Clip".into(),
            kind: "Movie".into(),
            ..Default::default()
        };
        host.db.save(&item)?;
        let other = host.media.accept("another", "watch");
        for (number, subtitle) in [(50, 1), (51, -1)] {
            session.message(json!({"type":"watch","request":number,"id":"clip","subtitle":subtitle,"quality":"480p"}),&offer,&key,&ice,&requests).await?;
        }
        let (_, first, old) = queue.try_recv()?;
        let (_, second, new) = queue.try_recv()?;
        let early = catalog::queued(&host, &id, &first, None, &old).unwrap();
        assert_eq!(early["request"], 50);
        assert_eq!(early["code"], "replaced");
        let latest = catalog::queued(&host, &id, &second, None, &new).unwrap();
        assert_eq!(latest["request"], 51);
        assert_eq!(latest["type"], "stream");
        // A job which was already preparing at the time of cancellation
        // must also fail its final publication check.
        let stale = MediaItem {
            id: "other".into(),
            ..item
        };
        assert!(
            !host
                .media
                .start(&id, &stale, File::open(&video)?, None, None, &old)
        );
        assert!(host.media.read(&id, "file/clip", 0, 4).is_some());
        assert!(!other.replaced());
        assert!(!new.replaced());
        let pending = host.media.accept(&id, "watch");
        drop(session);
        assert!(pending.replaced());
        assert!(!other.replaced());
        assert_eq!(host.connected.load(Ordering::Acquire), 0);
        Ok(())
    }
}
