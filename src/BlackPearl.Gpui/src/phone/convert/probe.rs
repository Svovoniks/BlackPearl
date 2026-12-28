//! One probe per local file revision. Only the raw stream information is
//! shared. A watch still chooses tracks and conversion settings for itself.
use super::*;
use std::{fs::Metadata, time::SystemTime};

const MAX_FILES: usize = 16;
const MAX_RUNNING: usize = 4;
const POLL: Duration = Duration::from_millis(15);

#[derive(Clone, PartialEq)]
struct Source {
    path: String,
    len: u64,
    modified: Option<SystemTime>,
}

impl Source {
    fn new(path: &str, file: &Metadata) -> Self {
        Self {
            path: path.into(),
            len: file.len(),
            modified: file.modified().ok(),
        }
    }
}

pub(super) struct Probe {
    pub details: Value,
    pub video: usize,
    pub width: u32,
    pub height: u32,
    pub duration: u64,
}

// Start listing encoders in parallel with the probe even for a sized phone
// original. Its first response is immediate, later ones use the cached result.
// A TV which can play the original need not start FFmpeg at all.
pub(super) fn available(can_copy: bool) -> bool {
    media_tools::location("ffprobe").is_some()
        && (can_copy
            || (media_tools::location("ffmpeg").is_some() && ENCODER.get() != Some(&false)))
}

pub(super) fn encoder_ready(
    result: &OnceLock<bool>,
    deadline: Instant,
    watch: &media::Watch,
) -> bool {
    while !watch.replaced() {
        if let Some(&available) = result.get() {
            return available;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(POLL.min(remaining));
    }
    false
}

fn read(path: &str) -> Option<Probe> {
    let mut command = tool("ffprobe");
    command.args([
        "-protocol_whitelist", "file", "-format_whitelist", FORMATS,
        "-probesize", "3000000", "-analyzeduration", "3000000",
        "-of", "json", "-show_entries",
        concat!(
            "format=duration,format_name,start_time:",
            "stream=index,codec_type,width,height,codec_name,profile,pix_fmt,channels,channel_layout,color_transfer,extradata_size,start_time:",
            "stream_tags=language,title:stream_disposition=default,forced,attached_pic"
        ),
        "-i",
    ]).arg(path);
    // A replacement watch or another device may still need this read.
    // Individual callers stop waiting as soon as they are replaced.
    let bytes = run(&mut command, 3, 1024 * 1024, &media::Watch::default())?;
    let details: Value = serde_json::from_slice(&bytes).ok()?;
    let streams = details["streams"].as_array()?;
    let video = streams
        .iter()
        .position(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] != 1)?;
    let dimension = |key: &str| {
        let n = streams[video][key].as_u64()?;
        (2..=16384).contains(&n).then_some(n as u32)
    };
    let duration = details["format"]["duration"]
        .as_str()?
        .parse::<f64>()
        .ok()?;
    if !(0.001..=604800.).contains(&duration) {
        return None;
    }
    Some(Probe {
        video,
        width: dimension("width")?,
        height: dimension("height")?,
        duration: (duration * 1000.).round() as u64,
        details,
    })
}

type Job = Arc<OnceLock<Option<Arc<Probe>>>>;

#[derive(Default)]
pub(in crate::phone) struct Probes(Mutex<VecDeque<(Source, Job)>>);

impl Probes {
    fn start(
        &self,
        source: &Source,
        load: impl FnOnce(&str) -> Option<Probe> + Send + 'static,
    ) -> Option<Job> {
        let mut entries = self.0.lock().unwrap();
        // A failed background read must not poison a later conversion.
        entries.retain(|(_, job)| !matches!(job.get(), Some(None)));
        if let Some((_, job)) = entries.iter().find(|(key, _)| key == source) {
            return Some(job.clone());
        }
        if entries
            .iter()
            .filter(|(_, job)| job.get().is_none())
            .count()
            >= MAX_RUNNING
        {
            return None;
        }
        if entries.len() >= MAX_FILES {
            let oldest = entries.iter().position(|(_, job)| job.get().is_some())?;
            entries.remove(oldest);
        }
        let job = Job::default();
        let worker = job.clone();
        let path = source.path.clone();
        if std::thread::Builder::new()
            .name("phone-probe".into())
            .spawn(move || {
                let _ = worker.set(load(&path).map(Arc::new));
            })
            .is_err()
        {
            let _ = job.set(None);
            return Some(job);
        }
        entries.push_back((source.clone(), job.clone()));
        Some(job)
    }

    pub(super) fn get(
        &self,
        path: &str,
        file: &Metadata,
        limit: Duration,
        watch: &media::Watch,
    ) -> Option<Arc<Probe>> {
        let source = Source::new(path, file);
        let start = Instant::now();
        let mut pending = None;
        while !watch.replaced() {
            // If all slots are busy, skip speculative reads and let a
            // conversion claim the next free slot within its time budget.
            pending = pending.or_else(|| self.start(&source, read));
            if let Some(result) = pending.as_ref().and_then(|job| job.get()) {
                return result.clone();
            }
            let remaining = limit.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                break;
            }
            std::thread::sleep(POLL.min(remaining));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_encoder_shares_the_probe_deadline_and_a_replacement_ends_the_wait() {
        let pending = OnceLock::new();
        let media = media::Resources::default();
        let watch = media.accept("phone", "watch");
        // A file probe that used the whole budget leaves no time for FFmpeg.
        let deadline = Instant::now();
        assert!(!encoder_ready(&pending, deadline, &watch));
        let (tx, rx) = ui::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let ready =
                    encoder_ready(&pending, Instant::now() + Duration::from_secs(5), &watch);
                tx.send(ready).unwrap();
            });
            assert!(rx.recv_timeout(Duration::from_millis(60)).is_err());
            media.accept("phone", "watch");
            assert!(!rx.recv_timeout(Duration::from_secs(1)).unwrap());
        });
        pending.set(true).unwrap();
        assert!(encoder_ready(&pending, deadline, &media::Watch::default()));
    }

    fn sample(_: &str) -> Option<Probe> {
        Some(Probe {
            video: 0,
            width: 320,
            height: 180,
            duration: 1000,
            details: Value::Null,
        })
    }

    #[test]
    fn pending_read_is_shared_and_only_successful_revisions_are_retained() -> Result<()> {
        let probes = Probes::default();
        let meta = tempfile::tempfile()?.metadata()?;
        let key = Source::new("movie.mkv", &meta);
        let (send, wait) = ui::channel();
        let first = probes
            .start(&key, move |path| {
                wait.recv_timeout(Duration::from_secs(5)).ok()?;
                sample(path)
            })
            .unwrap();
        assert!(
            probes
                .get(&key.path, &meta, Duration::ZERO, &media::Watch::default())
                .is_none()
        );
        assert!(Arc::ptr_eq(&first, &probes.start(&key, sample).unwrap()));
        send.send(())?;
        let result = first.wait().as_ref().unwrap();
        let cached = probes
            .get(&key.path, &meta, Duration::ZERO, &media::Watch::default())
            .unwrap();
        assert!(Arc::ptr_eq(&cached, result));
        for changed in [
            Source {
                len: key.len + 1,
                ..key.clone()
            },
            Source {
                modified: Some(SystemTime::UNIX_EPOCH),
                ..key.clone()
            },
            Source {
                path: "other.mkv".into(),
                ..key.clone()
            },
        ] {
            let failed = probes.start(&changed, |_| None).unwrap();
            assert!(failed.wait().is_none());
            assert!(probes.start(&changed, sample).unwrap().wait().is_some());
        }
        Ok(())
    }

    #[test]
    fn limit_workers_without_evicting_a_read_in_progress() {
        let probes = Probes::default();
        let next = |len| Source {
            path: "movie.mkv".into(),
            len,
            modified: None,
        };
        let mut gates = Vec::new();
        for id in 0..MAX_RUNNING {
            let (send, wait) = ui::channel();
            let job = probes
                .start(&next(id as u64), move |path| {
                    wait.recv_timeout(Duration::from_secs(5)).ok()?;
                    sample(path)
                })
                .unwrap();
            gates.push((send, job));
        }
        assert!(probes.start(&next(100), sample).is_none());
        let (send, job) = gates.pop().unwrap();
        send.send(()).unwrap();
        assert!(job.wait().is_some());
        for id in 100..100 + MAX_FILES {
            assert!(
                probes
                    .start(&next(id as u64), sample)
                    .unwrap()
                    .wait()
                    .is_some()
            );
        }
        assert_eq!(probes.0.lock().unwrap().len(), MAX_FILES);
        for (id, (send, job)) in gates.into_iter().enumerate() {
            assert!(Arc::ptr_eq(
                &job,
                &probes.start(&next(id as u64), sample).unwrap()
            ));
            send.send(()).unwrap();
            assert!(job.wait().is_some());
        }
    }
}
