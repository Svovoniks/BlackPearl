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

pub(super) fn shortcut(exe: &Path, args: &str, title: &str) -> Result<Vec<u8>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("episodes.lnk");
    // Run in a private STA so an existing GPUI worker's COM mode is unchanged.
    std::thread::scope(|scope| {
        scope
            .spawn(|| -> Result<()> {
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
                    let target = HSTRING::from(exe.as_os_str());
                    link.SetPath(&target)?;
                    link.SetArguments(&HSTRING::from(args))?;
                    link.SetDescription(&HSTRING::from(
                        title.chars().take(125).collect::<String>(),
                    ))?;
                    let icon = exe.with_file_name("Assets").join("NewEpisodes.ico");
                    let icon = if icon.is_file() {
                        HSTRING::from(icon.as_os_str())
                    } else {
                        target
                    };
                    link.SetIconLocation(&icon, 0)?;
                    link.cast::<IPersistFile>()?
                        .Save(&HSTRING::from(path.as_os_str()), true)?;
                }
                Ok(())
            })
            .join()
            .map_err(|_| anyhow::anyhow!("Creating the desktop shortcut failed."))
    })??;
    Ok(fs::read(path)?)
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
