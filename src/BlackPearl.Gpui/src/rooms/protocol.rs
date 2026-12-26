//! Protocol 2 uses a JSON string in WireMessage.data, including for nested JSON.
//! Membership comes from discovery. Only the designated streamer owns playback.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use url::{Host, Url};

pub(super) const MAX_TIME: i64 = 604_800_000;

pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub(super) fn server(value: &str) -> Result<String> {
    let url = Url::parse(value.trim())
        .map_err(|_| anyhow::anyhow!("Enter an HTTPS room server address in Settings."))?;
    let loopback = match url.host() {
        Some(Host::Domain(domain)) => domain == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    ensure!(
        (url.scheme() == "https" || (url.scheme() == "http" && loopback))
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Enter an HTTPS server address, or an HTTP localhost address for testing. Do not include credentials, a query or an invitation code."
    );
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

pub(super) fn invitation(input: &str, default: &str) -> Result<(String, String)> {
    let (address, code) = input.trim().rsplit_once('#').unwrap_or((default, input));
    let code = code.trim().to_ascii_uppercase();
    ensure!(
        hex(&code, 24),
        "Paste the full invitation link or its 24-character room code. Ask for a fresh invitation if it no longer works."
    );
    Ok((server(address)?, code))
}

pub(super) fn hex(code: &str, len: usize) -> bool {
    code.len() == len && code.as_bytes().iter().all(u8::is_ascii_hexdigit)
}

pub(super) fn valid_name(s: &str, max: usize) -> bool {
    !s.trim().is_empty()
        && s.trim().encode_utf16().count() <= max
        && !s.chars().any(char::is_control)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Saved {
    pub id: String,
    pub name: String,
    pub server: String,
    pub code: String,
    pub host_key: Option<String>,
}
impl Saved {
    pub fn key(&self, field: &str) -> String {
        format!(
            "room:{}:{}:{field}",
            self.server,
            self.code.to_ascii_uppercase()
        )
    }
    pub fn address(&self) -> String {
        format!("{}#{}", self.server, self.code)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Wire {
    #[serde(rename = "type")]
    pub kind: String,
    pub sender: Option<String>,
    pub target: Option<String>,
    pub text: Option<String>,
    pub data: Option<String>,
    #[serde(default)]
    pub number: i64,
}

impl Wire {
    pub fn new(kind: &str) -> Self {
        Self {
            kind: kind.into(),
            ..Default::default()
        }
    }
    pub fn with_text(mut self, text: &str) -> Self {
        self.text = Some(text.into());
        self
    }
    pub fn to(mut self, target: &str) -> Self {
        self.target = Some(target.into());
        self
    }
    pub fn number(mut self, number: i64) -> Self {
        self.number = number;
        self
    }
    pub fn with<T: Serialize>(mut self, data: &T) -> Self {
        self.data = Some(serde_json::to_string(data).expect("string-keyed room payload"));
        self
    }
    pub fn read<T: DeserializeOwned>(&self) -> Result<T> {
        Ok(serde_json::from_str(self.data.as_deref().unwrap_or(""))?)
    }
    pub fn encode(&self) -> Result<String> {
        let s = serde_json::to_string(self)?;
        ensure!(s.len() <= 65536, "Room message too large");
        Ok(s)
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Welcome {
    pub room: String,
    pub peer: String,
    pub host: bool,
    pub owner: bool,
    pub host_key: Option<String>,
    pub guest_key: Option<String>,
    pub ice_servers: Vec<String>,
    pub force_relay: bool,
}

#[derive(Serialize, Deserialize, Clone, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Person {
    pub id: String,
    pub name: String,
    pub is_host: bool,
    pub approved: bool,
    #[serde(default)]
    pub ready: bool,
    pub guest_id: Option<String>,
    #[serde(default)]
    pub owner: bool,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub(super) struct Member {
    pub id: String,
    pub name: String,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub(super) struct Voice {
    pub peer: String,
    pub slot: u8,
    pub joined: bool,
    pub muted: bool,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub(super) struct Media {
    pub id: String,
    pub title: String,
    pub length: u64,
    pub extension: String,
    pub subtitles: Option<Vec<Media>>,
}
impl Media {
    pub fn audio_only(&self) -> bool {
        crate::library::audio_path(std::path::Path::new(&format!("track{}", self.extension)))
    }
    pub fn valid(&self) -> bool {
        !self.id.is_empty()
            && self.id.len() <= 128
            && self.title.encode_utf16().count() <= 300
            && (1..=i64::MAX as u64).contains(&self.length)
            && self.extension.encode_utf16().count() <= 16
            && self.subtitles.as_ref().is_none_or(|subs| {
                subs.len() <= 12
                    && subs.iter().all(|s| {
                        s.length <= 8_388_608
                            && s.subtitles.as_ref().is_none_or(Vec::is_empty)
                            && s.valid()
                    })
            })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Track {
    pub index: i32,
    pub asset_id: Option<String>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Tracks {
    pub media_id: String,
    pub audio: Option<Track>,
    pub subtitles: Option<Track>,
    #[serde(default)]
    pub revision: i64,
}
impl Tracks {
    pub fn valid(&self, media: &Media) -> bool {
        self.media_id == media.id
            && self
                .audio
                .as_ref()
                .is_none_or(|t| (-1..=255).contains(&t.index) && t.asset_id.is_none())
            && self.subtitles.as_ref().is_none_or(|t| {
                (-1..=255).contains(&t.index)
                    && t.asset_id.as_ref().is_none_or(|id| {
                        t.index >= 0
                            && media
                                .subtitles
                                .iter()
                                .flatten()
                                .any(|asset| asset.id == *id)
                    })
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Stream {
    pub id: String,
    pub media_id: String,
    pub quality: String,
    pub height: u32,
    pub video_kbps: u32,
    pub duration_ms: u64,
    pub segment_ms: u64,
    pub segments: u64,
    #[serde(default)]
    pub preparing: bool,
}
impl Stream {
    pub fn valid(&self, media: &Media) -> bool {
        self.media_id == media.id
            && !self.id.is_empty()
            && self.id.len() <= 64
            && !self.id.contains('/')
            && (1..=16).contains(&self.quality.len())
            && (self.preparing
                || ((144..=4320).contains(&self.height)
                    && (100..=100000).contains(&self.video_kbps)
                    && (1..=MAX_TIME as u64).contains(&self.duration_ms)
                    && (1000..=30000).contains(&self.segment_ms)
                    && self.segments == self.duration_ms.div_ceil(self.segment_ms)))
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct LastSession {
    pub title: String,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub playing: bool,
    pub updated_at: i64,
    pub people: Option<Vec<String>>,
    pub host: Option<String>,
    pub library_id: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Playback {
    pub revision: i64,
    pub media_id: String,
    pub playing: bool,
    pub position_ms: i64,
    pub at_unix_ms: i64,
    pub command_id: Option<String>,
    pub requested_playing: Option<bool>,
    #[serde(default)]
    pub generation: i64,
    #[serde(default)]
    pub seek: bool,
    pub stop: Option<serde_json::Value>,
    pub started_by: Option<serde_json::Value>,
}
impl Playback {
    pub fn wants_playback(&self) -> bool {
        self.requested_playing.unwrap_or(self.playing)
    }
    pub fn target(&self, now: i64) -> i64 {
        self.position_ms
            .saturating_add(if self.playing {
                now.saturating_sub(self.at_unix_ms).max(0)
            } else {
                0
            })
            .clamp(0, MAX_TIME)
    }
    pub fn ready(&self, value: bool) -> Wire {
        Wire::new(if value { "ready" } else { "buffering" })
            .with(&json!({"mediaId":self.media_id,"generation":self.generation}))
    }
}

// The owner's detailed view and cursor are private to the browsing session.
// Only the public activity goes to other members, on either wire message.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct LibraryActivity {
    pub peer: String,
    pub name: String,
    pub location: String,
    pub query: String,
    pub updated_at: i64,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Snapshot {
    pub people: Vec<Person>,
    pub name: Option<String>,
    pub media: Option<Media>,
    pub playback: Option<Playback>,
    #[serde(default)]
    pub shared_controls: bool,
    #[serde(default)]
    pub library_browsing: bool,
    pub library_activity: Option<LibraryActivity>,
    #[serde(default)]
    pub guest_pointers: bool,
    pub admitted_guests: Option<Vec<Member>>,
    pub removed: Option<Vec<Member>>,
    #[serde(default)]
    pub epoch: i64,
    pub last_session: Option<LastSession>,
    pub voice: Option<Vec<Voice>>,
    pub queue: Option<Vec<String>>,
    pub tracks: Option<Tracks>,
    pub stream: Option<Stream>,
}
fn valid_queue(titles: &[String]) -> bool {
    titles.len() <= 1000 && titles.iter().all(|s| s.encode_utf16().count() <= 300)
}
impl Snapshot {
    pub fn host(&self) -> Option<&str> {
        self.people
            .iter()
            .find(|p| p.is_host && p.approved)
            .map(|p| p.id.as_str())
    }
    pub fn permitted(&self, id: &str) -> bool {
        self.people.iter().any(|p| p.approved && p.id == id)
    }
    pub fn valid(&self) -> bool {
        self.people.len() <= 8
            && self
                .people
                .iter()
                .all(|p| valid_name(&p.name, 40) && !p.id.is_empty() && p.id.len() <= 128)
            && self
                .people
                .iter()
                .filter(|p| p.is_host && p.approved)
                .count()
                == 1
            && self.media.as_ref().is_none_or(Media::valid)
            && self
                .tracks
                .as_ref()
                .is_none_or(|t| self.media.as_ref().is_some_and(|m| t.valid(m)))
            && self
                .stream
                .as_ref()
                .is_none_or(|s| self.media.as_ref().is_some_and(|m| s.valid(m)))
            && self.queue.as_ref().is_none_or(|q| valid_queue(q))
            && self.playback.as_ref().is_none_or(|p| {
                self.media.as_ref().is_some_and(|m| m.id == p.media_id)
                    && (0..=MAX_TIME).contains(&p.position_ms)
                    && p.at_unix_ms >= 0
            })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct HostState {
    pub sequence: i64,
    pub host_now_ms: i64,
    pub snapshot: Snapshot,
    pub epoch: i64,
    #[serde(default)]
    pub features: i32,
}
impl HostState {
    pub fn current(&self, roster: &Snapshot, sender: &str, received: i64) -> bool {
        self.sequence > received
            && self.epoch == roster.epoch
            && self.host_now_ms > 0
            && roster.host() == Some(sender)
            && self.snapshot.host() == Some(sender)
            && self.snapshot.valid()
    }
}

#[derive(Default)]
pub(super) struct Coordinator {
    pub state: Snapshot,
    pub linked: HashSet<String>,
    scoped: HashSet<String>,
    generation: i64,
    revision: i64,
    track_revision: i64,
}
impl Coordinator {
    pub fn discover(&mut self, roster: &Snapshot, now: i64) {
        self.state.name = roster.name.clone();
        self.state.epoch = roster.epoch;
        self.scoped.retain(|id| roster.permitted(id));
        self.linked.retain(|id| roster.permitted(id));
        self.state.people = roster
            .people
            .iter()
            .filter(|p| p.approved)
            .map(|person| {
                let mut p = person.clone();
                p.guest_id = None;
                p.ready = self
                    .state
                    .people
                    .iter()
                    .any(|old| old.id == p.id && old.ready);
                p
            })
            .collect();
        self.state
            .voice
            .get_or_insert_default()
            .retain(|v| roster.permitted(&v.peer));
        self.state.queue.get_or_insert_default();
        self.try_resume(now);
    }
    pub fn selected(&mut self, media: Media, position_ms: i64, now: i64) {
        self.generation += 1;
        for p in &mut self.state.people {
            p.ready = false;
        }
        let desired = Playback {
            media_id: media.id.clone(),
            playing: true,
            position_ms: position_ms.clamp(0, MAX_TIME),
            ..Default::default()
        };
        self.state.media = Some(media);
        self.state.tracks = None;
        self.state.stream = None;
        let host = self.state.host().unwrap_or_default().to_owned();
        self.apply(&host, &Wire::new("playback").with(&desired), now);
    }
    pub(super) fn waiting(&self) -> bool {
        self.state
            .people
            .iter()
            .any(|p| p.approved && !p.ready && (p.is_host || self.linked.contains(&p.id)))
    }
    pub fn try_resume(&mut self, now: i64) {
        if !self.waiting()
            && let Some(p) = self.state.playback.as_mut()
            && !p.playing
            && p.wants_playback()
        {
            self.revision += 1;
            p.revision = self.revision;
            p.playing = true;
            p.at_unix_ms = now + 200;
            p.stop = None;
        }
    }
    pub fn apply(&mut self, id: &str, msg: &Wire, now: i64) -> bool {
        let Some(person) = self.state.people.iter().find(|p| p.id == id && p.approved) else {
            return false;
        };
        let host = person.is_host;
        let actor = json!({"peer":id,"name":person.name});
        match msg.kind.as_str() {
            "controls" if host => self.state.shared_controls = msg.number == 1,
            "tracks" if host || self.state.shared_controls => {
                let Ok(mut next) = msg.read::<Tracks>() else {
                    return false;
                };
                if !self.state.media.as_ref().is_some_and(|m| next.valid(m)) {
                    return false;
                }
                if let Some(old) = &self.state.tracks {
                    next.audio = next.audio.or_else(|| old.audio.clone());
                    next.subtitles = next.subtitles.or_else(|| old.subtitles.clone());
                }
                self.track_revision += 1;
                next.revision = self.track_revision;
                self.state.tracks = Some(next);
            }
            "queue" if host => {
                let Ok(titles) = msg.read::<Vec<String>>() else {
                    return false;
                };
                if !valid_queue(&titles)
                    || msg
                        .data
                        .as_ref()
                        .is_some_and(|s| s.encode_utf16().count() > 32768)
                {
                    return false;
                }
                self.state.queue = Some(titles);
            }
            "voice" if (0..=3).contains(&msg.number) => {
                let voice = self.state.voice.get_or_insert_default();
                let slot = voice
                    .iter()
                    .find(|v| v.peer == id)
                    .map(|v| v.slot)
                    .or_else(|| (1..=250).find(|slot| voice.iter().all(|v| v.slot != *slot)));
                let Some(slot) = slot else { return false };
                voice.retain(|v| v.peer != id);
                voice.push(Voice {
                    peer: id.into(),
                    slot,
                    joined: msg.number & 1 != 0,
                    muted: msg.number & 2 != 0,
                });
                voice.sort_by_key(|v| v.slot);
            }
            "playback" if host || self.state.shared_controls => {
                let Ok(mut p) = msg.read::<Playback>() else {
                    return false;
                };
                if !self
                    .state
                    .media
                    .as_ref()
                    .is_some_and(|m| m.id == p.media_id)
                    || !(0..=MAX_TIME).contains(&p.position_ms)
                    || p.command_id.as_ref().is_some_and(|id| id.len() > 64)
                {
                    return false;
                }
                if p.seek {
                    self.generation += 1;
                    for member in &mut self.state.people {
                        if self.scoped.contains(&member.id) {
                            member.ready = false;
                        }
                    }
                }
                let waiting = p.playing && self.waiting();
                let reason = p
                    .stop
                    .as_ref()
                    .and_then(|s| s.get("reason"))
                    .and_then(|v| v.as_str());
                let previous = self
                    .state
                    .playback
                    .as_ref()
                    .filter(|s| !s.wants_playback())
                    .and_then(|s| s.stop.clone());
                p.stop = if waiting {
                    Some(json!({"reason":"buffering"}))
                } else if p.playing {
                    None
                } else if host && reason == Some("ended") {
                    Some(json!({"reason":"ended"}))
                } else if p.seek && previous.is_some() && reason != Some("stopped") {
                    previous
                } else {
                    let mut stop = actor.clone();
                    stop["reason"] = json!(if reason == Some("stopped") {
                        "stopped"
                    } else {
                        "paused"
                    });
                    Some(stop)
                };
                p.started_by = p.playing.then_some(actor);
                p.requested_playing = Some(p.playing);
                p.playing &= !waiting;
                self.revision += 1;
                p.generation = self.generation;
                p.revision = self.revision;
                p.at_unix_ms = now + if p.playing { 200 } else { 0 };
                self.state.playback = Some(p);
            }
            "ready" | "buffering" => {
                let Some(p) = self.state.playback.as_mut() else {
                    return false;
                };
                if msg.data.is_some() {
                    let Ok(scope) = msg.read::<serde_json::Value>() else {
                        return false;
                    };
                    if scope["mediaId"] != p.media_id || scope["generation"] != p.generation {
                        return true;
                    }
                    self.scoped.insert(id.to_owned());
                } else if self.scoped.contains(id) {
                    return true;
                }
                let ready = msg.kind == "ready";
                if let Some(person) = self.state.people.iter_mut().find(|p| p.id == id) {
                    person.ready = ready;
                }
                if !ready && p.playing {
                    self.revision += 1;
                    p.revision = self.revision;
                    p.position_ms = p.target(now);
                    p.playing = false;
                    p.at_unix_ms = now;
                    let mut stop = actor;
                    stop["reason"] = json!("buffering");
                    p.stop = Some(stop);
                }
                self.try_resume(now);
            }
            _ => return false,
        }
        true
    }
}

// Match ServerClock's monotonic anchor and ten-minute minimum uncertainty filter.
pub(super) struct Clock {
    anchor: Instant,
    unix: i64,
    sent: HashMap<i64, Instant>,
    samples: Vec<(Instant, i64, i64)>,
}
impl Clock {
    pub fn new(unix: i64) -> Self {
        Self {
            anchor: Instant::now(),
            unix,
            sent: HashMap::new(),
            samples: Vec::new(),
        }
    }
    pub fn now(&self) -> i64 {
        self.unix
            .saturating_add(self.anchor.elapsed().as_millis() as i64)
    }
    pub fn sent(&mut self, id: i64) {
        self.sent.retain(|_, at| at.elapsed().as_secs() < 10);
        self.sent.insert(id, Instant::now());
    }
    pub fn receive(&mut self, id: i64, server: i64) {
        let Some(sent) = self.sent.remove(&id) else {
            return;
        };
        let now = Instant::now();
        let rtt = now.duration_since(sent).as_millis() as i64;
        if server <= 0 || rtt > 10000 {
            return;
        }
        let estimate = server.saturating_add(rtt / 2);
        let age = |at: Instant| now.duration_since(at).as_millis() as i64;
        let bound = |at: Instant, r: i64| r * 1000 + age(at);
        self.samples.retain(|&(at, r, s)| {
            age(at) <= 600000
                && s.saturating_add(age(at)).abs_diff(estimate)
                    <= ((bound(at, r) + 1000 * rtt) / 2000 + 50) as u64
        });
        self.samples.push((now, rtt, estimate));
        if let Some(&(at, _, s)) = self
            .samples
            .iter()
            .rev()
            .min_by_key(|&&(at, r, _)| bound(at, r))
        {
            self.anchor = at;
            self.unix = s;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_invitations_and_preserves_nested_json() {
        assert_eq!(
            invitation(" https://Example.org/rooms/#0123456789abcdef12345678 ", "").unwrap(),
            (
                "https://example.org/rooms".into(),
                "0123456789ABCDEF12345678".into()
            )
        );
        assert!(invitation("1234", "https://example.org").is_err());
        for invalid in [
            "http://example.org",
            "https://bad@example.org",
            "https://example.org/?key=fake",
            "https://example.org/#invite",
        ] {
            assert!(server(invalid).is_err());
        }
        assert_eq!(server("http://[::1]:123/").unwrap(), "http://[::1]:123");
        let json = Wire::new("ready")
            .with(&json!({"mediaId":"abc","generation":2}))
            .encode()
            .unwrap();
        let wire: Wire = serde_json::from_str(&json).unwrap();
        assert_eq!(wire.read::<serde_json::Value>().unwrap()["mediaId"], "abc");
    }
    fn setup() -> Coordinator {
        let mut host = Coordinator::default();
        let mut roster = Snapshot {
            epoch: 4,
            ..Default::default()
        };
        for id in ["a", "b", "c"] {
            roster.people.push(Person {
                id: id.into(),
                name: id.into(),
                is_host: id == "a",
                approved: true,
                guest_id: Some("private-id".into()),
                ..Default::default()
            });
        }
        host.discover(&roster, 1000);
        host.linked.insert("b".into());
        host.selected(
            Media {
                id: "m".into(),
                title: "Sample".into(),
                length: 100,
                extension: ".mp4".into(),
                subtitles: None,
            },
            0,
            1000,
        );
        host
    }
    #[test]
    fn scope_shared_controls_and_buffering() {
        let mut host = setup();
        assert!(host.state.people.iter().all(|p| p.guest_id.is_none()));
        let old = host.state.playback.as_ref().unwrap().ready(true);
        assert!(host.apply("a", &old, 1100));
        assert!(!host.state.playback.as_ref().unwrap().playing);
        assert!(host.apply("b", &old, 1200));
        assert!(host.state.playback.as_ref().unwrap().playing);
        assert_eq!(host.state.playback.as_ref().unwrap().target(1800), 400);
        let seek = Wire::new("playback").with(&Playback {
            playing: true,
            seek: true,
            media_id: "m".into(),
            position_ms: 5000,
            ..Default::default()
        });
        assert!(!host.apply("b", &seek, 1900));
        assert!(!host.apply("b", &Wire::new("controls").number(1), 1900));
        assert!(host.apply("a", &Wire::new("controls").number(1), 1900));
        assert!(host.apply("b", &seek, 1900));
        let ready = host.state.playback.as_ref().unwrap().ready(true);
        host.apply("a", &ready, 2000);
        host.apply("b", &old, 2001);
        host.apply("b", &Wire::new("ready"), 2002);
        assert!(!host.state.playback.as_ref().unwrap().playing);
        host.apply("b", &ready, 2003);
        assert!(host.state.playback.as_ref().unwrap().playing);
        let wait = host.state.playback.as_ref().unwrap().ready(false);
        host.apply("b", &wait, 2500);
        let state = host.state.playback.as_ref().unwrap();
        assert!(!state.playing && state.wants_playback());
        assert_eq!(state.position_ms, 5297);
        host.linked.remove("b");
        host.try_resume(2800);
        assert!(host.state.playback.as_ref().unwrap().playing);
    }
    #[test]
    fn ignores_stale_or_unappointed_streamers() {
        let snapshot = setup().state;
        let host = HostState {
            sequence: 7,
            epoch: 4,
            host_now_ms: 500,
            snapshot: snapshot.clone(),
            features: 0,
        };
        assert!(host.current(&snapshot, "a", 6));
        assert!(!host.current(&snapshot, "b", 6));
        assert!(!host.current(&snapshot, "a", 7));
        assert!(!host.current(
            &Snapshot {
                epoch: 5,
                ..snapshot
            },
            "a",
            6
        ));
    }
    #[test]
    fn clock_follows_only_its_own_pings() {
        let mut clock = Clock::new(7000);
        clock.receive(1, 30000);
        assert!(clock.now() < 9000);
        clock.sent(1);
        clock.receive(1, 30000);
        clock.receive(1, 200);
        assert!((30000..31000).contains(&clock.now()));
    }
}
