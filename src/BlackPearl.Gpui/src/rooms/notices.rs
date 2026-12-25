//! Text for the room overlay. Waits follow the current readiness list. A
//! revision change alone isn't enough to tell who is still buffering.
use super::{Context, Duration, HashMap, Instant, Playback, Rooms, Snapshot, Task, valid_name};

#[derive(Default)]
pub(super) struct Notices {
    transient: Vec<(String, String, Instant)>,
    departures: HashMap<String, Task<()>>,
}

fn reason(state: &Playback) -> Option<&str> {
    state.stop.as_ref()?.get("reason")?.as_str()
}

fn wait(snapshot: &Snapshot) -> Option<String> {
    let state = snapshot.playback.as_ref()?;
    if state.playing {
        return None;
    }
    let names = snapshot
        .people
        .iter()
        .filter(|p| p.approved && !p.ready)
        .map(|p| p.name.as_str())
        .collect::<Vec<_>>();
    if state.wants_playback() || reason(state) == Some("buffering") {
        return Some(if names.is_empty() {
            "Waiting for playback to resume…".into()
        } else {
            format!(
                "Waiting for {} to buffer · Resumes on its own",
                names.join(", ")
            )
        });
    }
    (reason(state) == Some("loading") && !names.is_empty()).then(|| "Loading video…".into())
}

fn actor(data: &serde_json::Value) -> Option<&str> {
    data["name"].as_str().filter(|n| valid_name(n, 40))
}

fn action(previous: Option<&Playback>, state: &Playback, me: &str) -> Option<String> {
    if state.wants_playback() {
        let old = previous.filter(|p| p.media_id == state.media_id && !p.wants_playback())?;
        let who = state.started_by.as_ref().filter(|v| v["peer"] != me)?;
        let name = actor(who)?;
        return Some(if reason(old) == Some("loading") {
            format!("{name} started the video")
        } else {
            format!("{name} resumed")
        });
    }
    if state.stop.as_ref().is_some_and(|s| s["peer"] == me) {
        return None;
    }
    let name = state.stop.as_ref().and_then(actor);
    Some(match (reason(state), name) {
        (Some("paused"), Some(name)) => {
            let seconds = state.position_ms / 1000;
            let time = if seconds >= 3600 {
                format!(
                    "{}:{:02}:{:02}",
                    seconds / 3600,
                    seconds / 60 % 60,
                    seconds % 60
                )
            } else {
                format!("{}:{:02}", seconds / 60, seconds % 60)
            };
            format!("{name} paused at {time}")
        }
        (Some("stopped"), Some(name)) => format!("{name} stopped the video"),
        (Some("stopped"), _) => "Video stopped".into(),
        (Some("ended"), _) => "Video ended".into(),
        (Some("loading"), _) => "Ready to play".into(),
        _ => "Playback paused".into(),
    })
}

impl Rooms {
    pub fn notices(&self) -> Vec<String> {
        let now = Instant::now();
        wait(&self.state)
            .into_iter()
            .chain(
                self.notices
                    .transient
                    .iter()
                    .filter(|(_, _, until)| *until > now)
                    .map(|(_, text, _)| text.clone()),
            )
            .take(3)
            .collect()
    }

    fn flash(&mut self, key: String, text: String, seconds: u64, cx: &mut Context<Self>) {
        let now = Instant::now();
        let duration = Duration::from_secs(seconds);
        self.notices
            .transient
            .retain(|(k, _, until)| *k != key && *until > now);
        self.notices
            .transient
            .insert(0, (key, text, now + duration));
        self.notices.transient.truncate(3);
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(duration).await;
            let _ = view.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    pub(super) fn update_notices(
        &mut self,
        roster: &Snapshot,
        state: &Snapshot,
        cx: &mut Context<Self>,
    ) {
        let Some(me) = self.joined.as_ref().map(|me| me.peer.clone()) else {
            return;
        };
        for p in &roster.people {
            self.notices.departures.remove(&p.id);
        }
        for p in self
            .roster
            .people
            .iter()
            .filter(|p| p.approved && p.id != me && !roster.permitted(&p.id))
        {
            let id = p.id.clone();
            let name = p.name.clone();
            // Suppress short connection interruptions.
            self.notices.departures.insert(
                id.clone(),
                cx.spawn(async move |view, cx| {
                    cx.background_executor()
                        .timer(Duration::from_secs(30))
                        .await;
                    let _ = view.update(cx, |this, cx| {
                        this.notices.departures.remove(&id);
                        if !this.roster.permitted(&id) {
                            this.flash(format!("left:{id}"), format!("{name} disconnected"), 7, cx);
                        }
                    });
                }),
            );
        }
        let Some(next) = &state.playback else {
            self.notices.transient.retain(|(k, _, _)| k != "playback");
            return;
        };
        let previous = self.state.playback.as_ref();
        if previous != Some(next) || wait(&self.state).is_some() && wait(state).is_none() {
            let resumed = previous.is_some_and(|p| {
                p.wants_playback() && next.wants_playback() && p.media_id == next.media_id
            });
            if !resumed {
                self.notices.transient.retain(|(k, _, _)| k != "playback");
            }
            if (next.wants_playback() || wait(state).is_none())
                && let Some(text) = action(previous, next, &me)
            {
                self.flash(
                    "playback".into(),
                    text,
                    if next.wants_playback() { 3 } else { 4 },
                    cx,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn buffering_tracks_every_waiting_person_without_revision_change() {
        let mut snapshot = Snapshot {
            playback: Some(Playback {
                requested_playing: Some(true),
                ..Default::default()
            }),
            people: serde_json::from_value(json!([
                {"id":"a", "name":"Alex", "approved":true, "ready":false, "isHost":true},
                {"id":"b", "name":"Bao", "approved":true, "ready":false, "isHost":false}
            ]))
            .unwrap(),
            ..Default::default()
        };
        assert_eq!(
            wait(&snapshot).unwrap(),
            "Waiting for Alex, Bao to buffer · Resumes on its own"
        );
        snapshot.people[0].ready = true;
        assert_eq!(
            wait(&snapshot).unwrap(),
            "Waiting for Bao to buffer · Resumes on its own"
        );
        snapshot.playback.as_mut().unwrap().playing = true;
        assert_eq!(wait(&snapshot), None);
    }
    #[test]
    fn pause_and_resume_name_only_other_members_and_skip_automatic_resumes() {
        let paused = Playback {
            stop: Some(json!({"reason":"paused","peer":"a","name":"Alex"})),
            position_ms: 3692000,
            ..Default::default()
        };
        assert_eq!(action(None, &paused, "a"), None);
        assert_eq!(
            action(None, &paused, "b").unwrap(),
            "Alex paused at 1:01:32"
        );
        let playing = Playback {
            playing: true,
            started_by: Some(json!({"peer":"b","name":"Bao"})),
            ..Default::default()
        };
        assert_eq!(action(Some(&paused), &playing, "a").unwrap(), "Bao resumed");
        let buffering = Playback {
            requested_playing: Some(true),
            ..Default::default()
        };
        assert_eq!(action(Some(&buffering), &playing, "a"), None);
    }
}
