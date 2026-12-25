//! Rooms exchange zero-based ordinals for embedded streams, independent of
//! decoder IDs. External subtitles are addressed only by their room asset ID.
use super::*;
use native::Track;

type Asset = (String, String, String);

#[derive(Default)]
pub(super) struct Room {
    pub notices: Vec<String>,
    pub buffered: Option<i64>,
    pub can_change: bool,
    audio: Option<i32>,
    subtitles: Option<i32>,
    pub assets: Vec<Asset>,
    pub active: Option<String>,
    pub quality: String,
    pub offer: Option<(&'static str, String)>,
    pub choices: Vec<String>,
    applied: bool,
}
fn embedded_id(tracks: &[Track], index: Option<i32>) -> Option<i64> {
    let index = usize::try_from(index?).ok()?;
    tracks
        .iter()
        .filter(|t| t.external.is_none())
        .nth(index)
        .map(|t| t.id)
}
fn ordinal(tracks: &[Track], id: i64) -> Option<i32> {
    if id < 0 {
        return Some(-1);
    }
    tracks
        .iter()
        .filter(|t| t.external.is_none())
        .position(|t| t.id == id)
        .and_then(|i| i.try_into().ok())
}

impl Player {
    pub(crate) fn set_room_progress(
        &mut self,
        notices: Vec<String>,
        buffered: Option<i64>,
        cx: &mut Context<Self>,
    ) {
        self.room.notices = notices;
        self.room.buffered = buffered;
        cx.notify();
    }
    pub fn set_room_tracks(
        &mut self,
        audio: Option<i32>,
        subtitles: Option<i32>,
        can_change: bool,
        assets: Vec<Asset>,
        active: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let room = &mut self.room;
        if room.audio != audio
            || room.subtitles != subtitles
            || room.active != active
            || room.assets != assets
        {
            room.audio = audio;
            room.subtitles = subtitles;
            room.assets = assets;
            room.active = active;
            room.applied = false;
        }
        room.can_change = can_change;
        self.apply_tracks(cx);
        cx.notify();
    }
    pub fn set_room_quality(
        &mut self,
        current: &str,
        choices: Vec<&str>,
        offer: Option<(&'static str, String)>,
        cx: &mut Context<Self>,
    ) {
        self.room.offer = offer;
        self.room.quality = current.to_string();
        self.room.choices = choices.into_iter().map(str::to_string).collect();
        cx.notify();
    }
    pub(super) fn may_change_tracks(&self) -> bool {
        !self.in_room || self.room.can_change
    }
    pub(super) fn apply_tracks(&mut self, cx: &mut Context<Self>) {
        if !self.state.ready {
            return;
        }
        let initial = !self.tracks_set;
        if !initial && (!self.in_room || self.room.applied) {
            return;
        }
        self.tracks_set = true;
        self.room.applied = true;
        let local_preferences = initial && (!self.in_room || self.is_host);
        let show = self.show_key.as_deref();
        let audio = embedded_id(&self.state.audio, self.room.audio).or_else(|| {
            (local_preferences && !self.audio_detector.running() && !self.manual_audio)
                .then(|| {
                    self.tracks
                        .selected(show, false, &self.state.audio)
                        .or_else(|| self.preferences.pick_audio(&self.state.audio).map(|t| t.id))
                })
                .flatten()
        });
        if let Some(id) = audio
            && !self.state.audio.iter().any(|t| t.id == id && t.selected)
        {
            self.send(Command::Audio(id));
        }
        let selected = self.state.subtitles.iter().find(|t| t.selected);
        if initial {
            self.default_subtitle = selected.map_or(-1, |t| t.id);
        }
        let mut subtitles = None;
        let mut external = self.room.active.clone();
        if let Some(asset) = &self.room.active {
            if let Some((_, _, source)) = self.room.assets.iter().find(|(id, _, _)| id == asset) {
                if let Some(track) = self
                    .state
                    .subtitles
                    .iter()
                    .find(|t| t.external.as_deref() == Some(source))
                {
                    if !track.selected {
                        self.send(Command::Subtitle(track.id));
                    }
                } else {
                    self.send(Command::AddSubtitle(PathBuf::from(source)));
                }
            } else {
                // Asset information can arrive separately from the selected id.
                self.room.applied = false;
            }
        } else {
            subtitles = match self.room.subtitles {
                Some(-1) => Some(-1),
                Some(i) => embedded_id(&self.state.subtitles, Some(i)),
                None if local_preferences
                    && !self.manual_subtitles
                    && !self.detector.running()
                    && !self.audio_detector.running() =>
                {
                    let chosen = self.tracks.selected(show, true, &self.state.subtitles);
                    self.manual_subtitles = chosen.is_some();
                    chosen
                        .or_else(|| self.preferred_subtitle(audio, false))
                        .or(Some(self.default_subtitle))
                }
                _ => None,
            };
            if let Some(id) = subtitles {
                if self.in_room
                    && let Some(source) = self
                        .state
                        .subtitles
                        .iter()
                        .find(|t| t.id == id)
                        .and_then(|t| t.external.as_ref())
                {
                    external = self
                        .room
                        .assets
                        .iter()
                        .find(|(_, _, path)| path == source)
                        .map(|(id, _, _)| id.clone());
                    if external.is_none() {
                        subtitles = Some(-1);
                    }
                }
                if let Some(id) = subtitles
                    && id != selected.map_or(-1, |t| t.id)
                {
                    self.send(Command::Subtitle(id));
                }
            }
        }
        if self.in_room && self.is_host && initial && self.room.can_change {
            // Publish only previously unspecified slots. Applying later remote
            // snapshots must never retransmit the other participant's choice.
            let audio = audio.filter(|_| self.room.audio.is_none());
            let subtitles =
                subtitles.filter(|_| self.room.subtitles.is_none() && external.is_none());
            self.publish_tracks(audio, subtitles, cx);
            if self.room.active.is_none()
                && let Some(asset) = external
            {
                cx.emit(PlayerEvent::SubtitleAsset(asset));
            }
        }
    }
    pub(super) fn complete_detection(&mut self, audio_complete: bool, cx: &mut Context<Self>) {
        if self.audio_detector.running() || (self.in_room && !self.is_host) {
            return;
        }
        let mut audio = self.state.audio.iter().find(|t| t.selected).map(|t| t.id);
        // Re-run the same priority order once the languages are known. A
        // manual choice or a room update made while decoding always wins.
        if audio_complete && !self.manual_audio && (!self.in_room || self.room.audio.is_none()) {
            let target = self
                .tracks
                .selected(self.show_key.as_deref(), false, &self.state.audio)
                .or_else(|| self.preferences.pick_audio(&self.state.audio).map(|t| t.id));
            if let Some(id) = target {
                if audio != Some(id) {
                    self.send(Command::Audio(id));
                }
                audio = Some(id);
                self.publish_tracks(audio, None, cx);
            }
        }
        if self.manual_subtitles
            || self.detector.running()
            || (self.in_room
                && (!self.is_host || self.room.active.is_some() || self.room.subtitles.is_some()))
        {
            return;
        }
        let current = self
            .state
            .subtitles
            .iter()
            .find(|t| t.selected)
            .map_or(-1, |t| t.id);
        let carried = self
            .tracks
            .selected(self.show_key.as_deref(), true, &self.state.subtitles);
        let target = carried
            .or_else(|| self.preferred_subtitle(audio, false))
            .unwrap_or(current);
        self.manual_subtitles = carried.is_some();
        if target != current {
            self.send(Command::Subtitle(target));
        }
        self.publish_tracks(None, Some(target), cx);
    }
    pub(super) fn preferred_subtitle(&self, audio: Option<i64>, restore: bool) -> Option<i64> {
        if self.manual_subtitles || (self.in_room && (!self.is_host || self.room.active.is_some()))
        {
            return None;
        }
        let audio = self.state.audio.iter().find(|t| Some(t.id) == audio);
        self.preferences
            .pick_subtitles(audio, &self.state.subtitles)
            .or_else(|| restore.then_some(self.default_subtitle))
    }
    pub(super) fn publish_tracks(
        &self,
        audio: Option<i64>,
        subtitles: Option<i64>,
        cx: &mut Context<Self>,
    ) {
        if !self.in_room || !self.room.can_change {
            return;
        }
        let audio = audio.and_then(|id| ordinal(&self.state.audio, id));
        let subtitles = subtitles.and_then(|id| ordinal(&self.state.subtitles, id));
        if audio.is_some() || subtitles.is_some() {
            cx.emit(PlayerEvent::Tracks { audio, subtitles });
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_ordinals_exclude_sidecars_and_are_not_native_track_ids() {
        let track = |id, external| Track {
            status: Default::default(),
            id,
            external,
            bitmap: false,
            label: String::new(),
            language: String::new(),
            selected: false,
        };
        let tracks = [
            track(5, None),
            track(7, Some("captions.srt".into())),
            track(9, None),
        ];
        assert_eq!(embedded_id(&tracks, Some(0)), Some(5));
        assert_eq!(embedded_id(&tracks, Some(1)), Some(9));
        assert_eq!(embedded_id(&tracks, Some(2)), None);
        assert_eq!(ordinal(&tracks, 7), None);
        assert_eq!(ordinal(&tracks, 9), Some(1));
        assert_eq!(ordinal(&tracks, -1), Some(-1));
    }
}
