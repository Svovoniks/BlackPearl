//! Background episode checks and notification actions for the active profile.
//! Development launches and library copies never register a task or shortcut.
//! Actions resolve the displayed token again in SQLite before claiming releases.
use super::{Action, Engine, EpisodeRef, Outcome, Stop, follow, plugin};
use crate::library::Library;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;
#[cfg(any(test, all(windows, feature = "stable-desktop")))]
mod wpf;

const SCHEME: &str = if cfg!(feature = "stable-desktop") {
    "blackpearl-downloads"
} else {
    "blackpearl-gpui-downloads"
};

pub(crate) fn is_link(text: &str) -> bool {
    text.split_once(':')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case(SCHEME))
}

const SHORTCUT: &str = "gpui-follow-desktop";
const VERSION: &str = "gpui-follow-revision";

pub(crate) fn supported(root: &Path) -> bool {
    crate::background_profile(root) && super::automatic()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Invocation {
    Check,
    #[cfg(target_os = "linux")]
    Listen(Option<String>),
    Review(Option<String>),
    Approve(String),
    Skip(String),
    Desktop(String),
}

pub(crate) fn parse(text: &str) -> Option<Invocation> {
    if text == "--check-episodes" {
        return Some(Invocation::Check);
    }
    #[cfg(target_os = "linux")]
    if text == "--episode-report" {
        return Some(Invocation::Listen(None));
    }
    #[cfg(target_os = "linux")]
    if let Some(token) = text.strip_prefix("--episode-notice=") {
        return (token.len() == 32 && token.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| Invocation::Listen(Some(token.to_owned())));
    }
    let text = text.to_ascii_lowercase();
    let action = text
        .strip_prefix(SCHEME)?
        .strip_prefix(':')?
        .trim_matches('/');
    if action == "open" {
        return Some(Invocation::Review(None));
    }
    let (verb, token) = action.split_once("?token=")?;
    if token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match verb.trim_end_matches('/') {
        "open" => Some(Invocation::Review(Some(token.into()))),
        "approve" => Some(Invocation::Approve(token.into())),
        "skip" => Some(Invocation::Skip(token.into())),
        "desktop" => Some(Invocation::Desktop(token.into())),
        _ => None,
    }
}

struct Pending {
    id: EpisodeRef,
    label: String,
    release: Option<String>,
    start_at: i64,
}

fn pending(lib: &Library) -> Result<Vec<Pending>> {
    let mut list = Vec::new();
    for show in follow::shows(lib)? {
        for e in &show.episodes {
            if e.status == "pending" {
                list.push(Pending {
                    id: e.reference(&show),
                    label: format!("{} {}", show.title, e.code()),
                    release: e
                        .releases
                        .as_ref()
                        .and_then(|r| r.first())
                        .map(|r| r.title.clone()),
                    start_at: e.start_at,
                });
            }
        }
    }
    Ok(list)
}

fn labels(list: &[&Pending]) -> String {
    let mut names: Vec<_> = list
        .iter()
        .take(4)
        .map(|p| p.label.chars().take(96).collect::<String>())
        .collect();
    if list.len() > names.len() {
        names.push(format!("and {} more", list.len() - names.len()));
    }
    names.join(", ")
}

struct Notice {
    heading: String,
    body: String,
    footer: String,
    token: Option<String>,
    countdown: bool,
}

fn notice_lines<T>(items: &[T], describe: impl Fn(&T) -> String) -> String {
    let mut lines = items
        .iter()
        .take(3)
        .map(|item| {
            // Keep plugin text inside one line and leave room for the other episodes.
            describe(item)
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .take(160)
                .collect::<String>()
        })
        .collect::<Vec<_>>();
    if items.len() > lines.len() {
        lines.push(format!("and {} more", items.len() - lines.len()));
    }
    lines.join("\n")
}

fn ready(list: &[Pending], refs: &[EpisodeRef]) -> Option<Notice> {
    let group: Vec<_> = list.iter().filter(|p| refs.contains(&p.id)).collect();
    let first = group.first()?;
    let token = first.id.token.as_ref()?;
    parse(&format!("{SCHEME}:open?token={token}"))?;
    let count = group.len();
    let heading = if count == 1 {
        "A new episode is ready to download".into()
    } else {
        format!("{count} new episodes are ready to download")
    };
    let body = notice_lines(&group, |p| match p.release.as_deref() {
        Some(name) if !name.is_empty() => format!("{} · {name}", p.label),
        _ => p.label.clone(),
    });
    let start = group
        .iter()
        .map(|p| p.start_at)
        .filter(|&at| at > 0)
        .max()
        .and_then(chrono::DateTime::from_timestamp_millis);
    let footer = if let Some(at) = start {
        format!(
            "Downloads at {}. Review pauses the countdown.",
            at.with_timezone(&chrono::Local).format("%H:%M")
        )
    } else {
        "Nothing downloads until you choose Download.".into()
    };
    Some(Notice {
        heading,
        body,
        footer,
        token: Some(token.clone()),
        countdown: start.is_some(),
    })
}

fn report(out: &Outcome) -> Option<Notice> {
    let downloads = &out.downloads;
    let (heading, body, footer) = if !downloads.is_empty() {
        let count = downloads.len();
        let failed = downloads.iter().filter(|d| !d.success).count();
        let heading = match (failed, count) {
            (0, 1) => "Download started".into(),
            (0, _) => format!("{count} downloads started"),
            (n, _) if n == count => "Couldn't start the download".into(),
            _ => format!("{failed} of {count} downloads couldn't start"),
        };
        let footer = if failed == 0 {
            "The episodes join your library when the download finishes."
        } else {
            "Open Downloads in BlackPearl to retry."
        };
        (heading, notice_lines(downloads, |d| d.line.clone()), footer)
    } else if let Some(heading) = out.attention_heading() {
        (
            heading,
            notice_lines(&out.attention, String::clone),
            "Open Downloads in BlackPearl to retry or choose another source.",
        )
    } else if out.failed_shows > 0 {
        (
            "A followed show needs your attention".into(),
            out.message.clone(),
            "Open Downloads in BlackPearl to check the source.",
        )
    } else {
        return None;
    };
    Some(Notice {
        heading,
        body,
        footer: footer.into(),
        token: None,
        countdown: false,
    })
}

#[derive(Serialize, Deserialize)]
struct Shortcut {
    token: String,
    file_hash: String,
    ids: Vec<EpisodeRef>,
    exe: PathBuf,
}

fn shortcut(lib: &Library) -> Result<Option<Shortcut>> {
    Ok(lib
        .setting(SHORTCUT)?
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str(&s).ok()))
}

fn fingerprint(path: &Path) -> Result<String> {
    let metadata = path.symlink_metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() < 1024 * 1024,
        "Unexpected desktop file."
    );
    Ok(format!("{:x}", Sha256::digest(fs::read(path)?)))
}

fn desktop() -> Result<PathBuf> {
    match crate::profile::setting("DESKTOP") {
        Some(path) => Ok(std::path::absolute(path)?),
        None => platform::desktop(),
    }
}

fn shortcut_name(n: usize, app: &str, ext: &str) -> String {
    format!(
        "{n} new episode{} - {app}.{ext}",
        if n == 1 { "" } else { "s" }
    )
}

// Derive the target ourselves. A path from a copied database is never a
// deletion target. Leave any shortcut edited or replaced by its owner alone.
fn sync_shortcut(lib: &Library, list: &[Pending], folder: &Path, exe: &Path) -> Result<()> {
    let app = if cfg!(feature = "stable-desktop") {
        "BlackPearl"
    } else {
        "BlackPearl GPUI"
    };
    let name = |n| folder.join(shortcut_name(n, app, platform::EXT));
    let ids = list.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
    if let Some(old) = shortcut(lib)? {
        let path = name(old.ids.len());
        if path.try_exists()? && fingerprint(&path)? == old.file_hash {
            if old.ids == ids && old.exe == exe {
                return Ok(());
            }
            fs::remove_file(path)?;
        }
        lib.set_setting(SHORTCUT, "")?;
    }
    if ids.is_empty() {
        return Ok(());
    }
    let token = uuid::Uuid::new_v4().simple().to_string();
    let label = format!("Download {}", labels(&list.iter().collect::<Vec<_>>()));
    let file = name(ids.len());
    let tmp = tempfile::Builder::new()
        .suffix(&format!(".{}", platform::EXT))
        .tempfile_in(folder)?;
    let bytes = platform::shortcut(exe, &format!("{SCHEME}:desktop?token={token}"), &label)?;
    tmp.as_file().write_all(&bytes)?;
    platform::prepare(&tmp)?;
    let file_hash = fingerprint(tmp.path())?;
    tmp.persist_noclobber(&file)
        .context("Couldn't create the desktop shortcut. An existing file may be in the way.")?;
    let result = lib.set_setting(
        SHORTCUT,
        &serde_json::to_string(&Shortcut {
            token,
            file_hash: file_hash.clone(),
            ids,
            exe: exe.into(),
        })?,
    );
    if result.is_err() && fingerprint(&file).ok() == Some(file_hash) {
        let _ = fs::remove_file(file);
    }
    result
}

fn lock(root: &Path) -> Result<fs::File> {
    let file = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("gpui-follow.lock"))?;
    file.lock()?;
    Ok(file)
}

pub(super) fn synchronize(root: &Path, lib: &Library, schedule: bool) -> Result<()> {
    if !supported(root) {
        return Ok(());
    }
    let _lock = lock(root)?;
    let prefs = follow::settings(lib)?;
    let exe = env::current_exe()?;
    let result = if schedule {
        platform::schedule(prefs.enabled, &exe)
    } else {
        Ok(())
    };
    let icon = prefs.enabled && prefs.desktop_icon;
    let existing = shortcut(lib)?.is_some();
    #[cfg(all(windows, feature = "stable-desktop"))]
    let legacy = wpf::State::read(lib)?;
    #[cfg(all(windows, feature = "stable-desktop"))]
    let existing = existing || legacy.is_some();
    if icon || existing {
        let list = if icon { pending(lib)? } else { Vec::new() };
        if !list.is_empty() || existing {
            let desktop = desktop()?;
            #[cfg(all(windows, feature = "stable-desktop"))]
            if let Some(old) = legacy {
                old.migrate(lib, &list, &desktop, &exe, windows::wpf_link)?;
            }
            sync_shortcut(lib, &list, &desktop, &exe)?;
        }
    }
    result
}

pub(super) fn revision(lib: &Library) -> Option<String> {
    lib.setting(VERSION).unwrap_or_default()
}

impl Engine {
    fn announce(&self, out: &Outcome, refs: &[EpisodeRef], action: Option<Action>) -> Result<()> {
        if !supported(&self.root) {
            return Ok(());
        }
        self.lib
            .set_setting(VERSION, &uuid::Uuid::new_v4().to_string())?;
        let sync = synchronize(&self.root, &self.lib, false);
        if follow::settings(&self.lib)?.enabled {
            let list = pending(&self.lib)?;
            let mut seen = std::collections::HashSet::new();
            for token in refs.iter().filter_map(|r| r.token.as_deref()) {
                if seen.insert(token)
                    && (action == Some(Action::Pause)
                        || !list.iter().any(|p| p.id.token.as_deref() == Some(token)))
                {
                    platform::remove(token);
                }
            }
            if let Some(notice) = ready(&list, &out.ready) {
                platform::show(&notice)?;
            }
            if let Some(notice) = report(out) {
                platform::show(&notice)?;
            }
        }
        sync
    }

    pub(super) fn run_check(&self, key: &str) -> Result<Outcome> {
        let mut out = self.check(key)?;
        if let Err(e) = self.announce(&out, &[], None) {
            out.message
                .push_str(&format!(" · Desktop notification failed. {e}"));
        }
        Ok(out)
    }

    pub(super) fn run_action(&self, action: Action, refs: Vec<EpisodeRef>) -> Result<Outcome> {
        let mut out = self.act(action, refs.clone())?;
        if let Err(e) = self.announce(&out, &refs, Some(action)) {
            out.message
                .push_str(&format!(" · Desktop notification failed. {e}"));
        }
        Ok(out)
    }

    fn countdown(&self, wait: bool) -> Result<()> {
        let end = Instant::now() + Duration::from_secs(16 * 60);
        loop {
            let prefs = follow::settings(&self.lib)?;
            if !prefs.enabled || !prefs.countdown {
                return Ok(());
            }
            let list = pending(&self.lib)?;
            let at = follow::now();
            let due = list
                .iter()
                .filter(|p| p.start_at > 0 && p.start_at <= at)
                .map(|p| p.id.clone())
                .collect::<Vec<_>>();
            if !due.is_empty() {
                self.run_action(Action::Countdown, due)?;
            }
            if !wait || Instant::now() >= end || !list.iter().any(|p| p.start_at > at) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_secs(5));
        }
    }

    fn background_check(&self, key: &str) -> Result<()> {
        self.countdown(false)?;
        if follow::settings(&self.lib)?.enabled && !follow::shows(&self.lib)?.is_empty() {
            self.run_check(key)?;
            self.countdown(true)?;
        }
        Ok(())
    }

    fn activate(&self, command: Invocation) -> Result<()> {
        if !follow::settings(&self.lib)?.enabled {
            return Ok(());
        }
        let list = pending(&self.lib)?;
        let (action, ids) = match command {
            Invocation::Desktop(token) => {
                if !follow::settings(&self.lib)?.desktop_icon {
                    return Ok(());
                }
                let old = {
                    // A click can be the first launch after an update, or race
                    // with the running app taking over the WPF shortcut.
                    #[cfg(all(windows, feature = "stable-desktop"))]
                    let _lock = lock(&self.root)?;
                    let saved = shortcut(&self.lib)?;
                    #[cfg(all(windows, feature = "stable-desktop"))]
                    let saved = match saved {
                        None => wpf::activation(&self.lib, &list, &token)?,
                        current => current,
                    };
                    saved.filter(|s| s.token == token)
                };
                let Some(old) = old else {
                    return Ok(());
                };
                let ids = list
                    .into_iter()
                    .filter(|p| old.ids.contains(&p.id))
                    .map(|p| p.id)
                    .collect::<Vec<_>>();
                #[cfg(all(windows, feature = "stable-desktop"))]
                if ids.is_empty() {
                    return synchronize(&self.root, &self.lib, false);
                }
                (Action::Approve, ids)
            }
            Invocation::Check | Invocation::Review(None) => return Ok(()),
            cmd => {
                let (action, token) = match cmd {
                    Invocation::Review(Some(t)) => (Action::Pause, t),
                    Invocation::Skip(t) => (Action::Skip, t),
                    Invocation::Approve(t) => (Action::Approve, t),
                    _ => unreachable!(),
                };
                (
                    action,
                    list.into_iter()
                        .filter(|p| p.id.token.as_ref() == Some(&token))
                        .map(|p| p.id)
                        .collect(),
                )
            }
        };
        if !ids.is_empty() {
            self.run_action(action, ids)?;
        }
        Ok(())
    }
}

pub(crate) fn dispatch(root: &Path, command: Invocation) -> Result<bool> {
    ensure!(
        supported(root),
        "Background episode handling requires the default profile."
    );
    let lib = Library::open(root)?;
    let engine = Engine {
        lib,
        root: root.to_owned(),
        plugins: plugin::discover(root),
        stop: Stop::default(),
    };
    #[cfg(target_os = "linux")]
    if let Invocation::Listen(token) = &command {
        if follow::settings(&engine.lib)?.enabled {
            linux::listen(&engine, token.as_deref())?;
        }
        return Ok(true);
    }
    if command == Invocation::Check {
        if follow::settings(&engine.lib)?.enabled {
            // Access the same OS keychain as Settings without opening a window.
            gpui_platform::headless().run(move |cx| {
                let key = crate::settings::tmdb_key(&engine.root, cx);
                cx.spawn(async move |cx| {
                    let key = key.await.unwrap_or_default();
                    if let Err(e) = cx
                        .background_executor()
                        .spawn(async move { engine.background_check(&key) })
                        .await
                    {
                        eprintln!("Episode check failed. {e}");
                    }
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
        }
        return Ok(true);
    }
    let review = matches!(command, Invocation::Review(_));
    engine.activate(command)?;
    Ok(!review)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const A: &str = "1234567890abcdefabcdef0123456789";
    const B: &str = "bbcdef1234567890abcdeffedcba1234";

    pub(super) fn fixture(root: &Path) -> Result<Engine> {
        let lib = Library::open(root)?;
        lib.set_setting(
            "follow-settings",
            r#"{"enabled":true,"countdown":true,"desktopIcon":true}"#,
        )?;
        let at = follow::now() + 60_000;
        lib.set_setting(
            "follow:test",
            &json!({
                "key":"test","title":"A & B","episodes":[
                    {"season":2,"episode":3,"status":"pending","token":A,"startAt":at,
                     "releases":[{"id":"example","title":"Example 1080p & commentary"}]},
                    {"season":2,"episode":4,"status":"pending","token":B,"startAt":at,
                     "releases":[{"id":"example2","title":"Example second batch"}]}
                ]
            })
            .to_string(),
        )?;
        Ok(Engine {
            lib,
            root: root.into(),
            plugins: vec![],
            stop: Stop::default(),
        })
    }

    #[test]
    fn deep_links_are_scoped_to_the_active_profile_and_one_batch() {
        let other = if cfg!(feature = "stable-desktop") {
            "blackpearl-gpui-downloads"
        } else {
            "blackpearl-downloads"
        };
        assert!(is_link(&format!("{SCHEME}:open")));
        assert!(!is_link(&format!("{other}:open")));
        assert_eq!(
            parse(&format!("{SCHEME}://approve/?token={A}")),
            Some(Invocation::Approve(A.into()))
        );
        assert_eq!(
            parse(&format!("{SCHEME}:open")),
            Some(Invocation::Review(None))
        );
        for url in [
            format!("{SCHEME}:approve"),
            format!("{other}:skip?token={A}"),
            format!("{SCHEME}:skip?token={A}&token={B}"),
            format!("{SCHEME}:approve?token={A}z"),
            format!("{SCHEME}:desktop?token=bogus"),
            format!("{SCHEME}:open?token=.{B}"),
            format!("{SCHEME}:other?token={B}"),
        ] {
            assert_eq!(parse(&url), None);
        }
    }

    #[test]
    fn review_pauses_only_the_named_batch_and_stale_buttons_are_harmless() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let e = fixture(dir.path())?;
        assert!(!supported(dir.path()));
        let initial = pending(&e.lib)?;
        let n = ready(&initial, &[initial[0].id.clone()]).unwrap();
        assert_eq!(n.token.as_deref(), Some(A));
        assert!(n.body.contains("S02E03") && !n.body.contains("S02E04"));
        assert!(n.body.contains("Example 1080p & commentary"));
        assert!(n.countdown && n.footer.contains("Review pauses"));
        e.activate(Invocation::Review(Some(A.into())))?;
        let paused = pending(&e.lib)?;
        assert_eq!(paused[0].start_at, 0);
        assert!(paused[1].start_at > 0);
        let n = ready(&paused, &[paused[0].id.clone()]).unwrap();
        assert!(!n.countdown && n.footer.contains("Nothing downloads"));
        e.activate(Invocation::Skip(B.into()))?;
        e.activate(Invocation::Approve(B.into()))?;
        e.activate(Invocation::Skip("unknown".into()))?;
        let after = pending(&e.lib)?;
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].id, initial[0].id);
        e.lib
            .set_setting("follow-settings", r#"{"enabled":false}"#)?;
        e.activate(Invocation::Skip(A.into()))?;
        assert_eq!(pending(&e.lib)?.len(), 1);
        Ok(())
    }

    #[test]
    fn report_distinguishes_attention_success_and_partial_failure() {
        let mut out = Outcome::default();
        assert!(report(&out).is_none());
        out.attention = vec!["A S01E01 · no release found".into()];
        let n = report(&out).unwrap();
        assert_eq!(n.heading, "An episode needs your attention");
        assert_eq!(n.body, out.attention[0]);
        assert!(n.token.is_none() && n.footer.contains("another source"));
        out.attention.clear();
        out.downloads.push(follow::DownloadResult {
            success: true,
            line: "A S01E01 · accepted".into(),
        });
        let n = report(&out).unwrap();
        assert_eq!(n.heading, "Download started");
        assert!(n.token.is_none());
        out.downloads.push(follow::DownloadResult {
            success: false,
            line: "B S01E02 · unavailable\ntry again".into(),
        });
        let n = report(&out).unwrap();
        assert_eq!(n.heading, "1 of 2 downloads couldn't start");
        assert_eq!(
            n.body,
            "A S01E01 · accepted\nB S01E02 · unavailable try again"
        );
        assert!(n.footer.contains("retry"));
        out.downloads.remove(0);
        assert_eq!(report(&out).unwrap().heading, "Couldn't start the download");
        let lines = notice_lines(&["one", "two", "three", "four", "five"], |s| (*s).into());
        assert_eq!(lines, "one\ntwo\nthree\nand 2 more");
    }

    #[test]
    fn shortcut_tracks_the_exact_pending_set_and_preserves_a_replaced_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let e = fixture(dir.path())?;
        let desktop = dir.path().join("Desktop");
        fs::create_dir(&desktop)?;
        let current = pending(&e.lib)?;
        let exe = env::current_exe()?;
        sync_shortcut(&e.lib, &current, &desktop, &exe)?;
        let first = shortcut(&e.lib)?.unwrap();
        assert_eq!(first.ids.len(), 2);
        sync_shortcut(&e.lib, &current, &desktop, &exe)?;
        assert_eq!(shortcut(&e.lib)?.unwrap().token, first.token);
        e.activate(Invocation::Skip(A.into()))?;
        sync_shortcut(&e.lib, &pending(&e.lib)?, &desktop, &exe)?;
        let second = shortcut(&e.lib)?.unwrap();
        assert_ne!(first.token, second.token);
        assert_eq!(second.ids, vec![current[1].id.clone()]);
        e.activate(Invocation::Desktop(first.token))?;
        assert_eq!(pending(&e.lib)?.len(), 1);
        let files = fs::read_dir(&desktop)?.collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(files.len(), 1);
        fs::write(files[0].path(), "edited")?;
        sync_shortcut(&e.lib, &[], &desktop, &exe)?;
        assert_eq!(fs::read_to_string(files[0].path())?, "edited");
        assert!(shortcut(&e.lib)?.is_none());
        Ok(())
    }
}
