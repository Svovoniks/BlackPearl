//! Optional, local-only audio and subtitle identification. FFmpeg decodes a bounded
//! sample. Picture streams go through Tesseract before language detection.
//! Missing tools and failed decodes are never cached as a detected language.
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

const MAX_SAMPLES: usize = 24;
const WIDTH: usize = 960;
const HEIGHT: usize = 540;
const MISSING_FFMPEG: &str = "Install FFmpeg to identify untagged subtitle languages.";
const MISSING_OCR: &str = "Install Tesseract and its language data to identify picture subtitles.";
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
    ordinal: Option<i64>,
    path: PathBuf,
    bitmap: bool,
}

fn local(path: &Path) -> bool {
    let value = path.as_os_str().to_string_lossy();
    !value.contains("://")
        && !value.starts_with("//")
        && !value.starts_with(r"\\")
        && !value.is_empty()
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
        if !local(&self.file) {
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
        let mut ordinal = 0;
        let mut jobs = vec![];
        let selected = tracks.iter().find(|t| t.selected).map(|t| t.id);
        for track in tracks {
            if track.external.is_none() {
                ordinal += 1;
            }
            if !self.audio
                && let Some(file) = track.external.as_deref().map(Path::new)
                && local(file)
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
            if self.running() || self.attempted.len() >= 32 || !self.attempted.insert(track.id) {
                continue;
            }
            let path = track
                .external
                .as_deref()
                .map_or_else(|| self.file.clone(), PathBuf::from);
            if local(&path) {
                self.pending.insert(track.id);
                track.status = LanguageStatus::Pending;
                jobs.push(Sample {
                    audio: self.audio,
                    id: track.id,
                    path,
                    bitmap: track.bitmap,
                    ordinal: track.external.is_none().then_some(ordinal),
                });
            }
        }
        if !jobs.is_empty() {
            jobs.sort_by_key(|sample| Some(sample.id) != selected);
            let cancel = self.cancel.clone();
            let library = library.cloned();
            let (tx, rx) = mpsc::channel();
            self.updates = Some(rx);
            if thread::Builder::new()
                .name("BlackPearl track languages".into())
                .spawn(move || {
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

fn detect(
    sample: &Sample,
    library: Option<&Library>,
    cancel: &AtomicBool,
) -> Detection<Option<String>> {
    if cancel.load(Ordering::Acquire) {
        return Err(UNREADABLE);
    }
    if !local(&sample.path) || !sample.path.is_file() {
        return Ok(None);
    }
    if let (Some(ordinal), Some(library)) = (sample.ordinal, library)
        && let Ok(Some(value)) = library.track_language(&sample.path, sample.audio, ordinal)
    {
        return Ok((!value.is_empty()).then_some(value));
    }
    let metadata = sample
        .path
        .metadata()
        .ok()
        .and_then(|m| Some((m.len(), m.modified().ok()?)));
    let result = if sample.audio {
        speech::detect(sample, cancel)?
    } else {
        let text = if sample.bitmap {
            let images = bitmap_sample(sample, cancel)?;
            recognize(&images, cancel)?
        } else {
            text_sample(sample, cancel)?
        };
        identify(&text).map(str::to_string)
    };
    if !cancel.load(Ordering::Acquire)
        && let (Some(ordinal), Some(library)) = (sample.ordinal, library)
        && metadata.is_some()
        && sample
            .path
            .metadata()
            .ok()
            .and_then(|m| Some((m.len(), m.modified().ok()?)))
            == metadata
    {
        let _ =
            library.cache_track_language(&sample.path, sample.audio, ordinal, result.as_deref());
    }
    Ok(result)
}

// A short forced track can be mistaken for a neighbouring language. As on
// desktop, split on lines, discard tiny remainders and require a majority of
// the whole sample (including the chunks too uncertain to vote).
fn identify(text: &str) -> Option<&'static str> {
    if text.len() < 150 || text.chars().filter(|c| c.is_alphabetic()).count() < 40 {
        return None;
    }
    let confidence = if text.len() < 400 { 0.95 } else { 0.7 };
    let mut votes: HashMap<&str, usize> = HashMap::new();
    let mut chunks = 0;
    let mut tally = |chunk: &str| {
        chunks += 1;
        if let Some(estimate) = whatlang::detect(chunk)
            && estimate.is_reliable()
            && estimate.confidence() >= confidence
            && let Some(code) = language(estimate.lang().code())
        {
            *votes.entry(code).or_default() += 1;
        }
    };
    let mut chunk = String::new();
    let mut split = false;
    for line in text.lines() {
        if !chunk.is_empty() && chunk.len() + line.len() + 1 > 1000 {
            tally(&chunk);
            chunk.clear();
            split = true;
        }
        chunk.push_str(line);
        chunk.push('\n');
    }
    if !split || chunk.len() >= 500 {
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

fn ffmpeg(sample: &Sample) -> Command {
    let mut command = tool("ffmpeg");
    command.args(["-nostdin","-v","error","-protocol_whitelist","file",
        "-format_whitelist","matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,avi,mpeg,mpegts,asf,ogg,srt,ass,webvtt,microdvd,vobsub,sup,flv,mp3,flac,wav,aac",
        "-probesize","3000000","-analyzeduration","3000000","-t",if sample.audio {"720"}else{"600"},"-threads","1","-i"]).arg(&sample.path);
    command
}
fn text_sample(sample: &Sample, cancel: &AtomicBool) -> Detection<String> {
    let mut command = ffmpeg(sample);
    let stream = sample.ordinal.unwrap_or(1) - 1;
    command.args([
        "-map",
        &format!("0:s:{stream}"),
        "-frames:s",
        "144",
        "-c:s",
        "srt",
        "-f",
        "srt",
        "pipe:1",
    ]);
    let bytes = run(command, None, 512 * 1024, MISSING_FFMPEG, cancel, false)?;
    let mut text = String::new();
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
    Ok(text)
}

fn bitmap_sample(sample: &Sample, cancel: &AtomicBool) -> Detection<Vec<u8>> {
    let mut command = ffmpeg(sample);
    let stream = sample.ordinal.unwrap_or(1) - 1;
    let filter = format!(
        "[0:s:{stream}]scale={WIDTH}:{HEIGHT}:force_original_aspect_ratio=decrease,pad={WIDTH}:{HEIGHT}:(ow-iw)/2:(oh-ih)/2,format=gray,negate[text]"
    );
    command.args([
        "-filter_complex_threads",
        "1",
        "-filter_complex",
        &filter,
        "-map",
        "[text]",
        "-fps_mode",
        "passthrough",
        "-frames:v",
        &MAX_SAMPLES.to_string(),
        "-threads",
        "1",
        "-pix_fmt",
        "gray",
        "-f",
        "rawvideo",
        "pipe:1",
    ]);
    let pixels = run(
        command,
        None,
        WIDTH * HEIGHT * MAX_SAMPLES,
        MISSING_FFMPEG,
        cancel,
        false,
    )?;
    // Remove empty frames, duplicated subtitle events and blank margins. Feed
    // all lines in one image to avoid starting a new OCR engine for every line.
    let mut lines = vec![];
    let mut previous = None;
    for frame in pixels.as_chunks::<{ WIDTH * HEIGHT }>().0 {
        if previous == Some(frame) {
            continue;
        }
        previous = Some(frame);
        let visible = |row: &[u8; WIDTH]| row.iter().filter(|&&v| v < 128).take(8).count() == 8;
        let Some(top) = frame.as_chunks::<WIDTH>().0.iter().position(visible) else {
            continue;
        };
        let bottom = frame
            .as_chunks::<WIDTH>()
            .0
            .iter()
            .rposition(visible)
            .unwrap_or(top);
        if bottom - top > HEIGHT / 2 {
            continue;
        }
        let slice = &frame[top.saturating_sub(8) * WIDTH..(bottom + 9).min(HEIGHT) * WIDTH];
        lines.extend_from_slice(slice);
        if lines.len() >= WIDTH * 1600 {
            break;
        }
    }
    if lines.is_empty() {
        return Err(UNREADABLE);
    }
    let mut image = format!("P5\n{WIDTH} {}\n255\n", lines.len() / WIDTH).into_bytes();
    image.extend(lines);
    Ok(image)
}

fn tesseract() -> Command {
    let mut command = tool("tesseract");
    if let Some(models) = std::env::current_exe()
        .ok()
        .and_then(|p| Some(p.parent()?.join("Models/tessdata")))
        && models.is_dir()
    {
        command.env("TESSDATA_PREFIX", models);
    }
    command.env("OMP_THREAD_LIMIT", "1");
    command
}

fn recognize(image: &[u8], cancel: &AtomicBool) -> Detection<String> {
    let mut list = tesseract();
    list.arg("--list-langs");
    let available = run(list, None, 32768, MISSING_OCR, cancel, false)?;
    let models = String::from_utf8_lossy(&available);
    let mut best = (0., String::new());
    let mut tried = false;
    for choices in [
        &["Latin", "script/Latin", "eng"][..],
        &["Cyrillic", "script/Cyrillic", "rus"],
        &["Greek", "script/Greek", "ell"],
        &["Arabic", "script/Arabic", "ara"],
        &["Hebrew", "script/Hebrew", "heb"],
        &["Devanagari", "script/Devanagari", "hin"],
        &["Thai", "script/Thai", "tha"],
        &["Hangul", "script/Hangul", "kor"],
        &["Japanese", "script/Japanese", "jpn"],
        &["HanS", "script/HanS", "chi_sim"],
        &["HanT", "script/HanT", "chi_tra"],
        &["Vietnamese", "script/Vietnamese", "vie"],
    ] {
        let Some(model) = choices
            .iter()
            .find(|code| models.lines().any(|v| v.trim() == **code))
        else {
            continue;
        };
        tried = true;
        let mut engine = tesseract();
        engine.args(["stdin", "stdout", "--psm", "6", "-l", model, "tsv"]);
        let data = run(
            engine,
            Some(image.to_vec()),
            1024 * 1024,
            MISSING_OCR,
            cancel,
            false,
        )?;
        let mut confidence = 0.;
        let mut count = 0;
        let mut words = String::new();
        for row in String::from_utf8_lossy(&data).lines().skip(1) {
            let mut columns = row.splitn(12, '\t');
            let Some(score) = columns.nth(10).and_then(|v| v.parse::<f32>().ok()) else {
                continue;
            };
            let Some(word) = columns.next().filter(|v| !v.trim().is_empty()) else {
                continue;
            };
            if score < 0. {
                continue;
            }
            confidence += score;
            count += 1;
            words.push_str(word);
            words.push(' ');
        }
        let score = confidence / count.max(1) as f32;
        if score > best.0 {
            best = (score, words);
        }
        if score >= 80. {
            break;
        }
    }
    if !tried {
        return Err(MISSING_OCR);
    }
    if best.0 < 40. {
        return Err(UNREADABLE);
    }
    Ok(best.1)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mixed_subtitles_require_a_majority_of_substantial_chunks() {
        let english="Every morning we used to walk into town and stop at the little bakery to pick up bread for breakfast. ".repeat(7);
        let weak =
            "Мы отправились в небольшое путешествие за город и провели выходные на берегу озера. "
                .repeat(5);
        assert_eq!(identify(&weak), None);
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
            ordinal: None,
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
        sample.ordinal = Some(1);
        assert!(detect(&sample, Some(&db), &cancel).unwrap().is_none());
        assert_eq!(
            db.track_language(&path, false, 1).unwrap().as_deref(),
            Some("")
        );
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
