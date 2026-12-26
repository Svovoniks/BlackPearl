//! One-way offline import of a desktop profile. Never run SQLite (even a
//! read-only WAL connection can create a -shm file) on the original folder.
use super::*;
use rusqlite::OpenFlags;
use std::{fs, io, path::Component};

// Do not include plug-in programs, per-plug-in settings, diagnostics, logs,
// update payloads, user keys or old databases in a new installation.
const ASSETS: &[&str] = &[
    "posters",
    "episode-thumbnails",
    "music-artwork",
    "metadata-http-cache",
];

fn linked(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Includes directory junctions and other reparse points.
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        m.is_symlink()
    }
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(info) => Ok(Some(info)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn absolute(path: &Path) -> Result<PathBuf> {
    ensure!(!path.as_os_str().is_empty(), "A profile path is required.");
    let absolute = std::path::absolute(path)?;
    ensure!(
        !absolute
            .components()
            .any(|part| part == Component::ParentDir),
        "Use a direct path without parent directory references."
    );
    Ok(absolute)
}

fn directory(path: &Path) -> Result<()> {
    for ancestor in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let info = fs::symlink_metadata(ancestor)
            .context("Choose an existing parent directory for the profile.")?;
        ensure!(
            info.is_dir() && !linked(&info),
            "Profile paths cannot include symbolic links or junctions."
        );
    }
    Ok(())
}

fn copy_file(source: &Path, target: &Path, info: &fs::Metadata) -> Result<()> {
    ensure!(
        info.is_file() && !linked(info),
        "Expected a regular profile file."
    );
    let mut input = fs::File::open(source)?;
    let mut output = fs::File::create_new(target)?;
    ensure!(
        io::copy(&mut input, &mut output)? == info.len(),
        "A profile file changed. Close BlackPearl and try again."
    );
    // Preserve cache expiry dates. Importing artwork must not reset its age.
    output.set_modified(info.modified()?)?;
    Ok(())
}

fn copy_assets(source: &Path, target: &Path, depth: usize) -> Result<()> {
    let Some(info) = metadata(source)? else {
        return Ok(());
    };
    if linked(&info) {
        return Ok(());
    }
    if info.is_dir() {
        ensure!(depth < 64, "The artwork folder is nested too deeply.");
        fs::create_dir(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_assets(&entry.path(), &target.join(entry.file_name()), depth + 1)?;
        }
    } else if info.is_file() {
        copy_file(source, target, &info)?;
    }
    Ok(())
}

fn snapshot(source: &Path, scratch: &Path) -> Result<Connection> {
    let db = source.join("library.db");
    let wal = source.join("library.db-wal");
    let stamp = |file: &Path| -> Result<_> {
        metadata(file)?
            .map(|m| -> Result<_> {
                ensure!(
                    m.is_file() && !linked(&m),
                    "The desktop database must be a regular file."
                );
                Ok((m.len(), m.modified()?))
            })
            .transpose()
    };
    let journal = source.join("library.db-journal");
    let before = (stamp(&db)?, stamp(&wal)?, stamp(&journal)?);
    ensure!(
        before.0.is_some_and(|(len, _)| len > 0),
        "No library.db in the source profile."
    );
    ensure!(
        before.2.is_none_or(|(len, _)| len == 0),
        "The desktop database has a pending rollback journal. Close BlackPearl first."
    );
    for name in ["library.db", "library.db-wal"] {
        let file = source.join(name);
        if let Some(info) = metadata(&file)? {
            copy_file(&file, &scratch.join(name), &info)?;
        }
    }
    ensure!(
        before == (stamp(&db)?, stamp(&wal)?, stamp(&journal)?),
        "The desktop database changed. Close BlackPearl and try again."
    );
    // Only committed WAL frames are visible. The local connection builds its
    // own shared-memory index, ignoring stale -shm files from another system.
    let db = Connection::open_with_flags(
        scratch.join("library.db"),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
    let check: String = db.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    ensure!(
        check == "ok" && db.table_exists(None, "media")? && db.table_exists(None, "settings")?,
        "The source is not a healthy desktop library."
    );
    Ok(db)
}

fn windows(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || matches!(bytes[2], b'/' | b'\\'))
        || path.starts_with(r"\\")
        || path.starts_with("//")
}

/// Foreign paths are retained so an unmapped drive can be reconnected. In
/// particular, never treat C:\... as relative to the working directory.
pub(super) fn foreign(path: &str) -> bool {
    if cfg!(windows) {
        path.starts_with('/') && !path.starts_with("//")
    } else {
        windows(path)
    }
}
fn parts(path: &str) -> Vec<&str> {
    path.split(['/', '\\']).filter(|s| !s.is_empty()).collect()
}

struct Mapping {
    windows: bool,
    prefix: Vec<String>,
    to: PathBuf,
}

struct Paths {
    rules: Vec<Mapping>,
    profile: PathBuf,
}

fn text(path: &Path) -> Result<&str> {
    path.to_str()
        .context("A profile path is not valid Unicode.")
}

impl Paths {
    fn new(source: &Path, profile: &Path, mappings: &[(PathBuf, PathBuf)]) -> Result<Self> {
        let mut rules = Vec::<Mapping>::new();
        for (from, to) in std::iter::once((source, profile))
            .chain(mappings.iter().map(|(a, b)| (a.as_path(), b.as_path())))
        {
            let raw = text(from)?;
            let windows = windows(raw);
            ensure!(
                windows || from.is_absolute(),
                "Each mapping needs an absolute source path or Windows drive."
            );
            let to = absolute(to)?;
            ensure!(
                !inside(source, &to),
                "A mapping cannot point into the source profile."
            );
            let prefix = parts(raw)
                .into_iter()
                .map(|s| {
                    if windows {
                        s.to_lowercase()
                    } else {
                        s.to_owned()
                    }
                })
                .collect::<Vec<_>>();
            ensure!(
                !prefix.is_empty() && !prefix.iter().any(|s| matches!(s.as_str(), "." | "..")),
                "Invalid mapping prefix."
            );
            if let Some(existing) = rules
                .iter()
                .find(|m| m.windows == windows && m.prefix == prefix)
            {
                ensure!(
                    existing.to == to,
                    "Conflicting destinations for one path mapping."
                );
                continue;
            }
            rules.push(Mapping {
                windows,
                prefix,
                to,
            });
        }
        rules.sort_by_key(|m| std::cmp::Reverse(m.prefix.len()));
        Ok(Self {
            rules,
            profile: profile.to_owned(),
        })
    }

    fn rewrite(&self, raw: &str) -> Result<Option<String>> {
        let win = windows(raw);
        if !win && !raw.starts_with('/') {
            return Ok(None);
        }
        let path = parts(raw);
        let mut result = None;
        // A copied Windows profile can be mounted at an unrelated POSIX
        // path. Recognize the two historical default data directory names
        // for app-owned assets only. Custom profiles use an explicit map.
        if win
            && let Some(i) = path.windows(4).position(|p| {
                p[0].eq_ignore_ascii_case("AppData")
                    && p[1].eq_ignore_ascii_case("Local")
                    && (p[2].eq_ignore_ascii_case("BlackPearl")
                        || p[2].eq_ignore_ascii_case("Watchroom"))
                    && (p[3].eq_ignore_ascii_case(".missing")
                        || ASSETS.iter().any(|s| s.eq_ignore_ascii_case(p[3])))
            })
        {
            result = Some((&self.profile, i + 3));
        }
        for rule in &self.rules {
            if result.is_some_and(|(_, n)| n >= rule.prefix.len()) {
                continue;
            }
            if win == rule.windows
                && path.len() >= rule.prefix.len()
                && path.iter().zip(&rule.prefix).all(|(&part, prefix)| {
                    if win {
                        part.to_lowercase() == *prefix
                    } else {
                        part == prefix
                    }
                })
            {
                result = Some((&rule.to, rule.prefix.len()));
                break;
            }
        }
        let Some((base, skip)) = result else {
            return Ok(None);
        };
        let mut mapped = base.to_owned();
        for (i, part) in path[skip..].iter().copied().enumerate() {
            ensure!(
                !matches!(part, "." | "..") && !part.contains([':', '\0']),
                "Unsafe component in a mapped library path."
            );
            let component = if i == 0 && base == &self.profile {
                ASSETS
                    .iter()
                    .copied()
                    .find(|name| name.eq_ignore_ascii_case(part))
                    .unwrap_or(part)
            } else {
                part
            };
            mapped.push(component);
        }
        Ok(Some(text(&mapped)?.to_owned()))
    }

    fn json(&self, value: &mut Value, nested: bool) -> Result<bool> {
        let mut changed = false;
        match value {
            Value::Array(list) => {
                for field in list {
                    changed |= self.json(field, nested)?;
                }
            }
            Value::Object(fields) => {
                for field in fields.values_mut() {
                    changed |= self.json(field, nested)?;
                }
            }
            Value::String(s) => {
                if let Some(new) = self.rewrite(s)? {
                    *s = new;
                    changed = true;
                } else if nested
                    && s.starts_with(['"', '[', '{'])
                    && let Ok(mut body) = serde_json::from_str::<Value>(s)
                    && self.json(&mut body, false)?
                {
                    // TMDB field snapshots contain a second serialized JSON
                    // string, including the original local poster to restore.
                    *s = body.to_string();
                    changed = true;
                }
            }
            _ => {}
        }
        Ok(changed)
    }
}

fn inside(source: &Path, candidate: &Path) -> bool {
    let key = |path: &Path| PathBuf::from(path_key(&path.to_string_lossy()));
    key(candidate).starts_with(key(source))
}

fn setting(paths: &Paths, key: &str, raw: &str) -> Result<Option<String>> {
    let lower = key.to_ascii_lowercase();
    let compact = lower
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>();
    if [
        "phoneremote",
        "phonehost",
        "gpuifollow",
        "followdesktop",
        "autostart",
        "runatlogin",
        "startupregistration",
        "crashreports",
        "sentry",
        "autodownload",
        "pluginsettings",
        "deviceregistration",
    ]
    .iter()
    .any(|p| compact.starts_with(p))
        || [
            "apikey",
            "password",
            "secret",
            "credential",
            "token",
            "guestkey",
            "hostkey",
            "devicekey",
            "machinekey",
            "tmdbkey",
            "opensubtitleskey",
        ]
        .iter()
        .any(|p| compact.contains(p))
        || matches!(
            lower.as_str(),
            "voiceinput"
                | "voiceoutput"
                | "follow-settings"
                | "follow-checked"
                | "metadata-outstanding-v2"
        )
    {
        return Ok(None);
    }
    let Ok(mut value) = serde_json::from_str::<Value>(raw) else {
        return Ok(if lower == "rooms" || lower.starts_with("follow:") {
            None
        } else {
            Some(paths.rewrite(raw)?.unwrap_or_else(|| raw.into()))
        });
    };
    let mut modified = false;
    if lower == "rooms" {
        let Some(rooms) = value.as_array_mut() else {
            return Ok(None);
        };
        for room in rooms {
            let Some(fields) = room.as_object_mut() else {
                return Ok(None);
            };
            fields.retain(|key, _| matches!(key.as_str(), "id" | "name" | "server" | "code"));
        }
        modified = true;
    } else if lower.starts_with("follow:") {
        if let Some(rows) = value["episodes"].as_array_mut() {
            for entry in rows {
                if let Some(fields) = entry.as_object_mut() {
                    fields.remove("token");
                    fields.remove("startAt");
                    fields.remove("notifiedAt");
                }
            }
        }
        modified = true;
    }
    modified |= paths.json(&mut value, true)?;
    Ok(Some(if modified {
        value.to_string()
    } else {
        raw.into()
    }))
}

fn write_database(from: &Connection, destination: &Path, paths: &Paths) -> Result<usize> {
    // Write the four application tables to a clean database. Source triggers,
    // extension tables, deleted pages, identity settings and their journals
    // must never become part of the new profile.
    let library = Library::open(destination)?;
    let mut db = library.connect()?;
    let tx = db.transaction()?;
    tx.execute(
        "DELETE FROM settings WHERE key IN ('gpui-library-import','filename-reader-version')",
        [],
    )?;
    let mut count = 0;
    {
        let mut query = from.prepare("SELECT id,path,json FROM media")?;
        let mut rows = query.query([])?;
        let mut save = tx.prepare("INSERT INTO media (id,path,json) VALUES (?1,?2,?3)")?;
        while let Some(row) = rows.next()? {
            let id = row.get::<_, String>(0)?;
            let old = row.get::<_, String>(1)?;
            let path = paths.rewrite(&old)?.unwrap_or(old);
            let mut item = serde_json::from_str::<Value>(&row.get::<_, String>(2)?)?;
            ensure!(
                item["id"] == id,
                "A media record has an inconsistent identifier."
            );
            paths.json(&mut item, true)?;
            item["path"] = Value::String(path.clone());
            if foreign(&path) && item["isVirtual"] != true {
                item["available"] = Value::Bool(false);
            }
            serde_json::from_value::<MediaItem>(item.clone())
                .context("An imported media record cannot be read by this build.")?;
            save.execute(params![id, path, item.to_string()])
                .context("Could not import a media path. Check for overlapping drive mappings.")?;
            count += 1;
        }
    }
    for (table, select, insert) in [
        (
            "shows",
            "SELECT id,json,NULL FROM shows",
            "INSERT INTO shows(id,json) VALUES (?1,?2)",
        ),
        (
            "seasons",
            "SELECT id,json,show_id FROM seasons",
            "INSERT INTO seasons(id,json,show_id) VALUES (?1,?2,?3)",
        ),
    ] {
        if !from.table_exists(None, table)? {
            continue;
        }
        let mut query = from.prepare(select)?;
        let mut rows = query.query([])?;
        let mut save = tx.prepare(insert)?;
        while let Some(row) = rows.next()? {
            let id = row.get::<_, String>(0)?;
            let mut value: Value = serde_json::from_str(&row.get::<_, String>(1)?)?;
            paths.json(&mut value, true)?;
            if table == "shows" {
                save.execute(params![id, value.to_string()])?;
            } else {
                save.execute(params![id, value.to_string(), row.get::<_, String>(2)?])?;
            }
        }
    }
    let mut query = from.prepare("SELECT key,value FROM settings")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let key = row.get::<_, String>(0)?;
        if let Some(value) = setting(paths, &key, &row.get::<_, String>(1)?)? {
            store::put(&tx, &key, &value)?;
        }
    }
    tx.commit()?;
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    Ok(count)
}

/// Copy a desktop profile once. Leaves external media alone and
/// starts no background work. Destination must not already exist.
pub(crate) fn import_profile(
    source: &Path,
    destination: &Path,
    mappings: &[(PathBuf, PathBuf)],
) -> Result<usize> {
    let source = absolute(source)?;
    let destination = absolute(destination)?;
    ensure!(
        !inside(&source, &destination),
        "Choose a destination outside the source profile."
    );
    let parent = destination
        .parent()
        .context("Choose a new profile directory.")?;
    directory(&source)?;
    directory(parent)?;
    ensure!(
        metadata(&destination)?.is_none(),
        "The destination already exists. Choose a new directory."
    );
    let paths = Paths::new(&source, &destination, mappings)?;
    let stage = tempfile::Builder::new()
        .prefix(".blackpearl-import-")
        .tempdir_in(parent)?;
    let output = stage.path().join("profile");
    let count = {
        let from = snapshot(&source, stage.path())?;
        write_database(&from, &output, &paths)?
    };
    for name in ASSETS.iter().copied().chain(["anidb-titles.xml.gz"]) {
        copy_assets(&source.join(name), &output.join(name), 0)?;
    }
    // Reserve a fresh directory atomically. Publish the database last so a
    // partially copied profile cannot be mistaken for a finished import.
    fs::create_dir(&destination).context("Choose a new profile directory.")?;
    for entry in fs::read_dir(&output)? {
        let entry = entry?;
        if entry.file_name() != "library.db" {
            fs::rename(entry.path(), destination.join(entry.file_name()))?;
        }
    }
    fs::rename(output.join("library.db"), destination.join("library.db"))?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tree(p: &Path) -> Result<BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)>> {
        let mut out = BTreeMap::new();
        for entry in walkdir::WalkDir::new(p) {
            let e = entry?;
            if e.file_type().is_file() {
                out.insert(
                    e.path().to_owned(),
                    (fs::read(e.path())?, e.metadata()?.modified()?),
                );
            }
        }
        Ok(out)
    }

    #[test]
    fn wal_import_preserves_queue_and_ids_and_forgets_machine_identity() -> Result<()> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("original");
        let dest = root.path().join("copy");
        let media = root.path().join("медиа");
        let original = Library::open(&source)?;
        let db = original.connect()?;
        db.execute_batch("PRAGMA wal_autocheckpoint=0; CREATE TABLE private_table(value TEXT); INSERT INTO private_table VALUES('PRIVATE-MARKER');")?;
        let win = r"C:\Users\Я\AppData\Local\Watchroom\posters\p.jpg";
        let mut item = MediaItem {
            id: "file-01".into(),
            title: "Series".into(),
            path: r"M:\Shows\Series\Episode 1.mkv".into(),
            series: Some("Series".into()),
            series_path: Some(r"m:/shows/Series".into()),
            show_id: Some("remembered-id".into()),
            season: Some(1),
            episode: Some(1),
            series_poster: Some(win.into()),
            season_poster: Some(win.into()),
            tmdb_fields: json!({"seriesPoster":{"original":json!(win).to_string(),"value":json!(win).to_string(),"fetchedAt":chrono::Utc::now().timestamp_millis()}}),
            ..Default::default()
        };
        item.extra
            .insert("futureMetadata".into(), json!({"banner":win,"version":4}));
        store::write(&db, item, None)?;
        let queue = SavedQueue {
            id: "queue".into(),
            name: "Queue".into(),
            media_ids: vec!["file-01".into()],
        };
        original.set_queues(std::slice::from_ref(&queue))?;
        for (key, value) in [
            ("watched:file-01", "true"),
            ("phoneRemotePhones", "PRIVATE-MARKER"),
            ("phoneRemoteHostKey", "PRIVATE-MARKER"),
            ("room:https://localhost:123:guestKey", "PRIVATE-MARKER"),
            ("phoneRemoteAtSignIn", "on"),
            ("follow-settings", r#"{"enabled":true}"#),
            ("follow-desktop", "PRIVATE-MARKER"),
            (
                "rooms",
                r#"[{"id":"r","code":"a","name":"Room","server":"https://localhost","hostKey":"PRIVATE-MARKER"}]"#,
            ),
            (
                "folders",
                r#"[{"path":"M:\\SHOWS","kind":"Shows"},{"path":"M:\\Shows2","kind":"Mixed"}]"#,
            ),
            ("theme", "light"),
            ("trackLanguageFile:a", r"M:\Shows\Series\Episode 1.mkv"),
            ("tmdb-api-key", "PRIVATE-MARKER"),
        ] {
            store::put(&db, key, value)?;
        }
        let poster = source.join("posters").join("p.jpg");
        fs::create_dir_all(poster.parent().unwrap())?;
        fs::write(&poster, b"poster")?;
        store::put(
            &db,
            "wanted:provider",
            &json!({"poster":poster}).to_string(),
        )?;
        fs::write(source.join("log.txt"), "PRIVATE-MARKER")?;
        fs::write(source.join("api.key"), "PRIVATE-MARKER")?;
        assert!(source.join("library.db-wal").metadata()?.len() > 32);
        let before = tree(&source)?;
        let mappings = [(PathBuf::from(r"M:\Shows"), media.clone())];
        assert_eq!(import_profile(&source, &dest, &mappings)?, 1);
        assert_eq!(before, tree(&source)?);
        assert!(!dest.join("api.key").exists() && !dest.join("log.txt").exists());
        let poster = dest.join("posters").join("p.jpg");
        assert_eq!(fs::read(&poster)?, b"poster");
        assert!(
            !String::from_utf8_lossy(&fs::read(dest.join("library.db"))?)
                .contains("PRIVATE-MARKER")
        );
        let imported = Library::open(&dest)?;
        assert_eq!(imported.queues()?, [queue]);
        assert_eq!(imported.folders()?[0].path, text(&media)?);
        assert_eq!(imported.folders()?[1].path, r"M:\Shows2");
        let path = media.join("Series").join("Episode 1.mkv");
        let row = imported.all()?.remove(0);
        assert_eq!(row.path, text(&path)?);
        assert_eq!(row.id, "file-01");
        assert_eq!(row.show_id.as_deref(), Some("remembered-id"));
        assert!(row.watched);
        assert_eq!(row.series_poster.as_deref(), poster.to_str());
        assert_eq!(row.season_poster.as_deref(), poster.to_str());
        assert_eq!(row.extra["futureMetadata"]["banner"], json!(poster));
        assert_eq!(
            row.tmdb_fields["seriesPoster"]["original"],
            json!(poster).to_string()
        );
        assert_eq!(
            imported.setting("trackLanguageFile:a")?.as_deref(),
            path.to_str()
        );
        assert_eq!(imported.setting("theme")?.as_deref(), Some("light"));
        assert_eq!(
            imported.setting("wanted:provider")?,
            Some(json!({"poster":poster}).to_string())
        );
        assert_eq!(imported.setting("phoneRemoteAtSignIn")?, None);
        assert_eq!(imported.setting("follow-settings")?, None);
        let rooms: Value = serde_json::from_str(&imported.setting("rooms")?.unwrap())?;
        assert_eq!(rooms[0]["id"], "r");
        assert!(rooms[0]["hostKey"].is_null());
        assert!(import_profile(&source, &dest, &mappings).is_err());
        Ok(())
    }

    #[test]
    fn mapping_boundaries_unmapped_paths_and_collisions() -> Result<()> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("original");
        let dest = root.path().join("copy");
        let folder = root.path().join("media");
        let aliases = [
            (PathBuf::from("M:"), root.path().join("m")),
            (PathBuf::from(r"m:\SHoWS"), folder.clone()),
            (PathBuf::from(r"\\NAS\TV"), folder.clone()),
        ];
        let paths = Paths::new(&source, &dest, &aliases)?;
        assert_eq!(
            paths.rewrite(r"M:\Shows\A")?.as_deref(),
            folder.join("A").to_str()
        );
        assert_eq!(
            paths.rewrite(r"\\nas\tv\A")?.as_deref(),
            folder.join("A").to_str()
        );
        assert_eq!(
            paths.rewrite(r"m:\shows2\A")?.as_deref(),
            root.path().join("m").join("shows2").join("A").to_str()
        );
        assert!(paths.rewrite(r"m:\shows\..\escape").is_err());
        assert_eq!(paths.rewrite("https://example.com/M:/shows/A")?, None);
        assert_eq!(paths.rewrite(r"\\nas\tv2\A")?, None);
        let original = Library::open(&source)?;
        for (id, path) in [("a", r"m:\shows\A"), ("b", r"\\nas\TV\A")] {
            original.save(&MediaItem {
                id: id.into(),
                path: path.into(),
                ..Default::default()
            })?;
        }
        assert!(import_profile(&source, &dest, &aliases).is_err());
        assert!(!dest.exists());
        assert!(import_profile(&source, &source.join("nested"), &[]).is_err());
        assert!(!source.join("nested").exists());
        fs::create_dir(&dest)?;
        assert!(import_profile(&source, &dest, &[]).is_err());
        assert_eq!(original.all()?.len(), 2);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn import_never_follows_profile_links() -> Result<()> {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir()?;
        let source = root.path().join("source");
        let destination = root.path().join("copy");
        Library::open(&source)?;
        let alias = root.path().join("alias");
        symlink(&source, &alias)?;
        let outside = root.path().join("outside");
        fs::write(&outside, b"private")?;
        fs::create_dir(source.join("posters"))?;
        symlink(&outside, source.join("posters/alias.jpg"))?;
        symlink(root.path(), source.join("episode-thumbnails"))?;
        assert!(import_profile(&alias, &destination, &[]).is_err());
        assert!(import_profile(&source, &alias.join("nested"), &[]).is_err());
        assert_eq!(import_profile(&source, &destination, &[])?, 0);
        assert!(!destination.join("posters/alias.jpg").exists());
        assert!(!destination.join("episode-thumbnails").exists());
        let bad = root.path().join("bad");
        fs::create_dir(&bad)?;
        symlink(source.join("library.db"), bad.join("library.db"))?;
        assert!(import_profile(&bad, &root.path().join("other"), &[]).is_err());
        Ok(())
    }
}
