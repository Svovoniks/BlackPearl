use super::*;
use std::fs;

fn wpf(root: &Path, title: &str) -> Result<Connection> {
    let db = Connection::open(root.join("library.db"))?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA wal_autocheckpoint=0;
         CREATE TABLE media(id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL, json TEXT NOT NULL);
         CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
         INSERT INTO settings VALUES ('position:film','100');",
    )?;
    db.execute(
        "INSERT INTO media VALUES ('film','film.mkv',json_object('id','film','path','film.mkv','title',?1))",
        [title],
    )?;
    Ok(db)
}

fn check(path: &Path, position: &str, title: &str) -> Result<()> {
    let db = read_only(path)?;
    assert_eq!(
        store::setting(&db, "position:film")?.as_deref(),
        Some(position)
    );
    let value: String =
        db.query_row("SELECT json_extract(json,'$.title') FROM media", [], |r| {
            r.get(0)
        })?;
    assert_eq!(value, title);
    assert_eq!(store::setting(&db, "gpui-library-import")?, None);
    Ok(())
}

#[test]
fn retry_includes_later_wpf_settings_and_media_in_wal() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = wpf(root, "First")?;
    let latest = root.join(PRE_UPGRADE);
    Library::backup_for_upgrade(root)?;
    check(&latest, "100", "First")?;
    let before = fs::read(root.join("library.db"))?;
    store::put(&db, "position:film", "200")?;
    db.execute(
        "UPDATE media SET json=json_set(json,'$.title','Second')",
        [],
    )?;
    assert_eq!(fs::read(root.join("library.db"))?, before);
    let wal = fs::read(root.join("library.db-wal"))?;
    // Both the UI and a phone host can retry the same interrupted upgrade.
    std::thread::scope(|s| -> Result<()> {
        let phone = s.spawn(|| Library::backup_for_upgrade(root));
        Library::backup_for_upgrade(root)?;
        phone.join().unwrap()
    })?;
    check(&latest, "200", "Second")?;
    let history = previous_upgrades(root).collect::<Vec<_>>();
    assert_eq!(history.len(), 1);
    check(&history[0], "100", "First")?;
    check(&root.join("library.db"), "200", "Second")?;
    assert_eq!(fs::read(root.join("library.db"))?, before);
    assert_eq!(fs::read(root.join("library.db-wal"))?, wal);
    Ok(())
}

#[test]
fn retry_preserves_an_existing_standalone_wal_mode_database_byte_for_byte() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    drop(wpf(root, "First")?);
    let source = root.join("library.db");
    let latest = root.join(PRE_UPGRADE);
    fs::copy(&source, &latest)?;
    let original = fs::read(&latest)?;
    let db = Connection::open(&source)?;
    db.execute_batch("PRAGMA journal_mode=DELETE;")?;
    store::put(&db, "position:film", "300")?;
    Library::backup_for_upgrade(root)?;
    assert!(!root.join(format!("{PRE_UPGRADE}-wal")).exists());
    assert!(!root.join(format!("{PRE_UPGRADE}-shm")).exists());
    check(&latest, "300", "First")?;
    let history = previous_upgrades(root).collect::<Vec<_>>();
    assert_eq!(history.len(), 1);
    assert_eq!(fs::read(&history[0])?, original);
    Ok(())
}

#[test]
fn restored_wpf_database_gets_a_new_snapshot_and_older_copies_expire_metadata() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = wpf(root, "First")?;
    store::put(
        &db,
        "wanted:film",
        r#"{"provider":"tmdb","fetchedAt":1,"overview":"Expired"}"#,
    )?;
    Library::backup_for_upgrade(root)?;
    store::put(&db, "gpui-library-import", "1")?;
    drop(db);

    // Restore a different WPF data set beside the earlier recovery point.
    fs::remove_file(root.join("library.db"))?;
    let restored = wpf(root, "Restored")?;
    store::put(&restored, "position:film", "300")?;
    Library::backup_for_upgrade(root)?;
    check(&root.join(PRE_UPGRADE), "300", "Restored")?;
    let history = previous_upgrades(root).collect::<Vec<_>>();
    assert_eq!(history.len(), 1);
    check(&history[0], "100", "First")?;
    let wanted = || -> Result<Value> { store::get_json(&read_only(&history[0])?, "wanted:film") };
    assert_eq!(wanted()?["overview"], "Expired");
    Library::open(root)?.all()?;
    assert!(wanted()?["overview"].is_null());
    check(&history[0], "100", "First")?;
    Ok(())
}

#[test]
fn retry_refuses_orphaned_snapshot_journals_without_losing_either_database() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = wpf(root, "First")?;
    Library::backup_for_upgrade(root)?;
    let latest = root.join(PRE_UPGRADE);
    let original = fs::read(&latest)?;
    store::put(&db, "position:film", "200")?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = root.join(format!("{PRE_UPGRADE}{suffix}"));
        fs::write(&sidecar, b"partial")?;
        assert!(Library::backup_for_upgrade(root).is_err());
        assert_eq!(fs::read(&sidecar)?, b"partial");
        assert_eq!(fs::read(&latest)?, original);
        assert_eq!(previous_upgrades(root).count(), 0);
        fs::remove_file(sidecar)?;
    }
    check(&root.join("library.db"), "200", "First")?;
    Ok(())
}
