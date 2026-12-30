use super::*;
use std::fs;

#[test]
fn batched_decoding_keeps_query_order_and_reports_the_first_invalid_row() -> Result<()> {
    let db = Connection::open_in_memory()?;
    let mut query = db.prepare(
        "WITH RECURSIVE ids(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM ids WHERE i<1030)
         SELECT CAST(i AS TEXT), CAST(i AS TEXT) FROM ids ORDER BY i",
    )?;
    let kept = store::decode_rows(query.query([])?, |id, json| {
        assert_eq!(id, json);
        let n = json.parse::<usize>()?;
        Ok((n.is_multiple_of(3)).then_some(n))
    })?;
    assert_eq!(kept, (0..=1030).step_by(3).collect::<Vec<_>>());
    let result = store::decode_rows(query.query([])?, |id, _| {
        ensure!(id != "513" && id != "900", "Invalid row {id}");
        Ok(Some(id))
    });
    assert_eq!(result.unwrap_err().to_string(), "Invalid row 513");
    Ok(())
}

#[cfg(feature = "desktop-interop")]
#[tokio::test]
#[ignore = "run scripts/check-gpui-interop.py with .NET 10"]
async fn desktop_interop_library_round_trip() -> Result<()> {
    use crate::interop::Desktop;
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    Desktop::start("seed", root, "").finish().await;
    let original = root.join("original");
    // Test the direct update separately from the cross-machine import. The
    // former keeps device preferences and leaves artwork in the same place.
    let upgrade = tempfile::tempdir()?;
    Desktop::start("seed", upgrade.path(), "").finish().await;
    let existing = upgrade.path().join("original");
    Library::backup_for_upgrade(&existing)?;
    let upgraded = Library::open(&existing)?;
    let existing_items = upgraded.all()?;
    assert_eq!(existing_items.len(), 4);
    let film = existing_items.iter().find(|row| row.id == "film").unwrap();
    assert_eq!(film.position_ms, 90876);
    assert_eq!(
        film.poster.as_deref().map(Path::new),
        Some(existing.join("posters/cover.png").as_path())
    );
    assert_eq!(upgraded.setting("phoneRemote")?.as_deref(), Some("on"));
    assert_eq!(upgraded.queues()?[0].media_ids, ["ep2", "film", "ep2"]);
    let backup = Connection::open(existing.join(repair::PRE_UPGRADE))?;
    assert_eq!(store::setting(&backup, "gpui-library-import")?, None);
    assert_eq!(store::read_catalog(&backup)?.len(), 4);

    let imported = root.join("imported");
    let before = fs::read(original.join("library.db"))?;
    assert_eq!(import_profile(&original, &imported, &[])?, 4);
    let library = Library::open(&imported)?;
    assert_eq!(Path::new(&library.folders()?[0].path), root.join("videos"));
    let mut rows: HashMap<_, _> = library
        .all()?
        .into_iter()
        .map(|row| (row.id.clone(), row))
        .collect();
    assert_eq!(rows.len(), 4);
    let mut film = rows.remove("film").unwrap();
    assert_eq!(film.shown_title(), "Гавань");
    assert_eq!(film.position_ms, 90876);
    assert_eq!(film.runtime_minutes, Some(95));
    assert_eq!(
        film.poster.as_deref().map(Path::new),
        Some(imported.join("posters/cover.png").as_path())
    );
    assert_eq!(rows["song"].artist.as_deref(), Some("Quartet"));
    assert_eq!(rows["ep1"].position_ms, 54321);
    assert!(rows["ep1"].watched);
    assert_eq!(rows["ep1"].show_key(), rows["ep2"].show_key());
    assert_eq!(rows["ep2"].season_title.as_deref(), Some("First"));
    assert_eq!(rows["ep2"].provider_id("tvmaze").as_deref(), Some("123"));
    film.overview = Some("New overview".into());
    library.save(&film)?;
    let mut episode = rows.remove("ep2").unwrap();
    episode.episode_title = Some("Finale".into());
    library.save(&episode)?;
    library.mark_watched("ep2", true)?;
    library.save_progress("film", 102030, 5700000, false)?;
    let mut queues = library.queues()?;
    assert_eq!(queues[0].media_ids, ["ep2", "film", "ep2"]);
    queues[0].media_ids.push("ep1".into());
    library.set_queues(&queues)?;
    Desktop::start("verify", root, "").finish().await;
    assert!(
        fs::read(original.join("library.db"))? == before,
        "Changed the original library"
    );
    Ok(())
}

#[test]
fn direct_upgrade_captures_committed_wal_and_leaves_current_wpf_identities_alone() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = root.join("library.db");
    let backup = root.join(repair::PRE_UPGRADE);
    let db = Connection::open(&path)?;
    db.execute_batch(r#"
        PRAGMA journal_mode=WAL;
        PRAGMA wal_autocheckpoint=0;
        CREATE TABLE media(id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL, json TEXT NOT NULL);
        CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
        INSERT INTO settings VALUES
            ('hierarchy-version','1'),('release-folder-hierarchy-version','3'),
            ('wikipedia-numbered-episode-repair','1'),('metadata-identity-repair','1'),
            ('tmdb-retention-version','1'),('adaptation-confidence-version','1'),
            ('filename-reader-version','1'),('position:episode','43120'),('theme','light'),
            ('queues','[{"id":"q","name":"Tonight","mediaIds":["episode","episode"]}]');
        INSERT INTO media VALUES ('episode','a.mkv','{"id":"episode","title":"Chosen title","series":"Chosen show","kind":"Show","path":"a.mkv","episode":1,"season":2,"futureProperty":"keep"}');
    "#)?;
    assert!(root.join("library.db-wal").metadata()?.len() > 0);
    let raw =
        |db: &Connection| db.query_row("SELECT json FROM media", [], |row| row.get::<_, String>(0));
    let before = raw(&db)?;
    Library::backup_for_upgrade(root)?;
    let original = Connection::open(&backup)?;
    assert_eq!(
        store::setting(&original, "position:episode")?.as_deref(),
        Some("43120")
    );
    assert!(!original.table_exists(None, "shows")?);
    assert_eq!(raw(&original)?, before);
    drop(original);
    let upgraded = Library::open(root)?;
    assert_eq!(upgraded.all()?[0].position_ms, 43120);
    assert_eq!(raw(&db)?, before);
    assert_eq!(upgraded.queues()?[0].media_ids, ["episode", "episode"]);
    assert_eq!(upgraded.setting("theme")?.as_deref(), Some("light"));
    upgraded.set_setting("theme", "dark")?;
    Library::backup_for_upgrade(root)?;
    let previous = Connection::open(&backup)?;
    assert_eq!(
        store::setting(&previous, "theme")?.as_deref(),
        Some("light")
    );
    assert_eq!(store::setting(&previous, "gpui-library-import")?, None);
    assert_eq!(raw(&previous)?, before);
    Ok(())
}

#[test]
fn rollback_keeps_recent_season_tracking_even_when_the_id_lives_on_the_show() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Library::open(root.path())?;
    let conn = db.connect()?;
    conn.execute("DELETE FROM settings WHERE key='gpui-library-import'", [])?;
    let recent = chrono::Utc::now().timestamp_millis();
    let season = |at| {
        serde_json::json!({
            "title": "Season 1",
            "tmdbFields": {
                "providerIds.tmdb": {"value":"\"5\"","original":"null","fetchedAt":at},
            },
        })
        .to_string()
    };
    let original = season(recent);
    for (id, json) in [("recent", original.clone()), ("expired", season(1))] {
        conn.execute(
            "INSERT INTO seasons(id,show_id,json) VALUES (?1,'show',?2)",
            params![id, json],
        )?;
    }
    Library::backup_for_upgrade(root.path())?;
    db.all()?;
    let backup = Connection::open(root.path().join(repair::PRE_UPGRADE))?;
    let row = |db: &Connection, id: &str| {
        db.query_row("SELECT json FROM seasons WHERE id=?1", [id], |r| {
            r.get::<_, String>(0)
        })
    };
    assert_eq!(row(&backup, "recent")?, original);
    // Active maintenance follows WPF, and expired data is removed from both copies.
    for (db, id) in [(&conn, "recent"), (&conn, "expired"), (&backup, "expired")] {
        let json: Value = serde_json::from_str(&row(db, id)?)?;
        assert_eq!(json["title"], "Season 1");
        assert!(json["tmdbFields"].is_null());
    }
    Ok(())
}

#[test]
fn direct_upgrade_refuses_broken_database_or_incomplete_backup() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = root.join("library.db");
    let backup = root.join(repair::PRE_UPGRADE);
    Library::backup_for_upgrade(root)?;
    assert!(!path.exists());
    fs::write(&path, b"invalid")?;
    assert!(Library::backup_for_upgrade(root).is_err());
    assert_eq!(fs::read(&path)?, b"invalid");
    assert!(!backup.exists());
    fs::remove_file(&path)?;
    let library = Library::open(root)?;
    Library::backup_for_upgrade(root)?;
    assert!(!backup.exists());
    library
        .connect()?
        .execute("DELETE FROM settings WHERE key='gpui-library-import'", [])?;
    fs::write(&backup, b"partial")?;
    assert!(Library::backup_for_upgrade(root).is_err());
    assert_eq!(fs::read(&backup)?, b"partial");
    assert_eq!(library.setting("gpui-library-import")?, None);
    Ok(())
}

struct Fixture {
    _scratch: tempfile::TempDir,
    folder: PathBuf,
    library: Library,
}

impl Fixture {
    fn new() -> Result<Self> {
        let scratch = tempfile::tempdir()?;
        let library = Library::open(&scratch.path().join("profile"))?;
        let folder = scratch.path().join("Mixed");
        fs::create_dir(&folder)?;
        let result = Self {
            _scratch: scratch,
            folder,
            library,
        };
        result.library.set_folders(&[result.root("", "Mixed")])?;
        Ok(result)
    }

    // Build the same native path strings that a directory scan returns.
    fn path(&self, relative: &str) -> PathBuf {
        let mut path = self.folder.clone();
        path.extend(Path::new(relative).components());
        path
    }

    fn root(&self, path: &str, kind: &str) -> LibraryFolder {
        LibraryFolder {
            path: self.path(path).to_string_lossy().into_owned(),
            kind: kind.into(),
        }
    }

    fn file(&self, path: &str, data: impl AsRef<[u8]>) -> Result<PathBuf> {
        let file = self.path(path);
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(&file, data)?;
        Ok(file)
    }
}

#[test]
fn desktop_database_retains_metadata_locks_and_external_fields() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // A copy in the current WPF wire format. In particular collection fields
    // are nullable and the hierarchy is authoritative unless a field is locked.
    let db = Connection::open(dir.path().join("library.db"))?;
    db.execute_batch(r#"
        CREATE TABLE media(id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL, json TEXT NOT NULL);
        CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
        CREATE TABLE shows(id TEXT PRIMARY KEY, json TEXT NOT NULL);
        CREATE TABLE seasons(id TEXT PRIMARY KEY, show_id TEXT NOT NULL, json TEXT NOT NULL);
        INSERT INTO media VALUES ('one','one.mkv','{"id":"one","path":"one.mkv","kind":"Show","title":"Old","series":"Old","season":1,"episode":1,"showId":"show","seasonId":"season","genres":null,"cast":null,"providerIds":null,"lockedFields":["Overview"],"localMetadataFields":null,"overview":"Mine","tmdbFields":{"year":{"provider":"tmdb"}},"futureProperty":[42]}');
        INSERT INTO shows VALUES ('show','{"id":"show","kind":"Show","title":"New","overview":"Shared","year":2024,"poster":"poster.jpg","providerIds":{"tmdb":"1"},"numberingOrder":"dvd"}');
        INSERT INTO seasons VALUES ('season','show','{"id":"season","showId":"show","number":1,"title":"First","poster":"season.jpg"}');
        INSERT INTO settings VALUES ('watched:one','true'),('rewatch:one','64000'),('version:show','HQ'),('played:one','123'),('continue-hidden:one','124'),('added:one','110'),('folders','[{"path":"Media"}]'),('queues','[{"name":"Films","id":"q","mediaIds":["one","one"]}]');
    "#)?;
    drop(db);
    let library = Library::open(dir.path())?;
    let item = library.all()?.remove(0);
    assert_eq!(item.shown_title(), "New");
    assert_eq!(item.caption(), "New · S01 E01");
    assert_eq!(item.season_title.as_deref(), Some("First"));
    assert_eq!(item.overview.as_deref(), Some("Mine"));
    assert_eq!(item.numbering_order, "dvd");
    assert_eq!(item.provider_id("tmdb").as_deref(), Some("1"));
    assert_eq!(item.preferred_version.as_deref(), Some("HQ"));
    assert!(item.available && item.watched);
    assert_eq!(
        (
            item.position_ms,
            item.last_played,
            item.hidden_at,
            item.added_at
        ),
        (64_000, 123, 124, 110)
    );
    assert_eq!(library.folders()?[0].kind, "Mixed");
    let queues = library.queues()?;
    assert_eq!(queues[0].media_ids, ["one", "one"]);
    library.set_queues(&queues)?;
    library.save(&item)?;
    let reloaded = Library::open(dir.path())?.all()?.remove(0);
    assert_eq!(reloaded.extra["futureProperty"][0], 42);
    assert_eq!(reloaded.tmdb_fields["year"]["provider"], "tmdb");
    let payload: Value = serde_json::from_str(&library.connect()?.query_row(
        "SELECT json FROM media",
        [],
        |row| row.get::<_, String>(0),
    )?)?;
    assert!(payload.get("positionMs").is_none());
    assert_eq!(payload["showId"], "show");
    Ok(())
}

#[test]
fn normalized_ids_and_film_parts_match_desktop() {
    assert_eq!(hash("abc"), "BA7816BF8F01CFEA414140DE5DAE2223");
    assert_eq!(normalized("Cafe\u{301} · 2"), "café2");
    let mut movie = MediaItem {
        id: "id".into(),
        path: r"C:\Films\Harbor DTS 5.1.mkv".into(),
        title: "Local".into(),
        provider_title: Some("Harbor".into()),
        metadata_provider: Some("tmdb".into()),
        metadata_id: Some(97),
        ..Default::default()
    };
    assert_eq!(movie.shown_name(), "Harbor");
    assert_eq!(
        movie.title_key(),
        format!("film-{}", hash("tmdb:movie:97:0"))
    );
    movie.path = "Harbor CD2.mkv".into();
    assert_eq!(
        movie.title_key(),
        format!("film-{}", hash("tmdb:movie:97:2"))
    );
    movie.provider_title = Some("Harbor 2".into());
    movie.locked_fields.push("Title".into());
    assert_eq!(
        movie.title_key(),
        format!("film-{}", hash("tmdb:movie:97:0"))
    );
    assert_eq!(movie.shown_name(), "Local");
}

#[test]
fn subtitle_files_belong_to_the_longest_sibling_stem() -> Result<()> {
    for (short, long) in [
        ("Home", "Home.Alone"),
        ("Harbor.S01E01", "Harbor.S01E01.E02"),
    ] {
        let f = Fixture::new()?;
        let first = f.file(&format!("{short}.mkv"), "video")?;
        let second = f.file(&format!("{long}.mkv"), "video")?;
        let own = f.file(&format!("Subs/{short}.en.srt"), "")?;
        let other = f.file(&format!("Subs/{long}.fr.srt"), "")?;
        let beside = f.file(&format!("{long}.1080p.fr.srt"), "")?;
        let mut search = tracks::Sidecars::default();
        assert_eq!(subtitle_files(&first), [own.clone()]);
        assert_eq!(shareable_subtitles(&first), [own]);
        assert_eq!(search.list(&first, None), "en");
        let mut expected = [other, beside];
        expected.sort();
        assert_eq!(subtitle_files(&second), expected);
        assert_eq!(shareable_subtitles(&second), expected);
        assert_eq!(search.list(&second, None), "fr");
    }
    Ok(())
}

#[test]
fn subtitle_folders_prefer_exact_punctuation_for_colliding_stems() -> Result<()> {
    let f = Fixture::new()?;
    let episodes = [("Harbor.1-5", "fr"), ("Harbor.1.5", "en")];
    for (name, language) in episodes {
        f.file(&format!("{name}.mp4"), "video")?;
        f.file(&format!("Subs/{name}/{language}.srt"), "")?;
    }
    for with_loose_files in [false, true] {
        if with_loose_files {
            for (name, language) in episodes {
                f.file(&format!("{name}.{language}.srt"), "")?;
            }
        }
        let mut search = tracks::Sidecars::default();
        for (name, language) in episodes {
            let path = f.path(&format!("{name}.mp4"));
            let mut expected = vec![f.path(&format!("Subs/{name}/{language}.srt"))];
            if with_loose_files {
                expected.push(f.path(&format!("{name}.{language}.srt")));
                expected.sort();
            }
            assert_eq!(subtitle_files(&path), expected);
            assert_eq!(shareable_subtitles(&path), expected);
            assert_eq!(search.list(&path, None), language);
        }
    }
    Ok(())
}

#[test]
fn subtitle_sharing_does_not_fall_back_to_a_shorter_dot_prefix() -> Result<()> {
    let f = Fixture::new()?;
    let first = f.file("Harbor.mkv", "video")?;
    let second = f.file("Harbor Lights.mkv", "video")?;
    let caption = f.file("Subtitles/Harbor.Lights.fr.srt", "")?;
    assert!(subtitle_files(&first).is_empty());
    assert!(shareable_subtitles(&first).is_empty());
    assert_eq!(subtitle_files(&second), [caption]);
    assert!(shareable_subtitles(&second).is_empty());
    Ok(())
}

#[test]
fn subtitle_prefix_keeps_separate_numbers_but_rejects_longer_episode_numbers() -> Result<()> {
    let f = Fixture::new()?;
    let first = f.file("Harbor.1.mkv", "video")?;
    let tenth = f.file("Harbor.10.mkv", "video")?;
    let first_sub = f.file("Subs/Harbor.1.1080p.en.srt", "caption")?;
    let tenth_sub = f.file("Subs/Harbor.10.fr.srt", "caption")?;
    assert_eq!(subtitle_files(&first), [first_sub.clone()]);
    assert_eq!(shareable_subtitles(&first), [first_sub]);
    assert_eq!(subtitle_files(&tenth), [tenth_sub]);
    Ok(())
}

#[test]
fn subtitle_folders_and_files_preserve_fractional_episode_numbers() -> Result<()> {
    let f = Fixture::new()?;
    for (number, language) in [("1", "de"), ("1.5", "en"), ("15", "fr")] {
        f.file(&format!("Harbor - {number}.mkv"), "video")?;
        f.file(&format!("Subs/harbor_{number}/{language}.srt"), "caption")?;
        f.file(&format!("Subs/Harbor - {number}.{language}.srt"), "caption")?;
    }
    for (number, language) in [("1", "de"), ("1.5", "en"), ("15", "fr")] {
        let path = f.path(&format!("Harbor - {number}.mkv"));
        let expected = [
            f.path(&format!("Subs/Harbor - {number}.{language}.srt")),
            f.path(&format!("Subs/harbor_{number}/{language}.srt")),
        ];
        assert_eq!(subtitle_files(&path), expected, "{number}");
        assert_eq!(shareable_subtitles(&path), expected, "{number}");
        assert_eq!(tracks::Sidecars::default().list(&path, None), language);
    }
    Ok(())
}

#[test]
fn subtitle_labels_do_not_borrow_another_episode_in_a_partial_season() -> Result<()> {
    for (video, own, other) in [
        ("1.mkv", "1.fr.srt", "10.en.srt"),
        ("01.mp4", "Subs/01.fr.srt", "Subs/02.en.srt"),
        ("01.mp4", "Subs/01.fr.srt", "Subs/02_English.srt"),
        (
            "Harbor.2024.DUAL.S01E1.mkv",
            "Subs/Harbor.2024.S01E1.fr.srt",
            "Subs/Harbor.2024.S01E10.en.srt",
        ),
        (
            "Harbor.2024.DUAL.S01E15.mkv",
            "Subs/Harbor.2024.S01E15.fr.srt",
            "Subs/Harbor.2024.S01E1.5.en.srt",
        ),
        (
            "Harbor.2024.DUAL.S01E1.mkv",
            "Subs/Harbor.2024.S01E1.fr.srt",
            "Subs/Harbor.2024.S01E1.5.en.srt",
        ),
    ] {
        let f = Fixture::new()?;
        let path = f.file(video, "video")?;
        let caption = f.file(own, "caption")?;
        f.file(other, "other")?;
        assert_eq!(subtitle_files(&path), [caption.clone()], "{video}");
        assert_eq!(shareable_subtitles(&path), [caption], "{video}");
        assert_eq!(tracks::Sidecars::default().list(&path, None), "fr");
    }
    Ok(())
}

#[test]
fn subtitle_labels_are_not_shared_across_discs_parts_or_episodes() -> Result<()> {
    for label in [
        "[CD#]",
        "(Part.#)",
        "Disc-#",
        "{Pt #}",
        "Part.#of2",
        "CD#of2",
        "{S01E0#}",
        "H.264.AAC5.1.[Part.#of2]",
        "0#of02",
        "0#",
        "OVA0#",
        "SP0#",
        "0#v2",
        "Chapter0#",
    ] {
        let f = Fixture::new()?;
        f.file("Subs/2_English.srt", "caption")?;
        let part = |n: &str| format!("Harbor.2024.1080p.{}.mkv", label.replace('#', n));
        let first = f.file(&part("1"), "video")?;
        let second = f.file(&part("2"), "video")?;
        for path in [first, second] {
            assert!(subtitle_files(&path).is_empty(), "{label}");
            assert!(shareable_subtitles(&path).is_empty(), "{label}");
            assert!(
                tracks::Sidecars::default().list(&path, None).is_empty(),
                "{label}"
            );
        }
    }
    Ok(())
}

#[test]
fn subtitle_packs_are_not_shared_with_bonus_files() -> Result<()> {
    for extra in [
        "Trailer",
        "Sample",
        "Teaser",
        "NCOP",
        "Deleted.Scenes",
        "Featurette",
        "Bonus",
    ] {
        let f = Fixture::new()?;
        let movie = f.file("Harbor.2024.1080p.mkv", "video")?;
        let clip = f.file(&format!("Harbor.2024.1080p.{extra}.mkv"), "video")?;
        f.file("Subs/2_English.srt", "")?;
        for path in [movie, clip] {
            assert!(subtitle_files(&path).is_empty(), "{extra}");
            assert!(shareable_subtitles(&path).is_empty(), "{extra}");
            assert!(
                tracks::Sidecars::default().list(&path, None).is_empty(),
                "{extra}"
            );
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn subtitle_labels_respect_linked_nomedia_markers_at_both_levels() -> Result<()> {
    let f = Fixture::new()?;
    let video = f.file("Harbor.mkv", "video")?;
    let marker = f.file("hidden", "")?;
    for folder in ["Subs", "Subtitles/Harbor"] {
        f.file(&format!("{folder}/English.srt"), "caption")?;
        std::os::unix::fs::symlink(&marker, f.path(folder).join(".nomedia"))?;
    }
    assert!(subtitle_files(&video).is_empty());
    assert!(shareable_subtitles(&video).is_empty());
    Ok(())
}

#[test]
fn subtitle_folders_are_scoped_to_the_matching_video() -> Result<()> {
    let f = Fixture::new()?;
    let first = f.file("Season/Harbor.S01E01.mp4", b"video")?;
    let next = f.file("Season/Harbor.S01E02.mp4", b"video")?;
    let en = f.file("Season/sUbS/Harbor.S01E01/2_English.srt", "")?;
    let alt = f.file("Season/sUbS/Harbor.S01E01/3_English.srt", "")?;
    let es = f.file("Season/sUbS/harbor s01e02/Spanish.srt", "")?;
    let ru = f.file("Season/subtitles/Harbor.S01E02.ru.ass", "")?;
    for unrelated in [
        "Season/sUbS/4_German.srt",
        "Season/sUbS/Harbor.S01E010/4_German.srt",
        "Season/sUbS/Harbor.S01E01/README.txt",
        "Season/sUbS/Harbor.S01E01/more/4_German.srt",
        "Season/Other/Harbor.S01E01.pl.srt",
    ] {
        f.file(unrelated, "")?;
    }
    assert_eq!(subtitle_files(&first), [en, alt]);
    let mut expected = [es, ru];
    expected.sort();
    assert_eq!(subtitle_files(&next), expected);
    let mut search = tracks::Sidecars::default();
    assert_eq!(search.list(&first, None), "en");
    assert_eq!(search.list(&next, None), "es;ru");
    let db = &f.library;
    assert_eq!(db.scan()?.added, 2);
    for item in db.all()? {
        assert!(item.has_subtitles);
        let expected = if item.episode == Some(1) {
            vec!["en"]
        } else {
            vec!["es", "ru"]
        };
        assert_eq!(item.subtitle_languages, expected);
    }
    Ok(())
}

#[test]
fn movie_subtitle_labels_distinguish_languages_from_unrelated_titles() -> Result<()> {
    let f = Fixture::new()?;
    let movie = f.file("Film/Harbor.2024.DUAL.1080p.mkv", b"video")?;
    let mut expected = Vec::new();
    for (name, code) in [
        ("Subs/2_English.srt", "en"),
        ("Subs/English-SDH.srt", "en"),
        ("Subs/Spanish.spa.srt", "es"),
        ("Subs/Harbor.2024.1080p.SDH.fre.srt", "fr"),
        ("Subs/30_Bokmal.srt", "no"),
        ("Subs/17_Greek.srt", "el"),
        ("Subtitles/pt-BR.vtt", "pt"),
        ("3_ukr.srt", "uk"),
    ] {
        let path = f.file(&format!("Film/{name}"), "")?;
        assert_eq!(subtitle_language(&path), Some(code), "{name}");
        expected.push(path);
    }
    for name in [
        "Other.srt",
        "Subs/Other.pl.srt",
        "Subs/English.txt",
        "Subs/Harbor.2021.fr.srt",
    ] {
        f.file(&format!("Film/{name}"), "")?;
    }
    expected.sort();
    assert_eq!(subtitle_files(&movie), expected);
    let another = f.file("Film/Island.2024.mkv", b"video")?;
    assert!(subtitle_files(&another).is_empty());
    assert!(
        !subtitle_files(&movie)
            .iter()
            .any(|p| p.ends_with("2_English.srt"))
    );
    Ok(())
}

#[test]
fn subtitle_packs_skip_hidden_folders_and_links() -> Result<()> {
    let f = Fixture::new()?;
    let video = f.file("Harbor.mkv", "video")?;
    f.file("Subs/Harbor/.nomedia", "")?;
    f.file("Subs/Harbor/English.srt", "text")?;
    f.file("Other/2_French.srt", "text")?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(f.path("Other"), f.path("Subtitles"))?;
        std::os::unix::fs::symlink(f.path("Other/2_French.srt"), f.path("Subs/3_French.srt"))?;
    }
    assert!(subtitle_files(&video).is_empty());
    assert!(shareable_subtitles(&video).is_empty());
    Ok(())
}

#[test]
fn shared_release_labels_require_one_film_and_year() -> Result<()> {
    let f = Fixture::new()?;
    let first = f.file("Harbor.2001.BDRip.1080p.mkv", "v")?;
    let second = f.file("Harbor.2001.REMASTERED.1080p.H.264.AAC5.1.mp4", "v")?;
    let third = f.file("Harbor.2001.720p.WEB-DL.x265-GROUP.mkv", "v")?;
    let fourth = f.file("Harbor.2001.BluRay.1080p.TE4M.Opus.mkv", "v")?;
    let subs = f.file("Subs/2_English.srt", "track")?;
    let own = f.file("Subs/Harbor.2001.BDRip.1080p.fr.srt", "track")?;
    assert_eq!(subtitle_files(&first), [subs.clone(), own.clone()]);
    for path in [&second, &third, &fourth] {
        assert_eq!(subtitle_files(path), std::slice::from_ref(&subs));
        assert_eq!(shareable_subtitles(path), std::slice::from_ref(&subs));
    }
    f.file("Harbor.2024.1080p.mp4", "v")?;
    assert_eq!(subtitle_files(&first), [own]);
    assert!(subtitle_files(&second).is_empty());
    Ok(())
}

#[test]
fn folders_numbers_nfo_art_and_subtitles() -> Result<()> {
    let f = Fixture::new()?;
    f.file("Harbor/Season 2/Other.S02E03-E04.mkv", b"data")?;
    f.file("Harbor/Season 2/Other.S02E03-E04.nfo",r#"<episodedetails><title>First &amp; Last</title><plot><![CDATA[A < B]]></plot><runtime>43</runtime><uniqueid type="tmdb">666</uniqueid></episodedetails>"#)?;
    f.file("Harbor/Season 2/Subs/Other.S02E03-E04.ru.forced.srt", "")?;
    f.file("Harbor/Season 2/Other.S02E03-E04.eng.srt", "")?;
    f.file(
        "Harbor/Season 2/season.nfo",
        "<season><title>High Water</title></season>",
    )?;
    f.file("Harbor/tvshow.nfo",r#"<tvshow><title>Safe Harbor</title><genre>Drama</genre><genre>Crime</genre><actor><name>A. Test</name></actor><rating>7.5</rating><uniqueid type="tmdb">42</uniqueid></tvshow>"#)?;
    let poster = f.file("Harbor/Poster.jpg", "")?;
    let db = &f.library;
    assert_eq!(db.scan()?.added, 1);
    let item = db.all()?.remove(0);
    assert_eq!(item.shown_title(), "Safe Harbor");
    assert_eq!(
        (item.season, item.episode, item.episode_end),
        (Some(2), Some(3), Some(4))
    );
    assert_eq!(item.caption(), "Safe Harbor · S02 E03–E04");
    assert_eq!(item.episode_display_title(), "Episode 3–4 · First & Last");
    assert_eq!(item.season_title.as_deref(), Some("High Water"));
    assert_eq!(item.detail_overview(), Some("A < B"));
    assert_eq!(item.genres, ["Drama", "Crime"]);
    assert_eq!(item.cast, ["A. Test"]);
    assert_eq!(item.rating, Some(7.5));
    assert_eq!(item.duration_ms, 43 * 60_000);
    assert_eq!(item.provider_id("tmdb").as_deref(), Some("42"));
    assert_eq!(item.artwork(), poster.to_str());
    assert!(
        item.has_subtitles
            && item.subtitle_languages.contains(&"ru".into())
            && item.subtitle_languages.contains(&"en".into())
    );
    assert_eq!(db.scan()?.updated, 0);
    Ok(())
}

#[test]
fn no_media_exclusions_music_and_transport_streams() -> Result<()> {
    let f = Fixture::new()?;
    f.file("hidden/.nomedia", "")?;
    f.file("hidden/ignored.mp4", "")?;
    f.file("hidden/Chosen/Film.2021.mp4", "")?;
    f.file("excluded/Missing.mp4", "")?;
    f.file("code/node_modules/test.mp4", "")?;
    f.file("code/index.ts", "let i = 3;")?;
    f.file("loose.mp3", "")?;
    f.file("Music/Artist/Album/Disc 2/01 - First.mp3", "")?;
    f.file("Music/Artist/Album/Disc 2/02 - Second.mp3", "")?;
    let cover = f.file("Music/Artist/Album/Cover.PNG", "")?;
    f.file("Music/Artist/Album/demo.mp4", "")?;
    let mut stream = [0; 960];
    for n in 0..4 {
        stream[99 + n * 192] = 0x47;
    }
    f.file("Recording.ts", stream)?;
    f.file("Deferred.ts", [0; 150])?;
    let db = &f.library;
    db.set_folders(&[
        f.root("", "Mixed"),
        f.root("Music", "Music"),
        f.root("hidden/Chosen", "Movie"),
    ])?;
    db.set_exclusions(&[f.root("excluded", "Movie").path])?;
    let report = db.scan()?;
    assert_eq!(report.added, 5);
    let items = db.all()?;
    let tracks: Vec<_> = items.iter().filter(|item| item.is_music()).collect();
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].show_key(), tracks[1].show_key());
    assert_eq!(tracks[0].queue_title(), "First · Artist");
    assert_eq!(tracks[1].caption(), "Artist · Album");
    assert_eq!(tracks[1].season, Some(2));
    assert_eq!(tracks[1].episode, Some(2));
    assert_eq!(tracks[0].artwork(), cover.to_str());
    db.save_progress(&tracks[0].id, 42_000, 123_000, false)?;
    assert!(db.setting(&format!("position:{}", tracks[0].id))?.is_none());
    assert!(
        items
            .iter()
            .any(|i| i.path.ends_with("Deferred.ts") && i.file_write_time.is_none())
    );
    assert!(
        items
            .iter()
            .any(|i| i.title == "Film" && i.year == Some(2021))
    );
    assert!(items.iter().any(|i| i.title == "Recording"));
    db.set_setting("mixedMusic", "true")?;
    assert_eq!(db.scan()?.added, 1);
    Ok(())
}

#[test]
fn playing_coalesces_saves_and_retries_a_busy_library_at_the_latest_position() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    let film = MediaItem {
        id: "film".into(),
        path: "film.mp4".into(),
        kind: "Movie".into(),
        ..Default::default()
    };
    db.save(&film)?;
    let mut desktop = store::PlaybackProgress::default();
    let mut job = None;
    desktop.playing(db, &film, 12_000, 120_000, |save| job = Some(save))?;
    // Delay the worker. New frames must neither wait nor queue more jobs.
    desktop.playing(db, &film, 12_500, 120_000, |_| panic!("duplicate worker"))?;
    assert!(db.setting("position:film")?.is_none());

    let writer = db.connect()?;
    writer.execute_batch("BEGIN IMMEDIATE")?;
    let save = job.unwrap();
    let (done, wait) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        save();
        let _ = done.send(());
    });
    let finished = wait.recv_timeout(std::time::Duration::from_secs(2));
    writer.execute_batch("ROLLBACK")?;
    worker.join().unwrap();
    finished.expect("Periodic save waited for the writer");
    desktop.playing(db, &film, 13_500, 120_000, |save| save())?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("13500"));
    let checkpoint = desktop.playing(db, &film, 14_000, 120_000, |_| panic!("too soon"))?;
    let mut catalog = film.clone();
    checkpoint.unwrap().apply(&mut catalog);
    assert_eq!(catalog.position_ms, 13_500);

    assert!(desktop.report(14_500, true));
    desktop.save(db, &film, 14_500, 120_000, true, false)?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("14500"));
    Ok(())
}

#[test]
fn a_catalog_reload_can_overtake_the_completed_playing_write() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    let film = MediaItem {
        id: "film".into(),
        path: "film.mp4".into(),
        kind: "Movie".into(),
        ..Default::default()
    };
    db.save(&film)?;
    let mut desktop = store::PlaybackProgress::default();
    desktop.playing(db, &film, 31_100, 120_000, |save| save())?;
    db.mark_watched("film", true)?;
    let mut refreshed = db.all()?.remove(0);
    let update = desktop.playing(db, &film, 31_625, 120_000, |_| panic!("too soon"))?;
    update.unwrap().apply(&mut refreshed);
    assert_eq!(refreshed, db.all()?.remove(0));
    Ok(())
}

#[test]
fn explicit_saves_resolve_the_playing_checkpoint_before_phone_seek_and_end() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    let film = MediaItem {
        id: "film".into(),
        path: "film.mp4".into(),
        kind: "Movie".into(),
        ..Default::default()
    };
    db.save(&film)?;
    let mut desktop = store::PlaybackProgress::default();
    let mut job = None;
    desktop.playing(db, &film, 31_000, 120_000, |save| job = Some(save))?;
    // Publishing pause lets the phone save even before the decoder reports
    // the final paused position. Never let a queued sample overwrite it.
    job.unwrap()();
    db.save_progress("film", 67_000, 120_000, false)?;
    assert!(desktop.report(31_250, true));
    desktop.save(db, &film, 31_250, 120_000, true, false)?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("67000"));

    let mut replay = store::PlaybackProgress::default();
    replay.playing(db, &film, 68_000, 120_000, |save| save())?;
    replay.seek();
    replay.save(db, &film, 25_000, 120_000, false, false)?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("25000"));

    let mut ending = store::PlaybackProgress::default();
    ending.playing(db, &film, 85_000, 120_000, |save| save())?;
    ending.save(db, &film, 120_000, 120_000, true, true)?;
    ending.playing(db, &film, 119_000, 120_000, |_| panic!("resaved credits"))?;
    assert_eq!(db.setting("watched:film")?.as_deref(), Some("true"));
    assert_eq!(db.setting("position:film")?.as_deref(), Some("0"));
    Ok(())
}

#[test]
fn an_unpaused_retry_after_a_busy_write_checks_for_intervening_progress() -> Result<()> {
    for competing_save in [false, true] {
        let f = Fixture::new()?;
        let db = &f.library;
        let film = MediaItem {
            id: "film".into(),
            path: "film.mp4".into(),
            kind: "Movie".into(),
            ..Default::default()
        };
        db.save(&film)?;
        let mut desktop = store::PlaybackProgress::default();
        let writer = db.connect()?;
        writer.execute_batch("BEGIN IMMEDIATE")?;
        desktop.playing(db, &film, 31_100, 120_000, |save| save())?;
        writer.execute_batch("ROLLBACK")?;
        if competing_save {
            db.save_progress("film", 67_000, 120_000, false)?;
        }
        desktop.save(db, &film, 31_100, 120_000, false, false)?;
        let expected = if competing_save { 67_000 } else { 31_100 };
        assert_eq!(db.all()?.remove(0).position_ms, expected);
    }
    Ok(())
}

#[test]
fn unchanged_pause_does_not_wait_for_a_library_writer() -> Result<()> {
    use std::time::{Duration, Instant};

    let f = Fixture::new()?;
    let db = &f.library;
    let film = MediaItem {
        id: "film".into(),
        path: "film.mp4".into(),
        kind: "Movie".into(),
        ..Default::default()
    };
    db.save(&film)?;
    let mut desktop = store::PlaybackProgress::default();
    assert!(desktop.report(21_000, true));
    desktop.save(db, &film, 21_000, 120_000, true, false)?;

    // Hold a real SQLite writer until save returns. The timeout only breaks
    // the deadlock if the unchanged pause incorrectly requests another writer.
    let writer = db.connect()?;
    writer.execute_batch("BEGIN IMMEDIATE")?;
    let (release, wait) = std::sync::mpsc::channel();
    let blocker = std::thread::spawn(move || {
        let notified = wait.recv_timeout(Duration::from_millis(750)).is_ok();
        writer.execute_batch("ROLLBACK").unwrap();
        notified
    });
    let start = Instant::now();
    let saved = desktop.save(db, &film, 21_000, 120_000, true, false)?;
    let elapsed = start.elapsed();
    let _ = release.send(());
    eprintln!("Unchanged paused save with a concurrent writer: {elapsed:?}");
    assert!(blocker.join().unwrap(), "Paused save waited for the writer");
    assert!(saved.is_none());
    assert_eq!(db.setting("position:film")?.as_deref(), Some("21000"));
    Ok(())
}

#[test]
fn progress_queues_renames_rewatch_and_offline_files() -> Result<()> {
    let f = Fixture::new()?;
    let file = f.file("Harbor (2020).mkv", "media")?;
    let db = &f.library;
    db.scan()?;
    let id = db.all()?.remove(0).id;
    let queue = SavedQueue {
        id: "q".into(),
        name: "Now".into(),
        media_ids: vec![id.clone()],
    };
    db.set_queues(std::slice::from_ref(&queue))?;
    db.save_progress(&id, 12_345, 83_000, false)?;
    db.hide_continue(&id, true)?;
    let new = file.with_file_name("Harbor.2020.mp4");
    fs::rename(&file, &new)?;
    let moved = db.scan()?;
    assert_eq!((moved.updated, moved.added, moved.missing), (1, 0, 0));
    let item = db.all()?.remove(0);
    assert_eq!(item.id, id);
    assert_eq!(item.position_ms, 12_345);
    assert_eq!(item.duration_ms, 83_000);
    assert!(item.last_played > 0 && item.hidden_at >= item.last_played);
    assert_eq!(db.queues()?, [queue]);
    db.hide_continue(&id, false)?;
    db.save_progress(&id, 83_000, 83_000, true)?;
    db.save_progress(&id, 45_000, 83_000, false)?;
    let rewatch = db.all()?.remove(0);
    assert!(rewatch.watched && rewatch.position_ms == 45_000);
    assert_eq!(db.setting(&format!("position:{id}"))?.as_deref(), Some("0"));
    db.mark_watched(&id, false)?;
    let cleared = db.all()?.remove(0);
    assert!(!cleared.watched && cleared.position_ms == 0);
    db.remove_selection(std::slice::from_ref(&id), &[])?;
    assert_eq!(db.all()?.len(), 1);
    fs::remove_file(new)?;
    assert_eq!(db.scan()?.missing, 1);
    assert!(!db.all()?[0].available);
    db.remove_selection(std::slice::from_ref(&id), &[])?;
    assert!(db.all()?.is_empty());
    assert!(db.setting(&format!("played:{id}"))?.is_none());
    Ok(())
}

#[test]
fn automatic_scans_keep_offline_files_and_dont_steal_their_history() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    db.set_folders(&[f.root("removable", "Mixed"), f.root("local", "Mixed")])?;
    let file = f.file("removable/Harbor.mkv", "first")?;
    f.file("local/Old.mkv", "old")?;
    db.scan()?;
    let original = db
        .all()?
        .into_iter()
        .find(|i| Path::new(&i.path) == file)
        .unwrap();
    db.save_progress(&original.id, 3000, 9000, false)?;
    fs::rename(f.path("removable"), f.path("offline"))?;
    fs::remove_file(f.path("local/Old.mkv"))?;
    f.file("local/Harbor.mkv", "other")?;
    let report = db.scan_with_progress(ScanMode::Automatic, |_, _| true)?;
    assert_eq!((report.added, report.missing), (1, 1));
    let saved = || {
        db.all()
            .unwrap()
            .into_iter()
            .find(|i| i.id == original.id)
            .unwrap()
    };
    assert_eq!(saved().path, original.path);
    assert!(saved().available);
    assert_eq!(saved().position_ms, 3000);
    // An explicit desktop scan still reports an offline drive as unavailable.
    assert_eq!(db.scan()?.missing, 1);
    assert!(!saved().available);
    fs::rename(f.path("offline"), f.path("removable"))?;
    assert_eq!(
        db.scan_with_progress(ScanMode::Automatic, |_, _| true)?
            .updated,
        1
    );
    assert!(saved().available);
    assert_eq!(saved().position_ms, 3000);
    Ok(())
}

#[cfg(unix)] // WalkDir on Windows already has file metadata from the directory listing.
#[test]
fn failed_file_metadata_read_does_not_mark_a_file_missing() -> Result<()> {
    let f = Fixture::new()?;
    let path = f.file("Harbor.mkv", "media")?;
    let db = &f.library;
    db.scan()?;
    let moved = f.path("elsewhere.tmp");
    let result = db.scan_with_progress(ScanMode::Automatic, |_, current| {
        if current == path {
            fs::rename(&path, &moved).unwrap();
        }
        true
    })?;
    assert!(!result.warnings.is_empty());
    assert_eq!(result.missing, 0);
    assert!(db.all()?[0].available);
    assert_eq!(db.scan()?.missing, 1);
    Ok(())
}

#[test]
fn scan_cancellation_and_concurrent_edits() -> Result<()> {
    let f = Fixture::new()?;
    f.file("One.mkv", "")?;
    f.file("Two.mkv", "")?;
    let db = &f.library;
    assert!(
        db.scan_with_progress(ScanMode::Manual, |n, _| n < 1)
            .is_err()
    );
    assert!(db.all()?.is_empty());
    db.scan()?;
    let mut item = db.all()?.remove(0);
    item.title = "Hand corrected".into();
    item.locked_fields.push("Title".into());
    let mut edited = false;
    db.scan_with_progress(ScanMode::Manual, |n, _| {
        if n == 1 && !edited {
            db.save(&item).unwrap();
            edited = true;
        }
        true
    })?;
    assert!(
        edited
            && db
                .all()?
                .iter()
                .any(|i| i.id == item.id && i.title == "Hand corrected")
    );
    Ok(())
}

#[test]
fn duplicate_names_are_never_recovered_ambiguously() -> Result<()> {
    let f = Fixture::new()?;
    let one = f.file("a/Film.mkv", "one")?;
    let two = f.file("b/Film.mkv", "two")?;
    f.library.scan()?;
    fs::remove_file(one)?;
    fs::remove_file(two)?;
    f.file("c/Film.mkv", "new")?;
    let report = f.library.scan()?;
    assert_eq!((report.added, report.missing), (1, 2));
    assert_eq!(f.library.remove_unavailable()?, 2);
    Ok(())
}

#[test]
fn opened_copy_and_cached_player_languages_use_stable_id() -> Result<()> {
    let f = Fixture::new()?;
    f.file("Harbor S01E04.mkv", "1234")?;
    let db = &f.library;
    db.scan()?;
    let item = db.all()?.remove(0);
    let key = tracks::file_key(&item).unwrap();
    db.set_setting(&format!("trackList:{key}"), "a1=en;a2=;s3=")?;
    db.set_setting(&format!("trackLanguage:{key}:a2"), "es")?;
    db.save_progress(&item.id, 17_000, 44_000, false)?;
    let copy = f.file("new/Harbor S01E04.mkv", "1234")?;
    let Opened::Media(opened) = db.resolve_opened(&copy)? else {
        panic!("expected a movie");
    };
    assert_eq!(opened.id, item.id);
    assert_eq!(opened.path, copy.to_string_lossy());
    assert_eq!(opened.position_ms, 17_000);
    assert_eq!(opened.audio_languages, ["en", "es"]);
    assert!(opened.has_subtitles && opened.subtitle_languages.is_empty());
    Ok(())
}

// Cross-check the literal filename examples in the desktop fixture, keeping a
// single source of expectations for both front ends. The C# fixture also has
// procedural setup and other assertions which still require its own test run.
const FILENAME_INPUTS: &str =
    include_str!("../../../../tests/BlackPearl.Smoke/FilenameReadingFixture.cs");

fn path_in(root: &Path, parts: &[String]) -> Result<PathBuf> {
    let mut path = root.to_owned();
    for part in parts {
        ensure!(
            matches!(
                Path::new(part).components().next(),
                Some(std::path::Component::Normal(_))
            ) && Path::new(part).components().count() == 1
                && !part.contains(['\\', '/']),
            "Unexpected fixture path component"
        );
        path.push(part);
    }
    Ok(path)
}

#[test]
fn desktop_literal_filename_examples() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let root = scratch.path().join("Mixed");
    let folder = Regex::new(r#"(?m)^\s*Folder\((Path.Combine\(.*?\)|".*?"), (".*?")\);"#)?;
    for found in folder.captures_iter(FILENAME_INPUTS) {
        let path = found[1]
            .strip_prefix("Path.Combine(")
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or(&found[1]);
        let Ok(parts) = serde_json::from_str::<Vec<String>>(&format!("[{path}]")) else {
            continue;
        };
        let Ok(files) = serde_json::from_str::<Vec<String>>(&format!("[{}]", &found[2])) else {
            continue;
        };
        let directory = path_in(&root, &parts)?;
        fs::create_dir_all(&directory)?;
        for file in files {
            fs::write(path_in(&directory, &[file])?, [])?;
        }
    }
    let examples = Regex::new(r"(?m)^\s*(Named|Film|Numbered)\((.*?)\);")?;
    let mut files = local::Files::default();
    let mut total = 0;
    let mut errors = Vec::new();
    for c in examples.captures_iter(FILENAME_INPUTS) {
        let Ok(input) = serde_json::from_str::<Value>(&format!("[{}]", &c[2])) else {
            continue;
        };
        let parts = match input[0].as_str() {
            Some(s) => s.split('/').map(str::to_owned).collect(),
            None => serde_json::from_value::<Vec<String>>(input[0].clone())?,
        };
        let path = path_in(&root, &parts)?;
        let item = names::parse(&path, Some(&root), "Mixed", &mut files);
        let title =
            normalized(input[1].as_str().unwrap_or_default()) == normalized(item.shown_title());
        let n = |i: usize| input[i].as_i64().map(|n| n as i32);
        let matches = match &c[1] {
            "Named" => item.episode_title.as_deref() == input[1].as_str(),
            "Film" => {
                item.series.is_none()
                    && item.episode.is_none()
                    && title
                    && (n(2).is_none() || item.year == n(2))
            }
            "Numbered" => {
                title
                    && (n(2).is_none() || item.season == n(2))
                    && item.episode == n(3)
                    && item.episode_end == n(4)
            }
            _ => unreachable!(),
        };
        if !matches {
            errors.push(format!(
                "{} got {} {} {:?}",
                &c[0],
                item.shown_title(),
                item.caption(),
                item.episode_title
            ));
        }
        total += 1;
    }
    assert!(
        total >= 211 && errors.is_empty(),
        "{total} desktop cases, {} mismatches\n{}",
        errors.len(),
        errors.join("\n")
    );
    Ok(())
}

#[test]
fn desktop_numbered_folders() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let runs = Regex::new(
        r#"(?m)^\s*Run\("([^"]+)", (\[[^\]]*\]), n => \$"([^"]+)", (?:Span\((\d+), (\d+)\)|\[(\d+)\]), "([^"]+)"(?:, (\d+))?\);"#,
    )?;
    let mut total = 0;
    let mut errors = Vec::new();
    for (index, c) in runs.captures_iter(FILENAME_INPUTS).enumerate() {
        let root = scratch.path().join(index.to_string());
        let folder = path_in(&root, &serde_json::from_str::<Vec<String>>(&c[2])?)?;
        fs::create_dir_all(&folder)?;
        let number = |i: usize| c.get(i)?.as_str().parse::<i32>().ok();
        let start = number(4).or_else(|| number(6)).unwrap();
        let end = number(5).unwrap_or(start);
        let mut files = local::Files::default();
        let filename = |n: i32| {
            format!(
                "{}.mkv",
                c[3].replace("{n}", &n.to_string())
                    .replace("{n:00}", &format!("{n:02}"))
            )
        };
        for n in start..=end {
            fs::write(path_in(&folder, &[filename(n)])?, [])?;
        }
        let mut reported = false;
        for n in start..=end {
            total += 1;
            let name = filename(n);
            let item = names::parse(&folder.join(&name), Some(&root), "Mixed", &mut files);
            if !reported
                && (item.episode != Some(n)
                    || normalized(item.series.as_deref().unwrap_or_default()) != normalized(&c[7])
                    || number(8).is_some_and(|s| Some(s) != item.season))
            {
                errors.push(format!(
                    "{} expected {} for {name}, got {} {}",
                    &c[1],
                    &c[7],
                    item.shown_title(),
                    item.caption()
                ));
                reported = true;
            }
        }
    }
    assert!(
        total >= 373 && errors.is_empty(),
        "{} generated inputs\n{}",
        total,
        errors.join("\n")
    );
    Ok(())
}

#[test]
fn probe_real_silent_containers_when_ffmpeg_is_installed() -> Result<()> {
    use std::process::Command;
    if ["ffmpeg", "ffprobe"]
        .iter()
        .any(|tool| Command::new(tool).arg("-version").output().is_err())
    {
        return Ok(());
    }
    let f = Fixture::new()?;
    let video = f.folder.join("Color.mkv");
    let audio = f.folder.join("Muted.flac");
    let output = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=size=144x80:rate=5:duration=2",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=8000:cl=mono",
            "-t",
            "2",
            "-c:v",
            "ffv1",
            "-c:a",
            "flac",
            "-metadata:s:a:0",
            "language=fra",
        ])
        .arg(video)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=8000:cl=mono",
            "-t",
            "2",
            "-metadata",
            "title=Silence",
            "-metadata",
            "album=Quiet",
            "-metadata",
            "artist=Testing",
            "-metadata",
            "track=3",
            "-metadata",
            "disc=2",
        ])
        .arg(audio)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    f.library.set_setting("mixedMusic", "true")?;
    assert_eq!(f.library.scan()?.added, 2);
    let items = f.library.all()?;
    let video = items.iter().find(|item| !item.is_music()).unwrap();
    let track = items.iter().find(|item| item.is_music()).unwrap();
    assert_eq!(video.audio_languages, ["fr"]);
    assert_eq!(
        (video.file_video_width, video.file_video_height),
        (Some(144), Some(80))
    );
    assert_eq!(
        (video.duration_seconds, video.runtime_minutes),
        (Some(2), Some(1))
    );
    assert_eq!((track.season, track.episode), (Some(2), Some(3)));
    assert_eq!(track.queue_title(), "Silence · Testing");
    assert_eq!(track.caption(), "Testing · Quiet · 0:02");
    // An imported desktop row can already have track languages and a
    // runtime but no picture size, even when its file has not changed.
    f.library.connect()?.execute(
        "UPDATE media SET json=json_remove(json, '$.fileVideoHeight', '$.fileVideoWidth', '$.fileWriteTime') WHERE id=?1",
        [&video.id],
    )?;
    let legacy = f.library.all()?;
    let probes: Vec<_> = legacy
        .iter()
        .filter_map(MediaItem::missing_headers)
        .collect();
    assert_eq!(probes.len(), 1);
    assert_eq!(f.library.backfill_headers(&probes)?, 1);
    let filled = f.library.all()?;
    let restored = filled.iter().find(|item| item.id == video.id).unwrap();
    assert_eq!(
        (restored.file_video_width, restored.file_video_height),
        (Some(144), Some(80))
    );
    assert_eq!(restored.file_runtime_minutes, video.file_runtime_minutes);
    assert_eq!(restored.audio_languages, video.audio_languages);
    assert!(filled.iter().all(|item| item.missing_headers().is_none()));
    f.library.save(video)?;
    assert_eq!(f.library.scan()?.updated, 0);
    Ok(())
}

#[test]
fn wanted_movie_needs_confirmation_until_identified() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    let film = MediaItem {
        id: "pending".into(),
        path: "virtual-pending".into(),
        title: "Harbor".into(),
        is_virtual: true,
        available: false,
        ..Default::default()
    };
    db.save(&film)?;
    db.set_setting("wanted:pending",r#"{"id":"pending","title":"Harbor","year":2024,"kind":"Movie","type":"movie","provider":"tmdb","providerId":42}"#)?;
    db.mark_watched("pending", true)?;
    f.file("Harbor.mkv", "")?;
    db.scan()?;
    let wanted: Value = serde_json::from_str(&db.setting("wanted:pending")?.unwrap())?;
    assert!(wanted["candidate"]["key"].is_string());
    assert_eq!(db.all()?.len(), 2);
    f.file(
        "Harbor.nfo",
        r#"<movie><uniqueid type="tmdb">777</uniqueid><year>2024</year></movie>"#,
    )?;
    db.scan()?;
    assert_eq!(
        db.all()?.len(),
        2,
        "conflicting provider IDs rule out a match"
    );
    f.file(
        "Harbor.nfo",
        r#"<movie><uniqueid type="tmdb">42</uniqueid></movie>"#,
    )?;
    db.scan()?;
    let items = db.all()?;
    assert_eq!(items.len(), 1);
    assert!(!items[0].is_virtual && items[0].watched);
    assert!(db.setting("wanted:pending")?.is_none());
    Ok(())
}

#[test]
fn remove_unavailable_skips_selected_wanted_episode_and_siblings() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    let tracked = r#"{"id":"tracked","title":"Harbor","kind":"Show","type":"tv","provider":"tmdb","providerId":42,"seasons":[1,2]}"#;
    db.set_setting("wanted:tracked", tracked)?;
    for (id, season, is_virtual, available) in [
        ("selected", 1, true, false),
        ("sibling", 1, true, false),
        ("later", 2, true, false),
        ("offline", 2, false, false),
        ("arrived", 1, false, true),
    ] {
        db.save(&MediaItem {
            id: id.into(),
            path: id.into(),
            kind: "Show".into(),
            series: Some("Harbor".into()),
            show_id: Some("tracked".into()),
            season: Some(season),
            is_virtual,
            available,
            ..Default::default()
        })?;
        db.mark_watched(id, true)?;
    }
    db.remove_selection(
        &["selected".into(), "offline".into(), "arrived".into()],
        &[],
    )?;
    let items = db.all()?;
    assert_eq!(items.len(), 4);
    assert!(
        items
            .iter()
            .all(|m| m.id != "offline" && m.watched && m.wanted)
    );
    assert!(db.setting("watched:offline")?.is_none());
    assert_eq!(db.setting("wanted:tracked")?.as_deref(), Some(tracked));

    // Explicitly stopping a whole title removes only its virtual items.
    db.save(&MediaItem {
        id: "other".into(),
        path: "other-film".into(),
        is_virtual: true,
        available: false,
        ..Default::default()
    })?;
    db.set_setting("wanted:other", r#"{"id":"other","title":"Another","kind":"Movie","type":"movie","provider":"tmdb","providerId":43}"#)?;
    db.mark_watched("other", true)?;
    db.set_setting("position:sibling", "12000")?;
    db.set_setting("played:sibling", "1234")?;
    db.set_setting("added:sibling", "3456")?;
    db.set_setting("played:arrived", "5678")?;
    db.remove_selection(&["other".into()], &["tracked".into()])?;
    let (items, tracking) = db.all_with_tracking()?;
    assert_eq!(items.len(), 2);
    assert!(
        items
            .iter()
            .any(|m| m.id == "arrived" && m.watched && m.last_played == 5678 && !m.wanted)
    );
    assert!(
        items
            .iter()
            .any(|m| m.id == "other" && m.watched && m.wanted)
    );
    assert_eq!(tracking.len(), 1);
    assert!(tracking["other"].movie());
    for key in [
        "wanted:tracked",
        "watched:selected",
        "watched:sibling",
        "played:sibling",
        "position:sibling",
        "watched:later",
    ] {
        assert!(db.setting(key)?.is_none(), "{key}");
    }
    assert_eq!(db.setting("added:sibling")?.as_deref(), Some("3456"));
    db.remove_selection(&[], &["other".into()])?;
    assert_eq!(db.all()?.len(), 1);
    assert!(db.setting("watched:other")?.is_none());
    assert!(db.setting("wanted:other")?.is_none());
    Ok(())
}

#[test]
fn wanted_bulk_removal_rolls_back_files_and_history_on_failure() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    for id in ["pending", "offline"] {
        db.save(&MediaItem {
            id: id.into(),
            path: id.into(),
            available: false,
            is_virtual: id == "pending",
            ..Default::default()
        })?;
        db.mark_watched(id, true)?;
    }
    db.set_setting("wanted:pending", r#"{"id":"pending","title":"Harbor","kind":"Movie","type":"movie","provider":"tmdb","providerId":42}"#)?;
    let before = db.all_with_tracking()?;
    db.connect()?.execute_batch("CREATE TRIGGER keep_title BEFORE DELETE ON settings WHEN OLD.key='wanted:pending' BEGIN SELECT RAISE(ABORT,'test failure'); END;")?;
    assert!(
        db.remove_selection(&["offline".into()], &["pending".into()])
            .is_err()
    );
    assert_eq!(db.all_with_tracking()?, before);
    Ok(())
}

fn track_show(db: &Library) -> Result<()> {
    db.set_setting("wanted:tracked", r#"{"id":"tracked","title":"Harbor","kind":"Show","type":"tv","year":2024,"provider":"tmdb","providerId":42,"seasons":[1,2],"knownSeasons":[{"number":1,"episodes":1,"aired":1,"future":true},{"number":2,"episodes":1,"aired":0}],"addNewSeasons":false,"rejected":null,"providerIds":null,"future":"keep"}"#)?;
    for season in 1..=2 {
        db.save(&MediaItem {
            id: format!("missing-{season}"),
            path: format!("virtual-{season}"),
            kind: "Show".into(),
            title: "Harbor".into(),
            series: Some("Harbor".into()),
            show_id: Some("tracked".into()),
            season: Some(season),
            episode: Some(1),
            is_virtual: true,
            available: false,
            ..Default::default()
        })?;
        db.mark_watched(&format!("missing-{season}"), true)?;
    }
    Ok(())
}

#[test]
fn wanted_show_candidate_can_be_rejected_then_linked_by_folder() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    track_show(db)?;
    f.file("Harbor/Season 1/S01E01.mkv", "data")?;
    db.scan()?;
    let (items, tracking) = db.all_with_tracking()?;
    let candidate = tracking["tracked"].candidate.as_ref().unwrap();
    assert_eq!(candidate.reason, "The files have no year to confirm it");
    assert_eq!(Path::new(&candidate.path), f.path("Harbor"));
    assert!(db.reject_candidate("tracked", "stale").is_err());
    assert!(db.link_candidate("tracked", "stale").is_err());
    assert_eq!(db.all()?, items);
    db.reject_candidate("tracked", &candidate.key)?;
    db.scan()?;
    assert!(db.all_with_tracking()?.1["tracked"].candidate.is_none());
    assert!(db.link_candidate("tracked", &candidate.key).is_err());
    let saved: Value = serde_json::from_str(&db.setting("wanted:tracked")?.unwrap())?;
    assert_eq!(saved["rejected"][0], candidate.key);
    assert_eq!(saved["future"], "keep");
    assert_eq!(
        db.link_folder("tracked", &f.path("Harbor"), false)?,
        FolderLink::Linked(1)
    );
    db.scan()?;
    let (items, tracking) = db.all_with_tracking()?;
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|i| i.wanted && i.watched));
    assert!(
        items
            .iter()
            .any(|i| !i.is_virtual && i.matched && i.season == Some(1))
    );
    assert!(items.iter().any(|i| i.id == "missing-2"));
    assert!(tracking["tracked"].candidate.is_none());
    Ok(())
}

#[test]
fn wanted_candidate_link_rechecks_identity_and_transfers_movie_watch_mark() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    db.save(&MediaItem {
        id: "pending".into(),
        path: "placeholder".into(),
        title: "Harbor".into(),
        is_virtual: true,
        air_date: Some("2024-02-01".into()),
        tmdb_fields: serde_json::json!({"airDate":{"original":"null","value":"\"2024-02-01\"","fetchedAt":chrono::Utc::now().timestamp_millis()}}),
        available: false,
        ..Default::default()
    })?;
    db.set_setting("wanted:pending", r#"{"id":"pending","title":"Harbor","year":2024,"kind":"Movie","type":"movie","provider":"tmdb","providerId":42}"#)?;
    db.mark_watched("pending", true)?;
    f.file("Harbor.mkv", "")?;
    db.scan()?;
    let (items, tracking) = db.all_with_tracking()?;
    let candidate = &tracking["pending"].candidate.as_ref().unwrap().key;
    let mut physical = items.into_iter().find(|m| !m.is_virtual).unwrap();
    physical.provider_ids.insert("tmdb".into(), "77".into());
    db.save(&physical)?;
    assert!(db.link_candidate("pending", candidate).is_err());
    assert!(db.setting("wanted:pending")?.is_some());
    physical.provider_ids.clear();
    physical.metadata_locked = true;
    db.save(&physical)?;
    assert!(db.link_candidate("pending", candidate).is_err());
    assert!(db.setting("wanted:pending")?.is_some());
    physical.metadata_locked = false;
    physical.year = Some(2025);
    physical.air_date = Some("2025-01-01".into());
    db.save(&physical)?;
    assert_eq!(db.link_candidate("pending", candidate)?, 1);
    let (items, tracking) = db.all_with_tracking()?;
    assert!(tracking.is_empty());
    assert_eq!(items.len(), 1);
    assert!(items[0].watched && items[0].matched && !items[0].wanted);
    assert_eq!(items[0].metadata_id, Some(42));
    assert_eq!(items[0].year, Some(2024));
    assert_eq!(items[0].air_date.as_deref(), Some("2024-02-01"));
    assert!(items[0].tmdb_fields["airDate"]["fetchedAt"].is_i64());
    assert!(db.setting("watched:pending")?.is_none());
    Ok(())
}

#[test]
fn wanted_show_folder_link_confirms_mismatch_and_respects_locks() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    track_show(db)?;
    for id in ["eligible", "locked", "outside", "extra", "matching"] {
        let path = if id == "outside" {
            "Other copy"
        } else {
            "Other"
        };
        db.save(&MediaItem {
            id: id.into(),
            path: f
                .path(&format!("{path}/{id}.mkv"))
                .to_string_lossy()
                .into_owned(),
            kind: "Show".into(),
            title: "Original".into(),
            series: Some(
                if id == "matching" {
                    "Harbor"
                } else {
                    "Original"
                }
                .into(),
            ),
            show_id: Some(if id == "matching" { "another" } else { "other" }.into()),
            season: Some(1),
            episode: Some(1),
            metadata_provider: Some("tmdb".into()),
            metadata_id: Some(if id == "matching" { 42 } else { 77 }),
            metadata_locked: id == "locked",
            is_extra: id == "extra",
            ..Default::default()
        })?;
    }
    let before = db.all_with_tracking()?;
    assert_eq!(
        db.link_folder("tracked", &f.path("Empty"), false)?,
        FolderLink::Empty
    );
    assert_eq!(
        db.link_folder("tracked", &f.path("Other"), false)?,
        FolderLink::Confirm("Original".into())
    );
    assert_eq!(db.all_with_tracking()?, before);
    assert_eq!(
        db.link_folder("tracked", &f.path("Other"), true)?,
        FolderLink::Linked(2)
    );
    let items = db.all()?;
    assert_eq!(items.len(), 6);
    assert!(
        items
            .iter()
            .any(|i| i.id == "eligible" && i.wanted && i.matched && i.watched)
    );
    assert_eq!(items.iter().filter(|m| m.show_key() == "other").count(), 3);
    assert!(
        items
            .iter()
            .filter(|m| m.wanted)
            .all(|m| m.provider_id("tmdb").as_deref() == Some("42"))
    );
    assert!(
        items
            .iter()
            .filter(|m| !m.wanted)
            .all(|m| m.provider_id("tmdb").as_deref() == Some("77"))
    );
    Ok(())
}

fn arrived_show(f: &Fixture) -> Result<Vec<MediaItem>> {
    track_show(&f.library)?;
    f.file("Harbor (2024)/Season 1/S01E01.mkv", "first")?;
    f.file("Harbor (2024)/Season 2/S02E01.mkv", "second")?;
    f.library.scan()?;
    let items = f.library.all()?;
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|i| i.wanted && !i.is_virtual && i.watched));
    Ok(items)
}

#[test]
fn wanted_show_is_still_tracked_after_last_file_arrives_until_explicit_removal() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    arrived_show(&f)?;
    // A manual folder picker scans first, which may have joined the show.
    assert_eq!(
        db.link_folder("tracked", &f.path("Harbor (2024)"), false)?,
        FolderLink::Linked(2)
    );
    let (items, tracking) = db.all_with_tracking()?;
    assert!(items.iter().all(|i| i.wanted && i.matched));
    assert!(tracking.contains_key("tracked"));
    db.remove_selection(&[], &["tracked".into()])?;
    db.scan()?;
    let (items, tracking) = db.all_with_tracking()?;
    assert!(tracking.is_empty());
    assert_eq!(items.len(), 2);
    assert!(
        items
            .iter()
            .all(|i| !i.wanted && !i.is_virtual && i.watched)
    );
    Ok(())
}

#[test]
fn wanted_show_keeps_a_card_after_its_last_offline_file_is_removed() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    let files = arrived_show(&f)?;
    let tracking = db.setting("wanted:tracked")?;
    for file in &files {
        fs::remove_file(&file.path)?;
    }
    assert_eq!(db.scan()?.missing, 2);
    db.remove_selection(std::slice::from_ref(&files[0].id), &[])?;
    let remaining = db.all()?;
    assert_eq!(remaining.len(), 1);
    assert!(remaining[0].watched && !remaining[0].is_virtual);
    db.remove_selection(std::slice::from_ref(&files[1].id), &[])?;
    let cards = db.all()?;
    assert_eq!(cards.len(), 1);
    let card = &cards[0];
    assert!(card.wanted && card.is_virtual && !card.available && card.episode.is_none());
    assert_eq!(card.show_key(), "tracked");
    assert_eq!(card.shown_title(), "Harbor");
    assert_eq!(card.provider_id("tmdb").as_deref(), Some("42"));
    assert_eq!(db.setting("wanted:tracked")?, tracking);
    db.scan()?;
    assert_eq!(db.all()?, cards);
    fs::write(&files[0].path, "first")?;
    db.scan()?;
    let returned = db.all()?;
    assert_eq!(returned.len(), 1);
    assert!(returned[0].wanted && !returned[0].is_virtual && returned[0].available);
    Ok(())
}

#[test]
fn wanted_show_recovers_after_scan_prunes_or_finds_no_entries() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    arrived_show(&f)?;
    db.set_folders(&[])?;
    assert_eq!(db.scan()?.removed, 2);
    let cards = db.all()?;
    assert_eq!(cards.len(), 1);
    assert!(cards[0].wanted && cards[0].is_virtual && cards[0].episode.is_none());
    // Simulate a profile that already lost all media rows before this scan.
    store::remove(&db.connect()?, &cards[0].id, true)?;
    assert_eq!(db.scan()?.updated, 1);
    assert_eq!(db.all()?, cards);
    db.remove_selection(&[], &["tracked".into()])?;
    db.scan()?;
    assert!(db.all()?.is_empty());
    Ok(())
}

#[test]
fn wanted_show_recovery_rolls_back_removal_if_the_card_cannot_be_saved() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    let files = arrived_show(&f)?;
    for file in &files {
        fs::remove_file(&file.path)?;
    }
    let ids = files.into_iter().map(|item| item.id).collect::<Vec<_>>();
    assert_eq!(db.scan()?.missing, 2);
    let before = db.all_with_tracking()?;
    db.connect()?.execute_batch(
        "CREATE TRIGGER reject_card BEFORE INSERT ON media
         WHEN NEW.id='tracked' BEGIN SELECT RAISE(ABORT,'test failure'); END;",
    )?;
    assert!(db.remove_selection(&ids, &[]).is_err());
    assert_eq!(db.all_with_tracking()?, before);
    // Explicitly stopping tracking and removing the files skips recovery.
    db.remove_selection(&ids, &["tracked".into()])?;
    assert_eq!(db.all_with_tracking()?, Default::default());
    Ok(())
}

#[test]
fn wanted_cards_recover_offline_on_open_and_without_scan_folders() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let db = Library::open(profile.path())?;
    db.set_setting("artwork", "false")?;
    db.set_setting("wanted:tracked", r#"{"id":"tracked","title":"Harbor","kind":"Show","type":"tv","provider":"tmdb","providerId":42,"seasons":[1]}"#)?;
    db.set_setting("wanted:film", r#"{"id":"film","title":"Another","kind":"Movie","type":"movie","provider":"tmdb","providerId":43}"#)?;
    db.set_setting("wanted:invalid", "malformed")?;
    let reopened = Library::open(profile.path())?;
    let (items, tracking) = reopened.all_with_tracking()?;
    assert_eq!(items.len(), 2);
    assert_eq!(tracking.len(), 2);
    assert!(
        items
            .iter()
            .all(|m| m.wanted && m.is_virtual && !m.available)
    );
    assert!(items.iter().any(|m| m.id == "film" && m.series.is_none()));
    assert!(
        items
            .iter()
            .any(|m| m.show_key() == "tracked" && m.series.is_some())
    );
    store::remove(&reopened.connect()?, "tracked", true)?;
    assert_eq!(reopened.scan()?.updated, 1);
    assert_eq!(reopened.all()?, items);
    Ok(())
}

#[test]
fn wanted_add_and_scan_do_not_move_files_between_tracked_shows() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    arrived_show(&f)?;
    db.set_setting("wanted:other", r#"{"id":"other","title":"Port","originalTitle":"Harbor","year":2024,"kind":"Show","type":"tv","provider":"tvmaze","providerId":51,"seasons":[1]}"#)?;
    db.save(&MediaItem {
        id: "missing-other".into(),
        path: "virtual-other".into(),
        title: "Port".into(),
        kind: "Show".into(),
        series: Some("Port".into()),
        show_id: Some("other".into()),
        season: Some(1),
        episode: Some(1),
        is_virtual: true,
        available: false,
        ..Default::default()
    })?;
    let before = db.all_with_tracking()?;
    let mut conn = db.connect()?;
    let tx = conn.transaction()?;
    reconcile_added(&tx, &db.root, "other", store::read_catalog(&tx)?)?;
    tx.commit()?;
    assert_eq!(db.all_with_tracking()?, before);
    db.scan()?;
    assert_eq!(db.all_with_tracking()?, before);
    Ok(())
}

#[test]
fn wanted_movie_folder_links_only_the_largest_eligible_file() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    db.set_setting("wanted:pending", r#"{"id":"pending","title":"Harbor","year":2024,"kind":"Movie","type":"movie","provider":"tmdb","providerId":42}"#)?;
    for (id, size) in [("pending", 0), ("short", 1), ("main", 2), ("trailer", 3)] {
        db.save(&MediaItem {
            id: id.into(),
            path: f
                .path(&format!("Film/{id}.mkv"))
                .to_string_lossy()
                .into_owned(),
            title: "Harbor".into(),
            file_size: Some(size),
            year: Some(2025),
            air_date: Some("2025-01-01".into()),
            local_metadata_fields: vec!["AirDate".into()],
            is_extra: id == "trailer",
            is_virtual: id == "pending",
            available: id != "pending",
            ..Default::default()
        })?;
    }
    db.mark_watched("pending", true)?;
    assert_eq!(
        db.link_folder("pending", &f.path("Film"), false)?,
        FolderLink::Linked(1)
    );
    let (items, tracking) = db.all_with_tracking()?;
    assert!(tracking.is_empty());
    assert_eq!(items.len(), 3);
    for item in items {
        assert_eq!(item.air_date.as_deref(), Some("2025-01-01"));
        if item.id == "main" {
            assert_eq!(item.year, Some(2024));
        }
        assert_eq!(
            item.id == "main",
            item.watched && item.matched && item.metadata_id == Some(42)
        );
    }
    Ok(())
}

#[test]
fn wanted_seasons_keep_a_card_offline_and_preserve_other_fields() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    track_show(db)?;
    assert!(db.update_wanted_seasons("tracked", &[], true).is_err());
    assert!(!db.update_wanted_seasons("tracked", &[1, 1], true)?);
    let (items, tracking) = db.all_with_tracking()?;
    assert_eq!(items.len(), 1);
    assert!(items[0].wanted && items[0].watched && items[0].season == Some(1));
    assert!(db.setting("watched:missing-2")?.is_none());
    assert!(tracking["tracked"].add_new_seasons);
    assert!(db.update_wanted_seasons("tracked", &[2], false)?);
    let items = db.all()?;
    assert_eq!(items.len(), 1);
    assert!(items[0].wanted && items[0].is_virtual && items[0].episode.is_none());
    assert_eq!(items[0].id, "tracked");
    assert!(db.track_wanted_season("tracked", 1)?);
    assert!(db.track_wanted_season("tracked", 0)?);
    assert!(!db.track_wanted_season("tracked", 1)?);
    let saved: Value = serde_json::from_str(&db.setting("wanted:tracked")?.unwrap())?;
    assert_eq!(saved["seasons"], serde_json::json!([0, 1, 2]));
    assert_eq!(saved["addNewSeasons"], false);
    assert_eq!(saved["knownSeasons"][0]["future"], true);
    assert_eq!(saved["future"], "keep");
    Ok(())
}

#[test]
fn wanted_episode_ranges_replace_only_covered_placeholders() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    for n in 1..=3 {
        db.save(&MediaItem {
            id: format!("pending-{n}"),
            path: format!("virtual-{n}"),
            kind: "Show".into(),
            title: "Harbor".into(),
            series: Some("Harbor".into()),
            show_id: Some("tracked".into()),
            season: Some(2),
            episode: Some(n),
            is_virtual: true,
            available: false,
            ..Default::default()
        })?;
    }
    db.set_setting("wanted:tracked",r#"{"id":"tracked","title":"Harbor","year":2024,"kind":"Show","type":"tv","provider":"tmdb","providerId":42,"seasons":[2]}"#)?;
    db.mark_watched("pending-2", true)?;
    f.file("Harbor (2024)/Season 2/S02E01-E02.mkv", "")?;
    db.scan()?;
    let items = db.all()?;
    assert_eq!(items.len(), 2);
    assert!(
        items
            .iter()
            .all(|i| i.show_id.as_deref() == Some("tracked"))
    );
    assert!(items.iter().any(|i| i.is_virtual && i.episode == Some(3)));
    assert!(items.iter().any(|i| i.watched && !i.is_virtual));
    assert_eq!(db.reconcile_wanted()?, 0);
    db.remove_selection(&[], &["tracked".into()])?;
    assert_eq!(db.all()?.len(), 1);
    assert!(db.setting("wanted:tracked")?.is_none());
    Ok(())
}

#[test]
fn language_detection_maps_player_ordinals_to_container_ids() -> Result<()> {
    let f = Fixture::new()?;
    let path = f.file("Harbor.mkv", "data")?;
    let db = &f.library;
    db.scan()?;
    assert_eq!(language("ger"), Some("de"));
    assert_eq!(language("pt-BR"), Some("pt"));
    let key = tracks::file_key(&db.all()?.remove(0)).unwrap();
    // OCR can complete before the first container probe.
    db.cache_track_language(&path, false, 1, Some("ita"))?;
    assert_eq!(db.track_language(&path, false, 1)?.as_deref(), Some("it"));
    db.set_setting(&format!("trackList:{key}"), "a1=en;s2=;a3=;s4=")?;
    db.cache_track_language(&path, false, 2, Some("spa"))?;
    db.cache_track_language(&path, true, 2, None)?;
    assert_eq!(
        db.setting(&format!("trackLanguage:{key}:s4"))?.as_deref(),
        Some("es")
    );
    assert_eq!(db.track_language(&path, true, 1)?.as_deref(), Some("en"));
    assert_eq!(db.track_language(&path, true, 2)?.as_deref(), Some(""));
    assert_eq!(db.all()?[0].subtitle_languages, ["it", "es"]);
    fs::write(&path, "a different release")?;
    assert!(db.track_language(&path, false, 2)?.is_none());
    Ok(())
}

#[test]
fn metadata_expiry_reverts_provider_fields_and_keeps_user_edits() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    let now = chrono::Utc::now().timestamp_millis();
    let mut item = MediaItem {
        id: "one".into(),
        path: "episode.mkv".into(),
        title: "Local".into(),
        series: Some("Translated".into()),
        season: Some(1),
        season_title: Some("Downloaded".into()),
        overview: Some("User edit".into()),
        metadata_locked: true,
        metadata_fetched_at: now,
        episode_title: Some("Recent".into()),
        ..Default::default()
    };
    item.provider_ids.insert("tmdb".into(), "17".into());
    item.tmdb_fields = serde_json::json!({
        "series":{"value":"\"Translated\"","original":"\"Local\"","fetchedAt":1},
        "seasonTitle":{"value":"\"Downloaded\"","original":"null","fetchedAt":1},
        "overview":{"value":"\"Provider\"","original":"null","fetchedAt":1},
        "episodeTitle":{"value":"\"Recent\"","original":"null","fetchedAt":now},
        "providerIds.tmdb":{"value":"\"17\"","original":"null","fetchedAt":1}
    });
    db.save(&item)?;
    db.set_setting(
        "wanted:show",
        r#"{"id":"show","provider":"tmdb","fetchedAt":1,"title":"Chosen","overview":"Downloaded"}"#,
    )?;
    let folder = db.root.join("posters");
    fs::create_dir_all(&folder)?;
    let cached = folder.join(format!("gpui-{}.jpg", "a".repeat(32)));
    let personal = folder.join("my-poster.jpg");
    for file in [&cached, &personal] {
        fs::File::create(file)?
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(946_684_800))?;
    }
    let expired = db.all()?.remove(0);
    assert_eq!(expired.series.as_deref(), Some("Local"));
    assert_eq!(expired.season_title, None);
    assert_eq!(expired.overview.as_deref(), Some("User edit"));
    assert_eq!(expired.episode_title.as_deref(), Some("Recent"));
    assert_eq!(expired.provider_id("tmdb"), None);
    assert!(expired.metadata_locked && expired.metadata_fetched_at == 0);
    let wanted: Value = serde_json::from_str(&db.setting("wanted:show")?.unwrap())?;
    assert_eq!(wanted["title"], "Chosen");
    assert!(wanted["overview"].is_null());
    assert!(personal.is_file() && !cached.exists());
    Ok(())
}

#[test]
fn nfo_export_round_trips_local_fields_and_preserves_unknown_xml() -> Result<()> {
    let f = Fixture::new()?;
    let video = f.file("Harbor/Season 1/Harbor.S01E01-E02.mkv", "data")?;
    let path=f.file("Harbor/Season 1/Harbor.S01E01-E02.nfo",
        r#"<episodedetails xmlns:test="org.example"><title>Old</title><test:custom><child x="one"/></test:custom></episodedetails>"#)?;
    let mut item = names::parse(&video, Some(&f.folder), "Show", &mut Default::default());
    item.episode_title = Some("A & <B>".into());
    item.episode_overview = Some("Downloaded".into());
    item.tmdb_fields = serde_json::json!({"episodeOverview":{"value":"\"Downloaded\"","original":"\"Local plot\"","fetchedAt":1234}});
    item.season_title = Some("A season".into());
    item.provider_ids.insert("tvmaze".into(), "123".into());
    item.cast = vec!["A <C>".into()];
    item.locked_fields = vec!["EpisodeTitle".into()];
    item.export_nfo()?;
    let raw = fs::read_to_string(&path)?;
    assert!(raw.contains(r#"<test:custom><child x="one"/></test:custom>"#));
    assert!(raw.contains("A &amp; &lt;B&gt;"));
    assert!(!raw.contains("Downloaded") && !raw.contains("tvmaze"));
    let read = names::parse(&video, Some(&f.folder), "Show", &mut Default::default());
    assert_eq!(read.episode_title, item.episode_title);
    assert_eq!(read.episode_overview.as_deref(), Some("Local plot"));
    assert_eq!(read.episode_end, Some(2));
    assert_eq!(read.season_title, item.season_title);
    assert_eq!(read.provider_ids, item.provider_ids);
    assert_eq!(read.cast, item.cast);
    assert_eq!(read.locked_fields, item.locked_fields);
    fs::write(&path, "<episodedetails><broken>")?;
    assert!(item.export_nfo().is_err());
    assert_eq!(fs::read_to_string(path)?, "<episodedetails><broken>");
    Ok(())
}

#[test]
fn scans_combine_verified_copies_only_when_enabled_and_compatible() -> Result<()> {
    let f = Fixture::new()?;
    for (dir, tmdb, episode) in [("Harbor", 17, 1), ("Port", 17, 2), ("Unrelated", 18, 3)] {
        f.file(&format!("{dir}/Season 1/S01E0{episode}.mkv"), "")?;
        f.file(
            &format!("{dir}/tvshow.nfo"),
            format!(
                "<tvshow><title>{dir}</title><tmdbid>{tmdb}</tmdbid><imdbid>tt123</imdbid></tvshow>"
            ),
        )?;
    }
    let db = &f.library;
    db.set_setting("metadata-options", r#"{"combineShowFolders":false}"#)?;
    db.scan()?;
    let before = db.all()?;
    let count = |items: &[MediaItem]| {
        items
            .iter()
            .map(MediaItem::show_key)
            .collect::<std::collections::HashSet<_>>()
            .len()
    };
    assert_eq!(count(&before), 3);
    let mut locked = before[0].clone();
    locked.locked_fields.push("ShowId".into());
    db.save(&locked)?;
    db.set_setting("metadata-options", r#"{"combineShowFolders":true}"#)?;
    db.scan()?;
    assert_eq!(count(&db.all()?), 3);
    locked.locked_fields.clear();
    db.save(&locked)?;
    db.scan()?;
    let after = db.all()?;
    assert_eq!(count(&after), 2);
    let key = after
        .iter()
        .find(|i| i.episode == Some(1))
        .unwrap()
        .show_key();
    assert_eq!(
        db.setting(&format!("show-holds-copies:{key}"))?.as_deref(),
        Some("1")
    );
    assert!(after.iter().all(|i| {
        before
            .iter()
            .any(|old| old.id == i.id && old.path == i.path)
    }));
    db.set_setting("metadata-options", r#"{"combineShowFolders":false}"#)?;
    db.scan()?;
    assert_eq!(count(&db.all()?), 2);
    Ok(())
}

#[test]
fn loose_episode_joins_one_folder_and_replacement_inherits_progress() -> Result<()> {
    let f = Fixture::new()?;
    let original = f.file("Harbor/Season 1/Harbor.S01E01.mkv", "data")?;
    f.file("Harbor.S01E02.mkv", "episode2")?;
    let db = &f.library;
    db.scan()?;
    let items = db.all()?;
    assert_eq!(items[0].show_key(), items[1].show_key());
    let old = &items[0].id;
    db.mark_watched(old, true)?;
    db.save_progress(old, 42000, 60000, false)?;
    db.hide_continue(old, true)?;
    fs::remove_file(&original)?;
    f.file("Harbor/Season 1/Harbor.S01E01.1080p.mp4", "new release")?;
    let changed = db.scan()?;
    assert_eq!((changed.removed, changed.missing), (1, 0));
    let after = db.all()?;
    assert_eq!(after.len(), 2);
    assert_ne!(after[0].id, *old);
    assert!(after[0].watched && after[0].hidden_at > 0 && after[0].position_ms == 42000);
    Ok(())
}

#[test]
fn shared_season_waits_for_consistent_numbering_and_evidence() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    for copy in ["a", "b"] {
        for episode in 1..=3 {
            let id = format!("{copy}-{episode}");
            db.save(&MediaItem {
                id: id.clone(),
                path: format!("{id}.mkv"),
                title: "Harbor".into(),
                series: Some("Harbor".into()),
                show_id: Some(copy.into()),
                series_path: Some(copy.into()),
                metadata_provider: Some("tmdb".into()),
                metadata_id: Some(91),
                season: Some(1),
                episode: Some(episode),
                episode_title: Some(format!("Reading {episode}")),
                ..Default::default()
            })?;
        }
    }
    let c = db.connect()?;
    assert_eq!(grouping::settle(&c, true, false)?, 0);
    let all = db.all()?;
    for name in ["a", "b"] {
        let evidence = order::Evidence::new(all.iter().filter(|i| i.show_key() == name));
        db.set_setting(
            &format!("episode-order-weighed:{name}"),
            &evidence.signature("aired"),
        )?;
    }
    assert_eq!(grouping::settle(&c, true, false)?, 3);
    assert!(db.all()?.iter().all(|i| i.show_key() == "a"));
    Ok(())
}

#[test]
fn desktop_episode_schema_examples() -> Result<()> {
    const SCHEMA: &str =
        include_str!("../../../../tests/BlackPearl.Smoke/FilenameSchemaFixture.cs");
    let f = Fixture::new()?;
    let mut failures = Vec::new();
    let mut files = local::Files::default();
    let mut check = |name: &str,
                     season: Option<i32>,
                     episode: Option<i32>,
                     end: Option<i32>,
                     subtitle: Option<&str>,
                     conflict: bool| {
        let i = names::parse(&f.folder.join(name), Some(&f.folder), "Mixed", &mut files);
        if i.episode != episode
            || i.episode_end != end
            || i.numbering_conflict.is_some() != conflict
            || (season.is_some() && i.season != season)
            || (subtitle.is_some() && i.episode_title.as_deref() != subtitle)
            || (episode.is_some() && i.series.as_deref() != Some("Example"))
            || (episode.is_none() && i.series.is_some())
        {
            failures.push(format!(
                "{name} => {:?} {:?} {:?} {:?} {:?} {:?}",
                i.series, i.season, i.episode, i.episode_end, i.episode_title, i.numbering_conflict
            ));
        }
    };
    let literals = Regex::new(r#"foreach \(var (?:marker|name) in new\[\] \{ (".+?") \}\)"#)?;
    let mut cases = 0;
    for c in literals.captures_iter(SCHEMA) {
        for marker in serde_json::from_str::<Vec<String>>(&format!("[{}]", &c[1]))? {
            if c[1].starts_with("\"S02E03\"") {
                check(
                    &format!("Example {marker} - Pilot [1080p x265].mkv"),
                    Some(2),
                    Some(3),
                    None,
                    Some("Pilot"),
                    false,
                );
            } else if c[1].starts_with("\"- 03 -\"") {
                check(
                    &format!("Anime/Example {marker} Pilot [KM-Dual-DVDRIP].mkv"),
                    Some(1),
                    Some(3),
                    None,
                    Some("Pilot"),
                    false,
                );
            } else if c[1].starts_with("\"S01E02E04\"") {
                check(
                    &format!("Example {marker}.mkv"),
                    None,
                    Some(if marker.starts_with("S01E04") {
                        4
                    } else if marker.starts_with("S01E01") {
                        1
                    } else {
                        2
                    }),
                    None,
                    None,
                    true,
                );
            } else if c[1].starts_with("\"Example.2024") {
                check(&format!("Movies/{marker}"), None, None, None, None, false);
            } else {
                continue;
            }
            cases += 1;
        }
    }
    let ranges = Regex::new(r#"\("([^"]+)", 2, ([34])\)"#)?;
    for c in ranges.captures_iter(SCHEMA) {
        check(
            &format!("Example {} - Combined.mkv", &c[1]),
            Some(1),
            Some(2),
            Some(c[2].parse()?),
            Some("Combined"),
            false,
        );
        cases += 1;
    }
    check(
        "Anime/Example [02-04] - Combined.mkv",
        Some(1),
        Some(2),
        Some(4),
        Some("Combined"),
        false,
    );
    check(
        "Anime/Example-03-Pilot.mkv",
        Some(1),
        Some(3),
        None,
        Some("Pilot"),
        false,
    );
    check(
        "Example S03E07 - 42.mkv",
        Some(3),
        Some(7),
        None,
        Some("42"),
        false,
    );
    check(
        "Example S01E05 - 24 Hours.mkv",
        Some(1),
        Some(5),
        None,
        Some("24 Hours"),
        false,
    );
    check(
        "Shows/Example/Season 02/Example 203.mkv",
        Some(2),
        Some(3),
        None,
        None,
        false,
    );
    check(
        "Shows/Example/Season 02/Example 0203.mkv",
        Some(2),
        Some(3),
        None,
        None,
        false,
    );
    assert!(
        cases >= 56 && failures.is_empty(),
        "{cases} cases, {} failed\n{}",
        failures.len(),
        failures.join("\n")
    );
    Ok(())
}

#[test]
fn legacy_import_repairs_release_folders_and_backs_up_queues_and_ids() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    db.set_folders(&[f.root("", "Show")])?;
    let mut ids = Vec::new();
    for release in [
        "Harbor.S01.1080p",
        "Harbor.S02.1080p",
        "Harbor.S02E02.1080p",
    ] {
        let season = if release.contains("S01") { 1 } else { 2 };
        let episode = if release.contains("E02") { 2 } else { 1 };
        let path = f.file(
            &format!("Harbor/{release}/Harbor.S0{season}E0{episode}.mkv"),
            "",
        )?;
        let mut item = names::parse(&path, Some(&f.folder), "Show", &mut Default::default());
        let dir = path.parent().unwrap().to_string_lossy().into_owned();
        item.series_path = Some(dir.clone());
        item.show_id = Some(format!("show-{}", hash(&path_key(&dir))));
        item.overview = Some("Plot".into());
        ids.push(item.id.clone());
        db.save(&item)?;
    }
    db.set_setting("release-folder-hierarchy-version", "0")?;
    let queue = SavedQueue {
        id: "q".into(),
        name: "Series".into(),
        media_ids: ids.clone(),
    };
    db.set_queues(std::slice::from_ref(&queue))?;
    let reopened = Library::open(&db.root)?;
    let all = reopened.all()?;
    assert_eq!(all.iter().map(|i| i.id.clone()).collect::<Vec<_>>(), ids);
    assert_eq!(reopened.queues()?, [queue]);
    assert!(all.iter().all(|i| i.show_key() == all[0].show_key()
        && i.overview.as_deref() == Some("Plot")
        && i.series_path.as_deref() == f.folder.join("Harbor").to_str()));
    let backup = Connection::open(db.root.join(repair::BACKUPS[0]))?;
    let count =
        |db: &Connection| db.query_row("SELECT count(*) FROM shows", [], |r| r.get::<_, i32>(0));
    assert_eq!(count(&backup)?, 3);
    assert_eq!(count(&reopened.connect()?)?, 1);
    assert_eq!(reopened.scan()?.added, 0);
    Ok(())
}

#[test]
fn import_tracks_and_expires_legacy_tmdb_fields_in_library_and_recovery_copy() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    let path = f.file("Harbor/Season 1/Harbor.S01E01.mkv", "")?;
    let mut item = names::parse(&path, Some(&f.folder), "Show", &mut Default::default());
    item.metadata_provider = Some("tmdb".into());
    item.metadata_id = Some(5);
    item.provider_ids.insert("tmdb".into(), "5".into());
    item.artwork_fetched_at = 1;
    item.metadata_fetched_at = 1;
    item.episode_source = Some("https://www.themoviedb.org/tv/5/season/1/episode/1".into());
    item.episode_title = Some("Remote episode".into());
    item.overview = Some("Local description".into());
    item.local_metadata_fields.push("Overview".into());
    item.series = Some("Remote title".into());
    db.save(&item)?;
    db.mark_watched(&item.id, true)?;
    let conn = db.connect()?;
    conn.execute("DELETE FROM settings WHERE key='gpui-library-import'", [])?;
    let backup = db.root.join(repair::BACKUPS[1]);
    conn.execute("VACUUM INTO ?1", [backup.to_str().unwrap()])?;
    let imported = Library::open(&db.root)?.all()?.remove(0);
    assert!(imported.watched);
    assert_eq!(imported.id, item.id);
    for copy in [
        imported,
        store::read_catalog(&Connection::open(backup)?)?.remove(0),
    ] {
        assert_eq!(copy.series.as_deref(), Some("Harbor"));
        assert_eq!(copy.overview.as_deref(), Some("Local description"));
        assert!(copy.episode_title.is_none() && copy.provider_id("tmdb").is_none());
    }
    Ok(())
}

#[test]
fn restart_parts_and_numbered_specials_keep_distinct_numbering() -> Result<()> {
    let f = Fixture::new()?;
    f.library.set_folders(&[f.root("", "Anime")])?;
    for n in 1..=2 {
        f.file(
            &format!("Harbor/Part {n}/[Group] Harbor Part {n} - 01.mkv"),
            "",
        )?;
    }
    f.file("Harbor/Extras/Harbor.S00E01.mkv", "")?;
    f.library.scan()?;
    let items = f.library.all()?;
    assert_eq!(items.len(), 3);
    let next = items.iter().find(|i| i.source_part == Some(2)).unwrap();
    assert!(next.episode.is_none() && next.source_part_episode == Some(1));
    assert!(
        items
            .iter()
            .all(|i| i.show_key() == next.show_key() && !i.is_bonus)
    );
    assert!(
        items
            .iter()
            .any(|i| i.season == Some(0) && i.episode == Some(1))
    );
    let mut mapped = next.clone();
    mapped.metadata_provider = Some("tvmaze".into());
    mapped.metadata_type = Some("tv".into());
    mapped.season = Some(2);
    mapped.episode = Some(1);
    mapped.absolute_episode = Some(13);
    f.library.save(&mapped)?;
    f.library.scan()?;
    let next = f
        .library
        .all()?
        .into_iter()
        .find(|i| i.source_part == Some(2))
        .unwrap();
    assert_eq!(
        (next.season, next.episode, next.absolute_episode),
        (Some(2), Some(1), Some(13))
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn imported_unmapped_windows_roots_do_not_block_scans_or_lose_history() -> Result<()> {
    let root = tempfile::tempdir()?;
    let source = root.path().join("windows");
    let dest = root.path().join("copy");
    let media = root.path().join("mapped");
    fs::create_dir(&media)?;
    fs::write(media.join("Here.mkv"), b"video")?;
    let db = Library::open(&source)?;
    db.set_folders(&[
        LibraryFolder {
            path: r"M:\Shows".into(),
            kind: "Mixed".into(),
        },
        LibraryFolder {
            path: r"N:\Films".into(),
            kind: "Movie".into(),
        },
    ])?;
    db.save(&MediaItem {
        id: "here".into(),
        path: r"M:\Shows\Here.mkv".into(),
        title: "Here".into(),
        ..Default::default()
    })?;
    db.save(&MediaItem {
        id: "away".into(),
        path: r"n:\FILMS\Away.mkv".into(),
        title: "Away".into(),
        ..Default::default()
    })?;
    db.mark_watched("away", true)?;
    assert_eq!(
        import_profile(&source, &dest, &[(r"M:\Shows".into(), media)])?,
        2
    );
    let imported = Library::open(&dest)?;
    let report = imported.scan()?;
    assert_eq!(report.removed, 0);
    assert_eq!(report.warnings.len(), 1);
    assert_eq!(report.scanned, 1);
    let items = imported.all()?;
    assert!(items.iter().any(|i| i.id == "here" && i.available));
    assert!(
        items
            .iter()
            .any(|i| i.id == "away" && !i.available && i.watched)
    );
    Ok(())
}

#[test]
fn desktop_metadata_recovery_only_resets_contradicted_automatic_matches() -> Result<()> {
    let f = Fixture::new()?;
    for (id, file, year, text) in [
        (
            "title",
            "Blade.Runner.2049.2017.2160p.BluRay.mkv",
            2049,
            "Blade Runner is a 1982 science fiction film.",
        ),
        (
            "taxi",
            "Taxi.mkv",
            1998,
            "Taksi is a 1990 Indonesian drama film.",
        ),
        (
            "locked",
            "Locked.mkv",
            1998,
            "Taksi is a 1990 Indonesian drama film.",
        ),
        (
            "manual",
            "Manual.mkv",
            1998,
            "Taksi is a 1990 Indonesian drama film.",
        ),
        ("near", "Near.mkv", 2000, "A film is a 2001 comedy."),
        ("foreign", "Foreign.mkv", 2020, "Фильм 1998 года."),
    ] {
        f.library.save(&MediaItem {
            id: id.into(),
            path: f.folder.join(file).to_string_lossy().into_owned(),
            title: "Original".into(),
            kind: "Movie".into(),
            year: Some(year),
            metadata_provider: Some("wikipedia".into()),
            metadata_type: Some("movie".into()),
            metadata_id: Some(11),
            overview: Some(text.into()),
            poster_source: Some("Local artwork".into()),
            poster: Some("local.jpg".into()),
            matched: id == "manual",
            locked_fields: if id == "locked" {
                vec!["Year".into()]
            } else {
                vec![]
            },
            ..Default::default()
        })?;
    }
    f.library.set_setting("queues", "preserved")?;
    f.library.set_setting("metadata-identity-repair", "0")?;
    let db = Library::open(&f.library.root)?;
    let rows = db.all()?;
    for row in rows {
        if row.id == "title" {
            assert_eq!(row.title, "Blade Runner 2049");
            assert_eq!(row.year, Some(2017));
        }
        if matches!(row.id.as_str(), "title" | "taxi" | "foreign") {
            assert_eq!(row.metadata_id, None, "{}", row.id);
            assert_eq!(row.overview, None);
        } else {
            assert_eq!(row.metadata_id, Some(11));
        }
        assert_eq!(row.poster.as_deref(), Some("local.jpg"));
    }
    let backup = Connection::open(db.root.join(repair::BACKUPS[1]))?;
    assert_eq!(store::raw_item(&backup, "title")?.unwrap().year, Some(2049));
    assert_eq!(db.setting("queues")?.as_deref(), Some("preserved"));
    Ok(())
}

#[test]
fn pending_filename_reader_keeps_provenance_progress_and_manual_locks() -> Result<()> {
    let f = Fixture::new()?;
    assert_eq!(
        f.library.setting("filename-reader-version")?.as_deref(),
        Some("1")
    );
    for (id, file) in [
        ("wrong", "Harbor Lights/Harbor Lights - S01E03 - Name.mkv"),
        ("stale", "Harbor Lights/Harbor Lights - 05 [1080p].mkv"),
        ("locked", "Harbor Lights/Harbor Lights - 06 [1080p].mkv"),
        ("mapped", "Harbor Lights/Harbor Lights - 07 [1080p].mkv"),
        ("named", "Harbor Lights/Harbor Lights - 08 [1080p].mkv"),
        ("sequel", "Rock/Rock 2.mkv"),
    ] {
        let path = f.file(file, b"v")?;
        let mut item = names::parse(
            &path,
            Some(&f.folder),
            "Mixed",
            &mut local::Files::default(),
        );
        item.id = id.into();
        item.metadata_fetched_at = 5000;
        match id {
            "wrong" | "sequel" => {
                item.title = "Film".into();
                item.kind = "Movie".into();
                item.series = None;
                item.season = None;
                item.episode = None;
                item.episode_title = None;
                item.metadata_provider = Some("tvmaze".into());
                item.metadata_id = Some(70);
                item.metadata_type = Some("movie".into());
                item.overview = Some("Film plot".into());
                item.poster = Some("film.jpg".into());
                item.poster_source = Some("https://example.org/movie/70".into());
            }
            "mapped" => {
                item.season = Some(3);
                item.episode = Some(2);
                item.absolute_episode = Some(7);
                item.metadata_id = Some(44);
                item.metadata_provider = Some("tvmaze".into());
                item.metadata_type = Some("tv".into());
                item.numbering_order = "absolute".into();
                item.overview = Some("Provider plot".into());
            }
            _ => {
                item.season = Some(9);
                item.episode = Some(99);
                item.episode_overview = Some("Previous".into());
                item.episode_source = Some("fixture".into());
                if id == "locked" {
                    item.locked_fields = vec!["Season".into(), "Episode".into()];
                } else if id == "named" {
                    item.locked_fields = vec!["EpisodeOverview".into()];
                }
            }
        }
        f.library.save(&item)?;
    }
    f.file("Rock/Rock 3.mkv", b"v")?;
    f.library.set_setting("metadata-retry:title:wrong", "{}")?;
    f.library.mark_watched("stale", true)?;
    f.library.set_setting(
        "queues",
        r#"[{"id":"q","name":"Queue","mediaIds":["stale","wrong"]}]"#,
    )?;
    f.library.connect()?.execute(
        "DELETE FROM settings WHERE key IN ('gpui-library-import','filename-reader-version')",
        [],
    )?;
    let db = Library::open(&f.library.root)?;
    assert_eq!(
        db.setting("filename-reader-version")?.as_deref(),
        Some("pending")
    );
    db.scan()?;
    assert_eq!(db.setting("filename-reader-version")?.as_deref(), Some("1"));
    assert!(db.setting("metadata-retry:title:wrong")?.is_none());
    assert_eq!(db.queues()?[0].media_ids, ["stale", "wrong"]);
    let all = db.all()?;
    let entry = |id: &str| all.iter().find(|i| i.id == id).unwrap();
    assert_eq!(entry("stale").episode, Some(5));
    assert_eq!(entry("stale").episode_overview, None);
    assert_eq!(entry("stale").episode_source, None);
    assert!(entry("stale").watched);
    assert_eq!(entry("locked").episode, Some(99));
    assert_eq!(entry("named").episode, Some(8));
    assert_eq!(entry("named").episode_overview.as_deref(), Some("Previous"));
    assert_eq!(entry("wrong").episode, Some(3));
    assert_eq!(entry("wrong").metadata_id, None);
    assert_eq!(entry("wrong").poster, None);
    // The incorrect film overview is discarded. A catalogue read should
    // still inherit the real show's overview from the mapped episode.
    let raw = store::raw_item(&db.connect()?, "wrong")?.unwrap();
    assert_eq!(raw.overview, None);
    assert_eq!(entry("wrong").overview.as_deref(), Some("Provider plot"));
    assert_eq!(entry("wrong").provider_id("tvmaze").as_deref(), Some("44"));
    assert_eq!(entry("sequel").metadata_id, Some(70));
    assert_eq!(entry("mapped").episode, Some(2));
    assert_eq!(entry("mapped").season, Some(3));
    assert_eq!(entry("mapped").metadata_id, Some(44));
    assert_eq!(entry("mapped").metadata_fetched_at, 5000);
    let backup = Connection::open(db.root.join(repair::BACKUPS[2]))?;
    assert_eq!(
        store::raw_item(&backup, "stale")?.unwrap().episode,
        Some(99)
    );
    Ok(())
}

#[test]
fn reclassifying_a_film_keeps_existing_series_and_season_details() -> Result<()> {
    for film_first in [false, true] {
        let f = Fixture::new()?;
        let db = &f.library;
        let film = MediaItem {
            id: "misidentified".into(),
            path: "Harbor S01E01.mkv".into(),
            title: "Film".into(),
            kind: "Movie".into(),
            metadata_provider: Some("tvmaze".into()),
            metadata_id: Some(70),
            metadata_type: Some("movie".into()),
            overview: Some("Wrong plot".into()),
            ..Default::default()
        };
        db.save(&film)?;
        let corrected = MediaItem {
            id: film.id,
            path: film.path,
            kind: "Show".into(),
            series: Some("Harbor".into()),
            show_id: Some("harbor-folder".into()),
            season: Some(1),
            episode: Some(1),
            ..Default::default()
        };
        let known = MediaItem {
            id: "known".into(),
            path: "Harbor S01E02.mkv".into(),
            episode: Some(2),
            metadata_provider: Some("tvmaze".into()),
            metadata_id: Some(44),
            metadata_type: Some("tv".into()),
            overview: Some("Shared plot".into()),
            season_overview: Some("Season plot".into()),
            series_poster: Some("cover.jpg".into()),
            ..corrected.clone()
        };
        let order = if film_first {
            [&corrected, &known]
        } else {
            [&known, &corrected]
        };
        for row in order {
            db.save(row)?;
        }
        let rows = db.all()?;
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row.overview.as_deref(), Some("Shared plot"));
            assert_eq!(row.season_overview.as_deref(), Some("Season plot"));
            assert_eq!(row.series_poster.as_deref(), Some("cover.jpg"));
            assert_eq!(row.provider_id("tvmaze").as_deref(), Some("44"));
        }
    }
    Ok(())
}

#[test]
fn pending_reader_waits_for_video_drives_and_ignores_unmounted_music() -> Result<()> {
    let f = Fixture::new()?;
    f.library
        .set_setting("filename-reader-version", "pending")?;
    f.library.set_folders(&[f.root("offline", "Show")])?;
    f.library.scan()?;
    assert_eq!(
        f.library.setting("filename-reader-version")?.as_deref(),
        Some("pending")
    );
    f.library.set_folders(&[f.root("offline", "Music")])?;
    f.library.scan()?;
    assert_eq!(
        f.library.setting("filename-reader-version")?.as_deref(),
        Some("1")
    );
    Ok(())
}

#[test]
fn model_distinguishes_absolute_runs_packed_seasons_and_fractional_episodes() -> Result<()> {
    let f = Fixture::new()?;
    for n in 1..=220 {
        f.file(&format!("Harbor Flat/Harbor Flat - {n:03}.mkv"), b"v")?;
    }
    for n in 1..=12 {
        f.file(
            &format!("Harbor Pack/Season 1/Harbor Pack 01{n:02}.mkv"),
            b"v",
        )?;
    }
    for suffix in ["01", "02", "03", "02.5", "02.5v2"] {
        f.file(
            &format!("Half Beside/[Grp] Calm Beside - {suffix}.mkv"),
            b"v",
        )?;
    }
    let mut files = local::Files::default();
    let mut parse = |s: &str| names::parse(&f.folder.join(s), Some(&f.folder), "Mixed", &mut files);
    for n in 1..=220 {
        let i = parse(&format!("Harbor Flat/Harbor Flat - {n:03}.mkv"));
        assert_eq!((i.season, i.episode), (Some(1), Some(n)));
    }
    for n in 1..=12 {
        let i = parse(&format!("Harbor Pack/Season 1/Harbor Pack 01{n:02}.mkv"));
        assert_eq!((i.season, i.episode), (Some(1), Some(n)));
    }
    for file in [
        "[SubsPlease] Calm Half - 06.5 (1080p) [85FA2045].mkv",
        "Calm Half - 12.5.mkv",
        "[Grp] Calm Half - 07.5v2 [1080p].mkv",
    ] {
        let i = parse(&format!("Half Loose/{file}"));
        assert_eq!(i.series.as_deref(), Some("Calm Half"), "{file}");
        assert!(
            !i.is_bonus && i.episode.is_none() && i.kind != "Movie",
            "{file}"
        );
    }
    assert_eq!(
        parse("Half Loose/Calm Half - 12.5.mkv")
            .episode_title
            .as_deref(),
        Some("12.5")
    );
    for suffix in ["02.5", "02.5v2"] {
        let i = parse(&format!("Half Beside/[Grp] Calm Beside - {suffix}.mkv"));
        assert_eq!(i.series.as_deref(), Some("Calm Beside"));
        assert!(
            i.is_bonus && i.season == Some(0) && i.episode.is_none(),
            "{suffix}"
        );
    }
    let i = parse("Half Beside/[Grp] Calm Beside - 02.mkv");
    assert_eq!(i.episode, Some(2));
    Ok(())
}

#[test]
fn desktop_dates_disc_streams_and_show_context() -> Result<()> {
    let f = Fixture::new()?;
    for n in [3, 9, 14] {
        f.file(
            &format!("Knight Harbor 28/knight harbor 28 {n:02} zz.mkv"),
            b"v",
        )?;
    }
    for n in 1..=3 {
        f.file(
            &format!("Harbor Lights TV/Harbor Lights TV - {n:02}.mkv"),
            b"v",
        )?;
        for folder in ["Calm Harbor", "Calm Harbor (2010)"] {
            f.file(
                &format!(
                    "{folder}/Calm.Harbor.S04.1080p.BluRay.x265/Calm.Harbor.S04E{n:02}.1080p.mkv"
                ),
                b"v",
            )?;
        }
    }
    let mut files = local::Files::default();
    let mut parse = |s: &str| names::parse(&f.folder.join(s), Some(&f.folder), "Mixed", &mut files);
    for (s, expected) in [
        (
            "Harbor.News.2026.11.02.Guest.Name.1080p.WEB.h264-GRP.mkv",
            "2026-11-02",
        ),
        (
            "Harbor News 2026 10 29 720p WEBRip h264-GRP.mp4",
            "2026-10-29",
        ),
        (
            "Harbor News 4th December 2020 WEBRip h264-GRP.mkv",
            "2020-12-04",
        ),
        ("Harbor News 20200116.mp4", "2020-01-16"),
        ("Harbor News 2-29-24.mkv", "2024-02-29"),
    ] {
        let i = parse(s);
        assert_eq!(i.air_date.as_deref(), Some(expected), "{s}");
        assert_eq!(i.episode, None);
    }
    assert_eq!(
        parse("Knight Harbor 28/knight harbor 28 09 zz.mkv").episode,
        Some(9)
    );
    let i = parse("Anthology/[2001-09-25] [TV Series] Ccc Show - Song Name [A1B2C3D4].mp4");
    assert_eq!(i.title, "Ccc Show");
    let i = parse("[BDMV] Harbor Lights/OVA/BDMV/STREAM/00005.m2ts");
    assert_eq!(i.title, "Harbor Lights");
    assert_eq!(i.episode, None);
    let i = parse("Harbor Lights TV/Extras/CM/Harbor Lights TV - CM 07.mkv");
    assert!(i.is_bonus && i.episode.is_none() && !i.is_extra);
    for (folder, year) in [("Calm Harbor", None), ("Calm Harbor (2010)", Some(2010))] {
        let i = parse(&format!(
            "{folder}/Calm.Harbor.S04.1080p.BluRay.x265/Calm.Harbor.The.Long.Night.2016.1080p.BluRay.x264.mkv"
        ));
        assert!(i.is_bonus);
        assert_eq!(i.year, year);
    }
    Ok(())
}

#[test]
fn late_movie_sidecar_disambiguates_half_episode_but_keeps_numbered_runs() -> Result<()> {
    let f = Fixture::new()?;
    f.file("Late/Calm Late - 06.5.mkv", b"v")?;
    f.file("Regular/Calm Episodes - 01.mkv", b"v")?;
    f.file("Regular/Calm Episodes - 02.mkv", b"v")?;
    f.library.scan()?;
    assert!(f.library.all()?.iter().all(|item| item.series.is_some()));
    for folder in ["Late", "Regular"] {
        f.file(
            &format!("{folder}/movie.nfo"),
            b"https://www.imdb.com/title/tt0056802/",
        )?;
    }
    f.library.scan()?;
    let items = f.library.all()?;
    assert_eq!(items.len(), 3);
    let film = items.iter().find(|i| i.series.is_none()).unwrap();
    assert_eq!(film.provider_id("imdb").as_deref(), Some("tt0056802"));
    for number in [1, 2] {
        let part = items.iter().find(|i| i.episode == Some(number)).unwrap();
        assert_eq!(part.series.as_deref(), Some("Calm Episodes"));
        assert!(part.provider_id("imdb").is_none());
    }
    Ok(())
}

#[test]
fn camera_browses_one_level_and_respects_folder_boundaries() -> Result<()> {
    use camera::Kind;
    let f = Fixture::new()?;
    let db = &f.library;
    f.file("Film.mp4", "")?;
    f.file("Roll/b.MOV", "")?;
    db.scan()?;
    assert_eq!(db.all()?.len(), 2);
    f.file("Roll/A.JPG", "")?;
    f.file("Roll/notes.txt", "")?;
    f.file("Roll/Trips/One.webp", "")?;
    f.file("Roll/Hidden/.nomedia", "")?;
    f.file("Roll/Hidden/Two.jpg", "")?;
    f.file("Roll/Skip/Three.mp4", "")?;
    f.file("Roll/Shows/Series S01E01.mkv", "")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(f.path("Roll/Trips"), f.path("Roll/Link"))?;
    db.set_folders(&[
        f.root("", "Mixed"),
        f.root("Roll", "Camera"),
        f.root("Roll/Shows", "Show"),
    ])?;
    db.set_exclusions(&[f.path("Roll/Skip").to_string_lossy().into_owned()])?;
    db.scan()?;
    let movies = db.all()?;
    assert_eq!(movies.len(), 2);
    assert!(
        movies
            .iter()
            .all(|m| !m.path.ends_with("b.MOV") && !m.path.ends_with("Three.mp4"))
    );
    let roots = db.camera_entries(None)?;
    assert_eq!(roots.len(), 1);
    let contents = db.camera_entries(Some(&roots[0]))?;
    assert_eq!(
        contents
            .iter()
            .map(|e| (e.name.as_str(), e.kind))
            .collect::<Vec<_>>(),
        [
            ("Trips", Kind::Folder),
            ("A.JPG", Kind::Photo),
            ("b.MOV", Kind::Video)
        ]
    );
    let nested = db.camera_entries(Some(&contents[0]))?;
    assert_eq!(nested[0].name, "One.webp");
    f.file("Roll/Trips/Inland/Walk/One.webp", "")?;
    f.file("Roll/Trips/Inland/Two.mp4", "")?;
    let slides = db.camera_slides(&roots)?;
    let overlapping =
        db.camera_slides(&[contents[0].clone(), roots[0].clone(), roots[0].clone()])?;
    assert_eq!(
        slides.iter().map(|e| &e.path).collect::<Vec<_>>(),
        overlapping.iter().map(|e| &e.path).collect::<Vec<_>>()
    );
    assert_eq!(
        slides.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        ["A.JPG", "b.MOV", "One.webp", "One.webp", "Two.mp4"]
    );
    nested[0].validate(db)?;
    f.file("Roll/Trips/.nomedia", "")?;
    assert!(nested[0].validate(db).is_err());
    assert_eq!(db.camera_slides(&roots)?.len(), 2);
    db.set_folders(&[f.root("", "Mixed")])?;
    assert!(contents[1].validate(db).is_err());
    assert!(db.camera_entries(None)?.is_empty());
    Ok(())
}

#[test]
fn camera_frames_keep_orientation_and_bgra_channels_while_tv_receives_jpeg() -> Result<()> {
    if crate::media_tools::location("ffmpeg").is_none() {
        return Ok(());
    }
    let f = Fixture::new()?;
    let photo = image::RgbImage::from_fn(640, 480, |x, y| {
        if y < 240 {
            image::Rgb([255, 0, 0])
        } else if x < 320 {
            image::Rgb([0, 255, 0])
        } else {
            image::Rgb([0, 0, 255])
        }
    });
    photo.save(f.path("colors.png"))?;
    f.library.set_folders(&[f.root("", "Camera")])?;
    let roots = f.library.camera_entries(None)?;
    let files = f.library.camera_entries(Some(&roots[0]))?;
    let source = &files[0];
    let full = source.desktop_picture(&f.library, true)?;
    assert_eq!(full.dimensions(), (640, 480));
    assert_eq!(full.get_pixel(0, 0).0, [0, 0, 255, 255]);
    assert_eq!(full.get_pixel(0, 479).0, [0, 255, 0, 255]);
    assert_eq!(full.get_pixel(639, 479).0, [255, 0, 0, 255]);
    let small = source.desktop_picture(&f.library, false)?;
    assert_eq!(small.dimensions(), (420, 315));
    let tv = source.picture(&f.library, true)?;
    assert_eq!(image::guess_format(&tv)?, image::ImageFormat::Jpeg);
    Ok(())
}

#[test]
fn camera_jpeg_previews_rotate_once_and_keep_desktop_and_tv_colors() -> Result<()> {
    use image::ImageEncoder;
    let f = Fixture::new()?;
    let photo = image::RgbImage::from_fn(1600, 800, |x, _| {
        if x < 800 {
            image::Rgb([255, 0, 0])
        } else {
            image::Rgb([0, 0, 255])
        }
    });
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new(&mut bytes);
    // Little endian TIFF, one Orientation tag (6 = rotate 90° clockwise).
    encoder.set_exif_metadata(vec![
        73, 73, 42, 0, 8, 0, 0, 0, 1, 0, 18, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
    ])?;
    encoder.encode_image(&photo)?;
    f.file("rotated.JPG", &bytes)?;
    f.library.set_folders(&[f.root("", "Camera")])?;
    let roots = f.library.camera_entries(None)?;
    let files = f.library.camera_entries(Some(&roots[0]))?;
    let desktop = files[0].desktop_picture(&f.library, false)?;
    let tv = image::load_from_memory(&files[0].picture(&f.library, false)?)?.into_rgb8();
    assert_eq!(desktop.dimensions(), (160, 320));
    assert_eq!(tv.dimensions(), desktop.dimensions());
    for (y, channel) in [(10, 0), (300, 2)] {
        assert!(tv.get_pixel(80, y)[channel] > 240);
        assert!(desktop.get_pixel(80, y)[2 - channel] > 240);
    }
    Ok(())
}

#[test]
fn camera_transport_streams_skip_text_files() -> Result<()> {
    let f = Fixture::new()?;
    f.file("Roll/messages.ts", "<TS version='2.1'></TS>")?;
    let mut stream = [0; 940];
    for n in 0..5 {
        stream[n * 188] = 0x47;
    }
    f.file("Roll/Recording.TS", stream)?;
    let db = &f.library;
    db.set_folders(&[f.root("Roll", "Camera")])?;
    let roots = db.camera_entries(None)?;
    let files = db.camera_slides(&roots)?;
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].name, "Recording.TS");
    Ok(())
}

#[test]
fn camera_nested_roots_are_visible_and_play_once() -> Result<()> {
    let f = Fixture::new()?;
    f.file("Roll/One.jpg", "")?;
    f.file("Roll/Trip/Two.jpg", "")?;
    f.file("Roll/Trip/Day 1/Three.mov", "")?;
    f.file("Roll/Trip/Movies/Four.mp4", "")?;
    let db = &f.library;
    db.set_folders(&[
        f.root("Roll", "Camera"),
        f.root(
            if cfg!(windows) {
                "Roll/trip"
            } else {
                "Roll/Trip"
            },
            "Camera",
        ),
        f.root("Roll/Trip/Movies", "Movie"),
    ])?;
    let roots = db.camera_entries(None)?;
    assert_eq!(roots.len(), 2);
    let roll = roots.iter().find(|e| e.name == "Roll").unwrap();
    let contents = db.camera_entries(Some(roll))?;
    assert!(contents.iter().any(|e| e.name == "Trip"));
    for selection in [std::slice::from_ref(roll), roots.as_slice()] {
        let slides = db.camera_slides(selection)?;
        assert_eq!(
            slides.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["One.jpg", "Three.mov", "Two.jpg"]
        );
    }
    Ok(())
}

#[test]
fn camera_file_aliases_respect_exclusions_and_skip_links_inside_the_gallery() -> Result<()> {
    let f = Fixture::new()?;
    f.file("Films/Harbor.2024.mp4", "film")?;
    let clip = f.file("Roll/Harbor.2024.mp4", "clip")?;
    let db = &f.library;
    db.set_folders(&[f.root("Films", "Movie"), f.root("Roll", "Camera")])?;
    db.scan()?;
    let aliases = [
        f.path("Films/../Roll/Harbor.2024.mp4"),
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(f.path("Roll"), f.path("Alias"))?;
            f.path("Alias/Harbor.2024.mp4")
        },
    ];
    for data in ["clip", "longer clip"] {
        fs::write(&clip, data)?;
        for path in &aliases {
            let Opened::Camera(entry) = db.resolve_opened(path)? else {
                panic!("alias borrowed a film's history");
            };
            assert_eq!(entry.path, clip);
            entry.validate(db)?;
        }
    }
    #[cfg(unix)]
    {
        let link = f.path("Roll/Shortcut.mp4");
        std::os::unix::fs::symlink(&clip, &link)?;
        assert!(db.resolve_opened(&link).is_err());
    }
    db.set_exclusions(&[clip.to_string_lossy().into_owned()])?;
    for path in &aliases {
        assert!(db.resolve_opened(path).is_err());
    }
    Ok(())
}

#[test]
fn camera_open_file_does_not_match_an_unrelated_film() -> Result<()> {
    let f = Fixture::new()?;
    let movie = f.file("Harbor.2024.mp4", "film")?;
    let clip = f.file("Roll/Harbor.2024.mp4", "clip")?;
    let db = &f.library;
    db.set_folders(&[f.root("", "Mixed"), f.root("Roll", "Camera")])?;
    db.scan()?;
    let item = db.all()?.remove(0);
    assert_eq!(Path::new(&item.path), movie);
    for data in ["clip", "longer clip"] {
        fs::write(&clip, data)?;
        let Opened::Camera(entry) = db.resolve_opened(&clip)? else {
            panic!("matched a camera clip to a movie");
        };
        assert_ne!(entry.id, item.id);
        assert_eq!(entry.kind, camera::Kind::Video);
        assert_eq!(entry.path, clip);
        entry.validate(db)?;
    }
    Ok(())
}

#[test]
fn camera_disk_thumbnails_require_a_current_visible_file() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    let path = f.path("tile.png");
    image::RgbImage::new(32, 32).save(&path)?;
    let original = path.metadata()?;
    db.set_folders(&[f.root("", "Camera")])?;
    let entry = db.camera_slides(&db.camera_entries(None)?)?.remove(0);
    let dir = db.root.join("camera-thumbnails");
    assert!(!dir.exists());
    entry.desktop_picture(db, false)?;
    assert_eq!(fs::read_dir(&dir)?.count(), 1);
    f.file(".nomedia", "")?;
    assert!(entry.desktop_picture(db, false).is_err());
    fs::remove_file(f.path(".nomedia"))?;

    // A copy tool can preserve the timestamp of a differently sized file.
    image::RgbImage::new(240, 180).save(&path)?;
    fs::File::options()
        .write(true)
        .open(&path)?
        .set_modified(original.modified()?)?;
    assert_ne!(path.metadata()?.len(), original.len());
    assert!(entry.desktop_picture(db, false).is_err());
    let updated = db.camera_slides(&db.camera_entries(None)?)?.remove(0);
    assert_ne!(updated.id, entry.id);
    assert_eq!(updated.desktop_picture(db, false)?.dimensions(), (240, 180));
    fs::remove_file(&path)?;
    assert!(updated.desktop_picture(db, false).is_err());
    db.set_folders(&[])?;
    assert_eq!(fs::read_dir(&dir)?.count(), 0);
    Ok(())
}

#[test]
fn camera_cache_unavailable_does_not_break_the_grid() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.library;
    let dir = db.root.join("camera-thumbnails");
    image::RgbImage::new(32, 32).save(f.path("photo.png"))?;
    db.set_folders(&[f.root("", "Camera")])?;
    let entry = db.camera_slides(&db.camera_entries(None)?)?.remove(0);
    fs::write(&dir, "occupied")?;
    let tile = entry.desktop_picture(db, false)?;
    assert_eq!(tile.dimensions(), (32, 32));
    assert_eq!(fs::read_to_string(&dir)?, "occupied");
    #[cfg(unix)]
    {
        fs::remove_file(&dir)?;
        std::os::unix::fs::symlink(&f.folder, &dir)?;
        assert_eq!(entry.desktop_picture(db, false)?, tile);
        assert_eq!(fs::read_dir(&f.folder)?.count(), 1);
    }
    Ok(())
}
