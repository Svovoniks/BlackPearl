//! Exercise the real SQLite store with offline provider replies. No fixture
//! falls back to the network when a URL is missing.
use super::*;
use crate::library::Wanted;
mod recovery;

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
        let p = Self::providers(&library)?;
        Ok(Self { dir, library, p })
    }
    fn providers(library: &Library) -> Result<Providers> {
        let mut p = Providers::new(library, Stop::default(), String::new(), true)?;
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
        Ok(p)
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
fn automatic_refresh_skips_disabled_artwork_and_missing_tmdb_key() -> Result<()> {
    let mut f = Fixture::new()?;
    f.library.save(&f.file(1))?;
    let before = f.library.all()?;
    f.library.set_setting("artwork", "false")?;
    refresh(&f.p, &f.library, 4, |_| {
        panic!("automatic artwork disabled")
    })?;
    assert_eq!(before, f.library.all()?);
    f.library.set_setting("artwork", "true")?;
    f.library
        .set_setting("metadata-options", r#"{"providers":["tmdb","tvmaze"]}"#)?;
    f.p.options = Options::load(&f.library)?;
    refresh(&f.p, &f.library, 4, |_| {
        panic!("keyless startup used a fallback provider")
    })?;
    assert_eq!(before, f.library.all()?);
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
fn newly_tracked_season_only_adds_missing_episodes_to_its_show() -> Result<()> {
    let f = Fixture::new()?;
    let mut add = f.add()?;
    add.follow = false;
    let id = add.details.wanted_id();
    add.save(&f.library, f.dir.path(), &Stop::default())?;
    let mut file = f.file(1);
    file.show_id = Some(id.clone());
    file.episode_title = Some("My title".into());
    f.library.save(&file)?;
    // An unrelated, unidentified show with the same name must not be linked.
    let sibling = f.file(8);
    f.library.save(&sibling)?;
    assert!(f.library.track_wanted_season(&id, 2)?);
    let before = f.library.all()?;
    let wanted = Wanted::load(&f.library.connect()?, &id)?;
    let refreshed = refresh_wanted(&f.p, &f.library, &wanted)?;
    assert_eq!(refreshed.seasons, [1, 2].into());
    assert!(!refreshed.add_new_seasons);
    let after = f.library.all()?;
    assert_eq!(after.len(), before.len() + 1);
    assert!(before.iter().all(|i| after.contains(i)));
    let future = after.iter().find(|i| i.season == Some(2)).unwrap();
    assert_eq!(future.show_key(), id);
    assert!(future.is_virtual && !future.watched);
    assert_eq!(future.episode_title.as_deref(), Some("Future"));
    assert!(!f.library.update_wanted_seasons(&id, &[2], true)?);
    assert!(
        f.library
            .all()?
            .iter()
            .all(|i| !i.is_virtual || i.season == Some(2))
    );
    Ok(())
}

#[test]
fn replacing_the_last_tracked_season_replaces_the_temporary_show_card() -> Result<()> {
    let f = Fixture::new()?;
    let add = f.add()?;
    let id = add.details.wanted_id();
    add.save(&f.library, f.dir.path(), &Stop::default())?;
    assert!(f.library.update_wanted_seasons(&id, &[2], false)?);
    let interim = f.library.all()?;
    assert_eq!(interim.len(), 1);
    assert!(interim[0].is_virtual && interim[0].episode.is_none());
    let wanted = Wanted::load(&f.library.connect()?, &id)?;
    let mut partial = Providers::new(&f.library, Stop::default(), String::new(), true)?;
    partial.net.offline(
        false,
        [
            ("/shows/9", json!({"id":9,"name":"Example"})),
            ("/shows/9/seasons", json!([{"number":1},{"number":2}])),
            ("/shows/9/episodes", json!([])),
        ],
    );
    assert!(refresh_wanted(&partial, &f.library, &wanted).is_err());
    assert_eq!(f.library.all()?, interim);
    assert_eq!(Wanted::load(&f.library.connect()?, &id)?, wanted);
    refresh_wanted(&f.p, &f.library, &wanted)?;
    let items = f.library.all()?;
    assert_eq!(items.len(), 1);
    assert_eq!((items[0].season, items[0].episode), (Some(2), Some(1)));
    Ok(())
}

#[test]
fn season_edit_without_a_tmdb_key_keeps_tracking_and_never_falls_back() -> Result<()> {
    let mut f = Fixture::new()?;
    let mut add = f.add()?;
    add.details.provider = "tmdb";
    add.details.ids = HashMap::from([("tmdb".into(), "9".into())]);
    let id = add.details.wanted_id();
    let key = format!("wanted:{id}");
    f.library
        .set_setting("metadata-options", r#"{"providers":["tmdb","tvmaze"]}"#)?;
    f.p.options = Options::load(&f.library)?;
    add.options = f.p.options.clone();
    add.save(&f.library, f.dir.path(), &Stop::default())?;
    assert!(f.library.update_wanted_seasons(&id, &[1, 2], false)?);
    let before = f.library.all()?;
    let saved = f.library.setting(&key)?.unwrap();
    let wanted = Wanted::read(&id, &saved)?;
    assert_eq!(wanted.seasons, [1, 2].into());
    assert!(!wanted.add_new_seasons);
    let error = refresh_wanted(&f.p, &f.library, &wanted).unwrap_err();
    assert!(error.to_string().contains("TMDB key"));
    assert_eq!(f.library.all()?, before);
    assert_eq!(f.library.setting(&key)?, Some(saved));
    Ok(())
}

fn arrived_show(f: &Fixture, state: &str) -> Result<String> {
    let mut add = f.add()?;
    add.details.seasons.remove(&2);
    let id = add.details.wanted_id();
    add.save(&f.library, f.dir.path(), &Stop::default())?;
    for episode in 1..=3 {
        let mut file = f.file(episode);
        if state == "tmdb" {
            file.metadata_provider = Some("tmdb".into());
            file.metadata_id = Some(81);
            file.metadata_type = Some("tv".into());
            file.provider_ids.insert("imdb".into(), "tt123".into());
        }
        if state == "fresh" {
            file.locked_fields = ["Poster", "Overview", "EpisodeTitle", "EpisodePoster"]
                .map(str::to_owned)
                .into();
        }
        f.library.save(&file)?;
    }
    f.library.reconcile_wanted()?;
    let db = f.library.connect()?;
    let old = now() - 80 * 86_400_000;
    db.execute(
        "UPDATE settings SET value=json_set(value,'$.fetchedAt',?1) WHERE key GLOB 'wanted:*'",
        [old],
    )?;
    db.execute(
        "UPDATE media SET json=json_set(json,'$.metadataFetchedAt',?1,
            '$.available',json(?2),'$.metadataLocked',json(?3))",
        rusqlite::params![
            if state == "fresh" { now() } else { old },
            if state == "offline" { "false" } else { "true" },
            if state == "locked" { "true" } else { "false" },
        ],
    )?;
    let items = f.library.all()?;
    assert_eq!(items.len(), 3);
    assert!(
        items
            .iter()
            .all(|i| i.show_key() == id && !i.is_virtual && i.watched)
    );
    Ok(id)
}

#[test]
fn followed_show_discovers_seasons_after_all_files_arrive() -> Result<()> {
    for request in [1, 4] {
        for state in ["offline", "locked", "tmdb", "ordinary", "fresh"] {
            let f = Fixture::new()?;
            let id = arrived_show(&f, state)?;
            f.library
                .set_setting("missing-episodes-checked", "2:True:False")?;
            let db = f.library.connect()?;
            let before = (1..=3)
                .map(|n| store::raw_item(&db, &format!("file-{n}")))
                .collect::<Result<Vec<_>>>()?;
            let message = refresh(&f.p, &f.library, request, |_| {})?;
            let items = f.library.all()?;
            assert_eq!(
                items.len(),
                4,
                "request={request}, state={state}: {message}"
            );
            assert!(message.contains("1 missing episode added"), "{message}");
            let future = items.iter().find(|i| i.is_virtual).unwrap();
            assert_eq!(future.show_key(), id);
            assert_eq!((future.season, future.episode), (Some(2), Some(1)));
            assert!(!future.watched);
            assert_eq!(items.iter().filter(|i| i.watched).count(), 3);
            let wanted = Wanted::load(&db, &id)?;
            assert_eq!(wanted.seasons, [1, 2].into());
            assert!(wanted.add_new_seasons);
            assert!(wanted.fetched_at > now() - 86_400_000);
            for old in before.into_iter().flatten() {
                let file = store::raw_item(&db, &old.id)?.unwrap();
                if state == "ordinary" || state == "fresh" && request == 1 {
                    assert!(file.metadata_fetched_at > now() - 86_400_000);
                    assert_eq!(file.metadata_provider.as_deref(), Some("tvmaze"));
                } else {
                    assert_eq!(file, old, "request={request}, state={state}");
                }
            }
        }
    }
    Ok(())
}

#[test]
fn arrived_show_ignores_artwork_retry_and_disabled_provider() -> Result<()> {
    let f = Fixture::new()?;
    let id = arrived_show(&f, "offline")?;
    let key = format!("wanted:{id}");
    let saved = f.library.setting(&key)?;
    refresh(&f.p, &f.library, 3, |_| {
        panic!("artwork retry fetched a listing")
    })?;
    f.library
        .set_setting("metadata-options", r#"{"providers":["wikipedia"]}"#)?;
    let disabled = Fixture::providers(&f.library)?;
    refresh(&disabled, &f.library, 1, |_| {
        panic!("used disabled provider")
    })?;
    assert_eq!(f.library.setting(&key)?, saved);
    assert_eq!(f.library.all()?.len(), 3);
    f.library
        .set_setting("metadata-options", r#"{"providers":["tvmaze"]}"#)?;
    let enabled = Fixture::providers(&f.library)?;
    f.library.connect()?.execute(
        "UPDATE settings SET value=json_set(value,'$.fetchedAt',?1) WHERE key=?2",
        rusqlite::params![now(), key],
    )?;
    refresh(&enabled, &f.library, 4, |_| {
        panic!("fresh listing fetched again")
    })?;
    refresh(&enabled, &f.library, 1, |_| {})?;
    assert_eq!(f.library.all()?.len(), 4);
    Ok(())
}

#[test]
fn arrived_show_retries_partial_listing_and_keeps_edits() -> Result<()> {
    let f = Fixture::new()?;
    let id = arrived_show(&f, "locked")?;
    let key = format!("wanted:{id}");
    let saved = f.library.setting(&key)?;
    let before = f.library.all()?;
    let partial = partial_listing(&f, only_second_season())?;
    let result = refresh(&partial, &f.library, 4, |_| {})?;
    assert!(result.contains("1 provider failure"), "{result}");
    assert_eq!(f.library.setting(&key)?, saved);
    assert_eq!(f.library.all()?, before);
    refresh(&f.p, &f.library, 4, |_| {
        panic!("retried partial list before deadline")
    })?;
    let complete = Fixture::providers(&f.library)?;
    let result = refresh(&complete, &f.library, 1, |_| {
        f.library.update_wanted_seasons(&id, &[1], false).unwrap();
    })?;
    assert!(result.contains("1 changed title skipped"), "{result}");
    refresh(&complete, &f.library, 1, |_| {})?;
    let current = Wanted::load(&f.library.connect()?, &id)?;
    assert!(!current.add_new_seasons);
    assert_eq!(current.seasons, [1].into());
    assert!(current.known_seasons.iter().any(|s| s.number == 2));
    assert_eq!(f.library.all()?, before);
    assert!(
        f.library
            .setting(&format!("metadata-retry-gpui:{id}"))?
            .is_none()
    );
    Ok(())
}

fn partial_listing(f: &Fixture, episodes: Value) -> Result<Providers> {
    let mut partial = Providers::new(&f.library, Stop::default(), String::new(), true)?;
    partial.net.offline(
        false,
        [
            ("/shows/9", json!({"id":9,"name":"Example"})),
            ("/shows/9/seasons", json!([{"number":1},{"number":2}])),
            ("/shows/9/episodes", episodes),
        ],
    );
    Ok(partial)
}

fn incomplete_wanted(f: &Fixture, episodes: Value) -> Result<(Wanted, Providers)> {
    let add = f.add()?;
    let id = add.details.wanted_id();
    add.save(&f.library, f.dir.path(), &Stop::default())?;
    assert!(f.library.track_wanted_season(&id, 2)?);
    let db = f.library.connect()?;
    let old = now() - 8 * 86_400_000;
    db.execute(
        "UPDATE media SET json=json_set(json,'$.metadataFetchedAt',?1)",
        [old],
    )?;
    db.execute(
        "UPDATE settings SET value=json_set(value,'$.fetchedAt',?1) WHERE key GLOB 'wanted:*'",
        [old],
    )?;
    Ok((Wanted::load(&db, &id)?, partial_listing(f, episodes)?))
}

fn only_second_season() -> Value {
    json!([{"season":2,"number":1,"airdate":"2099-01-01"}])
}

#[test]
fn refresh_recovers_tracked_show_with_no_remaining_rows() -> Result<()> {
    for dedicated in [false, true] {
        let f = Fixture::new()?;
        let add = f.add()?;
        let id = add.details.wanted_id();
        add.save(&f.library, f.dir.path(), &Stop::default())?;
        let db = f.library.connect()?;
        let wanted = Wanted::load(&db, &id)?;
        db.execute("DELETE FROM media", [])?;
        store::clean_hierarchy(&db)?;
        if dedicated {
            refresh_wanted(&f.p, &f.library, &wanted)?;
        } else {
            refresh(&f.p, &f.library, 1, |_| {})?;
        }
        let items = f.library.all()?;
        assert_eq!(items.len(), 3, "dedicated = {dedicated}");
        assert!(
            items
                .iter()
                .all(|i| i.show_key() == id && i.season == Some(1) && i.is_virtual && i.watched)
        );
    }
    Ok(())
}

#[test]
fn season_edit_with_partial_listing_does_not_erase_watched_episodes() -> Result<()> {
    let f = Fixture::new()?;
    let (wanted, partial) = incomplete_wanted(&f, only_second_season())?;
    let key = format!("wanted:{}", wanted.id);
    let before = f.library.all()?;
    assert!(before.iter().all(|i| i.watched));
    let saved = f.library.setting(&key)?.unwrap();
    let error = refresh_wanted(&partial, &f.library, &wanted).unwrap_err();
    assert!(error.to_string().contains("incomplete"));
    assert_eq!(f.library.all()?, before);
    assert_eq!(f.library.setting(&key)?, Some(saved));
    Ok(())
}

fn check_incomplete_refresh(request: usize, episodes: Value) -> Result<()> {
    let f = Fixture::new()?;
    let (wanted, partial) = incomplete_wanted(&f, episodes)?;
    let key = format!("wanted:{}", wanted.id);
    let retry = format!("metadata-retry-gpui:{}", wanted.id);
    let saved = f.library.setting(&key)?;
    let before = f.library.all()?;
    assert_eq!(before.len(), 3);
    assert!(before.iter().all(|i| i.watched));
    let message = refresh(&partial, &f.library, request, |_| {})?;
    let after = f.library.all()?;
    assert_eq!(after.iter().filter(|i| i.watched).count(), 3, "{message}");
    assert_eq!(after, before);
    assert_eq!(f.library.setting(&key)?, saved);
    assert!(message.contains("1 provider failure"), "{message}");
    let db = f.library.connect()?;
    let (deadline, _): (i64, String) = store::get_json(&db, &retry)?;
    assert!(deadline > now() && deadline <= now() + 3_600_000);
    refresh(&f.p, &f.library, 4, |_| panic!("retried before deadline"))?;
    db.execute(
        "UPDATE settings SET value=json_set(value,'$[0]',0) WHERE key=?1",
        [&retry],
    )?;
    let message = refresh(&Fixture::providers(&f.library)?, &f.library, 4, |_| {})?;
    let recovered = f.library.all()?;
    assert_eq!(recovered.len(), 4, "{message}");
    assert_eq!(recovered.iter().filter(|i| i.watched).count(), 3);
    assert!(recovered.iter().any(|i| i.season == Some(2) && !i.watched));
    Ok(())
}

#[test]
fn incomplete_wanted_manual_refresh_preserves_history() -> Result<()> {
    check_incomplete_refresh(1, only_second_season())
}

#[test]
fn incomplete_wanted_automatic_refresh_preserves_history() -> Result<()> {
    check_incomplete_refresh(4, only_second_season())
}

#[test]
fn incomplete_wanted_empty_response_keeps_metadata_age() -> Result<()> {
    check_incomplete_refresh(2, json!([]))
}

#[test]
fn incomplete_wanted_manual_match_preserves_history() -> Result<()> {
    let f = Fixture::new()?;
    let (wanted, partial) = incomplete_wanted(&f, only_second_season())?;
    let mut file = f.file(4);
    file.show_id = Some(wanted.id.clone());
    f.library.save(&file)?;
    let key = format!("wanted:{}", wanted.id);
    let saved = f.library.setting(&key)?;
    let before = f.library.all()?;
    let group = Snapshot::tracked(
        &mut f.library.connect()?,
        &f.library.root,
        &wanted.id,
        &partial.options,
    )?;
    let choice = f.add()?.details;
    assert_eq!(choice.wanted_id(), group.key);
    let result = fix(&partial, &f.library, &group, &choice);
    let after = f.library.all()?;
    assert_eq!(after.iter().filter(|i| i.watched).count(), 3, "{result:?}");
    assert_eq!(after, before);
    assert_eq!(f.library.setting(&key)?, saved);
    assert!(result.unwrap_err().to_string().contains("incomplete"));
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

#[test]
fn only_committed_refreshes_with_export_enabled_write_sidecars() -> Result<()> {
    let mut f = Fixture::new()?;
    let item = f.file(1);
    let path = Path::new(&item.path).with_extension("nfo");
    std::fs::write(&item.path, b"fixture")?;
    f.library.save(&item)?;
    refresh(&f.p, &f.library, 1, |_| {})?;
    assert!(!path.exists());
    f.library.set_setting(
        "metadata-options",
        r#"{"providers":["tvmaze"],"saveNfo":true}"#,
    )?;
    f.p.options = Options::load(&f.library)?;
    let db = f.library.connect()?;
    db.execute_batch("UPDATE media SET json=json_set(json,'$.metadataFetchedAt',0); CREATE TRIGGER deny_update BEFORE UPDATE ON media BEGIN SELECT RAISE(ABORT,'test failure'); END;")?;
    assert!(refresh(&f.p, &f.library, 1, |_| {}).is_err());
    assert!(!path.exists());
    db.execute_batch("DROP TRIGGER deny_update")?;
    refresh(&f.p, &f.library, 1, |_| {})?;
    assert!(std::fs::read_to_string(path)?.contains("<title>One</title>"));
    Ok(())
}

#[test]
fn filename_evidence_chooses_a_provider_order_and_respects_locks() -> Result<()> {
    for locked in [true, false] {
        let mut f = Fixture::new()?;
        f.library
            .set_setting("metadata-options", r#"{"providers":["tmdb"]}"#)?;
        f.p.options = Options::load(&f.library)?;
        f.p.net.offline(true,[
            ("/3/tv/81",json!({"id":81,"name":"Fixture","overview":"Synopsis","first_air_date":"2021-04-04","seasons":[{"season_number":1}]})),
            ("/3/tv/81/season/1",json!({"season_number":1,"episodes":[{"episode_number":1,"name":"Night"},{"episode_number":2,"name":"Dawn"},{"episode_number":3,"name":"Noon"}]})),
            ("/3/tv/81/episode_groups",json!({"results":[{"type":3,"id":"disc"}]})),
            ("/3/tv/episode_group/disc",json!({"groups":[{"order":1,"episodes":[{"order":0,"name":"Dawn"},{"order":1,"name":"Noon"},{"order":2,"name":"Night"}]}]})),
        ]);
        for (index, name) in ["Dawn", "Noon", "Night"].into_iter().enumerate() {
            let mut item = f.file(index as i32 + 1);
            item.poster_source = Some("https://www.themoviedb.org/tv/81".into());
            item.episode_title = Some(name.into());
            if locked {
                item.locked_fields.push("NumberingOrder".into());
            }
            f.library.save(&item)?;
        }
        refresh(&f.p, &f.library, 1, |_| {})?;
        let all = f.library.all()?;
        assert_eq!(
            all[0].numbering_order,
            if locked { "aired" } else { "group:disc" }
        );
        assert_eq!(
            all[0].episode_title.as_deref(),
            Some(if locked { "Night" } else { "Dawn" })
        );
        assert_eq!(
            f.library
                .setting(&format!("episode-order-weighed:{}", all[0].show_key()))?
                .is_some(),
            !locked
        );
    }
    Ok(())
}

#[test]
fn toggling_missing_reconciles_fresh_shows_and_keeps_wanted_titles() -> Result<()> {
    let mut f = Fixture::new()?;
    f.library.save(&f.file(1))?;
    refresh(&f.p, &f.library, 1, |_| {})?;
    assert_eq!(f.library.all()?.len(), 3);
    f.library
        .set_setting("metadata-options", r#"{"providers":["tvmaze"]}"#)?;
    f.p.options = Options::load(&f.library)?;
    refresh(&f.p, &f.library, 4, |_| {})?;
    assert_eq!(f.library.all()?.len(), 1);
    f.library.set_setting(
        "metadata-options",
        r#"{"providers":["tvmaze"],"importUpcoming":true}"#,
    )?;
    f.p.options = Options::load(&f.library)?;
    refresh(&f.p, &f.library, 4, |_| {})?;
    let items = f.library.all()?;
    assert_eq!(items.len(), 2);
    assert!(items[1].is_virtual && items[1].season == Some(2));
    Ok(())
}

#[test]
fn numbering_refresh_is_scoped_to_selected_shows() -> Result<()> {
    let f = Fixture::new()?;
    let first = f.file(1);
    f.library.save(&first)?;
    f.library.save(&f.file(2))?;
    let mut second = f.file(3);
    second.show_id = Some("other-release".into());
    f.library.save(&second)?;
    f.library
        .set_setting("metadata-fetched-locale", "de-DE|DE")?;
    let mut before = f.library.all()?;
    let second = before.pop().unwrap();
    refresh_numbering(&f.p, &f.library, &[first.id], |_| {})?;
    let after = f.library.all()?;
    assert_eq!(
        after
            .iter()
            .filter(|i| i.metadata_id == Some(9) && !i.is_virtual)
            .count(),
        2
    );
    assert!(after.contains(&second));
    assert_eq!(
        f.library.setting("metadata-fetched-locale")?.as_deref(),
        Some("de-DE|DE")
    );
    assert!(f.library.setting("missing-episodes-checked")?.is_none());
    Ok(())
}

#[test]
fn alternate_filename_after_a_number_only_episode_can_identify_the_show() -> Result<()> {
    let f = Fixture::new()?;
    let mut first = f.file(1);
    let mut second = f.file(2);
    first.path = r"D:\Shows\Local\Season 1\01.mkv".into();
    second.path = r"D:\Shows\Local\Season 1\Example.S01E02 - Another Name.mkv".into();
    for file in [&mut first, &mut second] {
        file.series = Some("Local spelling".into());
        file.title = "Local spelling".into();
        file.show_id = Some("stable".into());
        f.library.save(file)?;
    }
    refresh(&f.p, &f.library, 1, |_| {})?;
    let files = f.library.all()?;
    assert_eq!(files.len(), 3);
    assert!(
        files
            .iter()
            .all(|i| i.show_key() == "stable" && i.metadata_id == Some(9))
    );
    Ok(())
}

#[test]
fn runtime_breaks_only_well_separated_movie_ties() -> Result<()> {
    for (other, netflix, winner) in [
        (Some(103), false, false),
        (Some(106), false, false),
        (Some(130), false, true),
        (None, false, false),
        (None, true, true),
    ] {
        let mut f = Fixture::new()?;
        f.library
            .set_setting("metadata-options", r#"{"providers":["tmdb"]}"#)?;
        f.p.options = Options::load(&f.library)?;
        let a = json!({"title":"Example","id":11,"release_date":"2014-05-01","runtime":100});
        let b = json!({"title":"Example","id":21,"release_date":"2001-06-01","runtime":other});
        f.p.net.offline(
            true,
            [
                ("/3/search/movie", json!({"results":[a,b]})),
                ("/3/movie/11", a),
                ("/3/movie/21", b),
                ("/3/movie/11/alternative_titles", json!({"titles":[]})),
                ("/3/movie/21/alternative_titles", json!({"titles":[]})),
                (
                    "/3/movie/11/watch/providers",
                    json!({"results":{"US":{"flatrate":[{"provider_name":"Netflix"}]}}}),
                ),
                (
                    "/3/movie/21/watch/providers",
                    json!({"results":{"US":{"flatrate":[{"provider_name":"Other"}]}}}),
                ),
            ],
        );
        f.library.save(&MediaItem {
            id: "film".into(),
            path: if netflix {
                "Example.NF.WEB-DL.mkv"
            } else {
                "Example.mkv"
            }
            .into(),
            title: "Example".into(),
            source_library_kind: Some("Movie".into()),
            file_runtime_minutes: Some(100),
            ..Default::default()
        })?;
        refresh(&f.p, &f.library, 1, |_| {})?;
        let row = f.library.all()?.remove(0);
        assert_eq!(row.metadata_id, winner.then_some(11), "{other:?} {netflix}");
    }
    Ok(())
}

#[test]
fn matching_another_copy_breaks_only_unambiguous_show_ties() -> Result<()> {
    for (copies, expected) in [
        (vec![], None),
        (vec![11], Some(11)),
        (vec![21], Some(21)),
        (vec![11, 21], None),
    ] {
        let mut f = Fixture::new()?;
        f.library
            .set_setting("metadata-options", r#"{"providers":["tmdb"]}"#)?;
        f.p.options = Options::load(&f.library)?;
        let a = json!({"name":"Example","id":11,"first_air_date":"2021-05-01"});
        let b = json!({"name":"Example","id":21,"first_air_date":"2021-06-01"});
        f.p.net.offline(
            true,
            [
                ("/3/search/tv", json!({"results":[a,b]})),
                ("/3/tv/11", a),
                ("/3/tv/21", b),
                ("/3/tv/11/alternative_titles", json!({"results":[]})),
                ("/3/tv/21/alternative_titles", json!({"results":[]})),
            ],
        );
        let mut new = f.file(1);
        new.show_id = Some("unidentified".into());
        f.library.save(&new)?;
        for id in &copies {
            let mut copy = f.file(*id);
            copy.show_id = Some(format!("copy-{id}"));
            copy.metadata_type = Some("tv".into());
            copy.metadata_provider = Some("tmdb".into());
            copy.metadata_id = Some(*id);
            if *id == 21 {
                copy.series = Some("Localized".into());
                copy.tmdb_fields =
                    json!({"series":{"original":"\"Example\"","value":"\"Localized\""}});
            }
            f.library.save(&copy)?;
        }
        refresh(&f.p, &f.library, 1, |_| {})?;
        let row = f
            .library
            .all()?
            .into_iter()
            .find(|i| i.id == new.id)
            .unwrap();
        assert_eq!(row.metadata_id, expected, "{copies:?}");
    }
    Ok(())
}

#[test]
fn season_count_breaks_a_show_tie_only_when_all_other_shows_are_shorter() -> Result<()> {
    for (count, chosen) in [(Some(2), true), (Some(5), false), (None, false)] {
        let mut f = Fixture::new()?;
        f.library
            .set_setting("metadata-options", r#"{"providers":["tmdb"]}"#)?;
        f.p.options = Options::load(&f.library)?;
        let a =
            json!({"name":"Example","id":11,"first_air_date":"2014-05-01","number_of_seasons":5});
        let b = json!({"name":"Example","id":21,"first_air_date":"2001-06-01","number_of_seasons":count});
        f.p.net.offline(
            true,
            [
                ("/3/search/tv", json!({"results":[a,b]})),
                ("/3/tv/11", a),
                ("/3/tv/21", b),
                ("/3/tv/11/alternative_titles", json!({"results":[]})),
                ("/3/tv/21/alternative_titles", json!({"results":[]})),
            ],
        );
        let mut item = f.file(1);
        item.season = Some(3);
        item.year = None;
        item.numbering_source = Some("filename".into());
        f.library.save(&item)?;
        refresh(&f.p, &f.library, 1, |_| {})?;
        let row = f.library.all()?.remove(0);
        assert_eq!(row.metadata_id, chosen.then_some(11), "{count:?}");
    }
    Ok(())
}

#[test]
fn local_refresh_reads_late_sidecars_before_provider_matching() -> Result<()> {
    let f = Fixture::new()?;
    let mut file = f.file(1);
    file.episode_overview = Some("My edit".into());
    file.locked_fields.push("EpisodeOverview".into());
    std::fs::write(&file.path, b"video")?;
    f.library.save(&file)?;
    let dir = f.dir.path();
    let thumb = "https://image.tmdb.org/t/p/original/thumb.jpg";
    let cache = dir.join("posters");
    std::fs::create_dir_all(&cache)?;
    let image = "0123456789ABCDEF0123456789ABCDEF.jpg";
    let poster = cache.join(format!("gpui-{image}"));
    std::fs::write(&poster, b"cached")?;
    std::fs::write(cache.join(format!("gpui-{}.ref", hash(thumb))), image)?;
    std::fs::write(
        dir.join("tvshow.nfo"),
        "<tvshow><tvmazeid>9</tvmazeid></tvshow>",
    )?;
    let nfo = Path::new(&file.path).with_extension("nfo");
    std::fs::write(
        &nfo,
        format!(
            "<episodedetails><title>Local name</title><plot>Different</plot><thumb>{thumb}</thumb><uniqueid type=\"tvmaze\">923</uniqueid></episodedetails>"
        ),
    )?;
    let msg = refresh(&f.p, &f.library, 1, |_| {})?;
    assert!(msg.contains("1 file updated"), "{msg}");
    let item = f
        .library
        .all()?
        .into_iter()
        .find(|i| i.id == file.id)
        .unwrap();
    assert_eq!(item.episode_title.as_deref(), Some("Local name"));
    assert_eq!(item.episode_overview.as_deref(), Some("My edit"));
    assert_eq!(item.episode_poster.as_deref(), poster.to_str());
    assert_eq!(item.metadata_id, Some(9));
    std::fs::remove_file(nfo)?;
    refresh(&f.p, &f.library, 1, |_| {})?;
    let item = f
        .library
        .all()?
        .into_iter()
        .find(|i| i.id == file.id)
        .unwrap();
    assert_eq!(item.episode_title.as_deref(), Some("One"));
    assert!(item.local_episode_poster_url.is_none());
    Ok(())
}

#[test]
fn provider_free_refresh_keeps_offline_edits_and_picks_up_new_order() -> Result<()> {
    let mut f = Fixture::new()?;
    f.library
        .set_setting("metadata-options", r#"{"providers":[]}"#)?;
    f.p.options = Options::load(&f.library)?;
    let file = f.file(1);
    std::fs::write(&file.path, b"video")?;
    f.library.save(&file)?;
    std::fs::write(
        f.dir.path().join("tvshow.nfo"),
        "<tvshow><title>Local show</title><displayorder>dvd</displayorder><lockdata>true</lockdata></tvshow>",
    )?;
    let msg = refresh(&f.p, &f.library, 1, |_| {})?;
    assert!(msg.contains("No providers enabled"));
    let item = f.library.all()?.remove(0);
    assert_eq!(item.shown_title(), "Local show");
    assert_eq!(item.numbering_order, "dvd");
    assert!(item.metadata_locked);
    Ok(())
}

#[test]
fn anime_alias_recovers_an_unmatched_show_without_changing_other_libraries() -> Result<()> {
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;
    let mut f = Fixture::new()?;
    let mut zip = GzEncoder::new(Vec::new(), Compression::fast());
    zip.write_all(br#"<animetitles><anime><title>Romaji</title><title xml:lang="en">English Title</title></anime></animetitles>"#)?;
    std::fs::write(f.dir.path().join("anidb-titles.xml.gz"), zip.finish()?)?;
    let found = json!({"name":"English Title","id":9,"premiered":"2021-01-01","type":"Animation","language":"Japanese"});
    f.p.net.offline(
        false,
        [
            ("/search/shows", json!([{"show":found}])),
            ("/shows/9/akas", json!([])),
            ("/shows/9", found),
        ],
    );
    let mut file = f.file(1);
    file.title = "Romaji".into();
    file.series = Some("Romaji".into());
    file.path = "Romaji.S01E01.mkv".into();
    let lookup = |item| matching::automatic(&f.p, &[item], false, &Default::default());
    assert!(lookup(file.clone())?.is_none());
    assert!(!f.dir.path().join("anidb-titles-attempt.txt").exists());
    file.source_library_kind = Some("Anime".into());
    let title = lookup(file)?.unwrap();
    assert_eq!(title.name, "English Title");
    assert_eq!(title.id, 9);
    Ok(())
}

#[test]
fn manual_movie_match_keeps_watched_placeholder() -> Result<()> {
    let f = Fixture::new()?;
    f.library
        .set_setting("metadata-options", r#"{"providers":["tmdb"]}"#)?;
    let mut p = Providers::new(&f.library, Stop::default(), String::new(), false)?;
    p.net.offline(
        true,
        [(
            "/3/movie/12",
            json!({"id":12,"title":"Test film","release_date":"2024-02-01","overview":"New plot."}),
        )],
    );
    let title = Title {
        name: "Test film".into(),
        id: 12,
        provider: "tmdb",
        ..Default::default()
    };
    let mut add = Add::new(title.clone(), None, p.options.clone());
    add.seen = true;
    add.save(&f.library, f.dir.path(), &Stop::default())?;
    let before = f.library.all()?.remove(0);
    assert!(before.is_virtual && before.watched);
    let group = Snapshot::all(&f.library, &p.options, Some(&before), false)?.remove(0);
    fix(&p, &f.library, &group, &title)?;
    let (items, tracked) = f.library.all_with_tracking()?;
    assert_eq!(items.len(), 1);
    assert!(items[0].watched && items[0].is_virtual);
    assert_eq!(items[0].overview.as_deref(), Some("New plot."));
    assert!(tracked.contains_key(&before.id));
    Ok(())
}
