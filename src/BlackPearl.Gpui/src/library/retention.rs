//! TMDB fields retain the local value they superseded. Expiry is independent
//! of metadata locks and leaves user edits and other providers' values intact.
use super::*;
use std::fs;

const DAY: i64 = 86_400_000;
const LIMIT: i64 = 175 * DAY;
pub(super) const SHOW: &[(&str, &str)] = &[
    ("series", "title"),
    ("kind", "kind"),
    ("year", "year"),
    ("seriesPoster", "poster"),
    ("overview", "overview"),
];
pub(super) const SEASON: &[(&str, &str)] = &[
    ("seasonTitle", "title"),
    ("seasonOverview", "overview"),
    ("seasonPoster", "poster"),
];

pub(super) fn transfer(
    fields: &Value,
    target: &mut Value,
    mapping: &[(&str, &str)],
    to_hierarchy: bool,
) {
    let Some(source) = fields.as_object() else {
        return;
    };
    for (name, field) in source {
        let mapped = mapping
            .iter()
            .find_map(|&(item, shared)| {
                let (from, to) = if to_hierarchy {
                    (item, shared)
                } else {
                    (shared, item)
                };
                (name == from).then_some(to)
            })
            .or_else(|| name.starts_with("providerIds.").then_some(name));
        if let Some(key) = mapped {
            if !target.is_object() {
                *target = serde_json::json!({});
            }
            target[key] = field.clone();
        }
    }
}

fn stored(value: &Value) -> Option<Value> {
    serde_json::from_str(value.as_str()?).ok()
}

fn expire(row: &mut Value, cutoff: i64, backup: bool) -> bool {
    let Some(mut tracked) = row["tmdbFields"].as_object().cloned() else {
        return false;
    };
    let count = tracked.len();
    tracked.retain(|name, field| {
        let (Some(value), Some(original), Some(at)) = (
            stored(&field["value"]),
            stored(&field["original"]),
            field["fetchedAt"].as_i64(),
        ) else {
            // Preserve unrecognized snapshots from other versions.
            return true;
        };
        let provider = name.strip_prefix("providerIds.");
        let current = provider.map_or_else(|| &row[name], |id| &row["providerIds"][id]);
        // WPF can copy show-level tracking to a season without copying the
        // provider ID itself. Do not normalize recovery copies on first open.
        // They still obey the same expiry deadline as the active database.
        if backup && at > cutoff {
            return true;
        }
        if current != &value {
            return false;
        }
        if at > cutoff {
            return true;
        }
        if let Some(id) = provider {
            if let Some(ids) = row["providerIds"].as_object_mut() {
                if original.is_null() {
                    ids.remove(id);
                } else {
                    ids.insert(id.to_owned(), original);
                }
            }
        } else {
            row[name] = original;
        }
        false
    });
    if count == tracked.len() {
        return false;
    }
    row["tmdbFields"] = if tracked.is_empty() {
        Value::Null
    } else {
        Value::Object(tracked)
    };
    for key in ["artworkFetchedAt", "metadataFetchedAt"] {
        if row.get(key).is_some() {
            row[key] = Value::from(0);
        }
    }
    true
}

/// Do not copy downloaded values into permanent files or back into a new match.
pub(super) fn local_copy(item: &MediaItem) -> Result<MediaItem> {
    let mut value = serde_json::to_value(item)?;
    expire(&mut value, i64::MAX, false);
    ensure!(
        value["tmdbFields"].as_object().is_none_or(|m| m.is_empty()),
        "This title has unrecognized metadata snapshots."
    );
    Ok(serde_json::from_value(value)?)
}

fn sweep_database(db: &mut Connection, now: i64, backup: bool) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let cutoff = now - LIMIT;
    for table in ["media", "shows", "seasons"] {
        if !tx.table_exists(None, table)? {
            continue;
        }
        let mut stmt = tx.prepare(&format!(
            "SELECT id,json FROM {table} WHERE json_type(json,'$.tmdbFields')='object'"
        ))?;
        let mut rows = stmt.query([])?;
        let mut expired = Vec::new();
        while let Some(row) = rows.next()? {
            let mut item: Value = serde_json::from_str(&row.get::<_, String>(1)?)?;
            if expire(&mut item, cutoff, backup) {
                if table == "media" {
                    // A malformed snapshot must never make the row unreadable.
                    serde_json::from_value::<MediaItem>(item.clone())
                        .context("Checking expired metadata")?;
                }
                expired.push((row.get::<_, String>(0)?, item.to_string()));
            }
        }
        let mut update = tx.prepare(&format!("UPDATE {table} SET json=?2 WHERE id=?1"))?;
        for (id, json) in expired {
            update.execute(params![id, json])?;
        }
    }
    if !tx.table_exists(None, "settings")? {
        return Ok(tx.commit()?);
    }
    let settings = tx.prepare("SELECT key,value FROM settings WHERE key GLOB 'wanted:*' OR key='metadata-outstanding-v2'")?
        .query_map([], |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for (key, raw) in settings {
        let Ok(mut row) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let changed = if key == "metadata-outstanding-v2" {
            let Some(entries) = row.as_array_mut() else {
                continue;
            };
            let before = entries.len();
            entries.retain(|v| v["at"].as_i64().is_none_or(|at| at > cutoff));
            entries.len() != before
        } else if row["provider"] == "tmdb"
            && row["fetchedAt"]
                .as_i64()
                .is_some_and(|n| n > 0 && n <= cutoff)
            && (!row["overview"].is_null() || !row["originalTitle"].is_null())
        {
            row["overview"] = Value::Null;
            row["originalTitle"] = Value::Null;
            true
        } else {
            false
        };
        if changed {
            store::put(&tx, &key, &row.to_string())?;
        }
    }
    Ok(tx.commit()?)
}

fn clean_cache(root: &Path) {
    // Limit deletion to app-owned cache names. Never follow a symlink out of
    // the profile or use an artwork path supplied by a media record or NFO.
    for name in [
        "metadata-fetch-report.json",
        "metadata-identity-repair-v1.json",
        "grouping-repair-v1.json",
    ] {
        let path = root.join(name);
        if let Ok(metadata) = fs::symlink_metadata(&path)
            && metadata.is_file()
            && metadata.modified().is_ok_and(|t| {
                t.elapsed()
                    .is_ok_and(|age| age.as_millis() >= LIMIT as u128)
            })
        {
            let _ = fs::remove_file(path);
        }
    }
    static POSTER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:(?:tv|movie)-\d+(?:-s\d+(?:-e\d+)?)?-w(?:500|780)-[A-Fa-f0-9]{12}(?:-[A-Fa-f0-9]{32})?\.jpg|tmdb-url-[A-Fa-f0-9]{64}(?:-[A-Fa-f0-9]{32})?\.(?:jpg|png)|gpui-[A-Fa-f0-9]{32}\.(?:jpg|png|ref))$").unwrap()
    });
    static RESPONSE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:gpui-)?[A-Fa-f0-9]{32,64}\.json$").unwrap());
    for (name, pattern, limit) in [
        ("posters", &POSTER, LIMIT),
        ("metadata-http-cache", &RESPONSE, 8 * DAY),
    ] {
        let folder = root.join(name);
        if !fs::symlink_metadata(&folder).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        for file in fs::read_dir(folder).into_iter().flatten().flatten() {
            if !file.file_type().is_ok_and(|kind| kind.is_file())
                || !pattern.is_match(&file.file_name().to_string_lossy())
            {
                continue;
            }
            if let Ok(then) = file.metadata().and_then(|m| m.modified())
                && then
                    .elapsed()
                    .is_ok_and(|age| age.as_millis() >= limit as u128)
            {
                let _ = fs::remove_file(file.path());
            }
        }
    }
}

impl Library {
    pub(crate) fn expire_metadata(&self, db: &mut Connection) -> Result<()> {
        let mut last = self
            .retention_checked
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = chrono::Utc::now().timestamp_millis();
        if (0..3_600_000).contains(&(now - *last)) {
            return Ok(());
        }
        if *last == 0 {
            repair::import(self, db)?;
        }
        sweep_database(db, now, false)?;
        for path in repair::BACKUPS
            .map(|backup| self.root.join(backup))
            .into_iter()
            .chain(repair::previous_upgrades(&self.root))
        {
            if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
                && let Ok(mut copy) = Connection::open_with_flags(
                    path,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                        | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
                )
            {
                // Older backups may predate hierarchy tables. An unavailable
                // backup should never prevent access to the active library.
                let _ = copy.busy_timeout(std::time::Duration::ZERO);
                let _ = repair::track_legacy(&mut copy)
                    .and_then(|()| sweep_database(&mut copy, now, true));
            }
        }
        clean_cache(&self.root);
        *last = now;
        Ok(())
    }
}
