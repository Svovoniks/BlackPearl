//! Rooms exchange zero-based ordinals for embedded streams, independent of
//! decoder IDs. External subtitles are addressed only by their room asset ID.
use super::*;
use native::Track;

type Asset = (String, String, String);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SubtitleSelection {
    Embedded(i32),
    Asset(String),
}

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
    sent_audio: Option<i32>,
    sent_subtitle: Option<SubtitleSelection>,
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

fn selection(index: Option<i32>, asset: Option<&String>) -> Option<SubtitleSelection> {
    asset
        .cloned()
        .map(SubtitleSelection::Asset)
        .or_else(|| index.map(SubtitleSelection::Embedded))
}

// A snapshot can acknowledge a local preference, restore a video on
// reconnect or reflect a new pick from a viewer with shared controls.
// Only the last case should override the host's next episode.
fn picked<T: PartialEq>(previous: Option<&T>, current: Option<&T>, sent: &mut Option<T>) -> bool {
    if previous == current {
        return false;
    }
    let pending = sent.take();
    current.is_some() && current != pending.as_ref()
}

impl Room {
    // One slot may still be pending identification while the other has
    // already been published. A guest can choose either at that point.
    fn tracks_established(&self) -> bool {
        self.audio.is_some()
            || self.subtitles.is_some()
            || self.active.is_some()
            || self.sent_audio.is_some()
            || self.sent_subtitle.is_some()
    }

    pub(super) fn active_name(&self) -> Option<&str> {
        let active = self.active.as_ref()?;
        self.assets
            .iter()
            .find(|(id, _, _)| id == active)
            .map(|(_, name, _)| name.as_str())
    }

    fn choice(&self, tracks: &[Track], id: i64) -> Option<SubtitleSelection> {
        if let Some(index) = ordinal(tracks, id) {
            return Some(SubtitleSelection::Embedded(index));
        }
        let source = tracks.iter().find(|t| t.id == id)?.external.as_ref()?;
        // Never send a local path or use a file the room cannot share.
        Some(
            self.assets
                .iter()
                .find(|(_, _, path)| path == source)
                .map_or(SubtitleSelection::Embedded(-1), |(id, _, _)| {
                    SubtitleSelection::Asset(id.clone())
                }),
        )
    }

    // A guest's decoder loads a shared file only when selected. Keep
    // those entries addressable by the phone even before the first load.
    fn phone_assets<'a>(&'a self, tracks: &'a [Track]) -> impl Iterator<Item = (i64, &'a Asset)> {
        self.assets.iter().enumerate().map(move |(index, asset)| {
            let id = tracks
                .iter()
                .find(|t| t.external.as_ref() == Some(&asset.2) && !asset.2.contains("://"))
                .map_or(i64::from(i32::MAX) - index as i64, |t| t.id);
            (id, asset)
        })
    }

    pub(super) fn phone_choice(&self, tracks: &[Track], id: i64) -> Option<Action> {
        if ordinal(tracks, id).is_some() && id >= -1 {
            return Some(Action::Subtitle(id));
        }
        self.phone_assets(tracks)
            .position(|(key, _)| id == key)
            .map(Action::Asset)
    }

    pub(super) fn phone_subtitles(
        &self,
        tracks: &[Track],
    ) -> (Vec<serde_json::Value>, Option<i64>) {
        use serde_json::json;
        let mut selected = None;
        let mut choices = Vec::new();
        for t in tracks.iter().filter(|t| t.external.is_none()) {
            let (name, detail) = languages::parts(t);
            choices.push(json!({"id":t.id, "name":name, "detail":detail}));
            if t.selected {
                selected = Some(t.id);
            }
        }
        for (key, (asset, name, _)) in self.phone_assets(tracks) {
            // The desktop menu uses the shared title, even if libmpv has
            // assigned a different label to the local download.
            choices.push(json!({"id":key,"name":name,"detail":null}));
            if self.active.as_ref() == Some(asset) {
                selected = Some(key);
            }
        }
        (choices, selected)
    }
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
        let changed = room.audio != audio
            || room.subtitles != subtitles
            || room.active != active
            || room.assets != assets;
        if changed && self.in_room && self.is_host && self.tracks_set && room.tracks_established() {
            let show = self.show_key.as_deref();
            if picked(room.audio.as_ref(), audio.as_ref(), &mut room.sent_audio)
                && let Some(id) = embedded_id(&self.state.audio, audio)
            {
                self.tracks.remember(show, false, id, &self.state.audio);
                self.manual_audio = true;
            }
            let old = selection(room.subtitles, room.active.as_ref());
            let new = selection(subtitles, active.as_ref());
            if picked(old.as_ref(), new.as_ref(), &mut room.sent_subtitle) {
                self.manual_subtitles = true;
                if let Some(asset) = active.as_ref() {
                    self.tracks
                        .remember_asset(show, asset, &assets, &self.state.subtitles);
                } else if let Some(id) = subtitles
                    .filter(|&s| s == -1)
                    .map(i64::from)
                    .or_else(|| embedded_id(&self.state.subtitles, subtitles))
                {
                    self.tracks.remember(show, true, id, &self.state.subtitles);
                }
            }
        }
        if changed {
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
    pub(super) fn has_subtitles(&self) -> bool {
        !self.state.subtitles.is_empty() || (self.in_room && !self.room.assets.is_empty())
    }
    pub(super) fn subtitles_off(&self) -> bool {
        (!self.in_room || self.room.active.is_none())
            && !self.state.subtitles.iter().any(|t| t.selected)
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
                let id = self.playable_subtitle(id);
                if id != selected.map_or(-1, |t| t.id) {
                    self.send(Command::Subtitle(id));
                }
            }
        }
        if self.in_room && self.is_host && initial && self.room.can_change {
            // Publish only previously unspecified slots. Applying later remote
            // snapshots must never retransmit the other participant's choice.
            self.publish_tracks(
                audio.filter(|_| self.room.audio.is_none()),
                subtitles.filter(|_| self.room.subtitles.is_none()),
                cx,
            );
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
        self.choose_tracks(None, Some(target), cx);
    }
    pub(super) fn preferred_subtitle(&self, audio: Option<i64>, restore: bool) -> Option<i64> {
        if self.manual_subtitles || (self.in_room && !self.is_host) {
            return None;
        }
        let audio = self.state.audio.iter().find(|t| Some(t.id) == audio);
        self.preferences
            .pick_subtitles(audio, &self.state.subtitles)
            .or_else(|| restore.then_some(self.default_subtitle))
    }
    fn playable_subtitle(&self, id: i64) -> i64 {
        if self.in_room
            && matches!(
                self.room.choice(&self.state.subtitles, id),
                Some(SubtitleSelection::Embedded(-1))
            )
        {
            -1
        } else {
            id
        }
    }

    pub(super) fn choose_tracks(
        &mut self,
        audio: Option<i64>,
        subtitles: Option<i64>,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = subtitles {
            self.send(Command::Subtitle(self.playable_subtitle(id)));
        }
        self.publish_tracks(audio, subtitles, cx);
    }

    pub(super) fn choose_asset(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some((id, _, _)) = self.room.assets.get(index) {
            self.manual_subtitles = true;
            self.tracks.remember_asset(
                self.show_key.as_deref(),
                id,
                &self.room.assets,
                &self.state.subtitles,
            );
            self.emit_tracks(None, Some(SubtitleSelection::Asset(id.clone())), cx);
        }
    }

    fn publish_tracks(
        &mut self,
        audio: Option<i64>,
        subtitles: Option<i64>,
        cx: &mut Context<Self>,
    ) {
        let audio = audio.and_then(|id| ordinal(&self.state.audio, id));
        let subtitles = subtitles.and_then(|id| self.room.choice(&self.state.subtitles, id));
        self.emit_tracks(audio, subtitles, cx);
    }

    fn emit_tracks(
        &mut self,
        audio: Option<i32>,
        subtitles: Option<SubtitleSelection>,
        cx: &mut Context<Self>,
    ) {
        if !self.in_room || !self.room.can_change {
            return;
        }
        if audio.is_some() {
            self.room.sent_audio = audio;
        }
        if subtitles.is_some() {
            self.room.sent_subtitle = subtitles.clone();
        }
        if audio.is_some() || subtitles.is_some() {
            cx.emit(PlayerEvent::Tracks { audio, subtitles });
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn track(id: i64, external: Option<String>) -> Track {
        Track {
            status: Default::default(),
            id,
            external,
            bitmap: false,
            label: String::new(),
            language: String::new(),
            selected: false,
        }
    }

    #[test]
    fn embedded_ordinals_exclude_sidecars_and_are_not_native_track_ids() {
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

    #[test]
    fn preferences_and_phone_choices_use_room_assets_only() {
        let mut french = track(7, Some("Video.fr.srt".into()));
        french.language = "fr".into();
        let audio = Track {
            language: "ja".into(),
            ..track(1, None)
        };
        let tracks = [track(3, None), french, track(8, Some("local.srt".into()))];
        let room = Room {
            assets: vec![(
                "shared".into(),
                "Video.fr.srt".into(),
                "Video.fr.srt".into(),
            )],
            active: Some("shared".into()),
            ..Default::default()
        };
        let rules = Preferences::new("", "off", r#"[{"audioLanguage":"ja","languages":["fr"]}]"#);
        for id in [
            Preferences::new("", "fr", "").pick_subtitles(None, &tracks),
            rules.pick_subtitles(Some(&audio), &tracks),
        ] {
            assert_eq!(
                room.choice(&tracks, id.unwrap()),
                Some(SubtitleSelection::Asset("shared".into()))
            );
        }
        let (menu, selected) = room.phone_subtitles(&tracks);
        assert_eq!(menu.len(), 2);
        assert_eq!(menu[1]["name"], "Video.fr.srt");
        assert_eq!(selected, Some(7));
        assert_eq!(room.phone_choice(&tracks, 7), Some(Action::Asset(0)));
        assert_eq!(room.phone_choice(&tracks, 3), Some(Action::Subtitle(3)));
        assert_eq!(room.phone_choice(&tracks, -1), Some(Action::Subtitle(-1)));
        assert_eq!(room.phone_choice(&tracks, 8), None);
        assert_eq!(
            room.choice(&tracks, 8),
            Some(SubtitleSelection::Embedded(-1))
        );
    }

    #[test]
    fn guest_phone_can_select_an_unloaded_asset_without_seeing_the_bridge_address() {
        let source = "http://localhost/sub-0.srt";
        let mut room = Room {
            assets: vec![("asset".into(), "Film.de.srt".into(), source.into())],
            ..Default::default()
        };
        let (menu, selected) = room.phone_subtitles(&[]);
        assert_eq!(selected, None);
        let id = menu[0]["id"].as_i64().unwrap();
        assert_eq!(room.phone_choice(&[], id), Some(Action::Asset(0)));
        room.active = Some("asset".into());
        let attached = [track(1, Some(source.into()))];
        let (loaded, selected) = room.phone_subtitles(&attached);
        assert_eq!(room.active_name(), Some("Film.de.srt"));
        assert_eq!(loaded, menu);
        assert_eq!(loaded[0]["name"], "Film.de.srt");
        assert!(!loaded[0].to_string().contains(source));
        assert_eq!(selected, Some(id));
        assert_eq!(room.phone_choice(&attached, id), Some(Action::Asset(0)));
    }

    #[test]
    fn only_a_later_room_pick_overrides_the_show_choice() {
        let mut room = Room::default();
        assert!(!room.tracks_established());
        room.audio = Some(0);
        assert!(room.tracks_established());
        assert!(picked(
            None,
            Some(&SubtitleSelection::Embedded(-1)),
            &mut room.sent_subtitle
        ));
        let mut pending = Some(1);
        assert!(!picked(Some(&0), Some(&0), &mut pending));
        assert!(!picked(Some(&0), Some(&1), &mut pending));
        assert!(picked(Some(&1), Some(&0), &mut pending));
        assert!(!picked(Some(&0), None, &mut pending));
        let assets = [("asset".into(), "First.de.srt".into(), "First.de.srt".into())];
        let mut tracks = languages::SessionTracks::default();
        for first in [
            vec![],
            vec![Track {
                language: "de".into(),
                ..track(7, Some("First.de.srt".into()))
            }],
        ] {
            tracks.remember_asset(Some("show"), "asset", &assets, &first);
            let next = [
                track(7, None),
                Track {
                    language: "de".into(),
                    ..track(9, Some("Next.de.srt".into()))
                },
            ];
            assert_eq!(tracks.selected(Some("show"), true, &next), Some(9));
            assert_eq!(tracks.selected(Some("different"), true, &next), None);
        }
    }
}
