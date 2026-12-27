use super::*;
use crate::acquisition::plugin;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    io::{Cursor, Read, Write},
    sync::Arc,
};
use tempfile::NamedTempFile;

const ARCHIVE: &str = "https://codeload.github.com/Svovoniks/BlackPearlPlugins/zip/HEAD";
const MAX_BYTES: u64 = 64 << 20;
const MANIFEST: &str = "plugin.json";
const LOCAL: &str = "settings.json";
struct Asset {
    bytes: Vec<u8>,
    executable: bool,
}
type Bundle = BTreeMap<String, Asset>;

fn executable(metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o100 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

#[derive(Default)]
struct Catalog {
    bundles: BTreeMap<String, Bundle>,
    rows: Vec<Plugin>,
    warnings: Vec<String>,
}
#[derive(Clone)]
struct Plugin {
    folder: String,
    id: String,
    name: String,
    description: String,
    group: String,
    types: String,
    requires: BTreeSet<String>,
    schema: Option<String>,
}
#[derive(Default)]
pub(super) struct Plugins {
    installed: Vec<Plugin>,
    catalog: Option<Arc<Catalog>>,
    updates: BTreeSet<String>,
    busy: bool,
    status: String,
    available: Option<bool>,
    form: Option<Form>,
}
struct Form {
    name: String,
    path: PathBuf,
    fields: Vec<(Field, Entity<TextInput>)>,
}
#[derive(Deserialize)]
struct Field {
    key: String,
    label: String,
    #[serde(rename = "type", default)]
    kind: String,
    choices: Option<Vec<String>>,
    default: Option<Value>,
    help: Option<String>,
}
fn part(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && !name.ends_with('.')
        && !name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|', '\0'])
        && !name.starts_with('.')
        && name.chars().all(|c| !c.is_control())
}
fn clean_child(root: &Path, name: &str) -> Result<PathBuf> {
    ensure!(part(name), "Invalid plugin file name.");
    let path = root.join(name);
    plugin::check_unlinked(&path)?;
    Ok(path)
}
fn target(root: &Path, folder: &str, path: &str) -> Result<PathBuf> {
    path.split('/')
        .try_fold(clean_child(root, folder)?, |dir, p| clean_child(&dir, p))
}
fn install(path: &Path, file: &Asset) -> Result<()> {
    replace(path, &file.bytes, file.executable)
}
fn replace(path: &Path, content: &[u8], executable: bool) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| anyhow!("No plugin directory."))?;
    fs::create_dir_all(dir)?;
    let mut temp = NamedTempFile::new_in(dir)?;
    temp.write_all(content)?;
    // A native command or a script with a shebang must stay runnable on Linux.
    // Preserve only the owner execute bit, never archive ownership or special modes.
    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    temp.persist(path)?;
    Ok(())
}
fn manifest(folder: &str, bytes: &[u8]) -> Result<Plugin> {
    let value: Value =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))?;
    let get = |key: &str| value[key].as_str().map(str::trim).filter(|s| !s.is_empty());
    let strings = |key: &str| {
        value[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
    };
    let command = get("command").ok_or_else(|| anyhow!("No plugin command."))?;
    let mut types = Vec::new();
    for v in strings("contentTypes") {
        let kind = match v.trim().to_lowercase().as_str() {
            "anime" => "Anime",
            "show" | "shows" | "tv" | "series" => "Shows",
            "movie" | "movies" | "film" | "films" => "Movies",
            _ => anyhow::bail!("Unknown plugin content type."),
        };
        if !types.contains(&kind) {
            types.push(kind);
        }
    }
    ensure!(!types.is_empty(), "No content types.");
    let mut requires = BTreeSet::new();
    for name in strings("requires").map(str::trim) {
        ensure!(part(name), "Invalid support folder.");
        requires.insert(name.to_owned());
    }
    for path in [command]
        .into_iter()
        .chain(strings("arguments"))
        .chain(get("settingsSchema"))
    {
        let normalized = path.trim().replace('\\', "/");
        if let Some((name, _)) = normalized
            .strip_prefix("../")
            .and_then(|path| path.split_once('/'))
        {
            ensure!(part(name), "Invalid support folder.");
            requires.insert(name.to_owned());
        }
    }
    requires.remove(folder);
    Ok(Plugin {
        folder: folder.to_owned(),
        id: get("id").unwrap_or(folder).to_owned(),
        name: get("name").unwrap_or(folder).to_owned(),
        description: get("description").unwrap_or_default().into(),
        group: get("group").unwrap_or_default().into(),
        types: types.join(" · "),
        requires,
        schema: get("settingsSchema").map(str::to_owned),
    })
}
fn discover(root: &Path) -> Result<(Vec<Plugin>, Vec<String>)> {
    let mut plugins = Vec::new();
    let mut warnings = Vec::new();
    if !root.try_exists()? {
        return Ok((plugins, warnings));
    }
    let mut ids = BTreeSet::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let folder = entry.file_name().to_string_lossy().to_string();
        if !part(&folder) {
            continue;
        }
        let path = target(root, &folder, MANIFEST)?;
        if !path.is_file() {
            continue;
        }
        match fs::read(path)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| manifest(&folder, &bytes))
        {
            Ok(plugin) if ids.insert(plugin.id.to_lowercase()) => plugins.push(plugin),
            Ok(_) => warnings.push(format!("{folder} · duplicate plugin ID.")),
            Err(e) => warnings.push(format!("{folder} · {e}")),
        }
    }
    plugins.sort_by_key(|p| p.folder.to_lowercase());
    Ok((plugins, warnings))
}
impl Catalog {
    fn load() -> Result<Self> {
        let source = crate::profile::setting("PLUGIN_CATALOG").unwrap_or_else(|| ARCHIVE.into());
        Self::from_source(&source)
    }
    fn from_source(source: &OsStr) -> Result<Self> {
        let mut bundles = BTreeMap::<String, Bundle>::new();
        let (mut count, mut bytes) = (0, 0);
        let mut add = |name: &str, file: &mut dyn Read, executable: bool| -> Result<()> {
            let Some((folder, relative)) = name.split_once('/') else {
                return Ok(());
            };
            if !part(folder)
                || relative.eq_ignore_ascii_case(LOCAL)
                || !relative.split('/').all(part)
            {
                return Ok(());
            }
            count += 1;
            ensure!(count <= 5000, "The plugin catalog contains too many files.");
            let mut data = Vec::new();
            file.take(MAX_BYTES + 1 - bytes).read_to_end(&mut data)?;
            bytes += data.len() as u64;
            ensure!(bytes <= MAX_BYTES, "The plugin catalog is too large.");
            bundles.entry(folder.to_owned()).or_default().insert(
                relative.to_owned(),
                Asset {
                    bytes: data,
                    executable,
                },
            );
            Ok(())
        };
        let url = source.to_str().filter(|s| {
            s.split_once("://")
                .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"))
        });
        if url.is_none() && Path::new(source).is_dir() {
            let mut root = PathBuf::from(source);
            if root.join("plugins").is_dir() {
                root = root.join("plugins");
            }
            for entry in walkdir::WalkDir::new(&root).follow_root_links(false) {
                let entry = entry?;
                if entry.file_type().is_file() {
                    add(
                        &entry
                            .path()
                            .strip_prefix(&root)?
                            .to_string_lossy()
                            .replace('\\', "/"),
                        &mut fs::File::open(entry.path())?,
                        executable(&entry.metadata()?),
                    )?;
                }
            }
        } else {
            let input: Box<dyn Read> = if let Some(url) = url {
                Box::new(
                    reqwest::blocking::Client::builder()
                        .https_only(true)
                        .timeout(Duration::from_secs(60))
                        .user_agent(concat!("BlackPearl/", env!("BLACKPEARL_VERSION")))
                        .build()?
                        .get(url)
                        .send()?
                        .error_for_status()?,
                )
            } else {
                Box::new(fs::File::open(source)?)
            };
            let mut data = Vec::new();
            input.take(MAX_BYTES + 1).read_to_end(&mut data)?;
            ensure!(
                data.len() as u64 <= MAX_BYTES,
                "The plugin catalog is too large."
            );
            let mut zip = zip::ZipArchive::new(Cursor::new(data))?;
            for i in 0..zip.len() {
                let mut file = zip.by_index(i)?;
                if !file.is_file() || file.is_symlink() {
                    continue;
                }
                let path = file.name().replace('\\', "/");
                if let Some((_, rest)) = path.split_once('/')
                    && let Some(name) = rest.strip_prefix("plugins/")
                {
                    let executable =
                        cfg!(unix) && file.unix_mode().is_some_and(|mode| mode & 0o100 != 0);
                    add(name, &mut file, executable)?;
                }
            }
        }
        let mut result = Self {
            bundles,
            ..Default::default()
        };
        for (folder, files) in &result.bundles {
            if let Some(bytes) = files.get(MANIFEST) {
                match manifest(folder, &bytes.bytes) {
                    Ok(row)
                        if row
                            .requires
                            .iter()
                            .all(|dep| result.bundles.contains_key(dep)) =>
                    {
                        result.rows.push(row)
                    }
                    Ok(_) => result
                        .warnings
                        .push(format!("{folder} needs missing support files.")),
                    Err(e) => result.warnings.push(format!("{folder} · {e}")),
                }
            }
        }
        Ok(result)
    }
    fn files(
        &self,
        root: &Path,
        plugin: &Plugin,
        mut check: impl FnMut(&Path, &Asset) -> Result<()>,
    ) -> Result<()> {
        for folder in plugin.requires.iter().chain([&plugin.folder]) {
            let files = self
                .bundles
                .get(folder)
                .ok_or_else(|| anyhow!("Missing support folder."))?;
            for (path, contents) in files
                .iter()
                .filter(|(p, _)| p.as_str() != MANIFEST)
                .chain(files.get_key_value(MANIFEST))
            {
                check(&target(root, folder, path)?, contents)?;
            }
        }
        Ok(())
    }
    fn changed(&self, root: &Path, plugin: &Plugin) -> bool {
        self.files(root, plugin, |path, data| {
            let metadata = path.metadata()?;
            ensure!(
                metadata.len() == data.bytes.len() as u64
                    && executable(&metadata) == data.executable
                    && fs::read(path)? == data.bytes,
                "File changed."
            );
            Ok(())
        })
        .is_err()
    }
}
fn remove(root: &Path, plugin: &Plugin, catalog: Option<&Catalog>) -> Result<()> {
    let own = clean_child(root, &plugin.folder)?;
    ensure!(
        clean_child(&own, MANIFEST)?.is_file(),
        "This plugin is no longer installed."
    );
    fs::remove_dir_all(own)?;
    // Only remove support folders installed by the catalog and unused by any remaining plugin.
    let Some(catalog) = catalog else {
        return Ok(());
    };
    let Some(row) = catalog.rows.iter().find(|p| p.folder == plugin.folder) else {
        return Ok(());
    };
    let (left, warnings) = discover(root)?;
    if !warnings.is_empty() {
        return Ok(());
    }
    for folder in &row.requires {
        if left.iter().any(|p| {
            p.folder.eq_ignore_ascii_case(folder)
                || p.requires.iter().any(|s| s.eq_ignore_ascii_case(folder))
        }) {
            continue;
        }
        let path = clean_child(root, folder)?;
        if path.is_dir() && !path.join(MANIFEST).exists() {
            // Never recursively delete a shared folder containing user additions.
            if let Some(files) = catalog.bundles.get(folder) {
                for (name, data) in files {
                    let file = target(root, folder, name)?;
                    if fs::read(&file).is_ok_and(|bytes| bytes == data.bytes) {
                        fs::remove_file(file)?;
                    }
                }
                let _ = fs::remove_dir(path);
            }
        }
    }
    Ok(())
}
fn read_options(path: &Path) -> Result<Value> {
    if path.try_exists()? {
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    } else {
        Ok(json!({}))
    }
}
fn nested(value: &mut Value, key: &str, new: Value) -> Result<()> {
    let mut current = value;
    for part in key.split('.') {
        ensure!(!part.is_empty(), "Invalid setting key.");
        let object = current
            .as_object_mut()
            .ok_or_else(|| anyhow!("Expected an object for {key}."))?;
        current = object.entry(part).or_insert_with(|| json!({}));
    }
    *current = new;
    Ok(())
}
impl Form {
    fn open(root: &Path, p: &Plugin, theme: Theme, cx: &mut Context<Settings>) -> Result<Self> {
        let path = target(root, &p.folder, LOCAL)?;
        let options = read_options(&path)?;
        let schema = p.schema.as_deref().unwrap_or_default().replace('\\', "/");
        let file = if let Some((support, name)) =
            schema.strip_prefix("../").and_then(|s| s.split_once('/'))
        {
            target(root, support, name)?
        } else {
            target(root, &p.folder, &schema)?
        };
        let fields: Vec<Field> = serde_json::from_slice(&fs::read(file)?)?;
        ensure!(!fields.is_empty(), "The plugin defines no settings.");
        let fields = fields
            .into_iter()
            .map(|field| {
                let current = field
                    .key
                    .split('.')
                    .try_fold(&options, |v, k| v.get(k))
                    .or(field.default.as_ref());
                let text = current
                    .map(|v| {
                        v.as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| v.to_string())
                    })
                    .unwrap_or_default();
                let input = cx.new(|cx| {
                    let mut input = TextInput::new("", theme, cx);
                    input.set_masked(field.kind == "password", cx);
                    input.set_value(text, cx);
                    input
                });
                (field, input)
            })
            .collect();
        Ok(Self {
            name: p.name.clone(),
            path,
            fields,
        })
    }
    fn save(&self, cx: &App) -> Result<()> {
        let mut options = read_options(&self.path)?;
        for (field, text) in &self.fields {
            let text = text.read(cx).value();
            let value = match field.kind.as_str() {
                "number" => json!(
                    text.trim()
                        .parse::<i32>()
                        .map_err(|_| anyhow!("Enter a whole number for {}.", field.label))?
                ),
                "choice" => {
                    ensure!(
                        field
                            .choices
                            .as_ref()
                            .is_some_and(|list| list.iter().any(|v| v == text)),
                        "Choose a value for {}.",
                        field.label
                    );
                    json!(text)
                }
                "" | "text" | "password" => json!(text),
                _ => anyhow::bail!("Unknown field type for {}.", field.label),
            };
            nested(&mut options, &field.key, value)?;
        }
        replace(&self.path, &serde_json::to_vec_pretty(&options)?, false)
    }
}

enum Change {
    Refresh(bool),
    Install(Vec<Plugin>),
    Remove(Plugin),
}
impl Settings {
    fn plugins_root(&self) -> Result<PathBuf> {
        let root = self
            .root
            .as_ref()
            .ok_or_else(|| anyhow!("No data directory."))?;
        plugin::directory(root)
    }
    pub(super) fn load_plugins(&mut self, reload: bool, cx: &mut Context<Self>) {
        if let Err(e) = self.change_plugins(Change::Refresh(reload), cx) {
            self.message(e, cx);
        }
    }
    fn change_plugins(&mut self, change: Change, cx: &mut Context<Self>) -> Result<()> {
        if self.plugins.busy {
            return Ok(());
        }
        let root = self.plugins_root()?;
        let mut catalog = self.plugins.catalog.clone();
        if matches!(change, Change::Refresh(_)) && self.plugins.installed.is_empty() {
            let directory = root.clone();
            let local = cx
                .background_executor()
                .spawn(async move { discover(&directory) });
            cx.spawn(async move |view, cx| {
                if let Ok((installed, _)) = local.await {
                    let _ = view.update(cx, |s, cx| {
                        if s.plugins.busy {
                            s.plugins.available.get_or_insert(installed.is_empty());
                            s.plugins.installed = installed;
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }
        self.plugins.busy = true;
        self.plugins.status = match change {
            Change::Refresh(_) => "Checking BlackPearlPlugins…",
            Change::Install(_) => "Installing plugins…",
            Change::Remove(_) => "Removing plugin…",
        }
        .into();
        let operation = cx.background_executor().spawn(async move {
            let mut messages = Vec::new();
            match change {
                Change::Refresh(reload) if reload || catalog.is_none() => match Catalog::load() {
                    Ok(new) => catalog = Some(Arc::new(new)),
                    Err(e) => messages.push(format!("Couldn't check BlackPearlPlugins. {e}")),
                },
                Change::Refresh(_) => {}
                Change::Install(plugins) => {
                    let source = catalog
                        .as_ref()
                        .ok_or_else(|| anyhow!("No plugin catalog."))?;
                    for plugin in plugins {
                        if let Err(e) = source.files(&root, &plugin, install) {
                            messages.push(format!("Couldn't install {}. {e}", plugin.name));
                        } else {
                            messages.push(format!("Installed {}.", plugin.name));
                        }
                    }
                }
                Change::Remove(plugin) => remove(&root, &plugin, catalog.as_deref())?,
            }
            let (mut installed, warnings) = discover(&root)?;
            messages.extend(warnings);
            let mut updates = BTreeSet::new();
            if let Some(source) = &catalog {
                messages.extend(source.warnings.clone());
                for plugin in &mut installed {
                    if let Some(published) = source.rows.iter().find(|p| p.folder == plugin.folder)
                    {
                        if plugin.group.is_empty() {
                            plugin.group = published.group.clone();
                        }
                        if source.changed(&root, published) {
                            updates.insert(plugin.folder.clone());
                        }
                    }
                }
            }
            Ok::<_, anyhow::Error>((installed, catalog, updates, messages.join("\n")))
        });
        cx.spawn(async move |view, cx| {
            let result = operation.await;
            let _ = view.update(cx, |s, cx| {
                s.plugins.busy = false;
                match result {
                    Ok((installed, catalog, updates, status)) => {
                        s.plugins.available.get_or_insert(installed.is_empty());
                        s.plugins.installed = installed;
                        s.plugins.catalog = catalog;
                        s.plugins.status = status;
                        s.plugins.updates = updates;
                        cx.emit(SettingsEvent::Changed("plugins"));
                    }
                    Err(e) => s.plugins.status = e.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }
    fn plugin_form(&self, form: &Form, cx: &Context<Self>) -> Div {
        let mut card = self.card().child(title(format!("{} settings", form.name)));
        for (i, (field, input)) in form.fields.iter().enumerate() {
            card = card.child(label_text(field.label.clone()).mt(px(12.)).mb(px(4.)));
            if field.kind == "choice" {
                let options = field.choices.clone().unwrap_or_default();
                let list = options.clone();
                let input = input.clone();
                card = card.child(self.picker(
                    ("plugin-field", i),
                    460.,
                    input.read(cx).value().to_owned(),
                    !options.is_empty(),
                    cx,
                    move |_| list.clone(),
                    move |_, n, cx| {
                        input.update(cx, |input, cx| input.set_value(options[n].clone(), cx));
                        Ok(())
                    },
                ));
            } else {
                card = card.child(div().max_w(px(460.)).child(input.clone()));
            }
            if let Some(help) = &field.help {
                card = card.child(self.hint(help.clone()));
            }
        }
        card.child(
            row()
                .gap(px(10.))
                .mt(px(16.))
                .child(self.button("plugin-save", "Save", true, cx, |s, _, cx| {
                    if let Some(form) = &s.plugins.form {
                        form.save(cx)?;
                    }
                    s.plugins.form = None;
                    s.plugins.status = "Settings saved.".into();
                    Ok(())
                }))
                .child(self.button("plugin-cancel", "Cancel", true, cx, |s, _, _| {
                    s.plugins.form = None;
                    Ok(())
                })),
        )
    }
    pub(super) fn plugin_page(&self, cx: &Context<Self>) -> Div {
        let p = &self.plugins;
        if let Some(form) = &p.form {
            return col().child(self.plugin_form(form, cx));
        }
        let available = p.available.unwrap_or(true);
        let free = !p.busy;
        let catalog = p
            .catalog
            .as_ref()
            .map(|catalog| catalog.rows.as_slice())
            .unwrap_or_default();
        let offered: Vec<_> = catalog
            .iter()
            .filter(|row| !p.installed.iter().any(|item| item.folder == row.folder))
            .collect();
        let mut head = row().flex_wrap().gap(px(4.)).mb(px(12.));
        for (flag, label) in [
            (false, format!("Installed · {}", p.installed.len())),
            (
                true,
                if p.catalog.is_some() {
                    format!("Available · {}", offered.len())
                } else {
                    "Available".into()
                },
            ),
        ] {
            head = head.child(self.word(
                ("plugin-tab", flag as usize),
                label,
                available == flag,
                false,
                true,
                cx,
                move |s, _, _| {
                    s.plugins.available = Some(flag);
                    Ok(())
                },
            ));
        }
        head = head
            .child(div().flex_1())
            .child(
                self.button(
                    "folder-plugins",
                    "Open plugins folder",
                    true,
                    cx,
                    |s, _, cx| {
                        let root = s.plugins_root()?;
                        fs::create_dir_all(&root)?;
                        cx.open_with_system(&root);
                        Ok(())
                    },
                )
                .bg(transparent_black()),
            )
            .child(
                self.button("reload-plugins", "Reload", free, cx, |s, _, cx| {
                    s.load_plugins(true, cx);
                    Ok(())
                })
                .bg(transparent_black()),
            );
        let mut page = col().child(head);
        if !p.status.is_empty() {
            page = page.child(self.hint(p.status.clone()).mb(px(12.)));
        }
        let rows = if available {
            offered
        } else {
            p.installed.iter().collect()
        };
        if rows.is_empty() && free {
            page = page.child(
                self.hint(if !available {
                    "No plugins installed yet. Choose Available to install published ones."
                } else if p.catalog.is_none() {
                    "No catalog available."
                } else if catalog.is_empty() {
                    "BlackPearlPlugins has no plugins yet."
                } else {
                    "You have every published plugin."
                })
                .mb(px(12.)),
            );
        }
        let mut groups: BTreeMap<String, Vec<&Plugin>> = BTreeMap::new();
        for row in rows {
            groups
                .entry(row.group.to_lowercase())
                .or_default()
                .push(row);
        }
        let ungrouped = groups.remove("").unwrap_or_default();
        for (key, group) in groups {
            let mut header = row().child(
                col()
                    .flex_1()
                    .child(title(group[0].group.clone()))
                    .child(self.hint("Plugin group")),
            );
            let change: Vec<_> = catalog
                .iter()
                .filter(|row| {
                    group.iter().any(|entry| entry.folder == row.folder)
                        && (available || p.updates.contains(&row.folder))
                })
                .cloned()
                .collect();
            if change.len() > usize::from(available) {
                header = header.child(self.button(
                    format!("group-{key}"),
                    if available { "Install all" } else { "Update" },
                    free,
                    cx,
                    move |s, _, cx| s.change_plugins(Change::Install(change.clone()), cx),
                ));
            }
            let mut card = self.card().p(px(16.)).child(header);
            for entry in group {
                card = card.child(self.plugin_row(entry, available, cx).mt(px(12.)));
            }
            page = page.child(card);
        }
        for entry in ungrouped {
            page = page.child(
                self.card()
                    .p(px(16.))
                    .child(self.plugin_row(entry, available, cx)),
            );
        }
        if available {
            page=page.child(row().gap(px(12.)).child(col().flex_1()
                .child(row().child(self.hint("Published in ")).child(self.link("BlackPearlPlugins","https://github.com/Svovoniks/BlackPearlPlugins",cx)))
                .child(self.hint("Settings you save for a plugin are kept when it updates. To add a plugin of your own, copy its folder into the plugins folder and choose Reload.")))
                .child(self.button("catalog","Check again",free,cx,|s,_,cx|{s.load_plugins(true,cx);Ok(())})));
        }
        page
    }
    fn plugin_row(&self, plugin: &Plugin, available: bool, cx: &Context<Self>) -> Div {
        let free = !self.plugins.busy;
        let mut line = row()
            .flex_wrap()
            .gap(px(10.))
            .child(self.badge(0xe896, 36.))
            .child(
                col()
                    .flex_1()
                    .min_w(px(155.))
                    .child(title(plugin.name.clone()))
                    .child(self.hint(plugin.types.clone()))
                    .when(!plugin.description.is_empty(), |d| {
                        d.child(self.hint(plugin.description.clone()))
                    }),
            );
        if available || plugin.group.is_empty() && self.plugins.updates.contains(&plugin.folder) {
            let p = plugin.clone();
            line = line.child(self.button(
                format!("install-{}", plugin.folder),
                if available { "Install" } else { "Update" },
                free,
                cx,
                move |s, _, cx| {
                    let published = s
                        .plugins
                        .catalog
                        .as_ref()
                        .and_then(|c| c.rows.iter().find(|row| row.folder == p.folder))
                        .cloned()
                        .ok_or_else(|| anyhow!("The catalog changed. Reload and try again."))?;
                    s.change_plugins(Change::Install(vec![published]), cx)
                },
            ));
        }
        if !available {
            if plugin.schema.is_some() {
                let p = plugin.clone();
                line = line.child(self.button(
                    format!("settings-{}", plugin.folder),
                    "Settings",
                    free,
                    cx,
                    move |s, _, cx| {
                        s.plugins.form = Some(Form::open(&s.plugins_root()?, &p, s.theme, cx)?);
                        Ok(())
                    },
                ));
            }
            let p = plugin.clone();
            line=line.child(self.button(format!("remove-{}",plugin.folder),"Remove",free,cx,move|_,window,cx|{
                let answer=window.prompt(PromptLevel::Warning,&format!("Remove {}",p.name),Some("Remove the plugin and its saved settings? You can install it again later."),&["Remove","Cancel"],cx);
                let item=p.clone();
                cx.spawn(async move|view,cx|{
                    if answer.await==Ok(0){let _=view.update(cx,|s,cx|if let Err(e)=s.change_plugins(Change::Remove(item),cx){s.message(e,cx);});}
                }).detach();
                Ok(())
            }));
        }
        line
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_overrides_are_shared_by_settings_and_acquisition() -> Result<()> {
        use std::{env, process::Command};
        // Avoid changing the environment of other tests running in parallel.
        const TEST: &str = "BLACKPEARL_TEST_PLUGIN_LOCATION";
        if let Ok(expected) = env::var(TEST) {
            let profile = Path::new("profile");
            if expected == "linked" {
                assert!(plugin::directory(profile).is_err());
                assert!(plugin::discover(profile).is_empty());
                return Ok(());
            }
            let root = plugin::directory(profile)?;
            assert_eq!(root, Path::new(&expected));
            let catalog = Catalog::load()?;
            let row = &catalog.rows[0];
            assert_eq!(
                row.folder,
                if expected == "old" {
                    "legacy"
                } else {
                    "current"
                }
            );
            catalog.files(&root, row, install)?;
            assert!(!catalog.changed(&root, row));
            let (installed, _) = discover(&root)?;
            assert_eq!(installed[0].id, row.id);
            assert_eq!(plugin::discover(profile)[0].dir, root.join(&row.folder));
            remove(&root, &installed[0], Some(&catalog))?;
            assert!(plugin::discover(profile).is_empty());
            #[cfg(unix)]
            {
                // A plugin folder may have been replaced since the last reload.
                let other = tempfile::tempdir()?;
                let file = other.path().join(MANIFEST);
                fs::write(&file, b"unrelated")?;
                std::os::unix::fs::symlink(other.path(), root.join(&row.folder))?;
                assert!(catalog.files(&root, row, install).is_err());
                assert!(remove(&root, row, Some(&catalog)).is_err());
                assert_eq!(fs::read(&file)?, b"unrelated");
            }
            return Ok(());
        }
        let temp = tempfile::tempdir()?;
        for name in ["current", "legacy"] {
            let dir = temp.path().join(format!("catalog-{name}/plugins/{name}"));
            fs::create_dir_all(&dir)?;
            fs::write(
                dir.join(MANIFEST),
                br#"{"command":"test","contentTypes":["movie"]}"#,
            )?;
        }
        let run = |expected: &str, current: &str, legacy: &str, source: &str| -> Result<()> {
            let out = Command::new(env::current_exe()?)
                .args(["--exact", "settings::plugins::tests::plugin_overrides_are_shared_by_settings_and_acquisition"])
                .current_dir(temp.path())
                .env(TEST, expected)
                .env("BLACKPEARL_PLUGINS", current)
                .env("WATCHROOM_PLUGINS", legacy)
                .env("BLACKPEARL_PLUGIN_CATALOG", source)
                .env("WATCHROOM_PLUGIN_CATALOG", "catalog-legacy")
                .output()?;
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stdout)
            );
            Ok(())
        };
        run("new", "new", "old", "catalog-current")?;
        run("old", "", "old", "")?;
        assert!(!temp.path().join("profile").exists());
        run("profile/plugins", "", "", "catalog-current")?;
        assert!(temp.path().join("profile/plugins").is_dir());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("old", temp.path().join("link"))?;
            run("linked", "link/", "old", "catalog-current")?;
            run("linked", "link/nested", "old", "catalog-current")?;
        }
        Ok(())
    }

    #[test]
    fn manifests_find_shared_dependencies_and_validate_types() {
        let value=br#"{"command":"../runtime/app","arguments":["../support/file"],"requires":["data"],"contentTypes":["show","anime","series"]}"#;
        let row = manifest("sample", value).unwrap();
        assert_eq!(row.types, "Shows · Anime");
        assert_eq!(
            row.requires,
            ["data", "runtime", "support"].map(str::to_owned).into()
        );
    }
    #[test]
    fn updates_preserve_settings_and_shared_commands() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("catalog");
        let root = temp.path().join("installed");
        for name in ["first", "second"] {
            let folder = source.join(name);
            fs::create_dir_all(&folder)?;
            fs::write(
                folder.join(MANIFEST),
                br#"{"command":"../runtime/app","contentTypes":["movie"]}"#,
            )?;
            fs::write(folder.join(LOCAL), b"{}")?;
        }
        let app = source.join("runtime/app");
        replace(&app, b"one", true)?;
        let load = || Catalog::from_source(source.as_os_str());
        let catalog = load()?;
        assert_eq!(catalog.rows.len(), 2);
        for plugin in &catalog.rows {
            catalog.files(&root, plugin, install)?;
            assert!(!catalog.changed(&root, plugin));
        }
        let settings = root.join("first/settings.json");
        assert!(!settings.exists());
        fs::write(&settings, br#"{"count":3}"#)?;
        replace(&app, b"two", true)?;
        let newer = load()?;
        let first = &newer.rows[0];
        assert!(newer.changed(&root, first));
        newer.files(&root, first, install)?;
        assert_eq!(fs::read(settings)?, br#"{"count":3}"#);
        let installed = root.join("runtime/app");
        #[cfg(unix)]
        assert!(executable(&installed.metadata()?));
        remove(&root, first, Some(&newer))?;
        assert_eq!(fs::read(&installed)?, b"two");
        remove(&root, &newer.rows[1], Some(&newer))?;
        assert!(!installed.exists());
        Ok(())
    }
    #[test]
    fn schema_changes_preserve_other_fields() {
        let mut data = json!({"one":{"two":2},"extra":true});
        nested(&mut data, "one.three", json!(3)).unwrap();
        assert_eq!(data, json!({"one":{"two":2,"three":3},"extra":true}));
        assert!(nested(&mut data, "extra.child", json!(false)).is_err());
    }
}
