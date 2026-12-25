//! Saved queues shared with a room. Only the owner writes the database.
//! Queue indices here include missing videos, unlike the playback cursor.
use super::*;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const INVALID: &str = "That queue change was not understood.";
const MISSING: &str = "That queue no longer exists.";
const STALE: &str = "The queue changed before your change arrived. Try again.";
const UNAVAILABLE: &str = "Those videos are not available in that library right now.";
const NAME: &str = "Queue names need 1 to 80 characters.";
const ADD: &str = "Those videos could not be added.";

fn fingerprint(ids: &[String]) -> String {
    let digest = Sha256::digest(ids.join("\n").as_bytes());
    digest[..8].iter().map(|b| format!("{b:02X}")).collect()
}

fn share(
    queues: &[SavedQueue],
    catalog: &Catalog,
    active: Option<&SavedQueue>,
    cursor: Option<usize>,
) -> Value {
    let mut seen = HashSet::new();
    let media: Vec<_> = queues
        .iter()
        .flat_map(|q| &q.media_ids)
        .filter(|id| seen.insert(id.as_str()))
        .filter_map(|id| catalog.get(id))
        .map(|m| {
            json!({
                "id": m.id, "title": m.shown_name(), "kind": m.kind, "year": m.year,
                "series": m.series, "season": m.season, "episode": m.episode,
                "episodeEnd": m.episode_end, "episodeTitle": m.episode_title,
                "runtimeMinutes": m.runtime_minutes, "available": m.available,
                "isVirtual": m.is_virtual, "isBonus": m.is_bonus,
            })
        })
        .collect();
    let index = active.zip(cursor).and_then(|(q, p)| catalog.entry(q, p));
    json!({
        "queues": queues, "media": media, "activeId": active.map(|q| &q.id),
        "activeIndex": index.map_or(-1, |i| i as i64)
    })
}

// Decode only public fields. A remote media record must never supply a path
// or poster location to the local artwork loader, even if its ID matches.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SharedMedia {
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
    available: Option<bool>,
    is_virtual: Option<bool>,
    is_bonus: Option<bool>,
}

impl From<SharedMedia> for MediaItem {
    fn from(m: SharedMedia) -> Self {
        Self {
            id: m.id,
            title: m.title,
            kind: m.kind,
            year: m.year,
            series: m.series,
            season: m.season,
            episode: m.episode,
            episode_end: m.episode_end,
            episode_title: m.episode_title,
            runtime_minutes: m.runtime_minutes,
            available: m.available.unwrap_or(true),
            is_virtual: m.is_virtual.unwrap_or(false),
            is_bonus: m.is_bonus.unwrap_or(false),
            ..Default::default()
        }
    }
}

pub(super) struct GuestView {
    snapshot: Value,
    pub queues: Vec<SavedQueue>,
    pub media: Catalog,
    pub playing: Option<(String, usize)>,
    pub name: String,
    confirmation: Option<String>,
    pub notice: Option<String>,
    dismiss: Option<Task<()>>,
}

impl GuestView {
    fn read(snapshot: Value) -> serde_json::Result<Self> {
        let queues: Vec<SavedQueue> = Vec::deserialize(&snapshot["queues"])?;
        let media: Vec<SharedMedia> = Vec::deserialize(&snapshot["media"])?;
        let name = snapshot["hostName"]
            .as_str()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or("the host")
            .to_owned();
        let playing = snapshot["activeId"]
            .as_str()
            .zip(snapshot["activeIndex"].as_u64())
            .filter(|&(id, i)| {
                queues
                    .iter()
                    .any(|q| q.id == id && i < q.media_ids.len() as u64)
            })
            .map(|(id, i)| (id.to_owned(), i as usize));
        Ok(Self {
            snapshot,
            queues,
            media: Catalog::new(media.into_iter().map(MediaItem::from).collect()),
            playing,
            name,
            confirmation: None,
            notice: None,
            dismiss: None,
        })
    }

    fn order(&mut self, id: &str, order: &[usize]) -> Result<Value, &'static str> {
        let q = self.queues.iter_mut().find(|q| q.id == id).ok_or(MISSING)?;
        let edit = json!({"action": "order", "queueId": id, "fingerprint": fingerprint(&q.media_ids), "order": order});
        validate_order(q, &edit, order)?;
        // Show moves immediately. The next authoritative snapshot wins.
        q.media_ids = order.iter().map(|&i| q.media_ids[i].clone()).collect();
        if let Some((playing, old)) = &self.playing
            && playing == id
        {
            self.playing = order
                .iter()
                .position(|i| i == old)
                .map(|i| (id.to_owned(), i));
        }
        Ok(edit)
    }
}

fn validate_order(q: &SavedQueue, edit: &Value, order: &[usize]) -> Result<(), &'static str> {
    if edit["fingerprint"] != fingerprint(&q.media_ids) {
        return Err(STALE);
    }
    let mut seen = HashSet::new();
    if order.len() > 20_000
        || order
            .iter()
            .any(|&i| i >= q.media_ids.len() || !seen.insert(i))
    {
        return Err(INVALID);
    }
    Ok(())
}

fn valid_name(name: &str) -> bool {
    (1..=80).contains(&name.encode_utf16().count()) && !name.chars().any(char::is_control)
}

fn valid_ids(ids: &[String]) -> bool {
    ids.len() <= 500
        && ids
            .iter()
            .all(|id| (1..=128).contains(&id.encode_utf16().count()))
}

impl Queues {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn share_state(&self) -> Value {
        share(
            &self.saved,
            &self.catalog,
            self.active_queue(),
            self.position,
        )
    }

    pub fn set_host_queues(&mut self, state: Option<Value>, cx: &mut Context<Self>) {
        if self.host.as_ref().map(|h| &h.snapshot) == state.as_ref() {
            return;
        }
        let mut next = match state.map(GuestView::read).transpose() {
            Ok(view) => view,
            Err(_) => {
                status(cx, "Could not read the host’s queues.");
                return;
            }
        };
        let switched = self.host.as_ref().map(|h| &h.name) != next.as_ref().map(|h| &h.name);
        if switched {
            self.open = None;
            self.clear_picker(cx);
        } else if let (Some(old), Some(new)) = (&mut self.host, &mut next) {
            if let Some(message) = old.confirmation.take() {
                status(cx, message);
            }
            new.notice = old.notice.take();
            new.dismiss = old.dismiss.take();
        }
        if switched || self.host.as_ref().map(|h| &h.queues) != next.as_ref().map(|h| &h.queues) {
            self.reset_controls(cx);
        }
        self.host = next;
        if self.opened().is_none() {
            self.open = None;
        }
        self.recheck(cx);
        cx.notify();
    }

    pub fn refused(&mut self, reason: String, cx: &mut Context<Self>) {
        let Some(host) = &mut self.host else { return };
        // A refusal can be followed by the same state as before the edit.
        // Restore it even when the shell deduplicates unchanged snapshots.
        host.confirmation = None;
        let snapshot = host.snapshot.take();
        self.set_host_queues(Some(snapshot), cx);
        if let Some(host) = &mut self.host {
            host.notice = Some(reason.clone());
            host.dismiss = Some(cx.spawn(async move |view, cx| {
                cx.background_executor().timer(Duration::from_secs(6)).await;
                let _ = view.update(cx, |s, cx| {
                    if let Some(h) = &mut s.host {
                        h.notice = None;
                        cx.notify();
                    }
                });
            }));
        }
        status(cx, reason);
        cx.notify();
    }

    pub(super) fn send_order(&mut self, id: &str, order: &[usize], cx: &mut Context<Self>) -> bool {
        let Some(host) = &mut self.host else {
            return false;
        };
        match host.order(id, order) {
            Ok(edit) => {
                self.drag_epoch += 1;
                cx.emit(QueueEvent::Edit(edit));
                true
            }
            Err(reason) => {
                status(cx, reason);
                false
            }
        }
    }

    pub(super) fn send_add(
        &mut self,
        existing: Option<String>,
        name: String,
        ids: Vec<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(host) = &mut self.host else {
            return false;
        };
        if !valid_ids(&ids) || (existing.is_some() && ids.is_empty()) {
            status(cx, ADD);
            return false;
        }
        let edit = if let Some(id) = existing {
            let Some(q) = host.queues.iter().find(|q| q.id == id) else {
                status(cx, MISSING);
                return false;
            };
            host.confirmation = Some(format!("Added to {}.", q.name));
            status(
                cx,
                format!("Adding {} to {}…", video_count(ids.len()), q.name),
            );
            json!({"action": "add", "queueId": id, "mediaIds": ids})
        } else {
            if !valid_name(&name) {
                status(cx, NAME);
                return false;
            }
            host.confirmation = Some(format!("Created {name} in {}'s queues.", host.name));
            status(cx, format!("Creating {name}…"));
            json!({"action": "create", "name": name, "mediaIds": ids})
        };
        cx.emit(QueueEvent::Edit(edit));
        true
    }

    // The room layer admits peers and validates the message envelope. Recheck
    // order, availability and queue identity against the owner's current data.
    pub fn guest_edit(
        &mut self,
        guest: &str,
        edit: &Value,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.host.is_some() || self.error.is_some() {
            return Err(INVALID.into());
        }
        let target = || {
            self.saved
                .iter()
                .position(|q| edit["queueId"] == q.id)
                .ok_or(MISSING)
        };
        let (saved, message) = match edit["action"].as_str() {
            Some("order") => {
                let q = &self.saved[target()?];
                let order = Vec::<usize>::deserialize(&edit["order"]).map_err(|_| INVALID)?;
                validate_order(q, edit, &order)?;
                let action = if order.len() < q.media_ids.len() {
                    "removed a video from"
                } else {
                    "reordered"
                };
                let message = format!("{guest} {action} {}.", q.name);
                let id = q.id.clone();
                (self.apply_order(&id, &order, cx), message)
            }
            Some(action @ ("add" | "create")) => {
                let create = action == "create";
                let mut ids = if create && edit["mediaIds"].is_null() {
                    Vec::new()
                } else {
                    Vec::<String>::deserialize(&edit["mediaIds"]).map_err(|_| ADD)?
                };
                if !valid_ids(&ids) || (!create && ids.is_empty()) {
                    return Err(ADD.into());
                }
                ids.retain(|id| self.catalog.get(id).is_some_and(available));
                let mut queues = self.saved.clone();
                let message = if create {
                    let name = edit["name"]
                        .as_str()
                        .map(str::trim)
                        .filter(|n| valid_name(n))
                        .ok_or(NAME)?;
                    queues.push(saved_queue(name.into(), ids));
                    format!("{guest} created {name}.")
                } else {
                    let q = &mut queues[target()?];
                    if ids.is_empty() {
                        return Err(UNAVAILABLE.into());
                    }
                    let count = video_count(ids.len());
                    q.media_ids.extend(ids);
                    format!("{guest} added {count} to {}.", q.name)
                };
                (self.save(queues, self.position, cx), message)
            }
            _ => return Err(INVALID.into()),
        };
        if !saved {
            // Keep storage details and local file paths on the host.
            return Err("That queue change could not be saved.".into());
        }
        self.reset_controls(cx);
        self.recheck(cx);
        status(cx, message);
        cx.notify();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Catalog, GuestView, INVALID, MediaItem, STALE, SavedQueue, fingerprint, share, valid_ids,
        valid_name, validate_order,
    };
    use serde_json::json;

    fn fixture() -> (Vec<SavedQueue>, Catalog) {
        let q = SavedQueue {
            id: "q".into(),
            name: "Friday".into(),
            media_ids: ["a", "missing", "a", "b"].map(String::from).to_vec(),
        };
        let items = ["a", "b", "unlisted"].map(|id| MediaItem {
            id: id.into(),
            title: id.into(),
            path: "owner-private-path".into(),
            poster: Some("owner-private-poster".into()),
            watched: true,
            position_ms: 10_000,
            available: true,
            ..Default::default()
        });
        (vec![q], Catalog::new(items.to_vec()))
    }

    #[test]
    fn only_queued_public_fields_round_trip() {
        let (queues, catalog) = fixture();
        let mut state = share(&queues, &catalog, queues.first(), Some(1));
        assert_eq!(state["media"].as_array().unwrap().len(), 2);
        assert_eq!(state["activeIndex"], 2);
        for private in ["owner-private", "unlisted", "watched", "positionMs"] {
            assert!(!state.to_string().contains(private));
        }
        state["media"][0]["path"] = json!("guest-path");
        state["media"][0]["poster"] = json!("guest-poster");
        let guest = GuestView::read(state).unwrap();
        let m = guest.media.get("a").unwrap();
        assert!(m.path.is_empty() && m.artwork().is_none() && !m.watched);
        assert_eq!(guest.queues, queues);
        assert_eq!(guest.playing, Some(("q".to_owned(), 2)));
        let idle = share(&queues, &catalog, None, None);
        assert!(idle["activeId"].is_null());
        assert_eq!(idle["activeIndex"], -1);
    }

    #[test]
    fn guest_moves_exact_occurrences_and_host_rejects_stale_indices() {
        let (queues, catalog) = fixture();
        let mut guest = GuestView::read(share(&queues, &catalog, queues.first(), Some(1))).unwrap();
        let edit = guest.order("q", &[2, 0, 3]).unwrap();
        assert_eq!(
            edit,
            json!({"action":"order","queueId":"q","order":[2,0,3],"fingerprint":"5B6B69D74B1BA490"})
        );
        assert_eq!(guest.queues[0].media_ids, ["a", "a", "b"]);
        assert_eq!(guest.playing, Some(("q".to_owned(), 0)));
        assert_eq!(validate_order(&queues[0], &edit, &[2, 0, 3]), Ok(()));
        assert_eq!(validate_order(&queues[0], &edit, &[2, 2]), Err(INVALID));
        assert_eq!(validate_order(&queues[0], &edit, &[4]), Err(INVALID));
        assert_eq!(validate_order(&guest.queues[0], &edit, &[2, 0]), Err(STALE));
        guest.order("q", &[1, 2]).unwrap();
        assert!(guest.playing.is_none());
        assert_eq!(
            fingerprint(&["α", "b", "α"].map(String::from)),
            "FF0A8C42FD544A6F"
        );
    }

    #[test]
    fn room_limits_match_desktop_utf16_units() {
        assert!(valid_name(&"🎞".repeat(40)));
        assert!(!valid_name(&"🎞".repeat(41)));
        assert!(!valid_name("a\nb"));
        assert!(valid_ids(&vec!["v".to_owned(); 500]));
        assert!(!valid_ids(&vec!["v".to_owned(); 501]));
        assert!(!valid_ids(&["a".repeat(129)]));
        assert!(!valid_ids(&[String::new()]));
    }
}
