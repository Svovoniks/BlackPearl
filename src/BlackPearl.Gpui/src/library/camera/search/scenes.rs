//! Sample both sides of hard cuts in camera clips. Keep long recordings seek-only.
use super::*;
use crate::media_tools::command;

pub(super) const MAX_SAMPLES: usize = 16;
const MAX_SCAN_SECONDS: f64 = 120.;

pub(super) fn sample_times(path: &Path) -> Vec<f64> {
    let duration = command("ffprobe")
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d > 0.);
    let Some(seconds) = duration else {
        return vec![0.];
    };
    let cuts = if seconds <= MAX_SCAN_SECONDS {
        command("ffmpeg")
            .args(["-nostdin","-v","error","-threads","2","-filter_threads","1",
                "-protocol_whitelist","file,pipe","-i"])
            .arg(path)
            .args(["-map","0:v:0","-t",&seconds.to_string(),"-vf",
                r"fps=4,scale=160:90,select=gt(scene\,0.25),metadata=print:key=lavfi.scene_score:file=-",
                "-frames:v",&MAX_SAMPLES.to_string(),"-f","null","-"])
            .output().ok().filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).lines()
                .filter_map(|s| s.split_once("pts_time:")?.1.trim().parse::<f64>().ok())
                .collect::<Vec<_>>()).unwrap_or_default()
    } else {
        vec![]
    };
    centers(seconds, &cuts)
}

fn centers(duration: f64, cuts: &[f64]) -> Vec<f64> {
    let mut boundaries = vec![0.];
    for &t in cuts {
        if t > *boundaries.last().unwrap() && t < duration {
            boundaries.push(t);
        }
    }
    // A rapid montage can exhaust the sample budget early. Keep coverage
    // across the whole recording in that case and if cut detection fails.
    if boundaries.len() > MAX_SAMPLES {
        boundaries.truncate(1);
    }
    boundaries.push(duration);
    let spans = boundaries
        .windows(2)
        .map(|w| w[1] - w[0])
        .collect::<Vec<_>>();
    let mut counts = vec![1usize; spans.len()];
    // Give every shot one sample, then spend spare samples on long shots.
    let budget = ((duration / 3.).ceil() as usize).clamp(2, MAX_SAMPLES);
    for _ in spans.len()..budget {
        let i = (0..spans.len())
            .max_by(|&a, &b| {
                (spans[a] / counts[a] as f64).total_cmp(&(spans[b] / counts[b] as f64))
            })
            .unwrap();
        counts[i] += 1;
    }
    let mut times = Vec::new();
    for (i, count) in counts.into_iter().enumerate() {
        for j in 0..count {
            times.push(boundaries[i] + (j as f64 + 0.5) * spans[i] / count as f64);
        }
    }
    times
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn brief_shots_get_coverage_and_ordinary_seeks_stay_bounded() {
        assert_eq!(centers(12., &[]), [1.5, 4.5, 7.5, 10.5]);
        let split = centers(12., &[0., 5.5, 6.5, 12.]);
        assert!(split.contains(&6.));
        assert_eq!(split.len(), 4);
        let many = (1..80).map(|i| i as f64).collect::<Vec<_>>();
        let times = centers(100., &many);
        assert_eq!(times.len(), 16);
        assert!(times.last().unwrap() > &95.);
        assert_eq!(centers(2., &[f64::NAN, -2., 3.]), [0.5, 1.5]);
    }
}
