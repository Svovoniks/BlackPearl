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
        let stream = sample.ordinal.unwrap_or(1) - 1;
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
            if let Some(image) = prepare(frame) {
                images.push(image);
                if images.len() == limit {
                    break;
                }
            }
        }
    }
    recognize(&images, cancel)
}

// Desktop's SubtitleText.Images crops the ink, straightens italic lettering
// by maximizing the vertical alignment of its strokes, then scales a line to
// about 40 pixels. Reject empty, tiny and implausibly tall pictures.
fn prepare(frame: &[u8]) -> Option<GrayImage> {
    let mut left = WIDTH;
    let mut right = 0;
    let mut top = HEIGHT;
    let mut bottom = 0;
    let mut run = 0;
    let mut tallest = 0;
    for (y, row) in frame.as_chunks::<WIDTH>().0.iter().enumerate() {
        if let Some(x) = row.iter().position(|&v| v <= INK) {
            left = left.min(x);
            right = right.max(row.iter().rposition(|&v| v <= INK)?);
            top = top.min(y);
            bottom = y;
            run += 1;
            tallest = tallest.max(run);
        } else {
            run = 0;
        }
    }
    let height = bottom.checked_sub(top)? + 1;
    if !(7..=HEIGHT / 2).contains(&height) {
        return None;
    }
    let width = right + 1 - left;
    let rows = || {
        frame[top * WIDTH..(bottom + 1) * WIDTH]
            .as_chunks::<WIDTH>()
            .0
            .iter()
            .map(|r| &r[left..=right])
    };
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
        assert!(prepare(&frame).is_none());
        for y in 0..20 {
            let start = (y + 200) * WIDTH + 500 - (y + 2) / 4;
            frame[start..start + 3].fill(0);
        }
        let image = prepare(&frame).unwrap();
        assert_eq!(image.height(), 40);
        let positions = image
            .rows()
            .map(|mut row| row.position(|v| v[0] < 128).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(positions.first(), positions.last());
    }

    #[test]
    #[ignore = "requires FFmpeg with drawtext, Tesseract, and a Latin or English model"]
    fn reads_pgs_with_local_script_models() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("episode.mkv");
        pgs::create(&path);
        let sample = Sample {
            id: 1,
            ordinal: Some(1),
            audio: false,
            bitmap: true,
            path,
        };
        let text = read(&sample, &AtomicBool::new(false)).unwrap();
        assert!(text.lines().count() > TRIAL, "{text}");
        assert_eq!(super::super::identify(&text), Some("en"));
    }
}
