use super::*;
use crate::library::LibraryFolder;

fn fixture() -> Result<Fixture> {
    let mut f = Fixture::new()?;
    f.library
        .set_setting("metadata-options", r#"{"providers":["tmdb"]}"#)?;
    f.p.options = Options::load(&f.library)?;
    f.p.net.offline(
        true,
        [
            ("/3/search/movie", json!({"results":[]})),
            ("/3/search/tv", json!({"results":[]})),
        ],
    );
    Ok(f)
}

fn parts(numbers: &[i32], count: i32, list: &[i32]) -> Result<Fixture> {
    let mut f = fixture()?;
    let movies = f.dir.path().join("Movies");
    let folder = movies.join("12 стульев");
    std::fs::create_dir_all(&folder)?;
    for n in numbers {
        std::fs::write(
            folder.join(format!("Dvenadcat Stulev (1977) {n:02}.mp4")),
            [0u8],
        )?;
    }
    f.library.set_folders(&[LibraryFolder {
        path: movies.to_string_lossy().into_owned(),
        kind: "Movie".into(),
    }])?;
    f.library.scan()?;
    let files = f.library.all()?;
    assert_eq!(files.len(), numbers.len());
    assert!(
        files
            .iter()
            .all(|i| i.series.is_none() && i.year == Some(1977) && i.title == "Dvenadcat Stulev"),
        "{:?}",
        files
            .iter()
            .map(|i| (&i.title, &i.series, i.year, i.episode, &i.metadata_type))
            .collect::<Vec<_>>()
    );
    let tv = json!({"id":71,"name":"Twelve Chairs","original_name":"12 стульев","first_air_date":"1977-01-01","number_of_seasons":1,"number_of_episodes":count,"seasons":[{"season_number":1}]});
    let episodes = list.iter().map(|n| json!({"episode_number":n,"name":format!("Part {n}"),"overview":format!("Plot {n}")})).collect::<Vec<_>>();
    f.p.net.offline(
        true,
        [
            ("/3/search/movie", json!({"results":[]})),
            ("/3/search/tv", json!({"results":[]})),
            ("/3/search/tv?query=12 стульев", json!({"results":[tv]})),
            ("/3/tv/71", tv),
            (
                "/3/tv/71/season/1",
                json!({"season_number":1,"episodes":episodes}),
            ),
        ],
    );
    Ok(f)
}

#[test]
fn complete_miniseries_survives_reopen_and_movie_folder_rescan() -> Result<()> {
    let f = parts(&[1, 2, 3, 4], 4, &[1, 2, 3, 4])?;
    let ids = f
        .library
        .all()?
        .into_iter()
        .map(|i| (i.path, i.id))
        .collect::<HashMap<_, _>>();
    f.library.set_setting("queues", "preserved")?;
    let message = refresh(&f.p, &f.library, 1, |_| {})?;
    let check = |db: &Library| -> Result<()> {
        let files = db.all()?;
        assert_eq!(files.len(), 4);
        assert_eq!(
            files
                .iter()
                .map(MediaItem::show_key)
                .collect::<BTreeSet<_>>()
                .len(),
            1,
            "{message}"
        );
        for file in files {
            assert_eq!(ids[&file.path], file.id);
            assert_eq!(file.metadata_type.as_deref(), Some("tv"));
            assert_eq!(file.metadata_id, Some(71));
            assert_eq!(file.season, Some(1));
            let n = file.episode.unwrap();
            assert!(file.path.ends_with(&format!(" {n:02}.mp4")));
            assert_eq!(file.episode_title, Some(format!("Part {n}")));
            assert_eq!(file.episode_overview, Some(format!("Plot {n}")));
        }
        assert_eq!(db.setting("queues")?.as_deref(), Some("preserved"));
        Ok(())
    };
    check(&f.library)?;
    let reopened = Library::open(f.dir.path())?;
    check(&reopened)?;
    reopened.scan()?;
    check(&reopened)
}

#[test]
fn miniseries_requires_consecutive_files_matching_provider_numbers_and_unlocked_siblings()
-> Result<()> {
    for f in [
        parts(&[1], 1, &[1])?,
        parts(&[1, 3], 2, &[1, 2])?,
        parts(&[1, 2, 3], 4, &[1, 2, 3])?,
        parts(&[1, 2, 3], 3, &[1, 2, 4])?,
    ] {
        refresh(&f.p, &f.library, 1, |_| {})?;
        assert!(
            f.library
                .all()?
                .iter()
                .all(|i| i.metadata_id.is_none() && i.series.is_none())
        );
    }
    for field in ["Kind", "Episode", "ProviderIds"] {
        let f = parts(&[1, 2, 3], 3, &[1, 2, 3])?;
        let mut last = f.library.all()?.pop().unwrap();
        last.locked_fields.push(field.into());
        f.library.save(&last)?;
        refresh(&f.p, &f.library, 1, |_| {})?;
        assert!(
            f.library
                .all()?
                .iter()
                .all(|i| i.metadata_id.is_none() && i.series.is_none()),
            "{field}"
        );
    }
    Ok(())
}

#[test]
fn changed_or_partially_written_numbered_set_cannot_commit() -> Result<()> {
    for add_file in [true, false] {
        let f = parts(&[1, 2, 3], 3, &[1, 2, 3])?;
        let original = f.library.all()?.pop().unwrap();
        let message = refresh(&f.p, &f.library, 1, |_| {
            let mut edited = original.clone();
            if add_file {
                edited.path = Path::new(&edited.path)
                    .with_file_name("Dvenadcat Stulev (1977) 04.mp4")
                    .to_string_lossy()
                    .into_owned();
                edited.id = "late".into();
            } else {
                edited.locked_fields.push("Episode".into());
            }
            f.library.save(&edited).unwrap();
        })?;
        assert!(message.contains("changed title"), "{message}");
        assert!(
            f.library
                .all()?
                .iter()
                .all(|i| i.metadata_id.is_none() && i.series.is_none())
        );
    }
    let f = parts(&[1, 2, 3], 3, &[1, 2, 3])?;
    f.library.connect()?.execute_batch("CREATE TRIGGER stop_part BEFORE UPDATE ON media WHEN json_extract(NEW.json,'$.episode')=2 BEGIN SELECT RAISE(ABORT,'simulated write failure'); END;")?;
    assert!(refresh(&f.p, &f.library, 1, |_| {}).is_err());
    assert!(
        f.library
            .all()?
            .iter()
            .all(|i| i.metadata_id.is_none() && i.series.is_none())
    );
    Ok(())
}

fn shorts(broken: bool) -> Result<Fixture> {
    let mut f = fixture()?;
    let mut replies = vec![
        ("/3/search/tv", json!({"results":[]})),
        ("/3/search/movie", json!({"results":[]})),
    ];
    let mut poster = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(24, 32).write_to(&mut poster, image::ImageFormat::Png)?;
    replies.push(("/t/p/w500/short.png", json!(poster.into_inner())));
    for (i, (query, detail)) in [
        ("/3/search/movie?query=Short A", "/3/movie/1"),
        ("/3/search/movie?query=Short B", "/3/movie/2"),
        ("/3/search/movie?query=Short C", "/3/movie/3"),
        ("/3/search/movie?query=Short D", "/3/movie/4"),
        ("/3/search/movie?query=Short E", "/3/movie/5"),
        ("/3/search/movie?query=Short F", "/3/movie/6"),
    ]
    .into_iter()
    .enumerate()
    {
        let n = i as i32 + 1;
        let title = query.split_once('=').unwrap().1;
        let mut file = f.file(n);
        file.episode_title = Some(title.into());
        file.show_id = Some("shorts".into());
        file.file_runtime_minutes = Some(7);
        f.library.save(&file)?;
        let mut film = json!({"title":title,"id":n,"release_date":"1965-01-01","runtime":7,"overview":format!("Plot {n}")});
        if n == 1 {
            film["poster_path"] = json!("/short.png");
            let feature = json!({"title":title,"id":10,"release_date":"1929-01-01","runtime":88});
            replies.push((query, json!({"results":[film,feature]})));
            replies.push(("/3/movie/10", feature));
        } else if broken && n == 3 {
            replies.push((query, json!({"error":"unavailable"})));
        } else {
            replies.push((query, json!({"results":[film]})));
        }
        replies.push((detail, film));
    }
    f.p.net.offline(true, replies);
    Ok(f)
}

#[test]
fn dated_short_filenames_match_from_scanned_show_folder() -> Result<()> {
    let f = shorts(false)?;
    let source = f.dir.path().join("Shows");
    let folder = source.join("Cartoon Library");
    std::fs::create_dir_all(&folder)?;
    for (n, letter) in "ABCDEF".chars().enumerate() {
        std::fs::write(
            folder.join(format!("{:03} Short {letter} (Jan 1, 1965).mp4", n + 1)),
            [0u8],
        )?;
    }
    f.library.set_folders(&[LibraryFolder {
        path: source.to_string_lossy().into_owned(),
        kind: "Show".into(),
    }])?;
    f.library.scan()?;
    let status = refresh(&f.p, &f.library, 1, |_| {})?;
    let scanned = f
        .library
        .all()?
        .into_iter()
        .filter(|i| i.path.contains("Cartoon Library"))
        .collect::<Vec<_>>();
    assert_eq!(scanned.len(), 6);
    assert!(
        scanned
            .iter()
            .all(|i| i.episode_source.is_some() && i.series.as_deref() == Some("Cartoon Library")),
        "{status} {:?}",
        scanned
            .iter()
            .map(|i| (
                &i.title,
                &i.series,
                i.episode,
                &i.episode_title,
                &i.episode_source
            ))
            .collect::<Vec<_>>()
    );
    Ok(())
}

#[test]
fn unidentified_show_can_be_individual_films_without_losing_its_card() -> Result<()> {
    let f = shorts(false)?;
    for request in [1, 0, 2] {
        let message = refresh(&f.p, &f.library, request, |_| {})?;
        let rows = f.library.all()?;
        assert_eq!(rows.len(), 6);
        for item in rows {
            let n = item.episode.unwrap();
            assert_eq!(
                item.episode_source,
                Some(format!("https://www.themoviedb.org/movie/{n}")),
                "{message}"
            );
            assert_eq!(item.episode_overview, Some(format!("Plot {n}")));
            assert_eq!(item.show_key(), "shorts");
            assert!(usable(&item.poster) && item.series_poster == item.poster);
            if n == 1 {
                assert_eq!(item.episode_poster, item.poster);
            }
            assert!(
                item.metadata_type.is_none()
                    && item.metadata_id.is_none()
                    && item.poster_source.is_none()
            );
        }
    }
    Ok(())
}

#[test]
fn shorts_require_independent_evidence_and_most_of_the_folder() -> Result<()> {
    for (n, expected) in [(4, 0), (5, 5), (6, 6)] {
        let f = shorts(false)?;
        for mut file in f.library.all()? {
            if file.episode.unwrap() > n {
                // Provider runtimes and the show's year cannot identify an episode.
                file.runtime_minutes = Some(7);
                file.file_runtime_minutes = Some(0);
            } else if file.episode == Some(2) {
                file.path = "002 Short B (Jan 1, 1965).mkv".into();
                file.file_runtime_minutes = Some(0);
                file.episode_overview = Some("Local".into());
                file.locked_fields.push("EpisodeOverview".into());
            }
            f.library.save(&file)?;
        }
        refresh(&f.p, &f.library, 1, |_| {})?;
        let rows = f.library.all()?;
        assert_eq!(
            rows.iter().filter(|i| i.episode_source.is_some()).count(),
            expected
        );
        assert_eq!(
            rows.iter()
                .find(|i| i.episode == Some(2))
                .unwrap()
                .episode_overview
                .as_deref(),
            Some("Local")
        );
    }
    let f = shorts(false)?;
    for n in 7..=11 {
        let mut extra = f.file(n);
        extra.episode_title = Some(format!("Other {n}"));
        extra.show_id = Some("shorts".into());
        extra.file_runtime_minutes = Some(7);
        f.library.save(&extra)?;
    }
    refresh(&f.p, &f.library, 1, |_| {})?;
    assert!(f.library.all()?.iter().all(|i| i.episode_source.is_none()));
    assert!(f.library.setting("short-films-checked:shorts")?.is_some());
    Ok(())
}

#[test]
fn failed_short_lookup_writes_neither_half_a_folder_nor_a_success_marker() -> Result<()> {
    let f = shorts(true)?;
    let message = refresh(&f.p, &f.library, 1, |_| {})?;
    assert!(message.contains("provider failure"), "{message}");
    assert!(f.library.all()?.iter().all(|i| i.episode_source.is_none()));
    assert!(f.library.setting("short-films-checked:shorts")?.is_none());
    Ok(())
}
