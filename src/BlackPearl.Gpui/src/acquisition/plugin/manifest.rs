//! Validate once for the plugin manager, picker, phone and automatic checks.
//! A bad or duplicate manifest only hides that provider, never its siblings.
use super::wire;
use anyhow::{Result, anyhow, ensure};
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
struct Manifest {
    id: Option<String>,
    name: Option<String>,
    description: Option<String>,
    #[serde(rename = "contenttypes")]
    content_types: Vec<String>,
    command: String,
    arguments: Option<Vec<String>>,
    #[serde(default, rename = "timeoutseconds", deserialize_with = "wire::integer")]
    timeout_seconds: Option<i32>,
    #[serde(default)]
    interactive: bool,
    #[serde(rename = "settingsschema")]
    settings_schema: Option<String>,
    group: Option<String>,
    requires: Option<Vec<String>>,
}

fn normalized_type(kind: &str) -> Option<&'static str> {
    match kind.trim().to_ascii_lowercase().as_str() {
        "anime" => Some("anime"),
        "show" | "shows" | "tv" | "series" => Some("show"),
        "movie" | "movies" | "film" | "films" => Some("movie"),
        _ => None,
    }
}

pub(crate) fn part(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && !name.ends_with('.')
        && !name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|', '\0'])
        && !name.starts_with('.')
        && name.chars().all(|c| !c.is_control())
}
pub(crate) fn clean_child(root: &Path, name: &str) -> Result<PathBuf> {
    ensure!(part(name), "Invalid plugin file name.");
    let path = root.join(name);
    super::check_unlinked(&path)?;
    Ok(path)
}
pub(crate) fn target(root: &Path, folder: &str, path: &str) -> Result<PathBuf> {
    path.split('/')
        .try_fold(clean_child(root, folder)?, |dir, p| clean_child(&dir, p))
}
#[derive(Clone)]
pub(crate) struct Descriptor {
    pub folder: String,
    pub id: String,
    pub name: String,
    pub description: String,
    pub group: String,
    pub requires: BTreeSet<String>,
    pub schema: Option<String>,
    pub(super) types: Vec<&'static str>,
    pub(super) command: String,
    pub(super) arguments: Vec<String>,
    pub(super) interactive: bool,
    pub(super) timeout: u64,
}

impl Descriptor {
    pub(crate) fn type_names(&self) -> String {
        self.types
            .iter()
            .map(|kind| match *kind {
                "anime" => "Anime",
                "show" => "Shows",
                _ => "Movies",
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }
    pub(crate) fn schema_file(&self, root: &Path) -> Result<Option<PathBuf>> {
        let Some(file) = &self.schema else {
            return Ok(None);
        };
        let file = relative_reference(file);
        ensure!(
            !file.is_empty() && !file.ends_with('/'),
            "Invalid settings schema path."
        );
        let (folder, relative) = file
            .strip_prefix("../")
            .and_then(|p| p.split_once('/'))
            .unwrap_or((&self.folder, &file));
        Ok(Some(target(root, folder, relative)?))
    }
}

// Schema references may include current-directory components. Keep the
// single supported ../sibling form and pass every real component through
// target(), including checks for links. Archive paths stay strict.
fn relative_reference(path: &str) -> String {
    let mut parts = path.split(['/', '\\']).peekable();
    let mut kept = Vec::new();
    while let Some(part) = parts.next() {
        if part != "." || parts.peek().is_none() {
            kept.push(part);
        }
    }
    kept.join("/")
}

pub(crate) fn manifest(folder: &str, bytes: &[u8]) -> Result<Descriptor> {
    let wire::Object(m): wire::Object<Manifest> =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))?;
    let command = m.command.trim().to_owned();
    ensure!(!command.is_empty(), "No plugin command.");
    let mut types = Vec::new();
    for kind in m.content_types {
        let value =
            normalized_type(&kind).ok_or_else(|| anyhow!("Unknown plugin content type."))?;
        if !types.contains(&value) {
            types.push(value);
        }
    }
    ensure!(!types.is_empty(), "No content types.");
    let cleaned = |s: Option<String>| s.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let schema = cleaned(m.settings_schema);
    let arguments = m.arguments.unwrap_or_default();
    let mut requires = BTreeSet::new();
    for name in m.requires.unwrap_or_default() {
        let name = name.trim();
        ensure!(part(name), "Invalid support folder.");
        requires.insert(name.to_owned());
    }
    for path in std::iter::once(&command).chain(&arguments).chain(&schema) {
        let path = relative_reference(path.trim());
        if let Some((support, _)) = path.strip_prefix("../").and_then(|p| p.split_once('/')) {
            ensure!(part(support), "Invalid support folder.");
            requires.insert(support.to_owned());
        }
    }
    requires.remove(folder);
    Ok(Descriptor {
        folder: folder.into(),
        id: cleaned(m.id).unwrap_or_else(|| folder.into()),
        name: cleaned(m.name).unwrap_or_else(|| folder.into()),
        description: cleaned(m.description).unwrap_or_default(),
        group: cleaned(m.group).unwrap_or_default(),
        types,
        command,
        arguments,
        requires,
        schema,
        interactive: m.interactive,
        timeout: m.timeout_seconds.unwrap_or(120).clamp(5, 3600) as u64,
    })
}

pub(crate) fn discover(root: &Path) -> Result<(Vec<Descriptor>, Vec<String>)> {
    let (mut plugins, mut warnings) = (Vec::new(), Vec::new());
    if !root.try_exists()? {
        return Ok((plugins, warnings));
    }
    let mut folders = Vec::new();
    for entry in fs::read_dir(root)? {
        match entry.and_then(|entry| Ok((entry.file_name(), entry.file_type()?))) {
            Ok((folder, kind)) if kind.is_dir() || kind.is_symlink() => {
                match folder.into_string() {
                    Ok(name) => folders.push(name),
                    Err(_) => warnings.push("Invalid plugin directory name.".into()),
                }
            }
            Ok(_) => (),
            Err(e) => warnings.push(format!("Couldn't read a plugin directory. {e}")),
        }
    }
    folders.sort_by_cached_key(|f| (f.to_lowercase(), f.clone()));
    let mut ids = BTreeSet::new();
    for folder in folders {
        let load = || -> Result<Option<Descriptor>> {
            let file = target(root, &folder, "plugin.json")?;
            if !file.try_exists()? {
                return Ok(None);
            }
            manifest(&folder, &fs::read(file)?).map(Some)
        };
        match load() {
            Ok(None) => (),
            Ok(Some(row)) if ids.insert(row.id.to_lowercase()) => plugins.push(row),
            Ok(Some(_)) => warnings.push(format!("{folder} · duplicate plugin ID.")),
            Err(e) => warnings.push(format!("{folder} · {e}")),
        }
    }
    Ok((plugins, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_manifest_and_schema_are_shared_by_both_editors() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("provider");
        fs::create_dir(&dir)?;
        let file = dir.join("settings.schema.json");
        fs::write(&file, "[]")?;
        for schema in ["./settings.schema.json", r".\.\settings.schema.json"] {
            fs::write(
                dir.join("plugin.json"),
                serde_json::to_vec(&serde_json::json!({
                    "ID": "MyProvider", "Command":"go", "ContentTypes":["tv"],
                    "timeoutSeconds":"15", "SettingsSchema":schema
                }))?,
            )?;
            let (rows, warnings) = discover(root.path())?;
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(rows[0].schema_file(root.path())?.as_ref(), Some(&file));
            let picker = super::super::discover_in(root.path());
            assert_eq!(picker[0].schema.as_ref(), Some(&file));
            assert_eq!(picker[0].id, "MyProvider");
            assert_eq!(picker[0].timeout, 15);
        }
        Ok(())
    }

    #[test]
    fn schema_paths_stay_inside_checked_plugin_and_support_folders() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut row = manifest("demo", br#"{"contentTypes":["show"],"command":"x","settingsSchema":"../runtime/./schema.json"}"#)?;
        assert_eq!(
            row.schema_file(root.path())?,
            Some(root.path().join("runtime/schema.json"))
        );
        for bad in [
            "../../other/secret",
            "./../../other/secret",
            "/absolute/path",
            r"C:\secret",
            "dir/../secret",
            "./",
            "nested/.",
        ] {
            row.schema = Some(bad.into());
            assert!(row.schema_file(root.path()).is_err(), "{bad}");
        }
        #[cfg(unix)]
        {
            fs::create_dir(root.path().join("demo"))?;
            std::os::unix::fs::symlink("..", root.path().join("demo/out"))?;
            row.schema = Some("./out/./schema.json".into());
            assert!(row.schema_file(root.path()).is_err());
        }
        Ok(())
    }

    #[test]
    fn settings_and_acquisition_choose_the_same_valid_providers() -> Result<()> {
        let root = tempfile::tempdir()?;
        let install = |name: &str, bytes: &[u8]| -> Result<()> {
            let dir = root.path().join(name);
            fs::create_dir(&dir)?;
            fs::write(dir.join("plugin.json"), bytes)?;
            Ok(())
        };
        install(
            "test2",
            br#"{"id":"SHARED","contentTypes":["tv"],"command":"other"}"#,
        )?;
        install(
            "bad",
            br#"{"contentTypes":["movie"],"command":"missing","arguments":"wrong"}"#,
        )?;
        install(
            "test",
            br#"{"id":"shared","contentTypes":["show"],"command":"test"}"#,
        )?;
        #[cfg(unix)]
        {
            fs::create_dir(root.path().join("link"))?;
            std::os::unix::fs::symlink(
                "../test/plugin.json",
                root.path().join("link/plugin.json"),
            )?;
        }
        let (settings, warnings) = discover(root.path())?;
        let picker = super::super::discover_in(root.path());
        assert_eq!(settings.len(), 1);
        assert_eq!(picker.len(), 1);
        assert_eq!(settings[0].folder, "test");
        assert_eq!(picker[0].dir, root.path().join("test"));
        assert!(warnings.iter().any(|w| w.starts_with("test2 · duplicate")));
        assert!(warnings.iter().any(|w| w.starts_with("bad ·")));
        #[cfg(unix)]
        assert!(warnings.iter().any(|w| w.starts_with("link ·")));
        Ok(())
    }
}
