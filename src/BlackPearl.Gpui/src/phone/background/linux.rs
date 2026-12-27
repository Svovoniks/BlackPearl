//! StatusNotifierItem and XDG sign-in entry.
const AUTOSTART: &str = if cfg!(feature = "stable-desktop") {
    "blackpearl-phone.desktop"
} else {
    "blackpearl-gpui-phone.desktop"
};
use super::{Action, Path, Result, env, fs, ui};
use std::collections::HashMap;
use zbus::{
    blocking::{Connection, connection::Builder},
    zvariant::{ObjectPath, Value},
};

pub(super) fn register(exe: &Path, wanted: bool) -> Result<()> {
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|p| std::path::PathBuf::from(p).join(".config")))
        .ok_or_else(|| anyhow::anyhow!("No configuration directory"))?;
    write_entry(&config.join("autostart"), exe, wanted)
}
fn write_entry(dir: &Path, exe: &Path, wanted: bool) -> Result<()> {
    use std::io::Write;
    let entry = dir.join(AUTOSTART);
    if wanted {
        let s = exe
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Invalid application path"))?;
        anyhow::ensure!(
            exe.is_absolute() && !s.chars().any(char::is_control),
            "Invalid application path"
        );
        let escaped = s
            .replace('\\', r"\\\\")
            .replace('"', r#"\\""#)
            .replace('\u{60}', "\\\\\u{60}")
            .replace('$', r"\\$")
            .replace('%', "%%");
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        writeln!(
            file,
            "[Desktop Entry]\nType=Application\nName=BlackPearl phone access\nExec=\"{escaped}\" --phone-host --signed-in\nTerminal=false\nX-GNOME-Autostart-enabled=true"
        )?;
        file.persist(entry)?;
    } else if entry.is_file() {
        fs::remove_file(entry)?;
    }
    Ok(())
}

pub(super) struct Tray {
    connection: Connection,
    rx: ui::Receiver<Action>,
}
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
impl Tray {
    pub fn new(intro: bool) -> Result<Self> {
        let (tx, rx) = ui::channel();
        let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        let connection = Builder::session()?
            .name(name.clone())?
            .serve_at("/StatusNotifierItem", Item(tx.clone()))?
            .serve_at("/Menu", Menu(tx))?
            .build()?;
        connection.call_method(
            Some(WATCHER),
            "/StatusNotifierWatcher",
            Some(WATCHER),
            "RegisterStatusNotifierItem",
            &(name,),
        )?;
        if intro {
            let _=connection.call_method(Some("org.freedesktop.Notifications"),"/org/freedesktop/Notifications",Some("org.freedesktop.Notifications"),"Notify",
            &("BlackPearl",0u32,"","Your phone can still reach BlackPearl","Your phone can browse and watch this PC's library while BlackPearl is closed. Right-click the tray icon to turn this off.",Vec::<String>::new(),Props::new(),-1i32));
        }
        Ok(Self { connection, rx })
    }
    pub fn poll(&self, _: usize) -> Option<Action> {
        if self.connection.unique_name().is_none() {
            return Some(Action::Quit);
        }
        self.rx.try_recv().ok()
    }
}
struct Item(ui::Sender<Action>);
#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }
    #[zbus(property)]
    fn id(&self) -> &str {
        if cfg!(feature = "stable-desktop") {
            "BlackPearl"
        } else {
            "BlackPearl-GPUI"
        }
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "BlackPearl: your phone can reach this PC's library"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        let Ok(img) = image::load_from_memory(include_bytes!(
            "../../../../BlackPearl.Desktop/Assets/BlackPearl.png"
        )) else {
            return vec![];
        };
        [22, 32, 64]
            .into_iter()
            .map(|n| {
                let mut rgba = img
                    .resize_exact(n, n, image::imageops::FilterType::Lanczos3)
                    .into_rgba8()
                    .into_raw();
                for pixel in rgba.as_chunks_mut::<4>().0 {
                    pixel.rotate_right(1);
                }
                (n as i32, n as i32, rgba)
            })
            .collect()
    }
    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::try_from("/Menu").unwrap()
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }
    fn activate(&self, _x: i32, _y: i32) {
        let _ = self.0.send(Action::Open);
    }
}
type Props = HashMap<String, Value<'static>>;
type Layout = (i32, Props, Vec<Value<'static>>);
struct Menu(ui::Sender<Action>);
fn row(id: i32) -> Props {
    let mut props = Props::new();
    if id == 0 {
        props.insert("children-display".into(), "submenu".into());
    } else {
        let label = if id == 1 {
            "Open BlackPearl"
        } else {
            "Turn off while BlackPearl is closed"
        };
        props.insert("label".into(), label.into());
    }
    props
}
#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }
    fn get_layout(&self, parent: i32, _depth: i32, _keys: Vec<String>) -> (u32, Layout) {
        let nodes = if parent == 0 {
            [1, 2]
                .into_iter()
                .map(|id| Value::from((id, row(id), Vec::<Value>::new())))
                .collect()
        } else {
            vec![]
        };
        (1, (parent, row(parent), nodes))
    }
    fn get_group_properties(&self, ids: Vec<i32>, _keys: Vec<String>) -> Vec<(i32, Props)> {
        ids.into_iter().map(|id| (id, row(id))).collect()
    }
    fn about_to_show(&self, _id: i32) -> bool {
        false
    }
    fn event(&self, id: i32, event: &str, _data: Value<'_>, _time: u32) {
        if event == "clicked" && matches!(id, 1 | 2) {
            let _ = self.0.send(if id == 1 {
                Action::Open
            } else {
                Action::Disable
            });
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolated_registration() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let exe = Path::new("/tmp/A 10% $demo/BlackPearl");
        let target = scratch.path().join(AUTOSTART);
        let unrelated = scratch.path().join("unrelated.desktop");
        fs::write(&unrelated, b"unchanged")?;
        write_entry(scratch.path(), exe, true)?;
        let text = fs::read_to_string(&target)?;
        assert!(text.contains("10%%"));
        assert!(text.contains("\" --phone-host --signed-in"));
        write_entry(scratch.path(), exe, false)?;
        assert!(!target.exists() && unrelated.exists());
        Ok(())
    }
}
