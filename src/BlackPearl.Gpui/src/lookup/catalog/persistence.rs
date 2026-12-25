//! Exercise the real SQLite store with offline provider replies. No fixture
//! falls back to the network when a URL is missing.
use super::*;

struct Fixture {
    dir: tempfile::TempDir,
    library: Library,
    p: Providers,
}

impl Fixture {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let library = Library::open(dir.path())?;
        library.set_setting(
            "metadata-options",
            r#"{"providers":["tvmaze"],"importMissing":true}"#,
        )?;
        let mut p = Providers::new(
            &library,
            dir.path().to_owned(),
            Stop::default(),
            String::new(),
            true,
        )?;
        let show = json!({"name":"Example","id":9,"premiered":"2021-01-01","type":"Scripted","summary":"<p>New description.</p>","externals":{"imdb":"tt123"}});
        p.net.offline(
            false,
            [
                ("/search/shows", json!([{"show":show}])),
                ("/shows/9", show),
                ("/shows/9/seasons", json!([{"number":1},{"number":2}])),
                (
                    "/shows/9/episodes",
                    json!([
                        {"season":1,"number":1,"airdate":"2021-01-01","name":"One"},
                        {"season":1,"number":2,"airdate":"2021-01-02","name":"Two"},
                        {"season":1,"number":3,"airdate":"2021-01-03","name":"Three"},
                        {"season":1,"number":4,"name":"Undated"},
                        {"season":2,"number":1,"airdate":"2099-01-01","name":"Future"}
                    ]),
                ),
            ],
        );
        Ok(Self { dir, library, p })
    }
    fn file(&self, n: i32) -> MediaItem {
        MediaItem {
            id: format!("file-{n}"),
            path: self
                .dir
                .path()
                .join(format!("Example.S01E{n:02}.mkv"))
                .display()
                .to_string(),
            title: "Example".into(),
            kind: "Show".into(),
            series: Some("Example".into()),
            year: Some(2021),
            season: Some(1),
            episode: Some(n),
            ..Default::default()
        }
    }
    fn add(&self) -> Result<Add> {
        let mut t = self.p.search("tvmaze", "Example", Some(true))?.remove(0);
        self.p.episodes(&mut t)?;
        let mut add = Add::new(t, None, self.p.options.clone());
        add.tracked.remove(&2);
        add.watched = 1;
        Ok(add)
    }
}

#[test]
fn failed_add_rolls_back_watch_marks_and_hierarchy() -> Result<()> {
    let f = Fixture::new()?;
    let add = f.add()?;
    let db = f.library.connect()?;
    db.execute_batch("CREATE TRIGGER reject_wanted BEFORE INSERT ON settings WHEN NEW.key GLOB 'wanted:*' BEGIN SELECT RAISE(ABORT,'test failure'); END;")?;
    assert!(
        add.save(&f.library, f.dir.path(), &Stop::default())
            .is_err()
    );
    for sql in [
        "SELECT count(*) FROM media",
        "SELECT count(*) FROM settings WHERE key GLOB 'watched:*'",
        "SELECT count(*) FROM shows",
        "SELECT count(*) FROM seasons",
    ] {
        assert_eq!(db.query_row(sql, [], |r| r.get::<_, i64>(0))?, 0);
    }
    Ok(())
}

#[test]
fn refresh_group_rolls_back_on_partial_sql_failure() -> Result<()> {
    let f = Fixture::new()?;
    f.library.save(&f.file(1))?;
    f.library.save(&f.file(2))?;
    let before = f.library.all()?;
    f.library.connect()?.execute_batch("CREATE TRIGGER deny_second BEFORE UPDATE ON media WHEN NEW.id='file-2' BEGIN SELECT RAISE(ABORT,'test failure'); END;")?;
    assert!(refresh(&f.p, &f.library, 1, |_| {}).is_err());
    assert_eq!(before, f.library.all()?);
    Ok(())
}

#[test]
fn manual_match_cannot_overwrite_an_edit_while_picker_open() -> Result<()> {
    let f = Fixture::new()?;
    f.library.save(&f.file(1))?;
    f.library.save(&f.file(2))?;
    let mut before = f.library.all()?;
    let results = matching::search(&f.p, &f.library, "Example", Some(&before[0]))?;
    before[1].episode_overview = Some("Local correction".into());
    f.library.save(&before[1])?;
    assert!(
        fix(
            &f.p,
            &f.library,
            &results.snapshot.unwrap(),
            &results.choices[0].title
        )
        .is_err()
    );
    assert_eq!(before, f.library.all()?);
    let results = matching::search(&f.p, &f.library, "Example", Some(&before[0]))?;
    f.library.mark_watched(&before[0].id, true)?;
    fix(
        &f.p,
        &f.library,
        &results.snapshot.unwrap(),
        &results.choices[0].title,
    )?;
    let after = f.library.all()?;
    assert_eq!(after.len(), 3);
    assert!(after[0].watched && after[0].matched);
    assert!(after.iter().all(|i| i.metadata_id == Some(9)));
    Ok(())
}

#[test]
fn refresh_skips_late_edits_new_members_and_rejected_matches() -> Result<()> {
    for change in ["overview", "season", "member", "rejected", "file"] {
        let f = Fixture::new()?;
        let item = f.file(1);
        f.library.save(&item)?;
        let msg = refresh(&f.p, &f.library, 1, |_| {
            let db = f.library.connect().unwrap();
            match change {
                "overview" => {
                    db.execute(
                        "UPDATE shows SET json=json_set(json,'$.overview','changed')",
                        [],
                    )
                    .unwrap();
                }
                "season" => {
                    db.execute(
                        "UPDATE seasons SET json=json_set(json,'$.title','changed')",
                        [],
                    )
                    .unwrap();
                }
                "member" => f.library.save(&f.file(2)).unwrap(),
                "rejected" => f
                    .library
                    .set_setting(
                        &format!("metadata-rejected:{}", item.show_key()),
                        r#"["tvmaze:tv:9"]"#,
                    )
                    .unwrap(),
                _ => {
                    db.execute(
                        "UPDATE media SET json=json_set(json,'$.fileWriteTime',12345)",
                        [],
                    )
                    .unwrap();
                }
            }
        })?;
        assert!(msg.contains("1 changed title skipped"), "{change} {msg}");
        assert!(
            f.library
                .all()?
                .iter()
                .all(|i| !i.is_virtual && i.metadata_id.is_none())
        );
        if change == "rejected" {
            let msg = refresh(&f.p, &f.library, 1, |_| {})?;
            assert!(msg.contains("1 unmatched"));
        }
    }
    Ok(())
}

#[test]
fn stopped_or_changed_settings_abort_writes() -> Result<()> {
    for cancel in [true, false] {
        let f = Fixture::new()?;
        f.library.save(&f.file(1))?;
        let result = refresh(&f.p, &f.library, 4, |_| {
            if cancel {
                f.p.net.stop.cancel()
            } else {
                f.library
                    .set_setting("metadata-options", r#"{"language":"ru-RU"}"#)
                    .unwrap();
            }
        });
        assert!(result.is_err());
        assert_eq!(f.library.all()?[0].metadata_id, None);
    }
    Ok(())
}

#[test]
fn no_key_or_conflicting_identity_cannot_fall_back_to_title() -> Result<()> {
    for provider in ["tmdb", "imdb", "tvdb", "tvmaze"] {
        let mut f = Fixture::new()?;
        f.library
            .set_setting("metadata-options", r#"{"providers":["tmdb","tvmaze"]}"#)?;
        f.p.options = Options::load(&f.library)?;
        let mut item = f.file(1);
        item.provider_ids.insert(provider.into(), "81".into());
        if provider == "tmdb" {
            item.metadata_provider = Some(provider.into());
            item.metadata_id = Some(81);
        }
        f.library.save(&item)?;
        let mut sibling = f.file(2);
        sibling.show_id = Some(item.show_key());
        f.library.save(&sibling)?;
        let before = f.library.all()?;
        for request in 0..=4 {
            refresh(&f.p, &f.library, request, |_| {})?;
            assert_eq!(before, f.library.all()?, "{provider} {request}");
        }
    }
    Ok(())
}

#[test]
fn refresh_fills_missing_and_transfers_watched_multiepisode_files() -> Result<()> {
    let f = Fixture::new()?;
    let mut item = f.file(1);
    item.episode_end = Some(2);
    f.library.save(&item)?;
    let msg = refresh(&f.p, &f.library, 1, |_| {})?;
    assert!(msg.contains("1 missing episode added"));
    let items = f.library.all()?;
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].episode_title.as_deref(), Some("One / Two"));
    assert!(items[1].is_virtual && items[1].episode == Some(3));
    f.library.mark_watched(&items[1].id, true)?;
    f.library.save(&f.file(3))?;
    refresh(&f.p, &f.library, 1, |_| {})?;
    let items = f.library.all()?;
    assert_eq!(items.len(), 2);
    assert!(!items[1].is_virtual && items[1].watched);
    Ok(())
}

#[test]
fn newly_identified_release_joins_wanted_show_and_keeps_progress() -> Result<()> {
    let f = Fixture::new()?;
    let mut add = f.add()?;
    add.category = "Anime";
    let key = add.details.wanted_id();
    add.save(&f.library, f.dir.path(), &Stop::default())?;
    let mut item = f.file(1);
    item.episode_end = Some(2);
    item.year = None;
    f.library.save(&item)?;
    assert_eq!(f.library.all()?.len(), 4);
    refresh(&f.p, &f.library, 1, |_| {})?;
    let after = f.library.all()?;
    assert_eq!(after.len(), 2);
    assert!(after.iter().all(|i| i.show_key() == key && i.watched));
    assert_eq!(after.iter().filter(|i| i.is_virtual).count(), 1);
    assert!(after.iter().all(|i| i.season == Some(1)));
    refresh(&f.p, &f.library, 1, |_| {})?;
    assert!(f.library.all()?.iter().all(|i| i.kind == "Anime"));
    Ok(())
}

#[test]
fn explicit_tmdb_order_and_provenance_survive_refresh() -> Result<()> {
    for order in ["dvd", "group:disc"] {
        let mut f = Fixture::new()?;
        f.library.set_setting(
            "metadata-options",
            r#"{"providers":["tmdb"],"language":"es-ES","country":"ES"}"#,
        )?;
        f.p.options = Options::load(&f.library)?;
        f.p.net.offline(true,[
            ("/3/tv/81",json!({"id":81,"name":"Fixture","overview":"Synopsis","first_air_date":"2020-04-04","external_ids":{"tvdb_id":282},"seasons":[{"season_number":2}]})),
            ("/3/tv/81/episode_groups",json!({"results":[{"type":3,"id":"disc"}]})),
            ("/3/tv/episode_group/disc",json!({"groups":[{"order":1,"name":"Disc 1","episodes":[{"order":0,"name":"First disc","season_number":2,"episode_number":3,"runtime":25}]}]})),
        ]);
        let mut item = f.file(1);
        item.numbering_order = order.to_owned();
        item.poster_source = Some("https://www.themoviedb.org/tv/81".into());
        f.library.save(&item)?;
        refresh(&f.p, &f.library, 1, |_| {})?;
        let i = f.library.all()?.remove(0);
        assert_eq!(i.metadata_id, Some(81));
        assert_eq!(i.numbering_order, order);
        assert_eq!(i.episode_title.as_deref(), Some("First disc"));
        assert_eq!(i.tmdb_fields["episodeTitle"]["value"], r#""First disc""#);
        assert_eq!(i.tmdb_fields["providerIds.tmdb"]["original"], "null");
        assert_eq!(i.provider_id("tvdb").as_deref(), Some("282"));
        assert_eq!(
            f.library.setting("metadata-fetched-locale")?.as_deref(),
            Some("es-ES|ES")
        );
        let before = f.library.all()?;
        refresh(&f.p, &f.library, 3, |_| {})?;
        assert_eq!(before, f.library.all()?);
    }
    Ok(())
}

#[test]
fn number_mapping_handles_part_breaks_absolute_ranges_and_dates() -> Result<()> {
    let f = Fixture::new()?;
    let t = f.add()?.details;
    let mut entry = f.file(1);
    entry.source_part = Some(2);
    entry.source_part_episode = Some(1);
    let art = Pictures {
        index: numbering::Index::new(&t, &[entry.clone()]),
        ..Default::default()
    };
    let result = apply(&entry, &t, &art, Mode::Text, false);
    assert_eq!(
        (result.season, result.episode, result.absolute_episode),
        (Some(2), Some(1), Some(5))
    );
    assert_eq!(result.episode_title.as_deref(), Some("Future"));
    let mut entry = f.file(1);
    entry.absolute_episode = Some(4);
    entry.absolute_episode_end = Some(5);
    let result = apply(&entry, &t, &art, Mode::Text, false);
    assert!(
        result
            .numbering_conflict
            .as_deref()
            .is_some_and(|s| s.contains("spans provider seasons"))
    );
    let mut entry = f.file(1);
    entry.numbering_source = Some("date".into());
    entry.air_date = Some("2021-01-03".into());
    assert_eq!(apply(&entry, &t, &art, Mode::Text, false).episode, Some(3));
    entry.air_date = Some("2021-06-07".into());
    let result = apply(&entry, &t, &art, Mode::Text, false);
    assert!(result.episode.is_none() && result.numbering_conflict.is_some());
    Ok(())
}

#[test]
fn automatic_retry_is_scoped_to_the_current_record() -> Result<()> {
    let f = Fixture::new()?;
    let mut item = f.file(1);
    item.year = Some(1980);
    f.library.save(&item)?;
    let first = refresh(&f.p, &f.library, 4, |_| {})?;
    assert!(first.contains("1 unmatched"));
    assert_eq!(f.library.all()?[0].metadata_fetched_at, 0);
    refresh(&f.p, &f.library, 4, |_| {
        panic!("repeated unchanged request")
    })?;
    item.year = Some(2021);
    f.library.save(&item)?;
    let retried = refresh(&f.p, &f.library, 4, |_| {})?;
    assert!(retried.contains("1 file updated"));
    assert_eq!(f.library.all()?[0].metadata_id, Some(9));
    Ok(())
}

#[test]
fn interrupted_wanted_listing_preserves_episodes_and_user_tracking() -> Result<()> {
    let mut f = Fixture::new()?;
    let add = f.add()?;
    let key = format!("wanted:{}", add.details.wanted_id());
    add.save(&f.library, f.dir.path(), &Stop::default())?;
    let before = f.library.all()?;
    let original = f.library.setting(&key)?.unwrap();
    let mut tracked: Value = serde_json::from_str(&original)?;
    tracked["addNewSeasons"] = json!(false);
    let changed = refresh(&f.p, &f.library, 1, |_| {
        f.library.set_setting(&key, &tracked.to_string()).unwrap()
    })?;
    assert!(changed.contains("1 changed title skipped"));
    assert_eq!(before, f.library.all()?);
    f.p.net
        .offline(false, [("/shows/9", json!({"id":9,"name":"New title"}))]);
    let msg = refresh(&f.p, &f.library, 1, |_| {})?;
    assert!(msg.contains("1 provider failure"));
    assert_eq!(before, f.library.all()?);
    assert_eq!(f.library.setting(&key)?, Some(tracked.to_string()));
    Ok(())
}

#[test]
fn desktop_escaped_text_keeps_its_original_on_tmdb_refresh() {
    let before = MediaItem {
        overview: Some("Café".into()),
        tmdb_fields: json!({"overview":{"value":r#""Caf\u00E9""#,"original":r#""Local text""#}}),
        ..Default::default()
    };
    let mut updated = before.clone();
    updated.overview = Some("New summary".into());
    provenance(&before, &mut updated, "tmdb");
    assert_eq!(
        updated.tmdb_fields["overview"]["original"],
        r#""Local text""#
    );
}
