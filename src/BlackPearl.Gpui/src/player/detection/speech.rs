//! Language identification only. whisper.cpp reads a short PCM WAV from
//! stdin. It receives neither the original file name nor any network URL.
use super::{Detection, Sample, ffmpeg, run, tool};
use crate::{library::language, media_tools};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const MODEL: &str = "ggml-tiny-q5_1.bin";
const RATE: usize = 16_000;
const WINDOW: usize = RATE * 30;
const LISTEN: usize = 720;
const MISSING_MODEL: &str =
    "Install the multilingual Whisper Tiny model in Models to identify untagged audio.";
const MISSING_CLI: &str = "Install whisper-cli to identify untagged audio languages offline.";
const MISSING_FFMPEG: &str = "Install FFmpeg to identify untagged audio languages.";
pub(super) const FAILED: &str =
    "Could not identify all audio languages. You can still choose a track.";

fn model() -> Detection<PathBuf> {
    std::env::var_os("BLACKPEARL_WHISPER_MODEL")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let exe = std::env::current_exe().ok()?;
            Some(exe.parent()?.join("Models").join(MODEL))
        })
        .filter(|p| super::local(p) && p.is_file())
        .ok_or(MISSING_MODEL)
}

pub(super) fn available() -> bool {
    model().is_ok() && media_tools::location("whisper-cli").is_some()
}

fn decode(sample: &Sample, cancel: &AtomicBool) -> Detection<Vec<u8>> {
    if sample.external {
        return Err(FAILED);
    }
    let stream = sample.ordinal - 1;
    let mut command = ffmpeg(sample);
    command.args([
        "-map",
        &format!("0:a:{stream}"),
        "-vn",
        "-sn",
        "-dn",
        "-ac",
        "1",
        "-ar",
        "16000",
        "-t",
        &LISTEN.to_string(),
        "-c:a",
        "pcm_s16le",
        "-f",
        "s16le",
        "pipe:1",
    ]);
    run(
        command,
        None,
        RATE * LISTEN * 2,
        MISSING_FFMPEG,
        cancel,
        false,
    )
    .map_err(|why| if why == MISSING_FFMPEG { why } else { FAILED })
}

// The desktop draws three 30-second windows ending 40%, 70% and 100%
// through the decoded span. Short clips contribute at most one vote.
fn windows(pcm: &[u8]) -> Vec<&[u8]> {
    let samples = pcm.len() / 2;
    if samples < RATE * 5 {
        return Vec::new();
    }
    let mut windows = Vec::with_capacity(3);
    if samples <= WINDOW * 3 / 2 {
        windows.push(&pcm[..samples.min(WINDOW) * 2]);
    } else {
        for percent in [40, 70, 100] {
            let start = (samples * percent / 100).saturating_sub(WINDOW);
            windows.push(&pcm[start * 2..(start + WINDOW) * 2]);
        }
    }
    windows.retain(|window| {
        let samples = window.as_chunks::<2>().0;
        let energy: f64 = samples
            .iter()
            .map(|bytes| (i16::from_le_bytes(*bytes) as f64 / 32768.).powi(2))
            .sum();
        energy > samples.len() as f64 * 0.005_f64.powi(2)
    });
    windows
}

fn wav(pcm: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(44 + pcm.len());
    bytes.extend(b"RIFF");
    bytes.extend((36 + pcm.len() as u32).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes()); // PCM
    bytes.extend(1u16.to_le_bytes()); // mono
    bytes.extend((RATE as u32).to_le_bytes());
    bytes.extend((RATE as u32 * 2).to_le_bytes());
    bytes.extend(2u16.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend((pcm.len() as u32).to_le_bytes());
    bytes.extend(pcm);
    bytes
}

// whisper-cli v1.7 reports this on stderr with --detect-language. Require
// the probability too. An incompatible CLI must not poison the negative cache.
fn parse(bytes: &[u8]) -> Detection<(Option<&'static str>, f64)> {
    let output = String::from_utf8_lossy(bytes);
    let Some((code, p)) = output.lines().find_map(|line| {
        let (_, result) = line.split_once("auto-detected language: ")?;
        result.split_once(" (p = ")
    }) else {
        return Err(FAILED);
    };
    let probability = p
        .trim()
        .strip_suffix(')')
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| (0.0..=1.0).contains(v))
        .ok_or(FAILED)?;
    let code = match code.trim() {
        "iw" => "he",
        "jw" => "jv",
        "ji" => "yi",
        "in" => "id",
        code => code,
    };
    Ok((language(code), probability))
}

fn listen(model: &Path, pcm: &[u8], cancel: &AtomicBool) -> Detection<(Option<&'static str>, f64)> {
    let threads = (std::thread::available_parallelism().map_or(1, usize::from) / 2).clamp(1, 4);
    let mut command = tool("whisper-cli");
    command
        .arg("--model")
        .arg(model)
        .args([
            "--language",
            "auto",
            "--detect-language",
            "--no-gpu",
            "--threads",
            &threads.to_string(),
            "-f",
            "-",
        ])
        .env("LC_ALL", "C");
    let bytes = run(command, Some(wav(pcm)), 65536, MISSING_CLI, cancel, true)
        .map_err(|why| if why == MISSING_CLI { why } else { FAILED })?;
    parse(&bytes)
}

fn winner(votes: &[(Option<&'static str>, f64)]) -> Option<String> {
    let mut totals: HashMap<&str, f64> = HashMap::new();
    for &(language, p) in votes {
        if let Some(code) = language {
            *totals.entry(code).or_default() += p;
        }
    }
    let (language, p) = totals.into_iter().max_by(|a, b| a.1.total_cmp(&b.1))?;
    (p / votes.len() as f64 >= 0.5).then(|| language.to_owned())
}

pub(super) fn detect(sample: &Sample, cancel: &AtomicBool) -> Detection<Option<String>> {
    let model = model()?;
    media_tools::location("whisper-cli").ok_or(MISSING_CLI)?;
    let pcm = decode(sample, cancel)?;
    let mut votes = Vec::new();
    for window in windows(&pcm) {
        if cancel.load(Ordering::Acquire) {
            return Err(FAILED);
        }
        votes.push(listen(&model, window, cancel)?);
    }
    Ok(winner(&votes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Library;

    #[test]
    fn sample_windows_follow_desktop_boundaries_and_discard_silence() {
        let loud = |seconds: usize| vec![0x40; RATE * seconds * 2];
        assert!(windows(&loud(4)).is_empty());
        assert_eq!(windows(&loud(5))[0].len(), RATE * 5 * 2);
        assert!(windows(&vec![0; RATE * 45 * 2]).is_empty());
        assert_eq!(windows(&loud(45)).len(), 1);
        let mut audio = loud(100);
        for (i, s) in audio.chunks_mut(RATE * 2).enumerate() {
            s[0] = i as u8;
        }
        assert_eq!(
            windows(&audio).iter().map(|w| w[0]).collect::<Vec<_>>(),
            [10, 40, 70]
        );
        audio[40 * RATE * 2..70 * RATE * 2].fill(0);
        assert_eq!(windows(&audio).len(), 2);
    }

    #[test]
    fn speech_requires_cumulative_confidence_and_valid_probabilities() {
        let good = b"whisper_full_with_state: auto-detected language: en (p = 0.941234)\r\n";
        assert_eq!(parse(good), Ok((Some("en"), 0.941234)));
        assert_eq!(
            parse(b"auto-detected language: iw (p = 0.920000)")
                .unwrap()
                .0,
            Some("he")
        );
        assert!(parse(b"auto-detected language: en (p = NaN)").is_err());
        assert!(parse(b"failed to load model").is_err());
        assert_eq!(
            winner(&[(Some("en"), 0.91), (Some("es"), 0.96), (Some("en"), 0.63)]).as_deref(),
            Some("en")
        );
        assert_eq!(winner(&[(Some("en"), 0.98), (None, 0.99)]), None);
        assert_eq!(winner(&[(Some("en"), 0.49)]), None);
        assert_eq!(winner(&[]), None);
    }

    #[test]
    fn a_cancelled_or_failed_sample_does_not_enter_the_cache() {
        let temp = tempfile::tempdir().unwrap();
        let library = Library::open(temp.path()).unwrap();
        let path = temp.path().join("unreadable.mkv");
        std::fs::write(&path, b"unreadable").unwrap();
        let sample = Sample {
            id: 3,
            audio: true,
            ordinal: 1,
            external: false,
            path: path.clone(),
            bitmap: false,
        };
        for cancelled in [true, false] {
            assert!(
                super::super::detect(&sample, Some(&library), &AtomicBool::new(cancelled)).is_err()
            );
            assert_eq!(library.track_language(&path, true, 1).unwrap(), None);
        }
        library
            .cache_track_language(&path, true, 1, Some("de"))
            .unwrap();
        assert_eq!(
            super::super::detect(&sample, Some(&library), &AtomicBool::new(false))
                .unwrap()
                .as_deref(),
            Some("de")
        );
    }

    // Exercise the real models when installed. Flite synthesizes the dialogue
    // locally, without speech recordings or a packaged test video.
    #[test]
    fn local_whisper_detects_synthetic_speech_and_skips_a_silent_first_track() {
        if model().is_err()
            || media_tools::location("whisper-cli").is_none()
            || media_tools::location("ffmpeg").is_none()
        {
            return;
        }
        let filters = tool("ffmpeg")
            .args(["-hide_banner", "-filters"])
            .output()
            .unwrap();
        if !String::from_utf8_lossy(&filters.stdout).contains(" flite ") {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let library = Library::open(temp.path()).unwrap();
        let path = temp.path().join("untagged.mkv");
        let text = "flite=text='Early one morning we walked down to the valley and listened to the waterfall. Everyone had a wonderful time on the way home. We will go there next summer with all the children.':voice=slt";
        let status = tool("ffmpeg")
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=16000:cl=mono",
                "-f",
                "lavfi",
                "-i",
                text,
                "-map",
                "0:a",
                "-map",
                "1:a",
                "-shortest",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        let mut sample = Sample {
            id: 4,
            audio: true,
            ordinal: 1,
            external: false,
            path: path.clone(),
            bitmap: false,
        };
        let cancel = AtomicBool::new(false);
        assert!(
            super::super::detect(&sample, Some(&library), &cancel)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            library.track_language(&path, true, 1).unwrap().as_deref(),
            Some("")
        );
        sample.ordinal = 2;
        assert_eq!(
            super::super::detect(&sample, Some(&library), &cancel)
                .unwrap()
                .as_deref(),
            Some("en")
        );
        assert_eq!(
            library.track_language(&path, true, 2).unwrap().as_deref(),
            Some("en")
        );
        assert!(library.track_language(&path, false, 2).unwrap().is_none());
    }
}
