//! One control connection to every other room member. The media-upgrade
//! handshake gives file traffic its own SCTP connection (PeerTransport.cs).
use super::{
    media::Pipe,
    protocol::{Welcome, Wire},
};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::json;
use std::{sync::Arc, time::Instant};
use tokio::sync::mpsc;
use webrtc::{
    api::APIBuilder,
    data_channel::{
        RTCDataChannel, data_channel_init::RTCDataChannelInit,
        data_channel_state::RTCDataChannelState,
    },
    ice_transport::ice_candidate::RTCIceCandidateInit,
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        peer_connection_state::RTCPeerConnectionState,
        policy::ice_transport_policy::RTCIceTransportPolicy,
        sdp::session_description::RTCSessionDescription,
    },
};
const CONTROL: &str = "watchroom-control-v2";
const VOICE: &str = "voice-v1";
const CATALOG: &str = "room-catalog-v1";

pub(super) enum Message {
    Signal(Wire),
    Open(Arc<RTCDataChannel>),
    Media(Arc<Pipe>, bool),
    Control(Wire),
    Voice(Vec<u8>),
    Closed,
}
pub(super) struct Event {
    pub peer: String,
    pub generation: i64,
    pub message: Message,
}
#[derive(Clone)]
struct Route {
    peer: String,
    generation: i64,
    tx: mpsc::Sender<Event>,
    isolated: bool,
}
impl Route {
    fn send(&self, message: Message) {
        let _ = self.tx.try_send(Event {
            peer: self.peer.clone(),
            generation: self.generation,
            message,
        });
    }
    fn signal(&self, kind: &str, data: serde_json::Value) {
        let wire = if self.isolated {
            Wire::new("media-signal")
        } else {
            Wire::new("signal").to(&self.peer).number(self.generation)
        };
        self.send(Message::Signal(wire.with_text(kind).with(&data)));
    }
    fn attach(&self, dc: Arc<RTCDataChannel>) {
        let label = dc.label();
        if self.isolated && label != "media-v2"
            || !self.isolated && !matches!(label, CONTROL | "media" | VOICE | CATALOG)
        {
            return;
        }
        let pipe = matches!(label, "media" | "media-v2").then(|| Pipe::new(dc.clone()));
        if label == CONTROL || self.isolated {
            let route = self.clone();
            dc.on_close(Box::new(move || {
                route.send(Message::Closed);
                Box::pin(async {})
            }));
        }
        // webrtc-rs dispatches on_open and the read loop on independent
        // tasks. A fast peer can send its hello before our on_open runs.
        // Register the channel exactly once, ahead of any control message.
        let opened = Arc::new(std::sync::Once::new());
        let target = self.clone();
        let weak = Arc::downgrade(&dc);
        let announce = move || {
            opened.call_once(|| {
                if let Some(channel) = weak.upgrade() {
                    target.send(Message::Open(channel));
                }
            });
        };
        if label == CONTROL || label == VOICE {
            let announce = announce.clone();
            let route = self.clone();
            let voice = label == VOICE;
            dc.on_message(Box::new(move |message| {
                if voice {
                    if !message.is_string
                        && (6..=605).contains(&message.data.len())
                        && message.data[0] == 1
                    {
                        route.send(Message::Voice(message.data.to_vec()));
                    }
                } else if message.is_string
                    && message.data.len() <= 65536
                    && let Ok(msg) = serde_json::from_slice(&message.data)
                {
                    announce();
                    route.send(Message::Control(msg));
                }
                Box::pin(async {})
            }));
        }
        let route = self.clone();
        dc.on_open(Box::new(move || {
            if let Some(pipe) = pipe {
                route.send(Message::Media(pipe, route.isolated));
            } else {
                announce();
            }
            Box::pin(async {})
        }));
    }
}

struct Connection {
    _relay: Option<crate::turn::Bridge>,
    pc: Arc<RTCPeerConnection>,
    route: Route,
    early: Vec<RTCIceCandidateInit>,
    described: bool,
}
impl Drop for Connection {
    fn drop(&mut self) {
        let pc = self.pc.clone();
        tokio::spawn(async move {
            let _ = pc.close().await;
        });
    }
}
impl Connection {
    async fn create(route: Route, welcome: &Welcome, offer: bool) -> Result<Self> {
        let (ice_servers, relay) =
            crate::turn::servers(welcome.ice_servers.iter().map(String::as_str)).await;
        let config = RTCConfiguration {
            ice_servers,
            ice_transport_policy: if welcome.force_relay {
                RTCIceTransportPolicy::Relay
            } else {
                RTCIceTransportPolicy::All
            },
            ..Default::default()
        };
        let builder = APIBuilder::new();
        #[cfg(test)]
        let builder = {
            let mut settings = webrtc::api::setting_engine::SettingEngine::default();
            settings.set_include_loopback_candidate(true);
            settings.set_ip_filter(Box::new(|ip| ip.is_loopback()));
            builder.with_setting_engine(settings)
        };
        let pc = Arc::new(builder.build().new_peer_connection(config).await?);
        let sender = route.clone();
        pc.on_ice_candidate(Box::new(move|candidate|{
            if let Some(candidate)=candidate && let Ok(init)=candidate.to_json(){
                sender.signal("ice",json!({"content":format!("a={}",init.candidate),"mid":init.sdp_mid.unwrap_or_else(||"0".to_owned())}));
            }
            Box::pin(async{})
        }));
        let target = route.clone();
        pc.on_peer_connection_state_change(Box::new(move |s| {
            if matches!(
                s,
                RTCPeerConnectionState::Failed
                    | RTCPeerConnectionState::Closed
                    | RTCPeerConnectionState::Disconnected
            ) {
                target.send(Message::Closed);
            }
            Box::pin(async {})
        }));
        let incoming = route.clone();
        pc.on_data_channel(Box::new(move |dc| {
            incoming.attach(dc);
            Box::pin(async {})
        }));
        let conn = Self {
            _relay: relay,
            pc,
            route,
            early: vec![],
            described: false,
        };
        if offer {
            let labels: &[&str] = if conn.route.isolated {
                &["media-v2"]
            } else {
                &[CONTROL, "media", VOICE, CATALOG]
            };
            for &label in labels {
                let init = RTCDataChannelInit {
                    ordered: Some(!matches!(label, "media" | "media-v2" | VOICE)),
                    max_packet_life_time: (label == VOICE).then_some(400),
                    ..Default::default()
                };
                conn.route
                    .attach(conn.pc.create_data_channel(label, Some(init)).await?);
            }
            conn.describe(conn.pc.create_offer(None).await?, 0).await?;
        }
        Ok(conn)
    }
    async fn describe(&self, description: RTCSessionDescription, kind: u8) -> Result<()> {
        // Wire.Json serializes DataChannelDotnet.RtcDescriptionType numerically.
        self.route
            .signal("sdp", json!({"type":kind,"sdp":description.sdp}));
        self.pc.set_local_description(description).await?;
        Ok(())
    }
    async fn signal(&mut self, msg: &Wire, offer: bool) -> Result<()> {
        match msg.text.as_deref() {
            Some("sdp") => {
                #[derive(Deserialize)]
                struct Description {
                    r#type: u8,
                    sdp: String,
                }
                let d: Description = msg.read()?;
                ensure!(
                    d.r#type == u8::from(offer) && !self.described,
                    "Unexpected peer description"
                );
                let remote = if offer {
                    RTCSessionDescription::answer(d.sdp)?
                } else {
                    RTCSessionDescription::offer(d.sdp)?
                };
                self.pc.set_remote_description(remote).await?;
                self.described = true;
                if !offer {
                    self.describe(self.pc.create_answer(None).await?, 1).await?;
                }
                for ice in self.early.drain(..) {
                    self.pc.add_ice_candidate(ice).await?;
                }
            }
            Some("ice") => {
                #[derive(Deserialize)]
                struct Candidate {
                    content: String,
                    mid: Option<String>,
                }
                let c: Candidate = msg.read()?;
                let init = RTCIceCandidateInit {
                    candidate: c.content.trim().trim_start_matches("a=").to_owned(),
                    sdp_mid: c.mid,
                    sdp_mline_index: Some(0),
                    ..Default::default()
                };
                if self.described {
                    self.pc.add_ice_candidate(init).await?;
                } else if self.early.len() < 64 {
                    self.early.push(init);
                }
            }
            _ => {}
        }
        Ok(())
    }
}
pub(super) struct Peer {
    main: Connection,
    isolated: Option<Connection>,
    offer: bool,
    pub generation: i64,
    pub negotiated: bool,
    pub heard: Instant,
    pub receive_rate: Option<(i64, Instant)>,
    pub created: Instant,
    pub media: Option<Arc<Pipe>>,
    pub upgraded: bool,
    control: Option<Arc<RTCDataChannel>>,
    voice: Option<Arc<RTCDataChannel>>,
    voice_budget: f32,
    voice_tick: Instant,
}
impl Drop for Peer {
    fn drop(&mut self) {
        if let Some(pipe) = self.media.take() {
            pipe.close();
        }
    }
}
impl Peer {
    pub async fn create(
        peer: String,
        generation: i64,
        tx: mpsc::Sender<Event>,
        welcome: &Welcome,
    ) -> Result<Self> {
        let offer = welcome.peer < peer;
        let route = Route {
            peer,
            generation,
            tx,
            isolated: false,
        };
        let main = Connection::create(route, welcome, offer).await?;
        let now = Instant::now();
        Ok(Self {
            main,
            isolated: None,
            offer,
            generation,
            negotiated: false,
            heard: now,
            receive_rate: None,
            created: now,
            media: None,
            upgraded: false,
            control: None,
            voice: None,
            voice_budget: 50.,
            voice_tick: now,
        })
    }
    pub async fn signal(&mut self, msg: &Wire, welcome: &Welcome) -> Result<()> {
        if msg.kind == "signal" {
            return self.main.signal(msg, self.offer).await;
        }
        if msg.kind == "media-signal" && !matches!(msg.text.as_deref(), Some("sdp" | "ice")) {
            return Ok(());
        }
        if self.isolated.is_none() {
            let route = Route {
                isolated: true,
                ..self.main.route.clone()
            };
            self.isolated = Some(Connection::create(route, welcome, self.offer).await?);
        }
        if msg.kind == "media-signal"
            && let Some(conn) = self.isolated.as_mut()
        {
            conn.signal(msg, self.offer).await?;
        }
        Ok(())
    }
    pub async fn opened(&mut self, channel: Arc<RTCDataChannel>) -> Result<()> {
        match channel.label() {
            CONTROL if self.control.is_none() => {
                self.control = Some(channel);
                self.send(&Wire::new("media-upgrade").number(2)).await?;
                self.send(&Wire::new("control-hello").number(3)).await?;
            }
            VOICE if self.voice.is_none() => self.voice = Some(channel),
            _ => {}
        }
        Ok(())
    }
    pub async fn send(&self, message: &Wire) -> Result<()> {
        let dc = self
            .control
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Room controls unavailable"))?;
        ensure!(
            dc.ready_state() == RTCDataChannelState::Open,
            "Room controls closed"
        );
        dc.send_text(message.encode()?).await?;
        Ok(())
    }
    pub fn admit_voice(&mut self) -> bool {
        self.voice_budget =
            (self.voice_budget + self.voice_tick.elapsed().as_secs_f32() * 60.).min(60.);
        self.voice_tick = Instant::now();
        if self.voice_budget < 1. {
            return false;
        }
        self.voice_budget -= 1.;
        true
    }
    pub async fn talk(&self, data: &[u8]) {
        if let Some(dc) = &self.voice
            && dc.buffered_amount().await < 6000
        {
            let _ = dc.send(&data.to_vec().into()).await;
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn room_offer_reaches_tcp_only_relay_without_incoming_traffic() -> Result<()> {
    use tokio::{io::AsyncReadExt, net::TcpListener, time::timeout};
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = listener.local_addr()?;
    let welcome = serde_json::from_value(json!({
        "room": "test", "peer": "a", "owner": true, "host": true, "forceRelay": true,
        "iceServers": [format!("turn://test:example@{endpoint}?transport=tcp")]
    }))?;
    let (tx, _events) = mpsc::channel(32);
    let peer = Peer::create("b".into(), 1, tx, &welcome).await?;
    let mut header = [0; 20];
    timeout(std::time::Duration::from_secs(5), async {
        let (mut stream, _) = listener.accept().await?;
        stream.read_exact(&mut header).await
    })
    .await??;
    assert_eq!(header[..2], [0, 3]);
    drop(peer);
    Ok(())
}
