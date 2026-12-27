//! Optional, local-only audio and subtitle identification. FFmpeg decodes a bounded
//! sample. Picture streams go through Tesseract before language detection.
//! Missing tools and failed decodes are never cached as a detected language.
mod cld3;
mod ocr;
mod prefetch;
pub(super) use prefetch::Prefetch;
mod speech;
use super::native::{LanguageStatus, Track};
use crate::library::{Library, language};
use std::{
    collections::{HashMap, HashSet},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

const MISSING_FFMPEG: &str = "Install FFmpeg to identify untagged subtitle languages.";
const MAX_TRACKS: usize = 32;
const UNREADABLE: &str = "Could not identify all subtitle languages. You can still choose a track.";
type Detection<T> = Result<T, &'static str>;

#[derive(Default)]
pub(super) struct Detector {
    file: PathBuf,
    audio: bool,
    pending: HashSet<i64>,
    attempted: HashSet<i64>,
    found: HashMap<i64, String>,
    cancel: Arc<AtomicBool>,
    updates: Option<Receiver<(i64, Detection<Option<String>>)>>,
    warning: Option<&'static str>,
}

impl Drop for Detector {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
struct Sample {
    audio: bool,
    id: i64,
    ordinal: i64,
    external: bool,
    path: PathBuf,
    bitmap: bool,
}

impl Sample {
    fn sidecar(&self, extension: &str) -> bool {
        self.external
            && self
                .path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
    }
}

fn local(path: &Path) -> bool {
    let value = path.as_os_str().to_string_lossy();
    !value.contains("://")
        && !value
            .as_bytes()
            .get(..2)
            .is_some_and(|s| s.iter().all(|b| matches!(b, b'/' | b'\\')))
        && !value.is_empty()
}

// Queue only filesystem paths. The worker must also check network paths
// against the configured folders before opening any files.
fn candidate(path: &Path, library: Option<&Library>) -> bool {
    local(path) || (library.is_some() && crate::library::unc_candidate(path))
}

fn allowed(path: &Path, library: Option<&Library>) -> bool {
    local(path) || library.is_some_and(|db| db.allows_unc(path))
}

impl Detector {
    pub fn new(file: PathBuf, audio: bool) -> Self {
        let mut detector = Self::default();
        detector.file = file;
        detector.audio = audio;
        detector
    }
    pub fn hint(&self) -> Option<&'static str> {
        if self.updates.is_some() {
            Some(if self.audio {
                "Identifying audio languages…"
            } else {
                "Identifying subtitle languages…"
            })
        } else {
            self.warning
        }
    }
    pub fn running(&self) -> bool {
        self.updates.is_some()
    }
    pub fn enrich(&mut self, tracks: &mut [Track], library: Option<&Library>) -> bool {
        if !candidate(&self.file, library) {
            return false;
        }
        let mut completed = false;
        if let Some(rx) = &self.updates {
            loop {
                match rx.try_recv() {
                    Ok((id, result)) => {
                        self.pending.remove(&id);
                        match result {
                            Ok(Some(lang)) => {
                                self.found.insert(id, lang);
                            }
                            Err(message) => self.warning = Some(message),
                            Ok(None) => (),
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.pending.clear();
                        self.updates = None;
                        completed = true;
                        break;
                    }
                }
            }
        }
        // MPV can expose several tracks for a single VobSub index.
        // Count within each source, including tracks with known languages.
        let mut embedded = 0;
        let mut sidecars = HashMap::new();
        let mut jobs = vec![];
        let selected = tracks.iter().find(|t| t.selected).map(|t| t.id);
        for track in tracks {
            let ordinal = match track.external.as_deref() {
                Some(path) => sidecars.entry(path).or_default(),
                None => &mut embedded,
            };
            *ordinal += 1;
            if !self.audio
                && let Some(file) = track.external.as_deref().map(Path::new)
                && candidate(file, library)
                && let Some(code) = crate::library::subtitle_language(file)
            {
                track.language = code.to_owned();
                track.status = LanguageStatus::Named;
                continue;
            }
            if let Some(lang) = self.found.get(&track.id) {
                track.language = lang.clone();
                track.status = LanguageStatus::Detected;
                continue;
            }
            if language(&track.language).is_some() || self.audio && track.external.is_some() {
                continue;
            }
            track.status = if self.pending.contains(&track.id) {
                LanguageStatus::Pending
            } else {
                LanguageStatus::Unknown
            };
            if self.running()
                || self.attempted.len() >= MAX_TRACKS
                || !self.attempted.insert(track.id)
            {
                continue;
            }
            let path = track
                .external
                .as_deref()
                .map_or_else(|| self.file.clone(), PathBuf::from);
            if candidate(&path, library) {
                self.pending.insert(track.id);
                track.status = LanguageStatus::Pending;
                jobs.push(Sample {
                    audio: self.audio,
                    id: track.id,
                    path,
                    bitmap: track.bitmap,
                    ordinal: *ordinal,
                    external: track.external.is_some(),
                });
            }
        }
        if !jobs.is_empty() {
            jobs.sort_by_key(|sample| Some(sample.id) != selected);
            let cancel = self.cancel.clone();
            let library = library.cloned();
            let video = self.file.clone();
            let (tx, rx) = mpsc::channel();
            self.updates = Some(rx);
            if thread::Builder::new()
                .name("BlackPearl track languages".into())
                .spawn(move || {
                    if !allowed(&video, library.as_ref()) {
                        return;
                    }
                    for sample in jobs {
                        if cancel.load(Ordering::Acquire) {
                            break;
                        }
                        let result = detect(&sample, library.as_ref(), &cancel);
                        if tx.send((sample.id, result)).is_err() {
                            break;
                        }
                    }
                })
                .is_err()
            {
                self.warning = Some(if self.audio {
                    speech::FAILED
                } else {
                    UNREADABLE
                });
            }
        }
        completed
    }
}

fn file_version(path: &Path) -> Option<(u64, std::time::SystemTime)> {
    let m = path.metadata().ok()?;
    m.is_file().then_some((m.len(), m.modified().ok()?))
}

fn detect(
    sample: &Sample,
    library: Option<&Library>,
    cancel: &AtomicBool,
) -> Detection<Option<String>> {
    if cancel.load(Ordering::Acquire) {
        return Err(UNREADABLE);
    }
    if !allowed(&sample.path, library) || !sample.path.is_file() {
        return Ok(None);
    }
    // Only embedded streams use the video's cache. A sidecar and its
    // companion packet file may change independently of the video.
    let library = library.filter(|_| !sample.external);
    // Another viewer of this file (Details, player, or prefetch) can be
    // halfway through the same OCR or speech sample. Read the cache after
    // it finishes so only a failed or cancelled attempt needs a retry.
    let _claim = library
        .map(|db| prefetch::Claim::acquire(db, sample, cancel))
        .transpose()?;
    if let Some(library) = library
        && let Ok(Some(value)) = library.track_language(&sample.path, sample.audio, sample.ordinal)
    {
        return Ok((!value.is_empty()).then_some(value));
    }
    let metadata = file_version(&sample.path);
    let result = if sample.audio {
        speech::detect(sample, cancel)?
    } else {
        subtitle_language(sample, cancel)?.map(str::to_string)
    };
    if !cancel.load(Ordering::Acquire)
        && let Some(library) = library
        && metadata.is_some()
        && file_version(&sample.path) == metadata
    {
        let _ = library.cache_track_language(
            &sample.path,
            sample.audio,
            sample.ordinal,
            result.as_deref(),
        );
    }
    Ok(result)
}

// A short forced track can be mistaken for a neighbouring language. As on
// desktop, split on lines, discard tiny remainders and require a majority of
// the whole sample (including the chunks too uncertain to vote).
fn identify(text: &str) -> Option<&'static str> {
    if text.len() < 150 || text.trim().is_empty() {
        return None;
    }
    let mut detector = cld3::Detector::open();
    let confidence = if text.len() < 400 { 0.95 } else { 0.7 };
    let mut votes: HashMap<&str, usize> = HashMap::new();
    let mut chunks = 0;
    let mut tally = |chunk: &str| {
        chunks += 1;
        let vote = if let Some(detector) = detector.as_mut() {
            detector.predict(chunk, confidence)
        } else {
            // Unpackaged development builds may not have the desktop model.
            whatlang::detect(chunk)
                .filter(|estimate| estimate.is_reliable() && estimate.confidence() >= confidence)
                .and_then(|estimate| language(estimate.lang().code()))
        };
        if let Some(code) = vote {
            *votes.entry(code).or_default() += 1;
        }
    };
    let mut chunk = String::new();
    let mut split = false;
    for line in text.split('\n') {
        if !chunk.is_empty() && chunk.len() + line.len() + 1 > 1000 {
            tally(&chunk);
            chunk.clear();
            split = true;
        }
        chunk.push_str(line);
        chunk.push('\n');
    }
    if if split {
        chunk.len() >= 500
    } else {
        chunk.encode_utf16().count() >= 40
    } {
        tally(&chunk)
    }
    votes
        .into_iter()
        .find(|(_, n)| *n * 2 > chunks)
        .map(|(code, _)| code)
}

use crate::media_tools::command as tool;

// Drain stdout concurrently so the child cannot block on pipe capacity.
// Cancellation and an output limit bound work on long or damaged containers.
fn run(
    mut command: Command,
    input: Option<Vec<u8>>,
    limit: usize,
    missing: &'static str,
    cancel: &AtomicBool,
    diagnostics: bool,
) -> Detection<Vec<u8>> {
    if cancel.load(Ordering::Acquire) {
        return Err(UNREADABLE);
    }
    let mut child = command
        .stderr(if diagnostics {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(if diagnostics {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .spawn()
        .map_err(|_| missing)?;
    let stdout: Box<dyn Read + Send> = if diagnostics {
        Box::new(child.stderr.take().ok_or(UNREADABLE)?)
    } else {
        Box::new(child.stdout.take().ok_or(UNREADABLE)?)
    };
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let writer = input
        .zip(child.stdin.take())
        .map(|(data, mut stdin)| thread::spawn(move || stdin.write_all(&data)));
    let started = Instant::now();
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None)
                if started.elapsed() < Duration::from_secs(30)
                    && !cancel.load(Ordering::Acquire) =>
            {
                thread::sleep(Duration::from_millis(35))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    let bytes = reader.join().ok().and_then(Result::ok).ok_or(UNREADABLE)?;
    if !success || bytes.len() > limit {
        return Err(UNREADABLE);
    }
    Ok(bytes)
}

const FORMATS: &str = "matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,avi,mpeg,mpegts,asf,ogg,srt,ass,webvtt,microdvd,vobsub,sup,flv,mp3,flac,wav,aac";

fn ffmpeg(sample: &Sample) -> Command {
    ffmpeg_at(sample, 0, if sample.audio { 720 } else { 600 })
}

// VobSub indexes and packets are separate files. Prefer the exact
// sibling, then accept a unique case-insensitive match on Linux.
fn vobsub_companion(path: &Path, extension: &str) -> Option<PathBuf> {
    let sibling = path.with_extension(extension);
    if sibling.is_file() {
        return Some(sibling);
    }
    let wanted = sibling.file_name()?.to_str()?.to_lowercase();
    let mut matches = std::fs::read_dir(path.parent()?)
        .ok()?
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.to_lowercase() == wanted)
                && entry.file_type().is_ok_and(|ty| ty.is_file())
        });
    let first = matches.next()?;
    matches.next().is_none().then(|| first.path())
}

fn local_input(program: &str) -> Command {
    let mut command = tool(program);
    command.args([
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-format_whitelist",
        FORMATS,
    ]);
    command
}

fn media_input(program: &str, sample: &Sample) -> Command {
    let mut command = local_input(program);
    if sample.sidecar("idx")
        && let Some(sub) = vobsub_companion(&sample.path, "sub")
    {
        command.arg("-sub_name").arg(sub);
    }
    command
}

fn ffmpeg_at(sample: &Sample, start: u64, duration: u64) -> Command {
    let mut command = media_input("ffmpeg", sample);
    command.args([
        "-nostdin",
        "-probesize",
        "3000000",
        "-analyzeduration",
        "3000000",
    ]);
    if start > 0 {
        command.args(["-ss", &start.to_string()]);
    }
    command
        .args(["-t", &duration.to_string(), "-threads", "1", "-i"])
        .arg(&sample.path);
    command
}

fn subtitle_info(sample: &Sample, entries: &str, cancel: &AtomicBool) -> Option<String> {
    let mut probe = media_input("ffprobe", sample);
    probe
        .args([
            "-select_streams",
            &format!("s:{}", sample.ordinal - 1),
            "-show_entries",
            entries,
            "-of",
            "csv=p=0",
            "-i",
        ])
        .arg(&sample.path);
    let bytes = run(probe, None, 256, MISSING_FFMPEG, cancel, false).ok()?;
    Some(String::from_utf8_lossy(&bytes).trim().to_owned())
}

// Sample six scenes for longer films, as in SubtitleText.ScanWindows. Seek
// by timestamp since FFmpeg handles container clusters and subtitle codecs.
fn subtitle_windows(sample: &Sample, cancel: &AtomicBool) -> Vec<(u64, u64)> {
    if !sample.external
        && let Some(duration) =
            subtitle_info(sample, "format=duration", cancel).and_then(|s| s.parse::<f64>().ok())
        && (600.0..=86400.0).contains(&duration)
    {
        let seconds = duration as u64;
        let span = (seconds / 40).clamp(20, 100);
        return (0..6)
            .map(|i| (seconds * (2 * i + 1) / 12 - span / 2, span))
            .collect();
    }
    vec![(0, 600)]
}

fn subtitle_language(sample: &Sample, cancel: &AtomicBool) -> Detection<Option<&'static str>> {
    // A file picker may refer to the VobSub packet file instead of its
    // index. Without a matching index, .sub may be plain MicroDVD text.
    let indexed;
    let sample = if sample.sidecar("sub")
        && let Some(path) = vobsub_companion(&sample.path, "idx")
    {
        indexed = Sample { path, ..*sample };
        &indexed
    } else {
        sample
    };
    let text = if sample.sidecar("idx") {
        if let Some(tag) = subtitle_info(sample, "stream_tags=language", cancel)
            && let Some(code) = language(&tag)
        {
            return Ok(Some(code));
        }
        ocr::read(sample, cancel)?
    } else if sample.bitmap && sample.sidecar("sub") {
        text_sample(sample, cancel).or_else(|_| ocr::read(sample, cancel))?
    } else if sample.bitmap {
        ocr::read(sample, cancel)?
    } else {
        text_sample(sample, cancel)?
    };
    Ok(identify(&text))
}

fn text_sample(sample: &Sample, cancel: &AtomicBool) -> Detection<String> {
    let stream = sample.ordinal - 1;
    let mut text = String::new();
    let windows = subtitle_windows(sample, cancel);
    for &(start, duration) in &windows {
        let mut command = ffmpeg_at(sample, start, duration);
        command.args([
            "-map",
            &format!("0:s:{stream}"),
            // FFmpeg can demux a sparse subtitle after the input cutoff.
            // Limit the output too, so a late line gets only one vote.
            "-t",
            &duration.to_string(),
            "-frames:s",
            if windows.len() == 1 { "144" } else { "24" },
            "-c:s",
            "srt",
            "-f",
            "srt",
            "pipe:1",
        ]);
        let bytes = run(command, None, 512 * 1024, MISSING_FFMPEG, cancel, false)?;
        for line in String::from_utf8_lossy(&bytes).lines() {
            if line.contains("-->") || !line.chars().any(|c| c.is_alphabetic()) {
                continue;
            }
            let mut tag = false;
            for c in line.chars() {
                match c {
                    '{' | '<' => tag = true,
                    '}' | '>' => tag = false,
                    _ if !tag => text.push(c),
                    _ => {}
                }
            }
            text.push('\n');
        }
        if text.encode_utf16().count() >= 2000 {
            break;
        }
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mixed_subtitles_require_a_majority_of_substantial_chunks() {
        let english="Every morning we used to walk into town and stop at the little bakery to pick up bread for breakfast. ".repeat(7);
        let repeated =
            "Мы отправились в небольшое путешествие за город и провели выходные на берегу озера. "
                .repeat(5);
        // CLD3 confidently recognizes the repeated Russian sentence. The
        // development fallback needs a more varied sample to cast a vote.
        let expected = cld3::Detector::open().map(|_| "ru");
        assert_eq!(identify(&repeated), expected);
        let uncertain = "12345 ... 67890 ".repeat(40);
        assert_eq!(identify(&uncertain), None);
        assert_eq!(identify(&format!("{english}\n{uncertain}")), None);
        let russian = concat!(
            "В субботу утром мы решили навестить наших друзей, которые живут в соседнем городе. ",
            "Дорога оказалась длинной, но из окна поезда открывался прекрасный вид на реку и лес. ",
            "Мы встретились на вокзале и отправились гулять по старым улицам. ",
            "Мы отправились в небольшое путешествие за город и провели выходные на берегу озера."
        );
        assert!((500..1000).contains(&english.len()) && (500..1000).contains(&russian.len()));
        assert_eq!(identify(&format!("{english}\n{russian}")), None);
        assert_eq!(
            identify(&format!("{english}\n{russian}\n{russian}")),
            Some("ru")
        );
        assert_eq!(
            identify(&format!("{english}\nКороткая подпись")),
            Some("en")
        );
        assert_eq!(identify(&english[..149]), None);
    }
    #[test]
    fn simultaneous_audio_and_subtitle_ids_load_distinct_cached_languages() {
        let temp = tempfile::tempdir().unwrap();
        let db = Library::open(temp.path()).unwrap();
        let path = temp.path().join("cached.mkv");
        std::fs::write(&path, b"cache fixture").unwrap();
        for (audio, expected) in [(true, "ja"), (false, "fr")] {
            db.cache_track_language(&path, audio, 1, Some(expected))
                .unwrap();
        }
        let track = || Track {
            id: 19,
            language: "und".into(),
            selected: true,
            label: "Track 19".into(),
            external: None,
            bitmap: false,
            status: LanguageStatus::Tagged,
        };
        let mut audio = Detector::new(path.clone(), true);
        let mut subtitles = Detector::new(path, false);
        let mut a = [track()];
        let mut s = [track()];
        for (detector, tracks) in [(&mut audio, &mut a), (&mut subtitles, &mut s)] {
            detector.enrich(tracks, Some(&db));
            assert_eq!(tracks[0].status, LanguageStatus::Pending);
            let start = Instant::now();
            while !detector.enrich(tracks, Some(&db)) {
                assert!(start.elapsed() < Duration::from_secs(5));
                thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(tracks[0].status, LanguageStatus::Detected);
        }
        assert_eq!(a[0].language, "ja");
        assert_eq!(s[0].language, "fr");
        assert_eq!(super::super::languages::label(&s[0]), "Detected - [French]");
        let stop = audio.cancel.clone();
        drop(audio);
        assert!(stop.load(Ordering::Acquire));
    }

    #[test]
    fn sidecar_text_is_rechecked_and_embedded_negatives_are_cached() {
        if crate::media_tools::location("ffmpeg").is_none() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let db = Library::open(temp.path()).unwrap();
        let path = temp.path().join("episode.srt");
        std::fs::write(&path,"1\n00:00:00,500 --> 00:00:08,100\n<i>One summer evening I took the children down to the water and watched the sun disappear behind the hill. They asked if they could stay a little longer, but we had to get home before dark.</i>\n").unwrap();
        let mut sample = Sample {
            id: 1,
            ordinal: 1,
            external: true,
            audio: false,
            path: path.clone(),
            bitmap: false,
        };
        let cancel = AtomicBool::new(false);
        assert_eq!(
            detect(&sample, Some(&db), &cancel).unwrap().as_deref(),
            Some("en")
        );
        assert_eq!(db.track_language(&path, false, 1).unwrap(), None);
        std::fs::write(&path, "1\n00:00:00,500 --> 00:00:08,100\nOK\n").unwrap();
        sample.external = false;
        assert!(detect(&sample, Some(&db), &cancel).unwrap().is_none());
        assert_eq!(
            db.track_language(&path, false, 1).unwrap().as_deref(),
            Some("")
        );
    }

    #[test]
    fn microdvd_sidecar_marked_as_a_picture_still_identifies_text() {
        if crate::media_tools::location("ffmpeg").is_none() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("episode.SUB");
        std::fs::write(
            &path,
            concat!(
                "{1}{1}25.000\n",
                "{25}{100}One summer evening I took the children down to the water\n",
                "{104}{180}and watched the sun disappear behind the hill.\n",
                "{185}{245}They asked if they could stay a little longer,\n",
                "{250}{330}but we had to get home before dark.\n",
            ),
        )
        .unwrap();
        let sample = Sample {
            id: 1,
            ordinal: 1,
            external: true,
            audio: false,
            path,
            bitmap: true,
        };
        let result = detect(&sample, None, &AtomicBool::new(false)).unwrap();
        assert_eq!(result.as_deref(), Some("en"));
    }

    #[test]
    fn a_late_sparse_caption_contributes_only_once() {
        if ["ffmpeg", "ffprobe"]
            .iter()
            .any(|name| crate::media_tools::location(name).is_none())
        {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let sidecar = temp.path().join("late.srt");
        let path = temp.path().join("episode.mkv");
        let line = "Each morning we like to take a stroll by the lake and enjoy watching birds on the water.";
        std::fs::write(
            &sidecar,
            format!("1\n00:15:00,500 --> 00:15:02,000\n{line}\n"),
        )
        .unwrap();
        let status = tool("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=s=16x16:r=1:d=1200",
                "-i",
            ])
            .arg(sidecar)
            .args(["-c:v", "ffv1", "-c:s", "srt"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        let sample = Sample {
            id: 1,
            ordinal: 1,
            external: false,
            audio: false,
            bitmap: false,
            path,
        };
        let cancel = AtomicBool::new(false);
        let text = text_sample(&sample, &cancel).unwrap();
        assert_eq!(text.trim(), line);
        assert!(identify(&text).is_none());
    }

    #[test]
    fn named_sidecars_take_priority_without_ocr_or_speech() {
        let mut detector = Detector::new("Film.mkv".into(), false);
        for (file, expected) in [("Film.ru.forced.srt", "ru"), ("Film_pt-BR.sdh.ass", "pt")] {
            let mut tracks = [Track {
                id: 1,
                language: String::new(),
                label: file.into(),
                status: LanguageStatus::Tagged,
                selected: true,
                external: Some(file.into()),
                bitmap: false,
            }];
            detector.enrich(&mut tracks, None);
            assert!(!detector.running());
            assert_eq!(tracks[0].status, LanguageStatus::Named);
            assert_eq!(tracks[0].language, expected);
        }
    }

    #[test]
    fn cancelled_decode_stops_the_running_helper() {
        if crate::media_tools::location("ffmpeg").is_none() {
            return;
        }
        let mut command = tool("ffmpeg");
        command.args([
            "-nostdin",
            "-loglevel",
            "error",
            "-re",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=16000:cl=mono",
            "-t",
            "10",
            "-f",
            "null",
            "-",
        ]);
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let start = Instant::now();
        let worker = thread::spawn(move || run(command, None, 1024, MISSING_FFMPEG, &flag, false));
        thread::sleep(Duration::from_millis(150));
        cancel.store(true, Ordering::Release);
        assert!(worker.join().unwrap().is_err());
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn detector_never_opens_unregistered_shares_or_guest_streams() {
        let dir = tempfile::tempdir().unwrap();
        let db = Library::open(dir.path()).unwrap();
        let share = Path::new(r"\\media-server\films\movie.mkv");
        assert!(!candidate(share, None));
        assert!(!allowed(share, Some(&db)));
        for path in [
            "https://example.invalid/movie",
            "http://127.0.0.1:1234/room",
        ] {
            assert!(!candidate(Path::new(path), Some(&db)));
            assert!(!allowed(Path::new(path), Some(&db)));
        }
        #[cfg(windows)]
        {
            db.set_folders(&[crate::library::LibraryFolder {
                path: r"\\media-server\films".into(),
                kind: "Movies".into(),
            }])
            .unwrap();
            assert!(candidate(share, Some(&db)));
            assert!(allowed(share, Some(&db)));
            assert!(!allowed(
                Path::new(r"\\media-server\other\movie.srt"),
                Some(&db)
            ));
        }
    }

    #[test]
    fn short_or_remote_samples_do_not_guess_a_language() {
        assert_eq!(identify("OK"), None);
        assert!(!local(Path::new("http://127.0.0.1:8080/movie")));
        assert!(!local(Path::new(r"\\remote\files\movie.mkv")));
        assert_eq!(
            identify(
                "This is an isolated subtitle language test. There are several words and enough context to identify this language with confidence. People are waiting at the bus stop and talking about the weather."
            ),
            Some("en")
        );
    }
}
