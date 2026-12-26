//! Import early desktop libraries once on the background catalog reader. Keep
//! file IDs, queue references, playback settings and explicitly merged shows.
use super::*;
use serde_json::json;
use std::fs;

#[cfg(test)]
mod upgrade_tests;

pub(super) const PRE_UPGRADE: &str = "library-before-rust-v1.db";
const PREVIOUS: &str = "library-before-rust-v1-previous-";
pub(super) const BACKUPS: [&str; 4] = [
    "library-before-grouping-repair-v1.db",
    "library-before-metadata-repair-v1.db",
    "library-before-filename-reader-v1.db",
    PRE_UPGRADE,
];

impl Library {
    /// The Windows update reuses the original database in place. Capture a
    /// complete SQLite snapshot before Library::open runs any schema changes.
    /// This also covers hourly checks and phone hosts started before the UI.
    pub(crate) fn backup_for_upgrade(root: &Path) -> Result<()> {
        let path = root.join("library.db");
        if !path.try_exists()? {
            return Ok(());
        }
        let db = read_only(&path)?;
        ensure!(
            db.table_exists(None, "settings")? && db.table_exists(None, "media")?,
            "The existing library is missing required tables. Restore library.db from a backup."
        );
        if store::setting(&db, "gpui-library-import")?.is_none() {
            upgrade_snapshot(root, &path, &db)
                .with_context(|| format!("Saving a pre-upgrade copy in {}", root.display()))?;
        }
        Ok(())
    }
}

fn read_only(path: &Path) -> Result<Connection> {
    use rusqlite::OpenFlags;
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?)
}

fn verify_snapshot(path: &Path) -> Result<()> {
    let db = read_only(path)?;
    let check: String = db.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    ensure!(
        check == "ok" && db.table_exists(None, "settings")? && db.table_exists(None, "media")?,
        "The database backup could not be verified."
    );
    Ok(())
}

pub(super) fn backup(library: &Library, db: &Connection, name: &str) -> Result<()> {
    snapshot(&library.root, db, name)
}

fn prepare_snapshot(root: &Path, db: &Connection) -> Result<tempfile::TempPath> {
    let partial = tempfile::NamedTempFile::new_in(root)?.into_temp_path();
    // VACUUM INTO includes committed rows still held in the WAL.
    db.execute(
        "VACUUM INTO ?1",
        [partial.to_str().context("Invalid backup path")?],
    )?;
    verify_snapshot(&partial)?;
    fs::File::options().write(true).open(&partial)?.sync_all()?;
    Ok(partial)
}

fn snapshot(root: &Path, db: &Connection, name: &str) -> Result<()> {
    let destination = root.join(name);
    if destination.try_exists()? {
        return verify_snapshot(&destination);
    }
    let partial = prepare_snapshot(root, db)?;
    match partial.persist_noclobber(&destination) {
        Ok(_) => Ok(()),
        // A phone host and the UI can start at the same time.
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
            verify_snapshot(&destination)
        }
        Err(e) => Err(e.into()),
    }
}

fn digest(path: &Path) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut hash)?;
    Ok(hash.finalize().into())
}

pub(super) fn previous_upgrades(root: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let id = name.to_str()?.strip_prefix(PREVIOUS)?.strip_suffix(".db")?;
            (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| entry.path())
        })
}

// A journal alongside the recovery copy could contain pending changes or
// be replayed against the replacement. Never rename just one of those files.
fn check_sidecars(root: &Path) -> Result<()> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = root.join(format!("{PRE_UPGRADE}{suffix}"));
        ensure!(
            fs::symlink_metadata(&sidecar).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
            "Close any open recovery copy and check {} before upgrading.",
            sidecar.display()
        );
    }
    Ok(())
}

fn upgrade_snapshot(root: &Path, path: &Path, db: &Connection) -> Result<()> {
    use rusqlite::{OpenFlags, config::DbConfig};
    // Serialize the UI, phone host and WPF writers. VACUUM INTO needs a
    // separate connection outside the transaction. This one never writes.
    let mut lock = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    lock.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    lock.busy_timeout(std::time::Duration::from_secs(15))?;
    let guard = lock.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if store::setting(&guard, "gpui-library-import")?.is_some() {
        return Ok(());
    }

    let destination = root.join(PRE_UPGRADE);
    let partial = prepare_snapshot(root, db)?;
    check_sidecars(root)?;
    if !destination.try_exists()? {
        partial.persist_noclobber(destination)?;
        return Ok(());
    }

    // A failed attempt or a restored WPF profile can leave a valid but
    // outdated recovery copy. Keep the old one until both saves succeed.
    ensure!(
        fs::symlink_metadata(&destination)?.is_file(),
        "Expected a regular recovery copy."
    );
    let old = digest(&destination)?;
    if old == digest(&partial)? {
        return Ok(());
    }
    // Even a read-only SQLite connection can create WAL sidecars. Verify
    // the old bytes in isolation so an invalid backup stays untouched.
    let staging = tempfile::tempdir_in(root)?;
    let mut previous = tempfile::NamedTempFile::new_in(&staging)?;
    std::io::copy(&mut fs::File::open(&destination)?, &mut previous)?;
    previous.as_file().sync_all()?;
    let previous = previous.into_temp_path();
    ensure!(
        digest(&previous)? == old,
        "The previous recovery copy changed during upgrade."
    );
    verify_snapshot(&previous)?;
    check_sidecars(root)?;
    let name = format!("{PREVIOUS}{}.db", uuid::Uuid::new_v4().simple());
    previous.persist_noclobber(root.join(name))?;
    partial.persist(destination)?;
    Ok(())
}

fn tmdb(url: Option<&str>) -> bool {
    url.and_then(|s| url::Url::parse(s).ok()).is_some_and(|u| {
        matches!(
            u.host_str(),
            Some("www.themoviedb.org" | "themoviedb.org" | "image.tmdb.org")
        )
    })
}

fn snapshots(item: &MediaItem, parsed: &MediaItem) -> Result<Value> {
    let source = serde_json::to_value(item)?;
    let baseline = serde_json::to_value(parsed)?;
    let mut fields = item.tmdb_fields.as_object().cloned().unwrap_or_default();
    let mut add = |name: &str, at: i64| {
        if fields.contains_key(name)
            || item
                .local_metadata_fields
                .iter()
                .any(|s| s.eq_ignore_ascii_case(name))
        {
            return;
        }
        let (value, original) = if let Some(key) = name.strip_prefix("providerIds.") {
            (&source["providerIds"][key], &baseline["providerIds"][key])
        } else {
            (&source[name], &baseline[name])
        };
        if !value.is_null() && value != original {
            fields.insert(
                name.to_owned(),
                json!({"value":value.to_string(),"original":original.to_string(),"fetchedAt":at}),
            );
        }
    };
    if item.metadata_provider.as_deref() == Some("tmdb") {
        for key in [
            "title",
            "providerTitle",
            "series",
            "kind",
            "year",
            "overview",
            "originalTitle",
            "genres",
            "cast",
            "rating",
            "metadataKind",
            "metadataType",
            "metadataProvider",
            "metadataId",
        ] {
            add(key, item.artwork_fetched_at);
        }
        for key in item.provider_ids.keys() {
            add(&format!("providerIds.{key}"), item.artwork_fetched_at);
        }
    }
    let season = tmdb(item.season_source.as_deref());
    let episode = tmdb(item.episode_source.as_deref());
    if season || episode {
        for key in [
            "season",
            "episode",
            "episodeEnd",
            "absoluteEpisode",
            "absoluteEpisodeEnd",
            "seasonTitle",
            "seasonOverview",
            "episodeTitle",
            "episodeOverview",
            "airDate",
            "runtimeMinutes",
            "seasonSource",
            "episodeSource",
            "numberingSource",
            "numberingOrder",
            "airsBeforeSeason",
            "airsBeforeEpisode",
            "airsAfterSeason",
        ] {
            add(key, item.metadata_fetched_at);
        }
    }
    if tmdb(item.poster_source.as_deref()) {
        for key in ["poster", "seriesPoster", "posterSource"] {
            add(key, item.artwork_fetched_at);
        }
    }
    if season {
        add("seasonPoster", item.metadata_fetched_at);
    }
    if episode {
        add("episodePoster", item.metadata_fetched_at);
        add("episodePosterQualityPath", item.metadata_fetched_at);
    }
    Ok(if fields.is_empty() {
        Value::Null
    } else {
        Value::Object(fields)
    })
}

pub(super) fn track_legacy(db: &mut Connection) -> Result<()> {
    let mut files = local::Files::default();
    let mut updates = Vec::new();
    {
        let mut stmt=db.prepare("SELECT id,json FROM media WHERE coalesce(json_extract(json,'$.tmdbRetentionVersion'),0)=0 AND
          (json_extract(json,'$.metadataProvider')='tmdb' OR json LIKE '%themoviedb.org%' OR json LIKE '%image.tmdb.org%')")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let raw: String = row.get(1)?;
            let item: MediaItem = serde_json::from_str(&raw)?;
            let path = Path::new(&item.path);
            let parsed = if item.is_virtual {
                MediaItem {
                    title: "Unavailable episode".into(),
                    kind: item.kind.clone(),
                    ..Default::default()
                }
            } else if path.is_absolute() && !import::foreign(&item.path) {
                names::parse(
                    path,
                    None,
                    item.source_library_kind.as_deref().unwrap_or("Mixed"),
                    &mut files,
                )
            } else {
                // Do not consult a relative path or another OS's drive.
                MediaItem {
                    title: names::stem(Path::new(
                        item.path.rsplit(['/', '\\']).next().unwrap_or_default(),
                    ))
                    .into(),
                    kind: item.kind.clone(),
                    ..Default::default()
                }
            };
            let fields = snapshots(&item, &parsed)?;
            updates.push((id, raw, item, fields));
        }
    }
    if updates.is_empty() {
        return Ok(());
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let shows = tx.table_exists(None, "shows")?;
    let seasons = tx.table_exists(None, "seasons")?;
    for (id, raw, item, fields) in updates {
        let mut node: Value = serde_json::from_str(&raw)?;
        node["tmdbRetentionVersion"] = json!(1);
        node["tmdbFields"] = fields.clone();
        if tx.execute(
            "UPDATE media SET json=?1 WHERE id=?2 AND json=?3",
            params![node.to_string(), id, raw],
        )? == 0
        {
            continue;
        }
        for (table, key, mapping) in [
            ("shows", item.show_id.filter(|_| shows), retention::SHOW),
            (
                "seasons",
                item.season_id.filter(|_| seasons),
                retention::SEASON,
            ),
        ] {
            let Some(key) = key else {
                continue;
            };
            if let Some(json) = tx
                .query_row(
                    &format!("SELECT json FROM {table} WHERE id=?1"),
                    [&key],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
            {
                let mut hierarchy: Value = serde_json::from_str(&json)?;
                let mut tracked = Value::Null;
                retention::transfer(&fields, &mut tracked, mapping, true);
                for (name, field) in tracked.as_object().into_iter().flatten() {
                    if hierarchy["tmdbFields"][name].is_null() {
                        hierarchy["tmdbFields"][name] = field.clone();
                    }
                }
                tx.execute(
                    &format!("UPDATE {table} SET json=?1 WHERE id=?2"),
                    params![hierarchy.to_string(), key],
                )?;
            }
        }
    }
    Ok(tx.commit()?)
}

pub(crate) fn wikipedia_lead_year(text: Option<&str>) -> Option<i32> {
    static DATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(?:is|was)\s+(?:an?\s+)?((?:19|20)\d{2})\b|\b((?:19|20)\d{2})\s*(?:года|г\.)",
        )
        .unwrap()
    });
    DATE.captures(text?)
        .and_then(|c| c.get(1).or_else(|| c.get(2))?.as_str().parse().ok())
}

fn repair_wikipedia(item: &MediaItem, files: &mut local::Files) -> Option<MediaItem> {
    if item.series.is_some()
        || item.locked("Year")
        || item.metadata_provider.as_deref() != Some("wikipedia")
    {
        return None;
    }
    let expected = item.year?;
    let path = Path::new(&item.path);
    let parsed = (path.is_absolute() && !import::foreign(&item.path)).then(|| {
        names::parse(
            path,
            None,
            item.source_library_kind.as_deref().unwrap_or("Mixed"),
            files,
        )
    });
    let source_year = parsed.as_ref().and_then(|p| p.year);
    let wrong_title = source_year.is_some_and(|year| year.abs_diff(expected) > 1);
    let wrong_match = wikipedia_lead_year(item.overview.as_deref())
        .is_some_and(|year| year.abs_diff(expected) > 1);
    if !wrong_match && !wrong_title {
        return None;
    }
    let mut fixed = item.clone();
    if wrong_title {
        fixed.title.clone_from(&parsed.as_ref()?.title);
    }
    fixed.year = source_year.or(item.year);
    fixed.metadata_provider = None;
    fixed.metadata_id = None;
    fixed.metadata_kind = None;
    fixed.metadata_type = None;
    fixed.provider_ids.clear();
    fixed.provider_title = None;
    if !item.locked("Overview") {
        fixed.overview = None;
    }
    if !item.locked("Poster") && item.poster_source.as_deref() != Some("Local artwork") {
        fixed.poster = parsed.and_then(|p| p.poster);
        fixed.poster_source = None;
    }
    fixed.metadata_fetched_at = 0;
    fixed.artwork_fetched_at = 0;
    Some(fixed)
}

pub(super) fn can_regroup(item: &MediaItem) -> bool {
    !item.is_virtual
        && !item.is_music()
        && !item.matched
        && ![
            "Title",
            "Kind",
            "Season",
            "Episode",
            "ShowId",
            "ProviderIds",
            "MetadataType",
        ]
        .iter()
        .any(|field| item.locked(field))
}

pub(super) fn import(library: &Library, db: &mut Connection) -> Result<()> {
    let legacy = store::setting(db, "gpui-library-import")?.is_none();
    let release = store::setting(db, "release-folder-hierarchy-version")?;
    let wiki = store::setting(db, "wikipedia-numbered-episode-repair")?;
    // A current WPF library already resolved its hierarchy. Missing values
    // on those records aren't permission to derive a different show from disk.
    let hierarchy_pending = store::setting(db, "hierarchy-version")?.as_deref() != Some("1");
    let releases = release.as_deref() != Some("3") && (legacy || release.is_some());
    let numbered = wiki.as_deref() != Some("1") && (legacy || wiki.is_some());
    let pending = |key: &str| -> Result<bool> {
        let version = store::setting(db, key)?;
        Ok(version.as_deref() != Some("1") && (legacy || version.is_some()))
    };
    let identity = pending("metadata-identity-repair")?;
    let adaptation = pending("adaptation-confidence-version")?;
    if legacy && store::setting(db, "tmdb-retention-version")?.as_deref() != Some("1") {
        track_legacy(db)?;
    }
    if (!legacy || !hierarchy_pending) && !releases && !numbered && !identity && !adaptation {
        if legacy {
            store::put(db, "gpui-library-import", "1")?;
        }
        return Ok(());
    }
    let mut roots: Vec<LibraryFolder> = store::get_json(db, "folders").unwrap_or_default();
    roots.sort_by_key(|r| std::cmp::Reverse(r.path.len()));
    let mut files = local::Files::default();
    let mut changes = Vec::new();
    let mut remapped = HashMap::new();
    let mut identity_repaired = false;
    let mut regroup = false;
    let items = store::read_catalog(db)?;
    for item in &items {
        if item.is_extra || !can_regroup(item) {
            continue;
        }
        let recheck_adaptation = adaptation
            && item.metadata_kind.as_deref() == Some("Show")
            && (item.kind == "Anime"
                || item.source_library_kind.as_deref() == Some("Anime")
                || item
                    .path
                    .split(['/', '\\'])
                    .any(|s| s.eq_ignore_ascii_case("anime")));
        let release = releases
            && item.series_path.as_deref().is_some_and(|dir| {
                names::release_folder(Path::new(dir))
                    && item.show_key() == format!("show-{}", hash(&path_key(dir)))
            });
        let missing = hierarchy_pending
            && item.series.is_some()
            && (item.show_id.is_none() || item.season_id.is_none());
        let wiki = numbered
            && item.metadata_provider.as_deref() == Some("wikipedia")
            && item.metadata_type.as_deref() == Some("movie");
        let hierarchy = release || missing || wiki;
        let mut updated = item.clone();
        if recheck_adaptation {
            updated.artwork_fetched_at = 0;
            updated.metadata_fetched_at = 0;
        }
        if !hierarchy && !identity && !recheck_adaptation {
            continue;
        }
        let path = Path::new(&item.path);
        let root = roots.iter().find(|r| path.starts_with(&r.path));
        if hierarchy && path.is_absolute() && !import::foreign(&item.path) {
            let kind = root
                .map(|f| f.kind.as_str())
                .or(item.source_library_kind.as_deref())
                .unwrap_or(&item.kind);
            let parsed = names::parse(path, root.map(|r| Path::new(&r.path)), kind, &mut files);
            if wiki && parsed.series.is_some() && parsed.episode.is_some() {
                updated.series = parsed.series;
                updated.title = parsed.title;
                updated.kind = parsed.kind;
                updated.season = parsed.season;
                updated.episode = parsed.episode;
                updated.episode_end = parsed.episode_end;
                updated.show_id = parsed.show_id;
                updated.series_path = parsed.series_path;
                updated.provider_ids.remove("wikipedia");
                updated.metadata_provider = None;
                updated.metadata_id = None;
                updated.provider_title = None;
                updated.poster_source = None;
                updated.metadata_kind = None;
                updated.metadata_type = None;
                updated.metadata_fetched_at = 0;
                updated.artwork_fetched_at = 0;
            } else if (release || missing && item.show_id.is_none()) && parsed.series.is_some() {
                if release
                    && item.series_path.as_deref().is_some_and(|s| {
                        normalized(names::name(Path::new(s))) == normalized(item.shown_title())
                    })
                {
                    updated.series = parsed.series;
                    updated.title = parsed.title;
                }
                updated.series_path = parsed.series_path;
                updated.show_id = parsed.show_id;
                if parsed.source_part.is_some() {
                    updated.source_part = parsed.source_part;
                    updated.source_part_episode = parsed.source_part_episode;
                    updated.source_part_episode_end = parsed.source_part_episode_end;
                    updated.season = parsed.season;
                    updated.episode = parsed.episode;
                    updated.episode_end = parsed.episode_end;
                    updated.absolute_episode = parsed.absolute_episode;
                    updated.absolute_episode_end = parsed.absolute_episode_end;
                    updated.numbering_order = parsed.numbering_order;
                    updated.metadata_fetched_at = 0;
                }
            }
        }
        if hierarchy {
            updated.ensure_identity();
            regroup |= *item != updated;
        }
        if identity && let Some(fixed) = repair_wikipedia(&updated, &mut files) {
            updated = fixed;
            identity_repaired = true;
        }
        if *item != updated {
            if release {
                remapped.insert(item.show_key(), updated.show_key());
            }
            changes.push((item, updated));
        }
    }
    for item in items.iter().filter(|i| i.is_virtual && !i.locked("ShowId")) {
        if let Some(target) = remapped.get(&item.show_key()) {
            let mut updated = item.clone();
            updated.show_id = Some(target.clone());
            changes.push((item, updated));
        }
    }
    if regroup {
        backup(library, db, BACKUPS[0])?;
    }
    if identity_repaired {
        backup(library, db, BACKUPS[1])?;
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !changes.is_empty() {
        ensure!(
            items == store::read_catalog(&tx)?,
            "Library changed during import. Please try again."
        );
        for (previous, updated) in changes {
            store::write(&tx, updated, Some(previous))?;
        }
        if regroup {
            let options: Value = store::get_json(&tx, "metadata-options")?;
            grouping::settle(&tx, options["combineShowFolders"] != false, true)?;
            store::clean_hierarchy(&tx)?;
        }
    }
    if releases {
        store::put(&tx, "release-folder-hierarchy-version", "3")?;
    }
    if numbered {
        store::put(&tx, "wikipedia-numbered-episode-repair", "1")?;
    }
    if identity {
        store::put(&tx, "metadata-identity-repair", "1")?;
    }
    if adaptation {
        store::put(&tx, "adaptation-confidence-version", "1")?;
    }
    store::put(&tx, "gpui-library-import", "1")?;
    Ok(tx.commit()?)
}

/// Re-evaluate a physical file when an old desktop library marked its
/// readings as pending. A weak number cannot discard a known film. Keep
/// resolved numbering when the underlying part or absolute number agrees.
pub(super) fn reread(old: &MediaItem, parsed: &MediaItem) -> Result<MediaItem> {
    let episodic = parsed.episode.is_some()
        || parsed.source_part_episode.is_some()
        || parsed.air_date.is_some();
    let film = old.metadata_type.as_deref() == Some("movie");
    let show = old.metadata_type.as_deref() == Some("tv");
    let special = parsed.season == Some(0) && old.season.is_some_and(|n| n > 0);
    let verified_part = show && parsed.series.is_none() && parsed.film_part().is_some();
    if film && parsed.series.is_some() && (!episodic || parsed.numbering_source.is_none())
        || verified_part
    {
        return Ok(old.clone());
    }
    let contradiction = film && parsed.series.is_some() && episodic
        || show
            && special
            && parsed
                .series
                .as_ref()
                .zip(old.series.as_ref())
                .is_some_and(|(a, b)| normalized(a) != normalized(b))
        || show
            && parsed.series.is_none()
            && parsed.year.is_some()
            && !parsed.is_extra
            && !parsed.is_bonus;
    let mut item = old.clone();
    if contradiction {
        item.metadata_kind = None;
        item.metadata_type = None;
        item.metadata_provider = None;
        item.metadata_id = None;
        item.provider_ids.clear();
        item.provider_title = None;
        item.artwork_fetched_at = 0;
        item.metadata_fetched_at = 0;
        if !old.locked("Overview") {
            item.overview = None;
        }
        if !old.locked("Poster") && old.poster_source.as_deref() != Some("Local artwork") {
            item.poster = None;
            item.series_poster = None;
            item.poster_source = None;
        }
    }
    if item.metadata_id.is_none() {
        item.title.clone_from(&parsed.title);
        item.kind.clone_from(&parsed.kind);
        item.series.clone_from(&parsed.series);
        if !old.locked("Year") {
            item.year = parsed.year.or_else(|| parsed.series.as_ref().and(old.year));
        }
    }
    if parsed.series.is_some() || item.metadata_id.is_none() {
        item.show_id.clone_from(&parsed.show_id);
        item.series_path.clone_from(&parsed.series_path);
        item.season_id = None;
    }
    let same = !special
        && !contradiction
        && (old.absolute_episode.is_some()
            && old.absolute_episode == parsed.absolute_episode.or(parsed.episode)
            && old.absolute_episode_end == parsed.absolute_episode_end.or(parsed.episode_end)
            || old.source_part_episode.is_some()
                && old.source_part_episode == parsed.source_part_episode
                && old.source_part == parsed.source_part
            || old.season == parsed.season
                && old.episode == parsed.episode
                && old.episode_end == parsed.episode_end);
    if !same && (parsed.series.is_some() || item.metadata_id.is_none()) {
        item.season = parsed.season;
        item.episode = parsed.episode;
        item.episode_end = parsed.episode_end;
        item.absolute_episode = parsed.absolute_episode;
        item.absolute_episode_end = parsed.absolute_episode_end;
        item.source_part = parsed.source_part;
        item.source_part_episode = parsed.source_part_episode;
        item.source_part_episode_end = parsed.source_part_episode_end;
        if !old.locked("NumberingOrder")
            && old.numbering_order != "dvd"
            && !old.numbering_order.starts_with("group:")
        {
            item.numbering_order.clone_from(&parsed.numbering_order);
        }
        item.numbering_source.clone_from(&parsed.numbering_source);
        if !old.locked("EpisodeTitle") {
            item.episode_title.clone_from(&parsed.episode_title);
        }
        if !old.locked("EpisodeOverview") {
            item.episode_overview = None;
        }
        if !old.locked("EpisodePoster") {
            item.episode_poster = None;
            item.episode_poster_quality_path = None;
        }
        if !old.locked("AirDate") {
            item.air_date.clone_from(&parsed.air_date);
        }
        if !["EpisodeTitle", "EpisodeOverview", "EpisodePoster"]
            .iter()
            .any(|key| old.locked(key))
        {
            item.episode_source = None;
        }
        if parsed.season != old.season {
            if !old.locked("SeasonTitle") {
                item.season_title = None;
            }
            if !old.locked("SeasonOverview") {
                item.season_overview = None;
            }
            if !old.locked("SeasonPoster") {
                item.season_poster = None;
            }
            if !old.locked("SeasonTitle") && !old.locked("SeasonOverview") {
                item.season_source = None;
            }
        }
        item.metadata_fetched_at = 0;
    }
    if let Some(fields) = item.tmdb_fields.as_object_mut() {
        let baseline = serde_json::to_value(parsed)?;
        for name in [
            "title",
            "series",
            "kind",
            "year",
            "season",
            "episode",
            "episodeEnd",
            "absoluteEpisode",
            "absoluteEpisodeEnd",
            "episodeTitle",
            "airDate",
            "numberingSource",
            "numberingOrder",
        ] {
            if let Some(field) = fields.get_mut(name).filter(|v| v["original"].is_string()) {
                field["original"] = Value::String(baseline[name].to_string());
            }
        }
    }
    Ok(item)
}
