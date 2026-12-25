//! Optional, local-only subtitle identification. FFmpeg decodes a bounded
//! sample. Picture streams go through Tesseract before language detection.
//! Missing tools and failed decodes are never cached as a detected language.
use super::native::Track;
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
    pub fn new(file: PathBuf) -> Self {
        let mut detector = Self::default();
        detector.file = file;
        detector
    }
    pub fn hint(&self) -> Option<&'static str> {
        if self.updates.is_some() {
            Some("Identifying subtitle languages…")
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
                    Ok((id, Ok(Some(lang)))) => {
                        self.found.insert(id, lang);
                    }
                    Ok((_, Err(message))) => self.warning = Some(message),
                    Ok((_, Ok(None))) => {}
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.updates = None;
                        completed = true;
                        break;
                    }
                }
            }
        }
        let mut ordinal = 0;
        let mut jobs = vec![];
        for track in tracks {
            if track.external.is_none() {
                ordinal += 1;
            }
            if let Some(lang) = self.found.get(&track.id) {
                track.language = lang.clone();
                continue;
            }
            if self.running()
                || language(&track.language).is_some()
                || self.attempted.len() >= 16
                || !self.attempted.insert(track.id)
            {
                continue;
            }
            let path = track
                .external
                .as_deref()
                .map_or_else(|| self.file.clone(), PathBuf::from);
            if local(&path) {
                jobs.push(Sample {
                    id: track.id,
                    path,
                    bitmap: track.bitmap,
                    ordinal: track.external.is_none().then_some(ordinal),
                });
            }
        }
        if !jobs.is_empty() {
            let cancel = self.cancel.clone();
            let library = library.cloned();
            let (tx, rx) = mpsc::channel();
            self.updates = Some(rx);
            if thread::Builder::new()
                .name("BlackPearl subtitle languages".into())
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
                self.warning = Some(UNREADABLE);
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
    if !local(&sample.path) || !sample.path.is_file() {
        return Ok(None);
    }
    if let (Some(ordinal), Some(library)) = (sample.ordinal, library)
        && let Ok(Some(value)) = library.track_language(&sample.path, false, ordinal)
    {
        return Ok((!value.is_empty()).then_some(value));
    }
    let metadata = sample
        .path
        .metadata()
        .ok()
        .and_then(|m| Some((m.len(), m.modified().ok()?)));
    let text = if sample.bitmap {
        let images = bitmap_sample(sample, cancel)?;
        recognize(&images, cancel)?
    } else {
        text_sample(sample, cancel)?
    };
    let result = identify(&text).map(str::to_string);
    if !cancel.load(Ordering::Acquire)
        && let (Some(ordinal), Some(library)) = (sample.ordinal, library)
        && result.is_some()
        && metadata.is_some()
        && sample
            .path
            .metadata()
            .ok()
            .and_then(|m| Some((m.len(), m.modified().ok()?)))
            == metadata
    {
        let _ = library.cache_track_language(&sample.path, false, ordinal, result.as_deref());
    }
    Ok(result)
}

fn identify(text: &str) -> Option<&'static str> {
    if text.chars().filter(|c| c.is_alphabetic()).count() < 60 {
        return None;
    }
    let estimate = whatlang::detect(text)?;
    if !estimate.is_reliable() {
        return None;
    }
    language(estimate.lang().code())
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
) -> Detection<Vec<u8>> {
    if cancel.load(Ordering::Acquire) {
        return Err(UNREADABLE);
    }
    let mut child = command
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .spawn()
        .map_err(|_| missing)?;
    let stdout = child.stdout.take().ok_or(UNREADABLE)?;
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
                if started.elapsed() < Duration::from_secs(12)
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
        "-format_whitelist","matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,avi,mpeg,mpegts,asf,ogg,srt,ass,webvtt,microdvd,vobsub,sup",
        "-probesize","3000000","-analyzeduration","3000000","-t","300","-threads","1","-i"]).arg(&sample.path);
    command
}
fn text_sample(sample: &Sample, cancel: &AtomicBool) -> Detection<String> {
    let mut command = ffmpeg(sample);
    let stream = sample.ordinal.unwrap_or(1) - 1;
    command.args([
        "-map",
        &format!("0:s:{stream}"),
        "-frames:s",
        "48",
        "-c:s",
        "srt",
        "-f",
        "srt",
        "pipe:1",
    ]);
    let bytes = run(command, None, 512 * 1024, MISSING_FFMPEG, cancel)?;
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
    let available = run(list, None, 32768, MISSING_OCR, cancel)?;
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
    fn short_or_remote_samples_do_not_guess_a_language() {
        assert_eq!(identify("OK"), None);
        assert!(!local(Path::new("http://127.0.0.1:8080/movie")));
        assert!(!local(Path::new(r"\\remote\files\movie.mkv")));
        assert_eq!(
            identify(
                "This is an isolated subtitle language test. There are several words and enough context to identify this language with confidence."
            ),
            Some("en")
        );
    }
}
