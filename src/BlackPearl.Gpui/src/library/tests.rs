use super::*;
use std::fs;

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

    fn root(&self, path: &str, kind: &str) -> LibraryFolder {
        LibraryFolder {
            path: self.folder.join(path).to_string_lossy().into_owned(),
            kind: kind.into(),
        }
    }

    fn file(&self, path: &str, data: impl AsRef<[u8]>) -> Result<PathBuf> {
        let file = self.folder.join(path);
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
    db.remove(std::slice::from_ref(&id))?;
    assert_eq!(db.all()?.len(), 1);
    fs::remove_file(new)?;
    assert_eq!(db.scan()?.missing, 1);
    assert!(!db.all()?[0].available);
    db.remove(std::slice::from_ref(&id))?;
    assert!(db.all()?.is_empty());
    assert!(db.setting(&format!("played:{id}"))?.is_none());
    Ok(())
}

#[test]
fn scan_cancellation_and_concurrent_edits() -> Result<()> {
    let f = Fixture::new()?;
    f.file("One.mkv", "")?;
    f.file("Two.mkv", "")?;
    let db = &f.library;
    assert!(db.scan_with_progress(|n, _| n < 1).is_err());
    assert!(db.all()?.is_empty());
    db.scan()?;
    let mut item = db.all()?.remove(0);
    item.title = "Hand corrected".into();
    item.locked_fields.push("Title".into());
    let mut edited = false;
    db.scan_with_progress(|n, _| {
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
    let opened = db.resolve_opened(&copy)?;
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
        assert!(
            matches,
            "{} got {} {} {:?}",
            &c[0],
            item.shown_title(),
            item.caption(),
            item.episode_title
        );
        total += 1;
    }
    assert!(total >= 211, "Only {total} desktop examples were read");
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
        total >= 300 && errors.is_empty(),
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
    db.remove(&["tracked".into()])?;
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
