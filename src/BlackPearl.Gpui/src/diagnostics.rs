//! The log only accepts program-defined event names and numeric measurements.
//! Titles, paths, room invitations and provider responses are never logged.
use crate::library::Library;
pub mod reports;
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender},
    },
    time::{Duration, Instant},
};

const MAX_BYTES: u64 = 5 * 1024 * 1024;
const KEEP: usize = 4;

enum Message {
    Log(Value),
    Flush(SyncSender<()>),
    Stop,
}
struct Log {
    root: PathBuf,
    sender: SyncSender<Message>,
    dropped: AtomicU64,
    start: Instant,
}
static LOG: OnceLock<Log> = OnceLock::new();

pub struct Guard(std::thread::JoinHandle<()>);
pub(crate) fn directory(root: &Path) -> PathBuf {
    crate::profile::setting("DIAGNOSTICS")
        .filter(|v| !v.to_string_lossy().trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("logs"))
}

pub fn start(root: &Path) -> Option<Guard> {
    let (sender, rx) = mpsc::sync_channel(2048);
    let root = root.to_owned();
    let dir = directory(&root);
    let worker = std::thread::Builder::new()
        .name("diagnostics".into())
        .spawn(move || {
            while let Ok(msg) = rx.recv() {
                match msg {
                    Message::Log(line) => {
                        let _ = append(&dir, &line, MAX_BYTES);
                        reports::breadcrumb(&line);
                        let report = match line["kind"].as_str() {
                            Some("player.error") => Some(("Playback failed", "error")),
                            Some("app.start.failed") => Some(("Startup failed", "error")),
                            Some("app.ready") => Some(("Application started", "info")),
                            _ => None,
                        };
                        if let Some((name, level)) = report {
                            let _ = reports::capture(name, level, line["data"].clone(), None);
                        }
                    }
                    Message::Flush(done) => {
                        let _ = done.send(());
                    }
                    Message::Stop => break,
                }
            }
        })
        .ok()?;
    LOG.set(Log {
        root,
        sender,
        dropped: AtomicU64::new(0),
        start: Instant::now(),
    })
    .ok()?;
    reports::start(&LOG.get()?.root);
    record("app.start", &[]);
    Some(Guard(worker))
}
impl Guard {
    pub fn finish(self) {
        record("app.exit", &[]);
        if let Some(log) = LOG.get() {
            let _ = log.sender.send(Message::Stop);
        }
        let _ = self.0.join();
    }
}
pub fn flush() {
    if let Some(log) = LOG.get() {
        let (tx, rx) = mpsc::sync_channel(1);
        if log.sender.try_send(Message::Flush(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_millis(250));
        }
    }
}
pub fn record(kind: &'static str, fields: &[(&'static str, i64)]) {
    let Some(log) = LOG.get() else { return };
    let data: serde_json::Map<_, _> = fields
        .iter()
        .map(|(k, v)| (k.to_string(), json!(v)))
        .collect();
    let line = json!({"kind":kind,"utcMs":chrono::Utc::now().timestamp_millis(),"monoMs":log.start.elapsed().as_millis(),"process":std::process::id(),"dropped":log.dropped.load(Ordering::Relaxed),"data":data});
    if log.sender.try_send(Message::Log(line)).is_err() {
        log.dropped.fetch_add(1, Ordering::Relaxed);
    }
}
pub fn ready() {
    if let Some(log) = LOG.get() {
        record(
            "app.ready",
            &[("elapsedMs", log.start.elapsed().as_millis() as i64)],
        );
    }
}
pub fn metadata_run(library: &Library, total: usize, issues: &[(String, String)]) {
    if !LOG.get().is_some_and(|l| l.root == library.root) {
        return;
    }
    let count = |reason: &str| issues.iter().filter(|(code, _)| code == reason).count() as i64;
    record(
        "metadata.run",
        &[
            ("titles", total as i64),
            ("unmatched", count("unmatched")),
            ("failures", count("provider-failure")),
            ("artwork", count("artwork")),
            ("episodes", count("episode-list")),
        ],
    );
    if reports::available() {
        let policy = reports::Policy::read(&library.root);
        if !policy.enabled {
            return;
        }
        let names = if policy.names {
            issues
                .iter()
                .filter(|(reason, _)| reason == "unmatched")
                .filter_map(|(_, name)| name.rsplit(['/', '\\']).next())
                .filter(|s| {
                    !s.is_empty()
                        && !s.contains(['?', ':', '#'])
                        && !s.chars().any(char::is_control)
                })
                .take(100)
                .map(|s| s.chars().take(255).collect::<String>())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let _ = reports::capture(
            "Metadata lookup",
            if count("provider-failure") > 0 {
                "warning"
            } else {
                "info"
            },
            json!({"titles":total,"unmatched":count("unmatched"),"failures":count("provider-failure")}),
            Some(&names),
        );
    }
}
fn append(dir: &Path, line: &Value, limit: u64) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(".diagnostics.lock"))?;
    append_with_lock(lock, dir, line, limit)
}

fn append_with_lock(lock: File, dir: &Path, line: &Value, limit: u64) -> io::Result<()> {
    lock.try_lock().map_err(io::Error::other)?;
    // On Unix a child spawned during the write can still hold the file
    // description until exec. Release explicitly before the next message,
    // including after an I/O failure. Another writer still never blocks us.
    let result = write_line(dir, line, limit);
    result.and(lock.unlock())
}

fn write_line(dir: &Path, line: &Value, limit: u64) -> io::Result<()> {
    let name = |i: usize| {
        if i == 0 {
            dir.join("diagnostics.jsonl")
        } else {
            dir.join(format!("diagnostics.{i}.jsonl"))
        }
    };
    let mut bytes = serde_json::to_vec(line)?;
    bytes.push(b'\n');
    if fs::metadata(name(0)).is_ok_and(|info| info.len() + bytes.len() as u64 > limit) {
        for i in (1..KEEP).rev() {
            if name(i - 1).exists() {
                if name(i).exists() {
                    fs::remove_file(name(i))?;
                }
                fs::rename(name(i - 1), name(i))?;
            }
        }
    }
    File::options()
        .create(true)
        .append(true)
        .open(name(0))?
        .write_all(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn another_descriptor_cannot_extend_a_completed_log_write() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let lock = File::create(dir.path().join(".diagnostics.lock"))?;
        // A concurrent fork briefly shares the open file description.
        let inherited = lock.try_clone()?;
        append_with_lock(lock, dir.path(), &json!({"n":0}), 12)?;
        append(dir.path(), &json!({"n":1}), 12)?;
        drop(inherited);
        Ok(())
    }

    #[test]
    fn log_rotates_between_complete_lines() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        for i in 0..12 {
            append(dir.path(), &json!({"n":i}), 12)?;
        }
        for i in 0..KEEP {
            let name = if i == 0 {
                "diagnostics.jsonl".to_owned()
            } else {
                format!("diagnostics.{i}.jsonl")
            };
            let line: Value = serde_json::from_slice(&fs::read(dir.path().join(name))?)?;
            assert_eq!(line["n"], 11 - i);
        }
        assert_eq!(fs::read_dir(dir.path())?.count(), KEEP + 1);
        Ok(())
    }
}
