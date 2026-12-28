//! Paired phones can listen to local playback. The media channel exchanges
//! opaque, phone-specific stream IDs. Only the player supplies a local path.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    io::{Read, Seek},
    process::Stdio,
};

const SEGMENT_MS: i64 = 4_000;
const SILENCE: Duration = Duration::from_secs(10);
const ROOM: &str = "Sound on the phone isn't available in a room.";
const BACK: &str = "The sound is back on the PC.";
const NO_CONVERTER: &str =
    "This copy of BlackPearl has no converter, so it can't send its sound to the phone.";
const FAILED: &str = "The PC couldn't read the sound of this video.";

type Snapshot = (PathBuf, Option<usize>, i64, i64, bool);
type Notices = watch::Sender<Option<Value>>;

#[derive(Clone, PartialEq, Eq)]
struct Source {
    path: PathBuf,
    audio: Option<usize>,
    duration: i64,
    clock: String,
}
impl Source {
    fn new(path: PathBuf, audio: Option<usize>, duration: i64) -> Self {
        let hash = format!("{:x}", Sha256::digest(path.to_string_lossy().as_bytes()));
        Self {
            path,
            audio,
            duration,
            clock: hash[..16].into(),
        }
    }
    fn segments(&self) -> u64 {
        (self.duration.max(0) as u64).div_ceil(SEGMENT_MS as u64)
    }
}

struct Stream {
    id: String,
    source: Source,
    cache: Mutex<VecDeque<(u64, Arc<Vec<u8>>)>>,
    stopped: AtomicBool,
}

struct Listener {
    name: String,
    notices: Notices,
    heard: Instant,
    stream: Option<Arc<Stream>>,
}
impl Listener {
    fn close(&mut self) {
        if let Some(stream) = self.stream.take() {
            stream.stopped.store(true, Ordering::Release);
        }
    }
    fn end(&mut self, why: &str) {
        self.close();
        self.notices
            .send_replace(Some(json!({"type":"sound","on":false,"why":why})));
    }
    fn update(&mut self, source: Option<&Source>) {
        if self.stream.as_ref().map(|s| &s.source) != source {
            self.close();
            if let Some(source) = source.filter(|s| s.audio.is_some()) {
                self.stream = Some(Arc::new(Stream {
                    id: uuid::Uuid::new_v4().simple().to_string(),
                    source: source.clone(),
                    cache: Default::default(),
                    stopped: AtomicBool::new(false),
                }));
            }
        }
        let stream=self.stream.as_ref().map(|stream|json!({
            "streamId":stream.id,"source":stream.source.clock,"segments":stream.source.segments(),
            "segmentMs":SEGMENT_MS,"durationMs":stream.source.duration
        }));
        let why = source
            .filter(|s| s.audio.is_none())
            .map(|_| "This video has no sound.");
        self.notices.send_replace(Some(
            json!({"type":"sound","on":true,"stream":stream,"why":why}),
        ));
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Default)]
struct Playback {
    source: Option<Source>,
    in_room: bool,
    position: i64,
    playing: bool,
    sampled: Option<Instant>,
    listeners: HashMap<String, Listener>,
}
impl Playback {
    fn end_all(&mut self, why: &str) {
        for (_, mut listener) in self.listeners.drain() {
            listener.end(why);
        }
    }
}

#[derive(Default)]
pub(super) struct Sound(Mutex<Playback>);
impl Sound {
    // Called at the shell's regular phone tick, even during reconnection.
    pub fn sync(&self, snapshot: Option<Snapshot>, in_room: bool) -> Option<String> {
        let mut state = self.0.lock().unwrap();
        state.in_room = in_room;
        if in_room {
            state.end_all(ROOM);
        }
        state
            .listeners
            .retain(|_, listener| listener.heard.elapsed() <= SILENCE);
        let source = if let Some((path, audio, duration, position, playing)) = snapshot
            .filter(|(p, _, d, _, _)| !in_room && *d > 0 && !p.to_string_lossy().contains("://"))
        {
            state.position = position.clamp(0, duration);
            state.playing = playing;
            state.sampled = Some(Instant::now());
            Some(Source::new(path, audio, duration))
        } else {
            state.position = 0;
            state.playing = false;
            state.sampled = None;
            None
        };
        if state.source != source {
            for listener in state.listeners.values_mut() {
                listener.update(source.as_ref());
            }
            state.source = source;
        }
        state
            .listeners
            .values()
            .min_by_key(|l| &l.name)
            .map(|l| l.name.clone())
    }
    pub fn take_back(&self) {
        self.0.lock().unwrap().end_all(BACK);
    }
    pub fn listen(
        &self,
        phone: &str,
        name: &str,
        request: i64,
        on: bool,
        notices: &Notices,
    ) -> Value {
        let mut state = self.0.lock().unwrap();
        if on {
            if state.in_room {
                return json!({"type":"error","request":request,"code":"in-room","message":ROOM});
            }
            let source = state.source.clone();
            let listener = state
                .listeners
                .entry(phone.into())
                .or_insert_with(|| Listener {
                    name: name.to_owned(),
                    notices: notices.clone(),
                    heard: Instant::now(),
                    stream: None,
                });
            listener.notices = notices.clone();
            listener.heard = Instant::now();
            listener.update(source.as_ref());
        } else {
            state.listeners.remove(phone);
            notices.send_replace(None);
        }
        json!({"type":"listen","request":request,"on":on})
    }
    pub fn clock(&self, phone: &str, request: i64) -> Value {
        let mut state = self.0.lock().unwrap();
        if let Some(listener) = state.listeners.get_mut(phone) {
            listener.heard = Instant::now();
        }
        let elapsed = if state.playing {
            state
                .sampled
                .map_or(0, |t| t.elapsed().as_millis().min(750) as i64)
        } else {
            0
        };
        let position = state
            .position
            .saturating_add(elapsed)
            .min(state.source.as_ref().map_or(0, |s| s.duration));
        let id = state
            .source
            .as_ref()
            .filter(|s| s.audio.is_some() && state.listeners.contains_key(phone))
            .map(|s| s.clock.as_str());
        json!({"type":"clock","request":request,"source":id,"positionMs":position,"playing":state.playing})
    }
    // Called from the media worker's blocking pool. Never hold the playback
    // mutex while waiting on FFmpeg or another link's read of the same piece.
    pub fn read(
        &self,
        phone: &str,
        resource: &str,
        offset: u64,
        count: usize,
    ) -> Option<(u64, Vec<u8>)> {
        if !(1..=262144).contains(&count) {
            return None;
        }
        let mut parts = resource.split('/');
        if parts.next()? != "stream" {
            return None;
        }
        let id = parts.next()?;
        let piece = parts.next()?;
        if parts.next().is_some() || !piece.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let index = piece.parse::<u64>().ok()?;
        let stream = self
            .0
            .lock()
            .unwrap()
            .listeners
            .get(phone)?
            .stream
            .clone()?;
        if stream.id != id || index >= stream.source.segments() {
            return None;
        }
        let bytes = match stream.piece(index) {
            Ok(bytes) => bytes,
            Err(why) => {
                let mut state = self.0.lock().unwrap();
                if state
                    .listeners
                    .get(phone)
                    .and_then(|l| l.stream.as_ref())
                    .is_some_and(|s| Arc::ptr_eq(s, &stream))
                    && let Some(mut listener) = state.listeners.remove(phone)
                {
                    listener.end(why);
                }
                return None;
            }
        };
        if stream.stopped.load(Ordering::Acquire) {
            return None;
        }
        let len = bytes.len() as u64;
        let start = offset.min(len) as usize;
        Some((len, bytes[start..(start + count).min(bytes.len())].to_vec()))
    }
}

impl Stream {
    fn piece(&self, index: u64) -> Result<Arc<Vec<u8>>, &'static str> {
        let mut cache = self.cache.lock().unwrap();
        if self.stopped.load(Ordering::Acquire) {
            return Err(FAILED);
        }
        if let Some((_, data)) = cache.iter().find(|(i, _)| *i == index) {
            return Ok(data.clone());
        }
        let bytes = Arc::new(self.encode(index)?);
        if cache.len() >= 6 {
            cache.pop_front();
        }
        cache.push_back((index, bytes.clone()));
        Ok(bytes)
    }
    fn encode(&self, index: u64) -> Result<Vec<u8>, &'static str> {
        let audio = self.source.audio.ok_or(FAILED)?;
        let start = index as i64 * SEGMENT_MS;
        let length = (self.source.duration - start).min(SEGMENT_MS);
        let mut output = tempfile::tempfile().map_err(|_| FAILED)?;
        // Each read may start a fresh encoder. Restore the absolute timestamp
        // and the desktop's 10 s MPEG-TS origin, allowing for AAC priming.
        let mut cmd = crate::media_tools::command("ffmpeg");
        cmd.args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            "matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,flv,avi,mpeg,mpegts,asf,ogg,mp3,flac,wav,aac",
        ]);
        crate::media_tools::sound_piece(
            &mut cmd,
            &self.source.path,
            audio,
            start as u64,
            length as u64,
            None,
        );
        cmd.args([
            "-vn",
            "-sn",
            "-dn",
            "-map_metadata",
            "-1",
            "-output_ts_offset",
            "10",
            "-muxdelay",
            "0",
            "-muxpreload",
            "0",
            "-mpegts_flags",
            "+resend_headers+initial_discontinuity",
            "-f",
            "mpegts",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(output.try_clone().map_err(|_| FAILED)?);
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                NO_CONVERTER
            } else {
                FAILED
            }
        })?;
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(None)
                    if started.elapsed() < Duration::from_secs(12)
                        && !self.stopped.load(Ordering::Acquire)
                        && output.metadata().is_ok_and(|m| m.len() <= 1024 * 1024) =>
                {
                    std::thread::sleep(Duration::from_millis(20))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(FAILED);
                }
            }
        }
        output.rewind().map_err(|_| FAILED)?;
        let mut data = vec![];
        output
            .take(1024 * 1024 + 1)
            .read_to_end(&mut data)
            .map_err(|_| FAILED)?;
        if data.is_empty() {
            return Ok(crate::media_tools::empty_segment().to_vec());
        }
        if data.len() > 1024 * 1024 || !data.len().is_multiple_of(188) || data[0] != 0x47 {
            return Err(FAILED);
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn snapshot(audio: Option<usize>) -> Option<Snapshot> {
        Some(("private-title.mkv".into(), audio, 9001, 2123, false))
    }
    fn latest(notices: &Notices) -> Value {
        notices.borrow().clone().unwrap()
    }

    #[test]
    fn track_changes_replace_stream_but_keep_clock_and_reconnect_resumes() {
        let sound = Sound::default();
        let notices = watch::channel(None).0;
        assert!(sound.sync(snapshot(Some(1)), false).is_none());
        assert_eq!(
            sound.listen("a", "Phone", 11, true, &notices),
            json!({"type":"listen","request":11,"on":true})
        );
        let first = latest(&notices);
        let stream = &first["stream"];
        assert_eq!(stream["streamId"].as_str().unwrap().len(), 32);
        assert_eq!(stream["source"].as_str().unwrap().len(), 16);
        assert_eq!(stream["segments"], 3);
        assert_eq!(stream["segmentMs"], 4000);
        assert!(!first.to_string().contains("private-title"));
        assert_eq!(
            sound.clock("a", 12),
            json!({"type":"clock","request":12,"source":stream["source"],"positionMs":2123,"playing":false})
        );
        let fresh = watch::channel(None).0;
        sound.listen("a", "Phone", 13, true, &fresh);
        assert_eq!(latest(&fresh), first);
        assert_eq!(
            sound.sync(snapshot(Some(0)), false).as_deref(),
            Some("Phone")
        );
        let second = latest(&fresh);
        assert_ne!(stream["streamId"], second["stream"]["streamId"]);
        assert_eq!(stream["source"], second["stream"]["source"]);
        assert_eq!(latest(&notices), first);
        let old = format!("stream/{}/0", stream["streamId"].as_str().unwrap());
        assert!(sound.read("a", &old, 0, 32).is_none());
        let next = Some(("next.mkv".into(), Some(0), 10000, 0, true));
        sound.sync(next, false);
        assert_ne!(stream["source"], latest(&fresh)["stream"]["source"]);
        sound.sync(snapshot(None), false);
        assert!(latest(&fresh)["stream"].is_null());
        assert!(latest(&fresh)["why"].is_string());
        assert!(sound.sync(None, false).is_some());
        assert_eq!(latest(&fresh)["on"], true);
        assert!(latest(&fresh)["stream"].is_null());
        assert!(sound.sync(None, true).is_none());
        assert_eq!(
            latest(&fresh),
            json!({"type":"sound","on":false,"why":ROOM})
        );
        assert_eq!(
            sound.listen("a", "Phone", 14, true, &fresh)["code"],
            "in-room"
        );
    }

    #[test]
    fn clock_follows_play_pause_and_seek_without_exposing_remote_sources() {
        let sound = Sound::default();
        let notices = watch::channel(None).0;
        sound.listen("a", "A", 1, true, &notices);
        let source =
            |position, playing| Some(("movie.mkv".into(), Some(0), 10000, position, playing));
        sound.sync(source(3500, true), false);
        sound.0.lock().unwrap().sampled = Some(Instant::now() - Duration::from_millis(300));
        let time = sound.clock("a", 2);
        assert!(time["playing"] == true);
        assert!((3800..=4250).contains(&time["positionMs"].as_i64().unwrap()));
        sound.sync(source(1500, false), false);
        let paused = sound.clock("a", 3);
        assert!(paused["playing"] == false);
        assert_eq!(paused["positionMs"], 1500);
        assert_eq!(paused["source"], time["source"]);
        sound.sync(source(9900, true), false);
        sound.0.lock().unwrap().sampled = Some(Instant::now() - Duration::from_secs(2));
        assert_eq!(sound.clock("a", 4)["positionMs"], 10000);
        sound.sync(
            Some(("http://127.0.0.1/stream".into(), Some(0), 10000, 100, true)),
            false,
        );
        assert!(latest(&notices)["stream"].is_null());
        assert!(sound.clock("a", 5)["source"].is_null());
    }

    #[test]
    fn mute_is_held_until_last_listener_leaves_expires_or_pc_reclaims_it() {
        let sound = Sound::default();
        let a = watch::channel(None).0;
        let b = watch::channel(None).0;
        sound.listen("a", "A", 1, true, &a);
        sound.listen("b", "B", 2, true, &b);
        assert_eq!(sound.listen("b", "B", 3, false, &b)["on"], false);
        assert_eq!(sound.sync(None, false).as_deref(), Some("A"));
        sound.listen("b", "B", 4, true, &b);
        let age = Instant::now() - Duration::from_secs(11);
        for listener in sound.0.lock().unwrap().listeners.values_mut() {
            listener.heard = age;
        }
        sound.clock("b", 5);
        assert_eq!(sound.sync(None, false).as_deref(), Some("B"));
        sound.take_back();
        assert_eq!(latest(&b), json!({"type":"sound","on":false,"why":BACK}));
        assert!(sound.sync(None, false).is_none());
    }

    #[test]
    fn second_audio_track_produces_seekable_transport_stream_for_its_phone_only() {
        if crate::media_tools::location("ffmpeg").is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("two tracks.mkv");
        let status = crate::media_tools::command("ffmpeg")
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=460:sample_rate=44100",
                "-t",
                "9",
                "-map",
                "0:a",
                "-map",
                "0:a",
                "-c:a",
                "aac",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        let sound = Sound::default();
        let notices = watch::channel(None).0;
        sound.sync(Some((path.clone(), Some(1), 9000, 4100, false)), false);
        sound.listen("a", "Phone", 1, true, &notices);
        let id = latest(&notices)["stream"]["streamId"]
            .as_str()
            .unwrap()
            .to_string();
        let piece = format!("stream/{id}/1");
        assert!(sound.read("b", &piece, 0, 256).is_none());
        assert!(sound.read("a", &format!("stream/{id}/3"), 0, 256).is_none());
        let (size, bytes) = sound.read("a", &piece, 0, 262144).unwrap();
        assert_eq!(size, bytes.len() as u64);
        assert!(size > 1024);
        assert!(bytes.chunks(188).all(|p| p.len() == 188 && p[0] == 0x47));
        assert_eq!(sound.read("a", &piece, 128, 64).unwrap().1, bytes[128..192]);
        assert!(sound.read("a", &piece, size, 64).unwrap().1.is_empty());
        if crate::media_tools::location("ffprobe").is_some() {
            let ts = tmp.path().join("piece.ts");
            std::fs::write(&ts, &bytes).unwrap();
            let probe = crate::media_tools::command("ffprobe")
                .args(["-v", "error", "-show_streams", "-of", "json"])
                .arg(&ts)
                .output()
                .unwrap();
            assert!(probe.status.success());
            let info: Value = serde_json::from_slice(&probe.stdout).unwrap();
            let stream = &info["streams"][0];
            assert_eq!(stream["codec_name"], "aac");
            assert_eq!(stream["sample_rate"], "48000");
            assert_eq!(stream["channels"], 2);
            let start = stream["start_time"]
                .as_str()
                .unwrap()
                .parse::<f64>()
                .unwrap();
            assert!((start - 14.).abs() < 0.03, "{start}");
            // Leave the last piece uncached for the failure path below.
            let pieces: Vec<_> = (0..2)
                .map(|n| {
                    sound
                        .read("a", &format!("stream/{id}/{n}"), 0, 262144)
                        .unwrap()
                        .1
                })
                .collect();
            crate::media_tools::check_tone(&pieces).unwrap();
        }
        // Conversion failure must release mute, even if the phone keeps asking for time.
        std::fs::remove_file(path).unwrap();
        assert!(sound.read("a", &format!("stream/{id}/2"), 0, 256).is_none());
        assert_eq!(latest(&notices)["on"], false);
        assert!(sound.sync(None, false).is_none());
    }
}
