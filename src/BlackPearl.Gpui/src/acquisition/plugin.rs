//! Installed acquisition plugins use a single JSON request on stdin and a
//! private temporary file. Only the last nonempty line of stdout is a reply.
use super::{
    rank,
    request::{Choice, Options, Request},
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub(crate) struct Plugin {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub dir: PathBuf,
    pub schema: Option<PathBuf>,
    pub interactive: bool,
    types: HashSet<&'static str>,
    command: String,
    arguments: Vec<String>,
    pub timeout: u64,
}

pub(crate) mod manifest;
pub(crate) mod wire;

pub(crate) fn check_unlinked(path: &Path) -> Result<()> {
    let info = match path.symlink_metadata() {
        Ok(info) => info,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    #[cfg(windows)]
    let linked = {
        use std::os::windows::fs::MetadataExt;
        info.file_attributes() & 0x400 != 0 // Includes directory junctions.
    };
    #[cfg(not(windows))]
    let linked = info.is_symlink();
    ensure!(!linked, "A symbolic link is not a plugin folder or file.");
    Ok(())
}

// Settings, the picker, phone and scheduled checks must agree on the same
// directory. An unusable override must never redirect edits to the profile.
pub(crate) fn directory(profile: &Path) -> Result<PathBuf> {
    let Some(configured) = crate::profile::setting("PLUGINS") else {
        let plugins = profile.join("plugins");
        check_unlinked(&plugins)?;
        return Ok(plugins);
    };
    // Drop trailing separators before checking for a link to a directory.
    let plugins: PathBuf = Path::new(&configured).components().collect();
    for path in plugins.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        check_unlinked(path)?;
    }
    Ok(plugins)
}

pub(crate) fn discover(root: &Path) -> Vec<Plugin> {
    let Ok(plugins) = directory(root) else {
        return Vec::new();
    };
    discover_in(&plugins)
}

pub(super) fn discover_in(plugins: &Path) -> Vec<Plugin> {
    let Ok((installed, _)) = manifest::discover(plugins) else {
        return Vec::new();
    };
    installed
        .into_iter()
        .map(|m| {
            let schema = m
                .schema_file(plugins)
                .ok()
                .flatten()
                .filter(|path| path.is_file());
            Plugin {
                id: m.id,
                name: m.name,
                description: (!m.description.is_empty()).then_some(m.description),
                dir: plugins.join(m.folder),
                schema,
                interactive: m.interactive,
                types: m.types.into_iter().collect(),
                command: m.command,
                arguments: m.arguments,
                timeout: m.timeout,
            }
        })
        .collect()
}

pub(crate) use crate::lookup::http::Stop;

impl Stop {
    pub fn cancelled(&self) -> bool {
        self.stopped()
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Response {
    success: Option<bool>,
    status: Option<String>,
    message: Option<String>,
    stage: Option<String>,
    choices: Option<Vec<wire::Object<Choice>>>,
}

#[derive(Default, Debug)]
pub(crate) struct Reply {
    pub success: bool,
    pub message: String,
    pub stage: Option<String>,
    pub choices: Vec<Choice>,
}

impl Reply {
    pub fn text(&self, r: &Request) -> String {
        let text = self.message.to_lowercase();
        if !self.success {
            format!("{} · not acquired · {}", r.name, self.message)
        } else if text.contains(&r.name.to_lowercase()) || text.contains(&r.title.to_lowercase()) {
            self.message.clone()
        } else {
            format!("{} · {}", r.name, self.message)
        }
    }
}

// Drain progress lines as the process runs. Avoid retaining unbounded logs
// or waiting indefinitely on a downloader that inherited an output handle.
fn output(mut pipe: impl Read + Send + 'static, limit: usize) -> mpsc::Receiver<Result<String>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let read = || -> Result<String> {
            let mut buf = [0; 8192];
            let mut last = String::new();
            let mut line = Vec::new();
            loop {
                let n = pipe.read(&mut buf)?;
                for piece in buf[..n].split_inclusive(|c| *c == b'\n') {
                    ensure!(
                        line.len() + piece.len() <= limit,
                        "A plugin output line was too large."
                    );
                    line.extend_from_slice(piece);
                    if piece.ends_with(b"\n") {
                        let s = String::from_utf8_lossy(&line);
                        if !s.trim().is_empty() {
                            last = s.trim().trim_start_matches('\u{feff}').to_owned()
                        }
                        line.clear();
                    }
                }
                if n == 0 {
                    let s = String::from_utf8_lossy(&line);
                    if !s.trim().is_empty() {
                        last = s.trim().trim_start_matches('\u{feff}').to_owned()
                    }
                    return Ok(last);
                }
            }
        };
        let mut read = read;
        let _ = tx.send(read());
    });
    rx
}

fn terminate(child: &mut Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .status();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill.exe")
            .creation_flags(0x08000000)
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

impl Plugin {
    pub fn supports(&self, kind: &str) -> bool {
        self.types.contains(kind)
    }
    pub fn defaults(&self, r: &Request) -> Option<Options> {
        let path = self.dir.join("settings.json");
        check_unlinked(&path).ok()?;
        let json = fs::read_to_string(path).ok()?;
        let v: serde_json::Value =
            serde_json::from_str(json.trim_start_matches('\u{feff}')).ok()?;
        let title = &v["titles"][&r.title];
        // Choice fields save strings, while number fields save JSON numbers.
        let number = |x: &serde_json::Value| {
            x.as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .or_else(|| x.as_str()?.trim().parse::<i32>().ok())
        };
        Some(Options {
            query: Some(title["title"].as_str().unwrap_or(&r.title).to_owned()),
            source_url: title["url"].as_str().map(str::to_owned),
            resolution: number(&title["resolution"]).or_else(|| number(&v["resolution"])),
            filter: title["filter"].as_str().map(str::to_owned),
            episode_offset: number(&title["episodeOffset"]),
            provider_season: number(&title["season"]),
        })
    }

    fn response(&self, exit: i32, last: String, errors: String) -> Result<Reply> {
        let ok = exit == 0;
        let fallback = |success| {
            if success {
                format!("{} is getting it.", self.name)
            } else {
                format!("{} failed (exit code {exit}).", self.name)
            }
        };
        if last.starts_with('{') {
            // A malformed structured reply cannot confirm a download, even
            // when the plugin process itself returned exit code zero.
            let wire::Object(value) = serde_json::from_str::<wire::Object<Response>>(&last)
                .context("The plugin returned an invalid reply.")?;
            let success = value.success.unwrap_or_else(|| {
                value
                    .status
                    .as_deref()
                    .map(|s| {
                        matches!(
                            s.to_ascii_lowercase().as_str(),
                            "queued" | "ok" | "success" | "started"
                        )
                    })
                    .unwrap_or(ok)
            });
            let message = value
                .message
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| match (success, value.stage.as_deref()) {
                    (true, Some("shows"))
                        if value.choices.as_ref().is_some_and(|c| !c.is_empty()) =>
                    {
                        "Choose a title to see its releases.".into()
                    }
                    (true, Some("shows")) => String::new(),
                    (true, Some("releases")) => String::new(),
                    _ => fallback(success),
                });
            let choices: Vec<_> = value
                .choices
                .unwrap_or_default()
                .into_iter()
                .map(|wire::Object(choice)| choice)
                .collect();
            ensure!(
                choices.iter().all(|c| !c.id.trim().is_empty()),
                "The plugin returned a choice without an ID."
            );
            return Ok(Reply {
                success,
                message,
                stage: value.stage,
                choices,
            });
        }
        let text = if !ok && !errors.is_empty() {
            errors
        } else {
            last
        };
        Ok(Reply {
            success: ok,
            message: if text.is_empty() { fallback(ok) } else { text },
            ..Default::default()
        })
    }

    pub fn run(&self, r: &Request, stop: &Stop) -> Result<Reply> {
        stop.check()?;
        if self.interactive {
            ensure!(
                matches!(r.action, Some("search" | "releases" | "acquire")),
                "Choose releases before downloading."
            );
            if r.action == Some("acquire") {
                ensure!(
                    r.selected_releases.as_ref().is_some_and(
                        |ids| !ids.is_empty() && ids.iter().all(|x| !x.trim().is_empty())
                    ),
                    "Choose at least one release."
                );
            }
        }
        let data = serde_json::to_vec(r)?;
        let mut file = tempfile::Builder::new()
            .prefix("blackpearl-acquire-")
            .suffix(".json")
            .tempfile()?;
        file.write_all(&data)?;
        let file = file.into_temp_path();
        let folder = std::path::absolute(&self.dir)?;
        let path = folder.join(&self.command);
        let path = if path.is_file() {
            path
        } else {
            PathBuf::from(&self.command)
        };
        let mut command = if self.command.to_ascii_lowercase().ends_with(".ps1") {
            let mut ps = Command::new(if cfg!(windows) {
                "powershell.exe"
            } else {
                "pwsh"
            });
            ps.args(["-NoProfile", "-NonInteractive"]);
            #[cfg(windows)]
            ps.args(["-ExecutionPolicy", "Bypass"]);
            ps.arg("-File").arg(path);
            ps
        } else {
            Command::new(path)
        };
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        for arg in &self.arguments {
            command.arg(arg.replace("{request}", &file.to_string_lossy()));
        }
        for prefix in ["BLACKPEARL", "WATCHROOM"] {
            command
                .env(format!("{prefix}_REQUEST_FILE"), file.as_os_str())
                .env(format!("{prefix}_PLUGIN_DIR"), &folder);
        }
        let mut child = command
            .current_dir(&folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| anyhow::anyhow!("{} couldn't start. {e}", self.name))?;
        let out = output(child.stdout.take().unwrap(), 32 << 20);
        let err = output(child.stderr.take().unwrap(), 1 << 20);
        let mut input = child.stdin.take().unwrap();
        thread::spawn(move || {
            let _ = input.write_all(&data);
        });
        let started = Instant::now();
        let exit = loop {
            if stop.cancelled() || started.elapsed() >= Duration::from_secs(self.timeout) {
                terminate(&mut child);
                stop.check()?;
                bail!(
                    "{} didn't finish within {} seconds.",
                    self.name,
                    self.timeout
                )
            }
            match child.try_wait() {
                Ok(Some(status)) => break status.code().unwrap_or(-1),
                Ok(None) => thread::sleep(Duration::from_millis(40)),
                Err(e) => {
                    terminate(&mut child);
                    return Err(e.into());
                }
            }
        };
        let wait = Duration::from_secs(2);
        let last = out
            .recv_timeout(wait)
            .context("The plugin didn't finish writing its reply.")??;
        let errors = err
            .recv_timeout(wait)
            .unwrap_or_else(|_| Ok(String::new()))?;
        stop.check()?;
        self.response(exit, last, errors)
    }

    // One automatic jump is allowed. A manual search always exposes the
    // provider's list, so an incorrect automatic pick can be changed.
    pub fn browse(
        &self,
        r: &mut Request,
        automatic: bool,
        existing: &[String],
        stop: &Stop,
    ) -> Result<Reply> {
        ensure!(
            matches!(r.action, Some("search" | "releases")) && self.interactive,
            "This plugin doesn't list releases."
        );
        let mut reply = self.run(r, stop)?;
        if automatic
            && reply.success
            && reply.stage.as_deref() == Some("shows")
            && let Some(title) = rank::best_title(
                &reply.choices,
                r,
                r.options
                    .as_ref()
                    .and_then(|o| o.query.as_deref())
                    .unwrap_or_default(),
            )
        {
            let options = r.options.get_or_insert_default();
            options.query = Some(title.title.clone());
            options.source_url = Some(title.id.clone());
            r.action = Some("releases");
            reply = self.run(r, stop)?;
        }
        if reply.success && reply.stage.as_deref() == Some("releases") {
            rank::rank(
                &mut reply.choices,
                r.options
                    .as_ref()
                    .and_then(|o| o.query.as_deref())
                    .unwrap_or_default(),
                existing,
            );
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_protocol_replies_preserve_choices_and_failures() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("test");
        fs::create_dir(&dir)?;
        fs::write(
            dir.join("plugin.json"),
            br#"{"command":"test","contentTypes":["movie"]}"#,
        )?;
        let plugin = discover_in(root.path()).remove(0);
        let parse = |reply: &str| plugin.response(0, reply.to_owned(), String::new());

        let reply = parse(
            r#"{"STatus":"ok","Stage":"releases","CHOICES":[
            {"Id":"XyZ","Title":"HD","Resolution":"1080","SuggestedFilter":"HeVC","Matches":true},
            {"Id":"ABC","Title":"SD","Resolution":480}
        ]}"#,
        )?;
        assert!(reply.success);
        assert_eq!(reply.stage.as_deref(), Some("releases"));
        let choice = &reply.choices[0];
        assert_eq!(choice.id, "XyZ");
        assert_eq!(choice.resolution, Some(1080));
        assert_eq!(choice.suggested_filter.as_deref(), Some("HeVC"));
        assert!(choice.matches);
        assert_eq!(reply.choices[1].resolution, Some(480));

        let failed = parse(r#"{"success":true,"SuCcEsS":false,"Message":"No room"}"#)?;
        assert!(!failed.success);
        assert_eq!(failed.message, "No room");
        assert!(!parse(r#"{"Status":"failed"}"#)?.success);
        assert!(parse(r#"{"Success":false,"Choices":"invalid"}"#).is_err());
        assert!(parse("Download queued")?.success);
        Ok(())
    }
}
