use super::*;
use ::windows::{
    Data::Xml::Dom::XmlDocument,
    UI::Notifications::{ToastNotification, ToastNotificationManager},
    Win32::{
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemFree, CoUninitialize, IPersistFile,
        },
        UI::Shell::{
            FOLDERID_Desktop, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink,
        },
    },
    core::{HSTRING, Interface},
};
use std::os::windows::process::CommandExt;

const APP: &str = if cfg!(feature = "stable-desktop") {
    "Svovoniks.BlackPearl.Downloads"
} else {
    "Svovoniks.BlackPearl.GpuiPreview.Downloads"
};
const TASK: &str = if cfg!(feature = "stable-desktop") {
    "BlackPearl episode check"
} else {
    "BlackPearl GPUI episode check"
};
pub(super) const EXT: &str = "lnk";

pub(super) fn desktop() -> Result<PathBuf> {
    // SHGetKnownFolderPath follows the user's desktop redirection, including OneDrive.
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None)?;
        let result = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        Ok(result?.into())
    }
}

// Use a private STA so an existing GPUI worker's COM mode is unchanged.
fn shell_link<T: Send>(work: impl FnOnce(&IShellLinkW) -> Result<T> + Send) -> Result<T> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                struct Apartment;
                impl Drop for Apartment {
                    fn drop(&mut self) {
                        unsafe { CoUninitialize() }
                    }
                }
                unsafe {
                    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
                    let _guard = Apartment;
                    let link: IShellLinkW =
                        CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                    work(&link)
                }
            })
            .join()
            .map_err(|_| anyhow::anyhow!("Accessing the desktop shortcut failed."))?
    })
}

pub(super) fn shortcut(exe: &Path, args: &str, title: &str) -> Result<Vec<u8>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("episodes.lnk");
    shell_link(|link| unsafe {
        let target = HSTRING::from(exe.as_os_str());
        link.SetPath(&target)?;
        link.SetArguments(&HSTRING::from(args))?;
        link.SetDescription(&HSTRING::from(title.chars().take(125).collect::<String>()))?;
        let icon = exe.with_file_name("Assets").join("NewEpisodes.ico");
        let icon = if icon.is_file() {
            HSTRING::from(icon.as_os_str())
        } else {
            target
        };
        link.SetIconLocation(&icon, 0)?;
        link.cast::<IPersistFile>()?
            .Save(&HSTRING::from(path.as_os_str()), true)?;
        Ok(())
    })?;
    Ok(fs::read(path)?)
}

#[cfg(feature = "stable-desktop")]
pub(super) fn wpf_link(path: &Path, exe: &Path, args: &str) -> Result<bool> {
    use ::windows::Win32::{System::Com::STGM_READ, UI::Shell::SLGP_RAWPATH};
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};

    fn text(buf: &[u16]) -> OsString {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        OsString::from_wide(&buf[..len])
    }

    // Inspect the saved fields only. Never resolve, execute or save a file
    // found on the desktop, even if its name matches DesktopIcon.Name.
    shell_link(|link| unsafe {
        if link
            .cast::<IPersistFile>()?
            .Load(&HSTRING::from(path.as_os_str()), STGM_READ)
            .is_err()
        {
            return Ok(false);
        }
        let mut buf = vec![0; 32768];
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)?;
        if !text(&buf).eq_ignore_ascii_case(exe.as_os_str()) {
            return Ok(false);
        }
        link.GetArguments(&mut buf)?;
        if text(&buf) != args {
            return Ok(false);
        }
        link.GetWorkingDirectory(&mut buf)?;
        if !exe
            .parent()
            .is_some_and(|dir| text(&buf).eq_ignore_ascii_case(dir.as_os_str()))
        {
            return Ok(false);
        }
        link.GetDescription(&mut buf)?;
        if !buf.starts_with(&"Download ".encode_utf16().collect::<Vec<_>>())
            || link.GetHotkey()? != 0
        {
            return Ok(false);
        }
        let mut index = 0;
        link.GetIconLocation(&mut buf, &mut index)?;
        let icon = text(&buf);
        let badge = exe.with_file_name("Assets").join("NewEpisodes.ico");
        Ok(index == 0
            && (icon.eq_ignore_ascii_case(exe.as_os_str())
                || icon.eq_ignore_ascii_case(badge.as_os_str())))
    })
}

pub(super) fn prepare(_file: &tempfile::NamedTempFile) -> Result<()> {
    Ok(())
}

fn system(tool: &str, args: &[&str]) -> Result<()> {
    let path = PathBuf::from(env::var_os("SystemRoot").context("No Windows folder.")?)
        .join("System32")
        .join(tool);
    let output = std::process::Command::new(path)
        .args(args)
        .creation_flags(0x08000000)
        .output()?;
    ensure!(
        output.status.success(),
        "{} failed. {}",
        tool,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

pub(super) fn schedule(enable: bool, exe: &Path) -> Result<()> {
    let scheme = format!(r"HKCU\Software\Classes\{SCHEME}");
    let identity = format!(r"HKCU\Software\Classes\AppUserModelId\{APP}");
    if !enable {
        if system("schtasks.exe", &["/Query", "/TN", TASK]).is_ok() {
            system("schtasks.exe", &["/Delete", "/TN", TASK, "/F"])?;
        }
        for key in [identity, scheme] {
            if system("reg.exe", &["query", &key]).is_ok() {
                system("reg.exe", &["delete", &key, "/f"])?;
            }
        }
        return Ok(());
    }
    let exe = exe
        .to_str()
        .context("The executable path must be Unicode.")?;
    system(
        "reg.exe",
        &[
            "add",
            &identity,
            "/v",
            "DisplayName",
            "/d",
            "BlackPearl",
            "/f",
        ],
    )?;
    system(
        "reg.exe",
        &[
            "add",
            &scheme,
            "/ve",
            "/d",
            "URL:BlackPearl downloads",
            "/f",
        ],
    )?;
    system(
        "reg.exe",
        &["add", &scheme, "/v", "URL Protocol", "/d", "", "/f"],
    )?;
    system(
        "reg.exe",
        &[
            "add",
            &format!(r"{scheme}\shell\open\command"),
            "/ve",
            "/d",
            &format!(r#""{exe}" --episode-link "%1""#),
            "/f",
        ],
    )?;
    let domain = env::var("USERDOMAIN")?;
    let name = env::var("USERNAME")?;
    let user = format!("{domain}\\{name}");
    let start = (chrono::Local::now() + chrono::Duration::minutes(1))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    let xml = task_xml(exe, &user, &start);
    let dir = tempfile::tempdir()?;
    let task = dir.path().join("task.xml");
    let bytes = std::iter::once(0xfeff)
        .chain(xml.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    fs::write(&task, bytes)?;
    system(
        "schtasks.exe",
        &[
            "/Create",
            "/TN",
            TASK,
            "/XML",
            task.to_str().context("Invalid task path.")?,
            "/F",
        ],
    )
}

fn task_xml(exe: &str, user: &str, start: &str) -> String {
    let exe = quick_xml::escape::escape(exe);
    let user = quick_xml::escape::escape(user);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
<RegistrationInfo><Description>Checks followed shows in BlackPearl for new episodes.</Description></RegistrationInfo>
<Triggers>
<TimeTrigger><Repetition><Interval>PT1H</Interval><StopAtDurationEnd>false</StopAtDurationEnd></Repetition><StartBoundary>{start}</StartBoundary><Enabled>true</Enabled></TimeTrigger>
<LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId><Delay>PT2M</Delay></LogonTrigger>
</Triggers>
<Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
<Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><StartWhenAvailable>true</StartWhenAvailable><RunOnlyIfNetworkAvailable>true</RunOnlyIfNetworkAvailable><ExecutionTimeLimit>PT1H</ExecutionTimeLimit></Settings>
<Actions Context="Author"><Exec><Command>{exe}</Command><Arguments>--check-episodes</Arguments></Exec></Actions>
</Task>"#
    )
}

pub(super) fn show(notice: &Notice) -> Result<()> {
    let title = quick_xml::escape::escape(&notice.heading);
    let text = quick_xml::escape::escape(&notice.body);
    let footer = quick_xml::escape::escape(&notice.footer);
    let mut open = format!("{SCHEME}:open");
    let mut scenario = "";
    let buttons = if let Some(token) = &notice.token {
        open.push_str(&format!("?token={token}"));
        let download = if notice.countdown {
            "Download now"
        } else {
            scenario = " scenario=\"reminder\"";
            "Download"
        };
        format!(
            r#"<action content="{download}" activationType="protocol" arguments="{SCHEME}:approve?token={token}"/>
<action content="Review" activationType="protocol" arguments="{open}"/>
<action content="Skip" activationType="protocol" arguments="{SCHEME}:skip?token={token}"/>"#
        )
    } else {
        format!(
            r#"<action content="Open Downloads" activationType="protocol" arguments="{open}"/>"#
        )
    };
    let xml = XmlDocument::new()?;
    xml.LoadXml(&HSTRING::from(format!(r#"<toast launch="{open}" activationType="protocol"{scenario}><visual><binding template="ToastGeneric"><text>{title}</text><text>{text}</text><text placement="attribution">{footer}</text></binding></visual><actions>{buttons}</actions></toast>"#)))?;
    let toast = ToastNotification::CreateToastNotification(&xml)?;
    if let Some(token) = &notice.token {
        toast.SetTag(&HSTRING::from(token))?;
        toast.SetGroup(&HSTRING::from("follow"))?;
    }
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP))?.Show(&toast)?;
    Ok(())
}
pub(super) fn remove(token: &str) {
    if let Ok(history) = ToastNotificationManager::History() {
        let _ = history.RemoveGroupedTagWithId(
            &HSTRING::from(token),
            &HSTRING::from("follow"),
            &HSTRING::from(APP),
        );
    }
}

#[cfg(all(test, feature = "stable-desktop"))]
#[test]
fn installed_wpf_link_survives_the_first_sync_and_cleans_up_after_activation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let desktop = dir.path();
    let e = super::tests::fixture(&desktop.join("Legacy profile"))?;
    let path = desktop.join("2 new episodes - BlackPearl.lnk");
    let exe = env::current_exe()?;
    let token = uuid::Uuid::new_v4().simple().to_string();
    let args = format!(
        r#"--data-dir "{}" blackpearl-downloads:desktop?token={token}"#,
        e.lib.root.display()
    );
    shell_link(|link| unsafe {
        let target = HSTRING::from(exe.as_os_str());
        link.SetPath(&target)?;
        link.SetWorkingDirectory(&HSTRING::from(exe.parent().unwrap().as_os_str()))?;
        link.SetIconLocation(&target, 0)?;
        link.SetArguments(&HSTRING::from(args.as_str()))?;
        link.SetDescription(&HSTRING::from("Download A & B S02E03, A & B S02E04"))?;
        link.cast::<IPersistFile>()?
            .Save(&HSTRING::from(path.as_os_str()), true)?;
        Ok(())
    })?;
    assert!(!wpf_link(&path, &exe.with_file_name("Other.exe"), &args)?);
    assert!(!wpf_link(&path, &exe, &format!("{args} extra"))?);
    e.lib.set_setting(
        "follow-desktop",
        &serde_json::json!({
            "token":token,"path":path,
            "episodes":[
                {"show":"test","season":2,"episode":3},
                {"show":"test","season":2,"episode":4}
            ]
        })
        .to_string(),
    )?;
    let before = fingerprint(&path)?;
    let list = pending(&e.lib)?;
    wpf::State::read(&e.lib)?
        .unwrap()
        .migrate(&e.lib, &list, desktop, &exe, wpf_link)?;
    sync_shortcut(&e.lib, &list, desktop, &exe)?;
    assert_eq!(fingerprint(&path)?, before);
    e.activate(Invocation::Desktop(token))?;
    assert!(pending(&e.lib)?.is_empty());
    sync_shortcut(&e.lib, &[], desktop, &exe)?;
    assert!(!path.exists());
    Ok(())
}
