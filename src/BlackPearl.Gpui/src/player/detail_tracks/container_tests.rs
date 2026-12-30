use super::*;
use crate::{library::LibraryFolder, player::native};
use anyhow::{Result, ensure};
use std::{
    fs, thread,
    time::{Duration, Instant},
};

fn make_video(path: &Path, sub: &Path) -> Result<Value> {
    let mkv = path.extension().unwrap() == "mkv";
    let output = crate::media_tools::command("ffmpeg")
        .args([
            "-v",
            "error",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "color=s=160x90:r=12",
            "-f",
            "lavfi",
            "-i",
            "anullsrc",
            "-i",
        ])
        .arg(sub)
        .args([
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "1:a",
            "-map",
            "2:s",
            "-map",
            "2:s",
            "-t",
            "2",
            "-c:v",
            "mpeg4",
            "-threads",
            "1",
            "-c:a",
            "aac",
            "-c:s",
            if mkv { "srt" } else { "mov_text" },
            "-metadata:s:a:0",
            "language=eng",
            "-metadata:s:a:1",
            "language=eng",
            "-metadata:s:s:0",
            "language=eng",
            "-metadata:s:s:1",
            "language=deu",
        ])
        .arg(path)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Leave the second audio and subtitle tracks explicitly tagged. Remove
    // only the first ones' languages without moving any packet offsets.
    let mut data = fs::read(path)?;
    let matches: Vec<_> = if mkv {
        data.windows(7)
            .enumerate()
            .filter_map(|(i, b)| (b == b"\x22\xb5\x9c\x83eng").then_some(i))
            .collect()
    } else {
        data.windows(4)
            .enumerate()
            .filter_map(|(i, b)| {
                if b != b"mdhd" {
                    return None;
                }
                let field = i + 4 + if data[i + 4] == 1 { 32 } else { 20 };
                (data[field..field + 2] == [0x15, 0xc7]).then_some(field)
            })
            .collect()
    };
    assert_eq!(matches.len(), 3);
    for i in [matches[0], matches[2]] {
        if mkv {
            data[i..i + 7].copy_from_slice(b"\xec\x85ABCDE");
        } else {
            data[i..i + 2].fill(0);
        }
    }
    fs::write(path, data)?;
    let output = crate::media_tools::command("ffprobe")
        .args(["-v", "error", "-of", "json", "-show_streams", "-i"])
        .arg(path)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn decoded(path: &Path) -> Result<native::Playback> {
    let session = native::Session::start(native::Options {
        paused: false,
        path: path.into(),
        start_ms: 0,
        volume: 0,
        muted: true,
        width: 160,
        height: 90,
        audio_languages: String::new(),
        subtitle_languages: String::new(),
        subtitles: true,
        silent: true,
    })
    .map_err(anyhow::Error::msg)?;
    let start = Instant::now();
    let playback = loop {
        let sample = session.take();
        ensure!(sample.error.is_none(), "{:?}", sample.error);
        if let Some(state) = sample.state.filter(|s| s.ready) {
            break state;
        }
        ensure!(
            start.elapsed() < Duration::from_secs(10),
            "Waiting for libmpv"
        );
        thread::sleep(Duration::from_millis(15));
    };
    drop(session);
    native::finish_shutdown();
    Ok(playback)
}

fn identify(path: &Path, db: &Library, tracks: &mut [Track], audio: bool) {
    let mut detector = Detector::new(path.into(), audio);
    let start = Instant::now();
    loop {
        detector.enrich(tracks, Some(db));
        if !detector.running() {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn playback_loads_the_same_external_subtitles_as_details() -> Result<()> {
    if native::check_player().is_err()
        || ["ffmpeg", "ffprobe"]
            .iter()
            .any(|tool| crate::media_tools::location(tool).is_none())
    {
        return Ok(());
    }
    let scratch = tempfile::tempdir()?;
    let db = Library::open(&scratch.path().join("profile"))?;
    // The file list separator is a valid filename character on each OS.
    let dir = scratch.path().join(if cfg!(windows) {
        "Video; sample [1]"
    } else {
        "Video: sample [1]"
    });
    for folder in ["Subs/The Movie (2010)", "Subtitles"] {
        fs::create_dir_all(dir.join(folder))?;
    }
    let path = dir.join("The Movie (2010).mkv");
    let sub = dir.join("The Movie (2010).pt.srt");
    fs::write(&sub, "1\n00:00:00,000 --> 00:00:01,000\nCaption\n\n")?;
    let probe = make_video(&path, &sub)?;
    for name in [
        "the.movie.2010.fr.srt",
        "The_Movie_2010.de.srt",
        "Subs/The Movie (2010).it.srt",
        "Subtitles/The Movie (2010).es.srt",
        "Subs/Other.pl.srt",
        "Subtitles/English-SDH.srt",
        "Subs/The Movie (2010)/2_English.srt",
        "Subs/The Movie (2010)/3_Russian.srt",
        "The Movie.nl.srt",
    ] {
        fs::copy(&sub, dir.join(name))?;
    }
    let external = |mut tracks: Vec<Track>| {
        tracks.retain(|t| t.external.is_some());
        identify(&path, &db, &mut tracks, false);
        let mut languages = tracks.into_iter().map(|t| t.language).collect::<Vec<_>>();
        languages.sort();
        languages
    };
    let expected = external(DetailTracks::read(&path, &probe).subtitles);
    assert_eq!(expected, ["de", "en", "en", "es", "fr", "it", "pt", "ru"]);
    let playback = decoded(&path)?;
    assert_eq!(
        playback
            .subtitles
            .iter()
            .filter(|t| t.external.is_none())
            .count(),
        2
    );
    assert_eq!(external(playback.subtitles), expected);
    Ok(())
}

fn verify(extension: &str) -> Result<()> {
    if ["ffmpeg", "ffprobe"]
        .iter()
        .any(|tool| crate::media_tools::location(tool).is_none())
    {
        return Ok(());
    }
    let scratch = tempfile::tempdir()?;
    let db = Library::open(&scratch.path().join("profile"))?;
    let folder = scratch.path().join("films");
    fs::create_dir(&folder)?;
    db.set_folders(&[LibraryFolder {
        path: folder.to_string_lossy().into_owned(),
        kind: "Mixed".into(),
    }])?;
    let sub = scratch.path().join("test.srt");
    fs::write(&sub, "1\n00:00:00,000 --> 00:00:01,000\nCaption\n\n")?;
    let path = folder.join(format!("Local.{extension}"));
    let probe = make_video(&path, &sub)?;
    assert_eq!(db.scan()?.added, 1);
    let before = db.all()?.remove(0);
    let mut raw = DetailTracks::read(&path, &probe);
    let first = raw.labels().unwrap();
    for (audio, language) in [(true, "ja"), (false, "fr")] {
        db.cache_track_language(&path, audio, 1, Some(language))?;
        db.cache_track_language(&path, audio, 2, Some("it"))?;
    }
    identify(&path, &db, &mut raw.audio, true);
    identify(&path, &db, &mut raw.subtitles, false);
    let after = db.all()?.remove(0);
    if native::check_player().is_ok() {
        let mut player = decoded(&path)?;
        identify(&path, &db, &mut player.audio, true);
        identify(&path, &db, &mut player.subtitles, false);
        for (tracks, code) in [(&player.audio, "ja"), (&player.subtitles, "fr")] {
            assert_eq!(tracks[0].language, code);
            assert_eq!(tracks[0].status, LanguageStatus::Detected);
            assert!(!tracks[0].label.contains("eng"));
            assert_eq!(tracks[1].status, LanguageStatus::Tagged);
        }
    }
    assert_eq!(before.audio_languages, ["en"]);
    assert_eq!(before.subtitle_languages, ["de"]);
    assert_eq!(
        first,
        (
            "Unknown language, English".into(),
            "Unknown language, German".into()
        )
    );
    assert_eq!(
        raw.labels().unwrap(),
        (
            "Japanese (detected), English".into(),
            "French (detected), German".into()
        )
    );
    assert_eq!(after.audio_languages, ["ja", "en"]);
    assert_eq!(after.subtitle_languages, ["fr", "de"]);

    // Restore the exact pre-fix list and preserve the detections. Exercise
    // each route to an old file separately, including an unchanged rescan.
    let connection = db.connect()?;
    let old_cache = || -> Result<()> {
        assert_eq!(
            connection.execute(
                "UPDATE settings SET value='a1=en;a2=en;s3=en;s4=de' WHERE key GLOB 'trackList:*'",
                []
            )?,
            1
        );
        assert_eq!(
            connection.execute("DELETE FROM settings WHERE key GLOB 'trackHeader:*'", [])?,
            1
        );
        Ok(())
    };
    let check_search = || -> Result<()> {
        let catalog = crate::browse::catalog::Catalog::new(db.all()?);
        assert_eq!(catalog.filters[0], ["en", "ja"]);
        assert_eq!(catalog.filters[1], ["No subtitles", "de", "fr"]);
        assert!(catalog.items[0].missing_headers().is_none());
        Ok(())
    };
    old_cache()?;
    let pending = db.all()?.remove(0).missing_headers().unwrap();
    assert_eq!(db.backfill_headers(&[pending])?, 1);
    check_search()?;
    old_cache()?;
    db.scan()?;
    check_search()?;
    old_cache()?;
    assert_eq!(db.track_language(&path, true, 1)?.as_deref(), Some("ja"));
    assert_eq!(db.track_language(&path, false, 2)?.as_deref(), Some("de"));
    check_search()?;
    Ok(())
}

#[test]
fn missing_matroska_tags_reach_the_detector() -> Result<()> {
    verify("mkv")
}
#[test]
fn zero_mp4_languages_reach_the_detector() -> Result<()> {
    verify("mp4")
}

#[test]
fn prefetch_caches_the_next_untagged_subtitle_before_playback() -> Result<()> {
    if ["ffmpeg", "ffprobe"]
        .iter()
        .any(|tool| crate::media_tools::location(tool).is_none())
    {
        return Ok(());
    }
    let scratch = tempfile::tempdir()?;
    let db = Library::open(&scratch.path().join("profile"))?;
    let path = scratch.path().join("Show S01E02.mkv");
    let sub = scratch.path().join("test.srt");
    fs::write(
        &sub,
        concat!(
            "1\n00:00:00,000 --> 00:00:01,000\n",
            "One summer evening I took the children down to the water and watched the sun disappear ",
            "behind the hill. They asked if they could stay a little longer, but we had to get home before dark.\n\n"
        ),
    )?;
    let probe = make_video(&path, &sub)?;
    let mut prefetch = crate::player::detection::Prefetch::default();
    prefetch.update(Some(&path), &db, false);
    assert_eq!(db.track_language(&path, false, 1)?, None);
    prefetch.update(Some(&path), &db, true);
    let start = Instant::now();
    while db.track_language(&path, false, 1)?.is_none() {
        ensure!(start.elapsed() < Duration::from_secs(10), "next subtitle");
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(db.track_language(&path, false, 1)?.as_deref(), Some("en"));
    // Both audio streams come before the two subtitles in this file.
    // Only the first subtitle should get a detection, at position 3.
    let rows = db
        .connect()?
        .prepare("SELECT key,value FROM settings WHERE key GLOB 'trackLanguage:*:s*'")?
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].0.ends_with(":s3"));
    assert_eq!(rows[0].1, "en");
    let mut tracks = DetailTracks::embedded(&path, &probe);
    identify(&path, &db, &mut tracks.subtitles, false);
    assert_eq!(tracks.subtitles[0].status, LanguageStatus::Detected);
    assert_eq!(tracks.subtitles[0].language, "en");
    assert_eq!(tracks.subtitles[1].status, LanguageStatus::Tagged);
    assert_eq!(tracks.subtitles[1].language, "deu");
    assert_eq!(tracks.code(false, 1), Some("de"));
    Ok(())
}
