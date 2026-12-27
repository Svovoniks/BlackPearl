//! Saved queues travel on the peer channel, separately from the player's
//! short list of titles. Only these public fields leave the library.
use super::RoomEvent;
use super::{
    Command, Rooms, Update, peer,
    protocol::{Wire, hex, now_ms, valid_name},
    session,
};
use anyhow::{Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const CHARS: usize = 40_000;
const PARTS: usize = 80;
const STATE: &str = "library-queues";
const EDIT: &str = "library-queue-edit";
const ERROR: &str = "library-queue-error";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Queue {
    id: String,
    name: String,
    media_ids: Vec<String>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    id: String,
    title: String,
    kind: String,
    year: Option<i32>,
    series: Option<String>,
    season: Option<i32>,
    episode: Option<i32>,
    episode_end: Option<i32>,
    episode_title: Option<String>,
    runtime_minutes: Option<i32>,
    #[serde(default = "available")]
    available: bool,
    #[serde(default)]
    is_virtual: bool,
    #[serde(default)]
    is_bonus: bool,
}
fn available() -> bool {
    true
}
fn none_playing() -> i64 {
    -1
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Shared {
    queues: Vec<Queue>,
    media: Vec<Item>,
    active_id: Option<String>,
    #[serde(default = "none_playing")]
    active_index: i64,
}

fn chunks(state: Value, revision: i64) -> Result<Vec<Wire>> {
    let state: Shared = serde_json::from_value(state)?;
    let bytes = STANDARD.encode(serde_json::to_vec(&state)?);
    let count = bytes.len().div_ceil(CHARS);
    ensure!(
        count <= PARTS,
        "These queues are too large to share with the room."
    );
    Ok(bytes
        .as_bytes()
        .chunks(CHARS)
        .enumerate()
        .map(|(index, part)| {
            let mut wire = Wire::new(STATE)
                .number(revision)
                .with_text(std::str::from_utf8(part).expect("base64 ASCII"));
            wire.data = Some(format!("{index}/{count}"));
            wire
        })
        .collect())
}

#[derive(Default)]
pub(super) struct Queues {
    outgoing: Vec<Wire>,
    revision: i64,
    partial: Vec<Option<String>>,
}
impl Queues {
    fn assemble(&mut self, msg: Wire) -> Option<Value> {
        let (index, total) = msg.data.as_ref()?.split_once('/')?;
        let index: usize = index.parse().ok()?;
        let total: usize = total.parse().ok()?;
        let part = msg.text?;
        if !(1..=PARTS).contains(&total)
            || index >= total
            || !(1..=CHARS).contains(&part.len())
            || msg.number < self.revision
        {
            return None;
        }
        if self.revision != msg.number || total != self.partial.len() {
            self.revision = msg.number;
            self.partial = vec![None; total];
        }
        self.partial[index] = Some(part);
        if self.partial.iter().any(Option::is_none) {
            return None;
        }
        let data: String = self.partial.drain(..).flatten().collect();
        let state: Shared = serde_json::from_slice(&STANDARD.decode(data).ok()?).ok()?;
        serde_json::to_value(state).ok()
    }
    pub(super) async fn publish(&self, peer: &peer::Peer) -> Result<()> {
        for msg in &self.outgoing {
            peer.send(msg).await?;
        }
        Ok(())
    }
}

fn valid_edit(edit: &Value) -> bool {
    let id = |v: &Value| {
        v.as_str()
            .is_some_and(|s| (1..=128).contains(&s.encode_utf16().count()))
    };
    let videos = |empty| {
        edit["mediaIds"]
            .as_array()
            .is_some_and(|a| (empty || !a.is_empty()) && a.len() <= 500 && a.iter().all(id))
    };
    match edit["action"].as_str() {
        Some("order") => {
            id(&edit["queueId"])
                && edit["fingerprint"].as_str().is_some_and(|s| hex(s, 16))
                && edit["order"].as_array().is_some_and(|a| {
                    let mut seen = std::collections::HashSet::new();
                    a.len() <= 20000
                        && a.iter().all(|i| {
                            i.as_u64()
                                .is_some_and(|i| i <= i32::MAX as u64 && seen.insert(i))
                        })
                })
        }
        Some("add") => id(&edit["queueId"]) && videos(false),
        Some("create") => {
            edit["name"].as_str().is_some_and(|s| valid_name(s, 80))
                && (edit["mediaIds"].is_null() || videos(true))
        }
        _ => false,
    }
}

pub(super) enum Request {
    Share(Value),
    Edit(String, Value),
    Reject(String, String),
}

impl session::Session {
    pub(super) async fn queue_command(&mut self, req: Request) -> Result<()> {
        match req {
            Request::Share(state) => {
                let revision = now_ms().max(self.queues.revision.saturating_add(1));
                self.queues.outgoing.clear();
                self.queues.outgoing = chunks(state, revision)?;
                self.queues.revision = revision;
                for peer in self.peers.values().filter(|p| p.negotiated) {
                    let _ = self.queues.publish(peer).await;
                }
            }
            Request::Edit(id, edit) => {
                ensure!(
                    self.roster.host() == Some(id.as_str()) && valid_edit(&edit),
                    "That queue change is no longer valid."
                );
                let peer = self
                    .peers
                    .get(&id)
                    .filter(|p| p.negotiated)
                    .ok_or_else(|| anyhow!("They are no longer connected."))?;
                peer.send(&Wire::new(EDIT).with(&edit)).await?;
            }
            Request::Reject(id, error) => {
                if let Some(peer) = self.peers.get(&id).filter(|p| p.negotiated) {
                    peer.send(&Wire::new(ERROR).with_text(&error)).await?;
                    self.queues.publish(peer).await?;
                }
            }
        }
        Ok(())
    }
    pub(super) async fn queue_message(&mut self, id: &str, msg: Wire, hosting: bool) -> Result<()> {
        if hosting && msg.kind == EDIT {
            let Some(person) = self
                .roster
                .people
                .iter()
                .find(|p| p.id == id && p.approved && !p.is_host)
            else {
                return Ok(());
            };
            if let Ok(edit) = msg.read::<Value>()
                && valid_edit(&edit)
                && self
                    .tx
                    .try_send(Update::QueueEdit(id.into(), person.name.clone(), edit))
                    .is_ok()
            {
                return Ok(());
            }
            self.queue_command(Request::Reject(
                id.into(),
                "That queue change was not understood.".into(),
            ))
            .await?;
        } else if !hosting && self.roster.host() == Some(id) {
            if msg.kind == STATE {
                if let Some(state) = self.queues.assemble(msg) {
                    let _ = self.tx.send(Update::Queues(state)).await;
                }
            } else if msg.kind == ERROR {
                let _ = self
                    .tx
                    .send(Update::QueueRefused(
                        msg.text
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| "That queue change could not be made.".into()),
                    ))
                    .await;
            }
        }
        Ok(())
    }
}

impl Rooms {
    pub fn queue_titles(&self) -> &[String] {
        self.state.queue.as_deref().unwrap_or_default()
    }
    pub fn publish_queue(&mut self, titles: Vec<String>, cx: &mut Context<Self>) {
        if !self.streaming() || self.queue_titles() == titles {
            return;
        }
        let wire = Wire::new("queue").with(&titles);
        if wire.encode().is_err()
            || wire
                .data
                .as_ref()
                .is_some_and(|s| s.encode_utf16().count() > 32768)
        {
            self.report("This queue is too large to show in the room player.", cx);
            return;
        }
        self.send(Command::Send(wire), cx);
    }
    pub fn share_queues(&mut self, state: Value, cx: &mut Context<Self>) {
        if self.streaming() && self.sender.is_some() {
            self.send(Command::Queues(Request::Share(state)), cx);
        }
    }
    pub fn host_queues(&self) -> Option<&Value> {
        if self.page.is_some() && self.viewing.as_deref() == self.roster.host() && !self.streaming()
        {
            self.host_queues.as_ref()
        } else {
            None
        }
    }
    pub fn edit_queue(&mut self, edit: Value, cx: &mut Context<Self>) {
        if let Some(host) = self.viewing.clone()
            && self.host_queues().is_some()
        {
            self.send(Command::Queues(Request::Edit(host, edit)), cx);
        } else {
            cx.emit(RoomEvent::QueueRefused(
                "Open the streamer's library to edit their queues.".into(),
            ));
        }
    }
    pub fn take_queue_edits(&mut self) -> Vec<(String, String, Value)> {
        std::mem::take(&mut self.queue_edits)
    }
    pub fn reject_queue_edit(&mut self, peer: String, reason: String, cx: &mut Context<Self>) {
        if self.streaming() {
            self.send(Command::Queues(Request::Reject(peer, reason)), cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn chunks_ignore_stale_revisions_and_keep_paths_local() {
        let state = json!({"queues":[{"id":"q","name":"映画","mediaIds":vec!["sample";5000]}],"media":[{"id":"sample","title":"A","kind":"Movie","path":"/private/path"}]});
        let mut parts = chunks(state, 3).unwrap();
        assert!(parts.len() > 1);
        let mut q = Queues::default();
        let mut earlier = parts[0].clone();
        earlier.number = 2;
        assert!(q.assemble(earlier.clone()).is_none());
        assert!(q.assemble(parts.pop().unwrap()).is_none());
        assert!(q.assemble(earlier).is_none());
        let state = parts.into_iter().find_map(|p| q.assemble(p)).unwrap();
        assert_eq!(
            state["queues"][0]["mediaIds"].as_array().unwrap().len(),
            5000
        );
        assert!(state["media"][0].get("path").is_none());
        assert!(!valid_edit(
            &json!({"action":"order","queueId":"q","fingerprint":"1234567890ABCDEF","order":[0,0]})
        ));
        assert!(!valid_edit(&json!({"action":"delete","queueId":"q"})));
        assert!(valid_edit(&json!({"action":"create","name":"Movies"})));
    }
}
