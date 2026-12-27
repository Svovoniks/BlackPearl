use super::{Devices, Processing, Shared, Transmit};
use crate::rooms::{Command, Rooms};
use gpui::{Context, Task};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

#[derive(Default)]
pub(in crate::rooms) struct Control {
    shared: Arc<Shared>,
    tick: Option<Task<()>>,
    attempted: bool,
    auto_join: Option<bool>,
    ducking: bool,
    meter: u16,
    pub(in crate::rooms) dragging: bool,
    saved_volume: Option<u16>,
    reduction: u8,
    talking: HashSet<u8>,
    roster: HashMap<u8, String>,
    muted: HashSet<String>,
    levels: HashMap<String, u16>,
    remembered: HashMap<String, u16>,
}

impl Control {
    fn handle_key(&self, down: bool, repeated: bool) -> bool {
        if self.shared.transmit().ptt {
            if !repeated || !down {
                self.shared.update(|s| s.held = down && !s.muted);
            }
            false
        } else {
            down && !repeated
        }
    }

    fn should_join(&mut self, pending: bool, active: bool) -> bool {
        if active || !pending && (self.attempted || self.auto_join != Some(true)) {
            return false;
        }
        self.attempted = true;
        true
    }

    fn step(&mut self, now: u64) -> bool {
        let before = self.reduction;
        let mut changed = false;
        let mut speaking = false;
        for &slot in self.roster.keys() {
            let at = self.shared.spoken[slot as usize].load(Ordering::Relaxed);
            let elapsed = now.saturating_sub(at);
            if at != 0 && elapsed < 300 {
                changed |= self.talking.insert(slot);
            } else {
                changed |= self.talking.remove(&slot);
            }
            speaking |= at != 0 && elapsed < 900 && self.shared.gain(slot) > 0.;
        }
        self.reduction = if !self.ducking {
            0
        } else if speaking && self.shared.volume.load(Ordering::Relaxed) != 0 {
            (before + 2).min(10)
        } else {
            before.saturating_sub(1)
        };
        let meter = self.shared.peak.swap(0, Ordering::Relaxed);
        changed |= meter != self.meter;
        self.meter = meter;
        changed || before != self.reduction
    }

    fn apply_levels(&self) {
        for (&slot, id) in &self.roster {
            let level = if self.muted.contains(id) {
                0
            } else {
                self.levels.get(id).copied().unwrap_or(100)
            };
            self.shared.gains[slot as usize].store(level, Ordering::Relaxed);
        }
    }
}

impl Rooms {
    pub fn voice_duck(&self) -> f32 {
        1. - self.voice_control.reduction as f32 * 0.05
    }

    pub fn voice_key(&mut self, down: bool, repeated: bool, cx: &mut Context<Self>) -> bool {
        if !self.voice_active {
            return false;
        }
        if self.voice_control.handle_key(down, repeated) {
            self.toggle_mic(cx);
        } else if !repeated {
            cx.notify();
        }
        true
    }

    pub(in crate::rooms) fn voice_hint(&self) -> &'static str {
        if self.voice_control.shared.no_input.load(Ordering::Acquire) {
            super::LISTEN_ONLY
        } else if self.muted {
            "Microphone muted."
        } else if self.voice_control.shared.transmit().ptt {
            if self.voice_control.shared.transmit().held {
                "Sending your voice…"
            } else {
                "Hold V to talk."
            }
        } else {
            "In voice chat. Press V to mute or unmute."
        }
    }

    pub(in crate::rooms) fn cancel_voice_pending(&mut self, cx: &mut Context<Self>) {
        self.voice_pending = false;
        self.voice_control.attempted = true;
        cx.notify();
    }
    pub(in crate::rooms) fn voice_input_meter(&self) -> Option<f32> {
        let control = &self.voice_control;
        (self.voice_active && !self.muted && !control.shared.no_input.load(Ordering::Acquire))
            .then_some(f32::from(control.meter) / 100.)
    }
    pub(in crate::rooms) fn voice_output_volume(&self) -> u16 {
        self.voice_control.shared.volume.load(Ordering::Relaxed)
    }
    pub(in crate::rooms) fn adjust_voice_volume(
        &mut self,
        volume: u16,
        commit: bool,
        cx: &mut Context<Self>,
    ) {
        let volume = volume.min(200);
        self.voice_control
            .shared
            .volume
            .store(volume, Ordering::Relaxed);
        self.voice_control.dragging = !commit;
        if commit {
            if self
                .library
                .set_setting("voiceVolume", &volume.to_string())
                .is_ok()
            {
                self.voice_control.saved_volume = Some(volume);
            } else {
                self.error = Some("Could not save voice volume.".into());
            }
        }
        cx.notify();
    }
    pub(crate) fn take_voice_volume(&mut self) -> Option<u16> {
        self.voice_control.saved_volume.take()
    }

    #[cfg(debug_assertions)]
    pub(in crate::rooms) fn fixture_voice(&mut self, no_input: bool, ptt: bool) {
        self.voice_active = true;
        self.muted = no_input;
        self.voice_control.meter = 62;
        self.voice_control
            .shared
            .no_input
            .store(no_input, Ordering::Relaxed);
        self.voice_control.shared.update(|s| {
            s.ptt = ptt;
            s.muted = no_input;
        });
    }
    fn voice_volume(&self) -> u16 {
        self.setting("voiceVolume")
            .parse::<i32>()
            .unwrap_or(100)
            .clamp(0, 200) as u16
    }

    pub(in crate::rooms) fn save_voice_level(&mut self) {
        let found = *self.voice_control.shared.echo_found.lock().unwrap();
        if let Some(found) = found {
            let value = if found { "true" } else { "false" };
            if self.setting("voiceEchoFound") != value {
                self.write("voiceEchoFound", value);
            }
        }
        let saved = self
            .voice_control
            .shared
            .calibration
            .lock()
            .unwrap()
            .saved();
        if let Some(saved) = saved
            && self.setting("voiceLevel") != saved
        {
            self.write("voiceLevel", &saved);
        }
    }
    pub(in crate::rooms) fn voice_devices(&mut self, _cx: &mut Context<Self>) -> Devices {
        self.save_voice_level();
        let shared = Arc::new(Shared::default());
        *shared.echo_found.lock().unwrap() = self.setting("voiceEchoFound").parse().ok();
        let transmit = Transmit {
            ptt: self.setting("voicePushToTalk") == "true",
            always: self.setting("voiceAlwaysOn") == "true",
            mode: Processing::from_setting(&self.setting("voiceProcessing")),
            muted: self.voice_active && self.muted,
            held: false,
        };
        shared.update(|state| *state = transmit);
        shared.volume.store(self.voice_volume(), Ordering::Relaxed);
        self.voice_control.ducking = self.setting("voiceDucking") != "false";
        self.voice_control.attempted = true;
        self.voice_control.shared = shared.clone();
        self.voice_control.apply_levels();
        Devices {
            input: self.setting("voiceInput"),
            calibration: self.setting("voiceLevel"),
            output: self.setting("voiceOutput"),
            shared,
        }
    }

    pub fn voice_settings_changed(&mut self, key: &str, cx: &mut Context<Self>) {
        if key == "voiceAutoJoin" {
            let enabled = self.setting(key) == "true";
            if enabled && self.voice_control.auto_join == Some(false) && !self.voice_active {
                self.voice_control.attempted = false;
            }
            if self.voice_control.auto_join.is_some() {
                self.voice_control.auto_join = Some(enabled);
            }
            self.voice_snapshot(cx);
        }
        if !self.voice_active {
            return;
        }
        let control = &self.voice_control;
        match key {
            "voiceDucking" => {
                self.voice_control.ducking = self.setting(key) != "false";
                if !self.voice_control.ducking {
                    self.voice_control.reduction = 0;
                }
            }
            "voiceVolume" => control
                .shared
                .volume
                .store(self.voice_volume(), Ordering::Relaxed),
            "voicePushToTalk" | "voiceAlwaysOn" | "voiceProcessing" => {
                let always = self.setting("voiceAlwaysOn") == "true";
                let ptt = self.setting("voicePushToTalk") == "true";
                let mode = Processing::from_setting(&self.setting("voiceProcessing"));
                #[cfg(windows)]
                if (control.shared.transmit().mode == Processing::Off) != (mode == Processing::Off)
                {
                    // WASAPI loopback is created only while echo suppression is enabled.
                    let devices = self.voice_devices(cx);
                    self.send(Command::Voice(Some(devices)), cx);
                    cx.notify();
                    return;
                }
                control.shared.update(|s| {
                    if s.ptt != ptt {
                        s.held = false;
                    }
                    s.ptt = ptt;
                    s.always = always;
                    s.mode = mode;
                });
            }
            "voiceInput" | "voiceOutput" => {
                let devices = self.voice_devices(cx);
                self.send(Command::Voice(Some(devices)), cx);
            }
            _ => return,
        }
        cx.notify();
    }

    pub(in crate::rooms) fn voice_snapshot(&mut self, cx: &mut Context<Self>) {
        let Some(members) = self.state.voice.as_ref() else {
            return;
        };
        let Some(me) = &self.joined else {
            return;
        };
        if self.voice_control.auto_join.is_none() {
            self.voice_control.auto_join = Some(self.setting("voiceAutoJoin") == "true");
            self.voice_control.remembered =
                serde_json::from_str(&self.setting("voiceLevels")).unwrap_or_default();
        }
        let control = &mut self.voice_control;
        let roster: HashMap<_, _> = members
            .iter()
            .filter(|v| v.joined && v.slot != 0 && v.peer != me.peer)
            .map(|v| (v.slot, v.peer.clone()))
            .collect();
        for (&slot, id) in &control.roster {
            if roster.get(&slot) != Some(id) {
                control.talking.remove(&slot);
                control.shared.spoken[slot as usize].store(0, Ordering::Relaxed);
                control.shared.mix.lock().unwrap().forget(slot);
            }
        }
        for person in &self.roster.people {
            if let Some(&level) = control.remembered.get(&person.name) {
                control
                    .levels
                    .entry(person.id.clone())
                    .or_insert(level.min(200));
            }
        }
        if self.voice_active {
            let arrived = roster
                .values()
                .any(|id| !control.roster.values().any(|v| v == id));
            let left = control.roster.values().any(|id| {
                !roster.values().any(|v| v == id) && self.roster.people.iter().any(|p| &p.id == id)
            });
            if arrived || left {
                control.shared.mix.lock().unwrap().cue(arrived);
            }
        }
        control.roster = roster;
        control.apply_levels();
        if control.should_join(self.voice_pending, self.voice_active || self.voice_joining) {
            self.voice_pending = false;
            self.toggle_voice(cx);
        }
    }

    pub(in crate::rooms) fn voice_state(&mut self, joined: bool, cx: &mut Context<Self>) {
        if !joined {
            self.save_voice_level();
        }
        let control = &mut self.voice_control;
        if !joined {
            control.tick = None;
            control.meter = 0;
            control.dragging = false;
            control.reduction = 0;
            control.talking.clear();
            control.shared = Default::default();
        } else if control.tick.is_none() {
            control.tick = Some(cx.spawn(async move |view, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;
                    if view
                        .update(cx, |room, cx| {
                            let c = &mut room.voice_control;
                            if c.step(c.shared.now()) {
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
        cx.notify();
    }

    pub(in crate::rooms) fn voice_speaking(&self, slot: u8) -> bool {
        if !self.voice_active {
            return false;
        }
        if self.voice_control.roster.contains_key(&slot) {
            return self.voice_control.talking.contains(&slot);
        }
        let shared = &self.voice_control.shared;
        let at = shared.local_spoken.load(Ordering::Relaxed);
        at != 0 && shared.transmit().enabled() && shared.now().saturating_sub(at) < 250
    }
    pub(in crate::rooms) fn voice_level(&self, id: &str) -> u16 {
        self.voice_control.levels.get(id).copied().unwrap_or(100)
    }
    pub(in crate::rooms) fn voice_locally_muted(&self, id: &str) -> bool {
        self.voice_control.muted.contains(id)
    }
    pub(in crate::rooms) fn voice_set_level(
        &mut self,
        id: &str,
        value: u16,
        cx: &mut Context<Self>,
    ) {
        let value = value.min(200);
        let control = &mut self.voice_control;
        control.levels.insert(id.to_owned(), value);
        control.apply_levels();
        if let Some(person) = self
            .roster
            .people
            .iter()
            .find(|p| p.id == id && !p.name.is_empty())
        {
            let saved = &mut control.remembered;
            if saved.len() >= 50
                && !saved.contains_key(&person.name)
                && let Some(old) = saved.keys().next().cloned()
            {
                saved.remove(&old);
            }
            saved.insert(person.name.clone(), value);
            if let Ok(json) = serde_json::to_string(saved) {
                self.write("voiceLevels", &json);
            }
        }
        cx.notify();
    }
    pub(in crate::rooms) fn voice_local_mute(&mut self, id: &str, cx: &mut Context<Self>) {
        let c = &mut self.voice_control;
        if !c.muted.remove(id) {
            c.muted.insert(id.to_owned());
        }
        c.apply_levels();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn auto_join_is_opt_in_once_per_room_and_manual_requests_retry() {
        let mut c = Control::default();
        assert!(!c.should_join(false, false));
        c.auto_join = Some(false);
        assert!(!c.should_join(false, false));
        c.auto_join = Some(true);
        assert!(!c.should_join(false, true));
        assert!(c.should_join(false, false));
        assert!(!c.should_join(false, false));
        assert!(!c.should_join(true, true));
        assert!(c.should_join(true, false));
    }
    #[test]
    fn push_to_talk_is_closed_on_release_or_mute_and_repeat_is_ignored() {
        let c = Control::default();
        assert!(c.handle_key(true, false));
        assert!(!c.handle_key(false, false));
        assert!(!c.handle_key(true, true));
        c.shared.update(|s| {
            s.ptt = true;
            s.always = true;
        });
        let generation = c.shared.state.load(Ordering::Acquire);
        assert!(!c.shared.transmit().enabled());
        assert!(!c.handle_key(true, false));
        assert!(c.shared.transmit().enabled());
        assert!(!c.handle_key(false, false));
        assert!(!c.shared.transmit().enabled());
        assert_ne!(generation, c.shared.state.load(Ordering::Acquire));
        c.handle_key(true, true);
        assert!(!c.shared.transmit().enabled());
        c.shared.update(|s| s.muted = true);
        c.handle_key(true, false);
        assert!(!c.shared.transmit().enabled() && !c.shared.transmit().held);
    }
    #[test]
    fn ducking_ignores_muted_peers_releases_and_respects_output_volume() {
        let mut c = Control {
            ducking: true,
            ..Default::default()
        };
        c.roster.insert(1, "peer".into());
        c.shared.spoken[1].store(100, Ordering::Relaxed);
        for now in [100, 200, 300, 400, 500] {
            c.step(now);
        }
        assert_eq!(c.reduction, 10);
        assert!(!c.talking.contains(&1));
        for n in 0..10 {
            c.step(1000 + n * 100);
        }
        assert_eq!(c.reduction, 0);
        c.shared.spoken[1].store(2100, Ordering::Relaxed);
        c.muted.insert("peer".into());
        c.apply_levels();
        c.step(2101);
        assert_eq!(c.reduction, 0);
        c.muted.clear();
        c.levels.insert("peer".into(), 150);
        c.apply_levels();
        assert_eq!(c.shared.gain(1), 1.5);
        c.shared.volume.store(0, Ordering::Relaxed);
        c.step(2200);
        assert_eq!(c.reduction, 0);
        c.shared.volume.store(30, Ordering::Relaxed);
        c.step(2300);
        assert_eq!(c.reduction, 2);
        c.ducking = false;
        c.step(2400);
        assert_eq!(c.reduction, 0);
    }
}
