//! Prepare a guest's first converted stream while the original stays playable.
//! The session polls this alongside the control channel, so a changed offer can
//! drop the bridge and its pending reads, and a seek can change the target.
use super::*;
use crate::rooms::protocol::{Clock, Playback, Track, Tracks};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

const PREPARE: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub(crate) struct SwitchLead(Arc<AtomicU64>);

impl Default for SwitchLead {
    fn default() -> Self {
        Self(Arc::new(AtomicU64::new(400)))
    }
}
impl SwitchLead {
    fn ms(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
    pub fn shown(&self, elapsed: Duration) {
        let ms = elapsed.as_millis().min(3000) as u64;
        self.0
            .store(((self.ms() + ms) / 2).clamp(250, 1500), Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Target {
    start: u64,
    segment: u64,
    playing: bool,
}

impl Target {
    fn new(stream: &Stream, playback: &Playback, position: u64, lead: u64) -> Option<Self> {
        if !playback.playing {
            return Some(Self {
                start: position,
                segment: (position / stream.segment_ms).min(stream.segments - 1),
                playing: false,
            });
        }
        // Each segment starts on a keyframe. Leave another 250 ms for timer jitter.
        let segment = (position + lead + 250).div_ceil(stream.segment_ms);
        (segment < stream.segments).then_some(Self {
            start: segment * stream.segment_ms,
            segment,
            playing: true,
        })
    }
    fn missing(self, stream: &Stream, store: &Store) -> Option<u64> {
        // The demuxer probes piece zero before seeking. Fetch it first so
        // the encoder can continue past the piece at the switch.
        [0, self.segment, self.segment + u64::from(self.playing)]
            .into_iter()
            .find(|&n| n < stream.segments && !store.has(n))
    }
}

pub(in crate::rooms) struct Switch {
    pub bridge: Bridge,
    tracks: Option<Tracks>,
    started: Instant,
    revision: i64,
    skipped: bool,
    waiting: Option<Target>,
    fetching: JoinSet<u64>,
    fetched: std::collections::HashSet<u64>,
}

impl Switch {
    pub fn new(bridge: Bridge, tracks: Option<Tracks>) -> Self {
        Self {
            bridge,
            tracks,
            started: Instant::now(),
            revision: 0,
            skipped: false,
            waiting: None,
            fetching: JoinSet::new(),
            fetched: Default::default(),
        }
    }

    // The host can keep the previous mix available to existing viewers
    // while it prepares the replacement. Do not switch off a working file
    // onto segments with stale audio or burnt-in captions.
    pub fn matches_tracks(&self, tracks: Option<&Tracks>) -> bool {
        fn mix(tracks: Option<&Tracks>) -> (Option<&Track>, Option<&Track>) {
            (
                tracks.and_then(|t| t.audio.as_ref()),
                tracks.and_then(|t| t.subtitles.as_ref()),
            )
        }
        mix(self.tracks.as_ref()) == mix(tracks)
    }

    // Some is a warmed-up start time. None reverts to a normal open (the
    // original stalled or preparation was too slow to keep up with playback).
    pub async fn wait(
        &mut self,
        current: &Bridge,
        playback: &Playback,
        clock: &Clock,
        lead: &SwitchLead,
    ) -> Option<i64> {
        let reader = &self.bridge.resources;
        let stream = reader.stream.as_ref().unwrap();
        let lead = lead.ms();
        if self.revision != playback.revision {
            self.revision = playback.revision;
            self.waiting = None;
            // A seek must not wait on the old segment. Already cached
            // pieces remain available to the revised plan.
            self.fetching = JoinSet::new();
            if std::mem::take(&mut self.skipped) {
                self.started = Instant::now();
            }
        }
        if self.skipped {
            return std::future::pending().await;
        }
        loop {
            if !current.ready() || self.started.elapsed() >= PREPARE {
                return None;
            }
            let position = playback.target(clock.now()) as u64;
            let mut delay = 100;
            if let Some(target) = self.waiting {
                if position > target.start - lead / 2 {
                    self.waiting = None;
                    continue;
                }
                delay = (target.start - lead).saturating_sub(position).min(delay);
            } else {
                // Near the end there is no boundary to switch to. The next
                // snapshot (e.g. a seek) polls this method afresh.
                let Some(target) = Target::new(stream, playback, position, lead) else {
                    self.skipped = true;
                    self.fetching.abort_all();
                    return std::future::pending().await;
                };
                if self.fetching.is_empty() {
                    if let Some(index) = target.missing(stream, &reader.store) {
                        // A very large piece may evict an earlier one from a
                        // memory-only store. Never loop fetching them in turn.
                        if self.fetched.contains(&index) {
                            return None;
                        }
                        let reader = reader.clone();
                        self.fetching.spawn(async move {
                            reader.request(index);
                            loop {
                                if reader.unit(index, false).await.is_ok() {
                                    return index;
                                }
                                sleep(Duration::from_secs(1)).await;
                            }
                        });
                    } else if !target.playing {
                        return Some(target.start as i64);
                    } else {
                        self.waiting = Some(target);
                        continue;
                    }
                }
            }
            if delay == 0 {
                return Some(self.waiting.unwrap().start as i64);
            }
            tokio::select! {
                result = self.fetching.join_next(), if !self.fetching.is_empty() => {
                    if let Some(Ok(index)) = result {
                        self.fetched.insert(index);
                    }
                },
                _ = sleep(Duration::from_millis(delay)) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rooms::cache::Buffers;

    fn offer() -> Stream {
        Stream {
            id: "converted".into(),
            media_id: "title".into(),
            quality: "480p".into(),
            height: 480,
            video_kbps: 1000,
            duration_ms: 20000,
            segment_ms: 4000,
            segments: 5,
            preparing: false,
        }
    }

    #[test]
    fn playing_aims_for_a_reachable_keyframe_and_paused_keeps_the_exact_time() {
        let stream = offer();
        let lead = SwitchLead::default();
        let mut playback = Playback {
            playing: true,
            ..Default::default()
        };
        let target = |playback: &Playback, ms| Target::new(&stream, playback, ms, lead.ms());
        assert_eq!(target(&playback, 3350).unwrap().start, 4000);
        assert_eq!(target(&playback, 3351).unwrap().start, 8000);
        assert!(target(&playback, 15500).is_none());
        lead.shown(Duration::from_millis(1000));
        assert_eq!(lead.ms(), 700);
        assert_eq!(target(&playback, 3350).unwrap().start, 8000);
        playback.playing = false;
        let paused = target(&playback, 18452).unwrap();
        assert_eq!((paused.start, paused.segment), (18452, 4));
    }

    #[tokio::test]
    async fn preparation_keeps_the_original_readable_and_replans_on_pause_or_stall() {
        let dir = tempfile::tempdir().unwrap();
        let mut buffers = Buffers::default();
        let media = Media {
            id: "title".into(),
            title: "Test".into(),
            extension: ".mkv".into(),
            length: 4,
            subtitles: None,
        };
        let pipe = watch::channel(None).0;
        let original = buffers.open(dir.path(), &media, None).await;
        let file = Bridge::new(media.clone(), None, pipe.clone(), original.clone())
            .await
            .unwrap();
        let window = Window {
            from: 0,
            ahead: 0,
            segments: false,
        };
        original.put(0, Arc::new(b"file".to_vec()), window).await;
        file.progress().set_player(true, 20_000);
        let stream = offer();
        let store = buffers.open(dir.path(), &media, Some(&stream)).await;
        let next = Bridge::new(media, Some(stream.clone()), pipe, store.clone())
            .await
            .unwrap();
        let mut switch = Switch::new(next, None);
        let mut tracks = Tracks {
            revision: 2,
            ..Default::default()
        };
        assert!(switch.matches_tracks(Some(&tracks)));
        tracks.subtitles = Some(Track {
            index: 0,
            asset_id: Some("french".into()),
        });
        assert!(!switch.matches_tracks(Some(&tracks)));
        switch.tracks = Some(tracks.clone());
        tracks.revision += 1;
        assert!(switch.matches_tracks(Some(&tracks)));
        tracks.audio = Some(Default::default());
        assert!(!switch.matches_tracks(Some(&tracks)));
        let mut playback = Playback {
            playing: true,
            position_ms: 5500,
            ..Default::default()
        };
        let clock = Clock::new(0);
        let lead = SwitchLead::default();
        let target = Target::new(&stream, &playback, 5500, lead.ms()).unwrap();
        for n in [0, 2, 3] {
            assert_eq!(target.missing(&stream, &store), Some(n));
            store
                .put(
                    n,
                    Arc::new(vec![1]),
                    Window {
                        segments: true,
                        ..window
                    },
                )
                .await;
        }
        assert_eq!(target.missing(&stream, &store), None);
        assert!(
            timeout(
                Duration::from_millis(10),
                switch.wait(&file, &playback, &clock, &lead)
            )
            .await
            .is_err()
        );
        assert_eq!(switch.waiting.unwrap().start, 8000);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let body = client
            .get(&file.source)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(&body[..], b"file");

        // A new revision while waiting for the boundary takes priority.
        playback.revision += 1;
        playback.position_ms = 19_500;
        assert!(
            timeout(
                Duration::from_millis(10),
                switch.wait(&file, &playback, &clock, &lead)
            )
            .await
            .is_err()
        );
        assert!(switch.skipped);
        playback.revision += 1;
        playback.playing = false;
        playback.position_ms = 9333;
        assert_eq!(
            switch.wait(&file, &playback, &clock, &lead).await,
            Some(9333)
        );
        playback.position_ms = 14100;
        playback.playing = true;
        file.progress().set_player(false, 20_000);
        assert_eq!(switch.wait(&file, &playback, &clock, &lead).await, None);
    }
}
