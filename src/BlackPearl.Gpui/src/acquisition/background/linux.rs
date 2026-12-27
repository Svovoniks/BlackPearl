use super::*;
use std::{
    io::Read,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};

const NAME: &str = if cfg!(feature = "stable-desktop") {
    "blackpearl-episodes"
} else {
    "blackpearl-gpui-episodes"
};
pub(super) const EXT: &str = "desktop";
const HEADER: &str = "# Managed by BlackPearl GPUI episode following\n";

pub(super) fn desktop() -> Result<PathBuf> {
    let configured = Command::new("xdg-user-dir")
        .arg("DESKTOP")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| p.is_absolute());
    let home = PathBuf::from(env::var_os("HOME").context("No home directory.")?);
    let path = configured.unwrap_or_else(|| home.join("Desktop"));
    ensure!(
        path != home && path.is_dir(),
        "No desktop folder is configured."
    );
    Ok(path)
}

fn quote(path: &Path, unit: bool) -> Result<String> {
    let s = path
        .to_str()
        .context("The executable path must be Unicode.")?;
    ensure!(
        path.is_absolute() && !s.chars().any(char::is_control),
        "Invalid executable path."
    );
    let mut s = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    if unit {
        s = s.replace('$', "$$");
    } else {
        s = s
            .replace('$', "\\$")
            .replace('`', "\\`")
            .replace('\\', "\\\\");
    }
    Ok(format!("\"{s}\""))
}

pub(super) fn shortcut(exe: &Path, args: &str, title: &str) -> Result<Vec<u8>> {
    let name = title
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect::<String>()
        .replace('\\', "\\\\");
    Ok(format!("[Desktop Entry]\nType=Application\nName={name}\nExec={} {args}\nIcon=folder-download\nTerminal=false\n",quote(exe,false)?).into_bytes())
}

pub(super) fn prepare(f: &tempfile::NamedTempFile) -> Result<()> {
    Ok(f.as_file()
        .set_permissions(fs::Permissions::from_mode(0o700))?)
}

fn units(exe: &Path) -> Result<[String; 2]> {
    let service = format!(
        "{HEADER}[Unit]\nDescription=Check followed BlackPearl episodes\n[Service]\nType=exec\nExitType=cgroup\nEnvironment=BLACKPEARL_EPISODE_JOB=1\nExecStart={} --check-episodes\nRuntimeMaxSec=55min\n",
        quote(exe, true)?
    );
    let timer = format!(
        "{HEADER}[Unit]\nDescription=Check for new BlackPearl episodes hourly\n[Timer]\nOnStartupSec=2min\nOnCalendar=hourly\nPersistent=true\n[Install]\nWantedBy=timers.target\n"
    );
    Ok([service, timer])
}

fn control(args: &[&str]) -> Result<()> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "Couldn't set up the hourly episode check. {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

pub(super) fn schedule(enable: bool, exe: &Path) -> Result<()> {
    let dir = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .context("No configuration folder.")?
        .join("systemd/user");
    let timer = format!("{NAME}.timer");
    let files = [dir.join(format!("{NAME}.service")), dir.join(&timer)];
    for file in &files {
        if file.try_exists()? {
            ensure!(
                file.symlink_metadata()?.is_file() && fs::read_to_string(file)?.starts_with(HEADER),
                "A different task already uses this file name."
            );
        }
    }
    if enable {
        fs::create_dir_all(&dir)?;
        for (path, text) in files.iter().zip(units(exe)?) {
            if fs::read_to_string(path).ok().as_deref() != Some(&text) {
                let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
                tmp.write_all(text.as_bytes())?;
                tmp.persist(path)?;
            }
        }
        control(&["daemon-reload"])?;
        control(&["enable", "--now", &timer])?;
    } else {
        if files[1].exists() {
            control(&["disable", "--now", &timer])?;
        }
        for file in files {
            if file.try_exists()? {
                fs::remove_file(file)?;
            }
        }
        control(&["daemon-reload"])?;
    }
    Ok(())
}

pub(super) fn show(notice: &Notice) -> Result<()> {
    // Keep listening for actions after the app or the hourly checker exits.
    // A ready prompt is reconstructed from its token. Reports pass only text
    // over stdin, without granting approval or skip actions.
    let mut cmd = Command::new(env::current_exe()?);
    if let Some(token) = &notice.token {
        cmd.arg(format!("--episode-notice={token}"))
            .stdin(Stdio::null());
    } else {
        cmd.arg("--episode-report").stdin(Stdio::piped());
    }
    let mut listener = cmd.stdout(Stdio::null()).spawn()?;
    let input = listener.stdin.take();
    std::thread::spawn(move || {
        let _ = listener.wait();
    });
    if let Some(pipe) = input {
        serde_json::to_writer(pipe, &(&notice.heading, &notice.body, &notice.footer))?;
    }
    Ok(())
}

fn notify(notice: &Notice) -> Command {
    let mut cmd = Command::new("notify-send");
    // Keep the actions available through even the longest (15-minute) timer.
    cmd.args(["--app-name=BlackPearl", "--expire-time=960000"]);
    if notice.token.is_some() {
        cmd.args([
            if notice.countdown {
                "--action=approve=Download now"
            } else {
                "--action=approve=Download"
            },
            "--action=open=Review",
            "--action=skip=Skip",
        ]);
    } else {
        cmd.arg("--action=open=Open Downloads");
    }
    cmd.arg("--")
        .arg(&notice.heading)
        .arg(quick_xml::escape::escape(format!("{}\n{}", notice.body, notice.footer)).as_ref());
    cmd
}

fn report_from(reader: impl Read) -> Result<Notice> {
    let (heading, body, footer) = serde_json::from_reader(reader.take(8192))?;
    Ok(Notice {
        heading,
        body,
        footer,
        token: None,
        countdown: false,
    })
}

fn action_link(token: Option<&str>, verb: &str) -> Option<String> {
    match (token, verb) {
        (None, "open") => Some(format!("{SCHEME}:open")),
        (Some(token), "approve" | "skip" | "open") => {
            Some(format!("{SCHEME}:{verb}?token={token}"))
        }
        _ => None,
    }
}

pub(super) fn listen(engine: &Engine, token: Option<&str>) -> Result<()> {
    let mut current = Vec::new();
    let notice = if let Some(token) = token {
        current = pending(&engine.lib)?;
        current.retain(|p| p.id.token.as_deref() == Some(token));
        let ids = current.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        let Some(notice) = ready(&current, &ids) else {
            return Ok(());
        };
        notice
    } else {
        report_from(std::io::stdin().lock())?
    };
    let mut child = notify(&notice).stdout(Stdio::piped()).spawn()?;
    let end = Instant::now() + Duration::from_secs(965);
    loop {
        if child.try_wait()?.is_some() {
            let out = child.wait_with_output()?;
            let verb = String::from_utf8_lossy(&out.stdout);
            let verb = verb.trim();
            if let Some(link) = action_link(token, verb) {
                let exe = env::current_exe()?;
                // A window opened from the timer must outlive the one-hour
                // job. The user manager gives it a separate application unit.
                let status = if verb == "open" && env::var_os("BLACKPEARL_EPISODE_JOB").is_some() {
                    Command::new("systemd-run")
                        .args(["--user", "--collect", "--quiet", "--"])
                        .arg(exe)
                        .arg(link)
                        .status()?
                } else {
                    Command::new(exe).arg(link).status()?
                };
                ensure!(status.success(), "Could not open the episode action.");
            }
            break;
        }
        if Instant::now() >= end
            || !follow::settings(&engine.lib)?.enabled
            || (token.is_some()
                && !pending(&engine.lib)?.iter().any(|p| {
                    current
                        .iter()
                        .any(|c| c.id == p.id && c.start_at == p.start_at)
                }))
        {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    Ok(())
}

pub(super) fn remove(_token: &str) {
    // The per-notice listener exits as soon as the pending set changes.
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reports_only_open_downloads_and_never_approve_episodes() -> Result<()> {
        let data = serde_json::to_vec(&("Download started", "A & B <HD>", "Look in Downloads."))?;
        let n = report_from(&data[..])?;
        let cmd = notify(&n);
        let args = cmd
            .get_args()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>();
        assert!(args.iter().any(|a| a == "--action=open=Open Downloads"));
        assert!(
            !args
                .iter()
                .any(|a| a.contains("approve") || a.contains("skip"))
        );
        assert_eq!(
            args.last().unwrap(),
            "A &amp; B &lt;HD&gt;\nLook in Downloads."
        );
        assert_eq!(
            parse(&action_link(None, "open").unwrap()),
            Some(Invocation::Review(None))
        );
        assert_eq!(action_link(None, "approve"), None);
        assert_eq!(action_link(None, "skip"), None);
        let token = "1234567890abcdefabcdef0123456789";
        assert_eq!(
            parse(&action_link(Some(token), "approve").unwrap()),
            Some(Invocation::Approve(token.into()))
        );
        Ok(())
    }

    #[test]
    fn schedule_registers_and_removes_only_its_own_units() -> Result<()> {
        // Use a separate process to avoid changing HOME or PATH in concurrent tests.
        const TEST: &str = "BLACKPEARL_TEST_TIMER";
        if let Some(dir) = env::var_os(TEST) {
            let root = PathBuf::from(dir);
            ensure!(
                root.join("mock").is_file()
                    && env::var_os("PATH").as_ref() == Some(&root.as_os_str().to_os_string()),
                "Need an isolated timer fixture."
            );
            let dir = root.join("systemd/user");
            let exe = root.join("example/blackpearl");
            schedule(true, &exe)?;
            let timer = dir.join(format!("{NAME}.timer"));
            let unit = dir.join(format!("{NAME}.service"));
            let [service, timing] = units(&exe)?;
            assert_eq!(fs::read_to_string(&unit)?, service);
            assert_eq!(fs::read_to_string(&timer)?, timing);
            schedule(false, &exe)?;
            assert!(!timer.exists() && !unit.exists());
            let calls = fs::read_to_string(root.join("calls"))?;
            assert!(calls.contains(&format!("--user enable --now {NAME}.timer")));
            assert!(calls.contains(&format!("--user disable --now {NAME}.timer")));
            fs::write(&timer, "foreign file")?;
            assert!(schedule(true, &exe).is_err());
            assert!(schedule(false, &exe).is_err());
            assert_eq!(fs::read_to_string(&timer)?, "foreign file");
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mock = root.join("systemctl");
        fs::write(root.join("mock"), "")?;
        fs::write(&mock, "#!/bin/sh\necho \"$*\" >> \"$HOME/calls\"\n")?;
        fs::set_permissions(&mock, fs::Permissions::from_mode(0o700))?;
        let out=Command::new(env::current_exe()?).args(["--exact","acquisition::background::linux::tests::schedule_registers_and_removes_only_its_own_units"]).env(TEST,root)
            .env("HOME",root).env("XDG_CONFIG_HOME",root).env("PATH",root).output()?;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(root.join("calls").is_file());
        Ok(())
    }
    #[test]
    fn schedule_is_per_user_and_runs_the_unpacked_binary_without_a_shell() -> Result<()> {
        let exe = Path::new("/opt/Test 5%/$USER/blackpearl");
        let [service, timer] = units(exe)?;
        assert!(service.contains("ExecStart=\"/opt/Test 5%%/$$USER/blackpearl\" --check-episodes"));
        assert!(timer.contains("OnCalendar=hourly"));
        assert!(units(Path::new("/bad\nExecStart=cmd")).is_err());
        let bytes = shortcut(exe, &format!("{SCHEME}:open"), "Episode\nExec=no")?;
        let file = String::from_utf8(bytes)?;
        assert_eq!(file.lines().filter(|l| l.starts_with("Exec=")).count(), 1);
        Ok(())
    }
}
