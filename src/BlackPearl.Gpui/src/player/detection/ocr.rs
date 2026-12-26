//! PGS and VobSub pictures. Let FFmpeg handle each container's palette,
//! alpha and timing. Tesseract only receives cropped local pixels on stdin.
use super::{
    AtomicBool, Command, Detection, MISSING_FFMPEG, Sample, UNREADABLE, ffmpeg_at, run,
    subtitle_windows, tool,
};
use image::{
    GrayImage,
    imageops::{self, FilterType},
};

const MISSING_OCR: &str = "Install Tesseract and its language data to identify picture subtitles.";
const WIDTH: usize = 960;
const HEIGHT: usize = 540;
const TRIAL: usize = 6;
const MARGIN: usize = 12;
const INK: u8 = 255 - 96;

pub(super) fn read(sample: &Sample, cancel: &AtomicBool) -> Detection<String> {
    let mut images = Vec::new();
    let windows = subtitle_windows(sample, cancel);
    for &(start, duration) in &windows {
        let mut command = ffmpeg_at(sample, start, duration);
        let stream = sample.ordinal - 1;
        let filter = format!(
            "[0:s:{stream}]scale={WIDTH}:{HEIGHT}:force_original_aspect_ratio=decrease,pad={WIDTH}:{HEIGHT}:(ow-iw)/2:(oh-ih)/2,format=yuva444p,premultiply=inplace=1,format=gray,negate[text]"
        );
        // A single picture can generate a pair of blank frames and two
        // identical subtitle frames. Allow those without processing twice.
        let wanted = if windows.len() == 1 { TRIAL * 2 } else { TRIAL };
        let frames = wanted * 4;
        command.args([
            "-filter_complex_threads",
            "1",
            "-filter_complex",
            &filter,
            "-map",
            "[text]",
            "-t",
            &duration.to_string(),
            "-fps_mode",
            "passthrough",
            "-frames:v",
            &frames.to_string(),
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
            WIDTH * HEIGHT * frames,
            MISSING_FFMPEG,
            cancel,
            false,
        )?;
        let mut previous = None;
        let limit = images.len() + wanted;
        for frame in pixels.as_chunks::<{ WIDTH * HEIGHT }>().0 {
            if previous == Some(frame) {
                continue;
            }
            previous = Some(frame);
            images.extend(captions(frame).take(limit - images.len()));
            if images.len() == limit {
                break;
            }
        }
    }
    recognize(&images, cancel)
}

// FFmpeg composites every visible object onto the same canvas. Keep
// adjacent lines together, but crop a distant sign separately from the
// dialogue so their combined height doesn't disqualify both as non-text.
fn captions(frame: &[u8]) -> impl Iterator<Item = GrayImage> + '_ {
    let rows = frame.as_chunks::<WIDTH>().0;
    let mut bands: Vec<std::ops::Range<usize>> = Vec::new();
    for (y, row) in rows.iter().enumerate() {
        if row.iter().all(|&v| v > INK) {
            continue;
        }
        if let Some(last) = bands.last_mut()
            && y - last.end < HEIGHT / 10
        {
            last.end = y + 1;
        } else {
            bands.push(y..y + 1);
        }
    }
    bands
        .into_iter()
        .filter_map(move |band| prepare(&rows[band]))
}

// Desktop's SubtitleText.Images crops the ink, straightens italic lettering
// by maximizing the vertical alignment of its strokes, then scales a line to
// about 40 pixels. Reject empty, tiny and implausibly tall pictures.
fn prepare(band: &[[u8; WIDTH]]) -> Option<GrayImage> {
    let height = band.len();
    if !(7..=HEIGHT / 2).contains(&height) {
        return None;
    }
    let mut left = WIDTH;
    let mut right = 0;
    let mut run = 0;
    let mut tallest = 0;
    for row in band {
        if let Some(x) = row.iter().position(|&v| v <= INK) {
            left = left.min(x);
            right = right.max(row.iter().rposition(|&v| v <= INK)?);
            run += 1;
            tallest = tallest.max(run);
        } else {
            run = 0;
        }
    }
    let width = right.checked_sub(left)? + 1;
    let rows = || band.iter().map(|r| &r[left..=right]);
    let offset = |y, step| (y * step + 10usize) / 20;
    let mut best = (0u64, 0usize);
    let mut columns = vec![0u64; width + height];
    for step in 0..=10 {
        columns.fill(0);
        for (y, row) in rows().enumerate() {
            let shift = offset(y, step);
            for (x, &v) in row.iter().enumerate() {
                if v <= INK {
                    columns[x + shift] += 1;
                }
            }
        }
        let score = columns.iter().map(|n| n * n).sum();
        if score > best.0 {
            best = (score, step);
        }
    }
    let upright_width = width + offset(height - 1, best.1);
    let mut pixels = vec![255; upright_width * height];
    for (y, row) in rows().enumerate() {
        let from = y * upright_width + offset(y, best.1);
        pixels[from..from + width].copy_from_slice(row);
    }
    let picture = GrayImage::from_raw(upright_width as u32, height as u32, pixels)?;
    let scale = (40. / tallest as f32).clamp(0.25, 3.);
    Some(imageops::resize(
        &picture,
        (upright_width as f32 * scale).round().max(1.) as u32,
        (height as f32 * scale).round() as u32,
        FilterType::Triangle,
    ))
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

// Group by source picture, even when a two-line caption spans several OCR
// rows. A script must read the whole sample, not just one confident word.
fn score(data: &[u8], bottoms: &[usize]) -> (f32, String) {
    let mut lines = vec![(0f32, 0usize, String::new()); bottoms.len()];
    for row in String::from_utf8_lossy(data).lines() {
        let mut fields = row.splitn(12, '\t');
        if fields.next() != Some("5") {
            continue;
        }
        let Some(top) = fields.nth(6).and_then(|s| s.parse::<usize>().ok()) else {
            continue;
        };
        let Some(confidence) = fields
            .nth(2)
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|s| (0.0..=100.0).contains(s))
        else {
            continue;
        };
        let Some(word) = fields.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let i = bottoms.partition_point(|&end| end <= top);
        if let Some((sum, count, text)) = lines.get_mut(i) {
            *sum += confidence;
            *count += 1;
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(word);
        }
    }
    let mean = lines
        .iter()
        .map(|(s, n, _)| s / (*n).max(1) as f32)
        .sum::<f32>()
        / lines.len().max(1) as f32;
    let text = lines
        .into_iter()
        .map(|(_, _, text)| text)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    (mean, text)
}

fn batch(images: &[GrayImage], model: &str, cancel: &AtomicBool) -> Detection<(f32, String)> {
    // Send one PGM sheet per batch instead of starting an engine per line.
    let width = images
        .iter()
        .map(|im| im.width() as usize)
        .max()
        .ok_or(UNREADABLE)?
        + 2 * MARGIN;
    let height = images
        .iter()
        .map(|im| im.height() as usize + 2 * MARGIN)
        .sum::<usize>();
    let mut page = format!("P5\n{width} {height}\n255\n").into_bytes();
    let base = page.len();
    page.resize(base + width * height, 255);
    let mut y = 0;
    let mut bottoms = Vec::new();
    for image in images {
        y += MARGIN;
        let w = image.width() as usize;
        for row in image.as_raw().chunks_exact(w) {
            let start = base + y * width + (width - w) / 2;
            page[start..start + w].copy_from_slice(row);
            y += 1;
        }
        y += MARGIN;
        bottoms.push(y);
    }
    let mut command = tesseract();
    // Explicit TSV output also works with a bundled tessdata directory
    // containing only traineddata files, without configs/tsv.
    command.args([
        "stdin",
        "stdout",
        "--oem",
        "1",
        "--psm",
        "6",
        "-l",
        model,
        "-c",
        "tessedit_create_tsv=1",
    ]);
    let bytes = run(command, Some(page), 1024 * 1024, MISSING_OCR, cancel, false)?;
    Ok(score(&bytes, &bottoms))
}

fn recognize(images: &[GrayImage], cancel: &AtomicBool) -> Detection<String> {
    if images.is_empty() {
        return Err(UNREADABLE);
    }
    let mut list = tesseract();
    list.arg("--list-langs");
    let available = run(list, None, 32768, MISSING_OCR, cancel, false)?;
    let models = String::from_utf8_lossy(&available);
    let (trial, rest) = images.split_at(images.len().min(TRIAL));
    let mut best = None;
    for (script, fallback) in [
        ("Latin", "eng"),
        ("Cyrillic", "rus"),
        ("Greek", "ell"),
        ("Arabic", "ara"),
        ("Hebrew", "heb"),
        ("Devanagari", "hin"),
        ("Thai", "tha"),
        ("Hangul", "kor"),
        ("Japanese", "jpn"),
        ("HanS", "chi_sim"),
        ("HanT", "chi_tra"),
        ("Vietnamese", "vie"),
    ] {
        let nested = format!("script/{script}");
        let Some(model) = [script, &nested, fallback]
            .into_iter()
            .find(|&code| models.lines().any(|s| s.trim() == code))
        else {
            continue;
        };
        let (confidence, text) = batch(trial, model, cancel)?;
        if best.as_ref().is_none_or(|(best, _, _)| confidence > *best) {
            best = Some((confidence, model.to_owned(), text));
        }
        if script == "Latin" && confidence >= 80. {
            break;
        }
    }
    let (confidence, model, mut text) = best.ok_or(MISSING_OCR)?;
    if confidence < 40. || text.is_empty() {
        return Err(UNREADABLE);
    }
    for group in rest.chunks(TRIAL) {
        text.push('\n');
        text.push_str(&batch(group, &model, cancel)?.1);
    }
    Ok(text)
}

#[cfg(test)]
mod pgs;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confidence_counts_all_trial_pictures_and_preserves_line_breaks() {
        let tsv=b"5\t1\t1\t1\t1\t1\t12\t20\t10\t20\t90.0\tGood\n5\t1\t1\t1\t2\t1\t12\t50\t10\t20\t70.0\tmorning\n5\t1\t1\t1\t3\t1\t12\t100\t10\t20\t100.0\tHello\n";
        assert_eq!(
            score(tsv, &[80, 160, 240]),
            (60., "Good morning\nHello".into())
        );
        assert_eq!(score(tsv, &[80, 160, 240, 320, 400, 480]).0, 30.);
    }

    #[test]
    fn empty_events_are_ignored_and_italics_are_straightened() {
        let mut frame = vec![255; WIDTH * HEIGHT];
        assert!(captions(&frame).next().is_none());
        for y in 0..20 {
            let start = (y + 200) * WIDTH + 500 - (y + 2) / 4;
            frame[start..start + 3].fill(0);
        }
        let image = captions(&frame).next().unwrap();
        assert_eq!(image.height(), 40);
        let positions = image
            .rows()
            .map(|mut row| row.position(|v| v[0] < 128).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(positions.first(), positions.last());
    }

    #[test]
    fn separates_distant_objects_but_preserves_two_line_dialogue() {
        let mut frame = vec![255; WIDTH * HEIGHT];
        for (y, x, w) in [(20, 60, 40), (450, 500, 80), (480, 500, 80)] {
            for row in y..y + 20 {
                let offset = row * WIDTH + x;
                frame[offset..offset + w].fill(0);
            }
        }
        // An isolated dot in between should not produce an extra crop.
        frame[250 * WIDTH] = 0;
        let sizes: Vec<_> = captions(&frame).map(|im| im.dimensions()).collect();
        assert_eq!(sizes, [(80, 40), (160, 100)]);
        frame.fill(0);
        assert_eq!(captions(&frame).count(), 0);
    }

    #[test]
    #[ignore = "requires FFmpeg with drawtext, Tesseract, and a Latin or English model"]
    fn reads_pgs_with_local_script_models() {
        check_pgs(false);
    }

    #[test]
    #[ignore = "requires FFmpeg with drawtext, Tesseract, and a Latin or English model"]
    fn reads_simultaneous_top_and_bottom_pgs_objects() {
        check_pgs(true);
    }

    #[test]
    #[ignore = "requires FFmpeg with drawtext and dvdsub, Tesseract, and a Latin or English model"]
    fn reads_vobsub_with_local_script_models() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("episode.mkv");
        let path = temp.path().join("dvd.mkv");
        pgs::create(&source, false);
        let status = tool("ffmpeg")
            .args(["-nostdin", "-v", "error", "-fix_sub_duration", "-i"])
            .arg(source)
            .args([
                "-map", "0:v", "-map", "0:s", "-c:v", "copy", "-c:s", "dvdsub",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        check_captions(path);
    }

    #[test]
    fn matches_vobsub_pairs_only_in_the_same_folder_ignoring_case() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("episode.mkv");
        let mut expected = Vec::new();
        for folder in [
            dir.path().to_owned(),
            dir.path().join("Subs"),
            dir.path().join("Subtitles"),
        ] {
            std::fs::create_dir_all(&folder).unwrap();
            let idx = folder.join("Episode.IdX");
            std::fs::write(&idx, b"").unwrap();
            std::fs::write(folder.join("EPISODE.sUb"), b"").unwrap();
            expected.push(idx);
        }
        for path in [
            dir.path().join("episode.fr.sub"),
            dir.path().join("Subs/episode.fr.idx"),
        ] {
            std::fs::write(&path, b"").unwrap();
            expected.push(path);
        }
        expected.sort();
        assert_eq!(crate::library::subtitle_files(&video), expected);
    }

    #[test]
    #[ignore = "requires FFmpeg with drawtext and dvdsub, FFprobe, Tesseract, and a Latin or English model"]
    fn detects_separate_languages_in_a_single_vobsub_pair() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("episode.mkv");
        pgs::create_vobsub_pair(&video);
        let idx = video.with_extension("idx");
        let sub = video.with_extension("sub");
        assert_eq!(
            crate::library::subtitle_files(&video),
            std::slice::from_ref(&idx)
        );
        check_sidecar(&video, &idx);
        let folder = dir.path().join("Subtitles");
        std::fs::create_dir(&folder).unwrap();
        let mixed = folder.join("Episode.IdX");
        std::fs::rename(idx, &mixed).unwrap();
        let packets = folder.join("EPISODE.sUb");
        std::fs::rename(sub, &packets).unwrap();
        assert_eq!(
            crate::library::subtitle_files(&video),
            std::slice::from_ref(&mixed)
        );
        check_sidecar(&video, &mixed);
        check_sidecar(&video, &packets);
    }

    fn check_sidecar(video: &std::path::Path, path: &std::path::Path) {
        use super::super::{Detector, LanguageStatus, Track};
        let mut tracks = [1, 2].map(|id| Track {
            id,
            label: String::new(),
            language: String::new(),
            status: LanguageStatus::Unknown,
            selected: id == 2,
            external: Some(path.to_string_lossy().into_owned()),
            bitmap: true,
        });
        let mut detector = Detector::new(video.into(), false);
        detector.enrich(&mut tracks, None);
        let start = std::time::Instant::now();
        while detector.running() {
            assert!(start.elapsed().as_secs() < 90);
            std::thread::sleep(std::time::Duration::from_millis(20));
            detector.enrich(&mut tracks, None);
        }
        assert_eq!(tracks[0].language, "en", "{:?}", detector.hint());
        assert_eq!(tracks[0].status, LanguageStatus::Detected);
        assert_eq!(tracks[1].language, "fr", "{:?}", detector.hint());
    }

    fn check_pgs(paired: bool) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("episode.mkv");
        pgs::create(&path, paired);
        check_captions(path);
    }

    fn check_captions(path: std::path::PathBuf) {
        let sample = Sample {
            id: 1,
            ordinal: 1,
            external: false,
            audio: false,
            bitmap: true,
            path,
        };
        let text = read(&sample, &AtomicBool::new(false)).unwrap();
        assert!(text.lines().count() > TRIAL, "{text}");
        assert_eq!(super::super::identify(&text), Some("en"));
    }
}
