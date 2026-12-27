use super::*;

fn folder(path: &Path) -> LibraryFolder {
    LibraryFolder {
        path: path.display().to_string(),
        kind: "Mixed".into(),
    }
}

fn received(requests: &async_channel::Receiver<()>) {
    let start = Instant::now();
    while requests.try_recv().is_err() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "no rescan requested"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn quiet(requests: &async_channel::Receiver<()>) {
    thread::sleep(Duration::from_millis(300));
    assert!(requests.is_empty(), "unexpected rescan requested");
}

#[test]
fn filters_match_the_scan_plan_and_consider_both_sides_of_a_rename() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let media = dir.path();
    let profile = media.join("profile");
    let db = Library::open(&profile)?;
    let hidden = media.join("hidden");
    let songs = hidden.join("songs");
    fs::create_dir_all(&songs)?;
    fs::write(hidden.join(".nomedia"), [])?;
    db.set_folders(&[
        folder(media),
        LibraryFolder {
            kind: "Music".into(),
            ..folder(&songs)
        },
    ])?;
    db.set_exclusions(&[media.join("excluded").display().to_string()])?;
    let plan = Plan::read(&db.connect()?)?;
    let affects =
        |kind, path: &str| plan.affects(&profile, &Event::new(kind).add_path(media.join(path)));
    let created = EventKind::Create(CreateKind::File);
    let removed = EventKind::Remove(RemoveKind::Any);
    for ignored in [
        "profile/temp.mkv",
        "node_modules/test.mkv",
        "excluded/Film.mp4",
        "hidden/Film.mkv",
        "hidden/songs/Film.mkv",
        "Film.part",
        "Film.srt",
        "Film.jpg",
        "Film.nfo",
        "song.flac",
    ] {
        for event in [created, removed] {
            assert!(!affects(event, ignored), "{event:?} {ignored}");
        }
    }
    for relevant in ["Film.MKV", "hidden/.nomedia", "hidden/songs/Audio.flac"] {
        for event in [created, removed] {
            assert!(affects(event, relevant), "{event:?} {relevant}");
        }
    }
    fs::write(media.join("source.ts"), "export default {}")?;
    assert!(!affects(created, "source.ts"));
    assert!(affects(removed, "source.ts"));
    assert!(affects(created, "recording.ts"));
    assert!(affects(removed, "Series.2020"));
    let rename = |from: &str, to: &str| {
        plan.affects(
            &profile,
            &Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
                .add_path(media.join(from))
                .add_path(media.join(to)),
        )
    };
    assert!(rename("Film.ts", "Film.tmp"));
    assert!(rename("Film.tmp", "Film.mp4"));
    assert!(!rename("Film.tmp", "Film.jpg"));
    Ok(())
}

#[test]
fn recursive_events_debounce_and_follow_new_folder_settings() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Library::open(&dir.path().join("profile"))?;
    let first = dir.path().join("first");
    let nested = first.join("season");
    let next = dir.path().join("next");
    fs::create_dir_all(&nested)?;
    fs::create_dir(&next)?;
    db.set_folders(&[folder(&first)])?;
    let (watch, requests) = FolderWatch::spawn(
        db.clone(),
        Duration::from_millis(100),
        Duration::from_secs(30),
    );
    // An explicit plugin request also serves as a registration barrier.
    watch.request_scan();
    received(&requests);
    fs::write(nested.join("ignored.srt"), [])?;
    fs::write(nested.join("ignored.mp3"), [])?;
    quiet(&requests);

    let first_file = nested.join("Harbor.mkv");
    fs::write(&first_file, "first")?;
    fs::write(nested.join("Harbor 2.mp4"), "second")?;
    received(&requests);
    quiet(&requests);
    fs::rename(&first_file, nested.join("download.part"))?;
    received(&requests);
    fs::remove_file(nested.join("Harbor 2.mp4"))?;
    received(&requests);
    let batch = dir.path().join("batch");
    fs::create_dir(&batch)?;
    fs::write(batch.join("New.mkv"), [])?;
    fs::rename(&batch, nested.join("Series.2021"))?;
    received(&requests);

    db.set_folders(&[folder(&next)])?;
    db.set_setting("mixedMusic", "true")?;
    watch.settings_changed();
    watch.request_scan();
    received(&requests);
    fs::write(first.join("old.mkv"), [])?;
    quiet(&requests);
    fs::write(next.join("new.mp3"), [])?;
    received(&requests);
    drop(watch);
    assert!(requests.is_closed());
    Ok(())
}

#[test]
fn exporting_and_replacing_a_sidecar_does_not_rescan_the_library() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Library::open(&dir.path().join("profile"))?;
    let media = dir.path().join("media");
    fs::create_dir(&media)?;
    let video = media.join("Harbor.mkv");
    fs::write(&video, [])?;
    db.set_folders(&[folder(&media)])?;
    let (watch, requests) =
        FolderWatch::spawn(db, Duration::from_millis(100), Duration::from_secs(30));
    watch.request_scan();
    received(&requests);
    let mut item = MediaItem {
        path: video.display().to_string(),
        title: "Harbor".into(),
        ..Default::default()
    };
    item.export_nfo()?;
    quiet(&requests);
    item.title.push_str(" 2");
    item.export_nfo()?;
    quiet(&requests);
    assert!(fs::read_to_string(video.with_extension("nfo"))?.contains("Harbor 2"));
    fs::rename(video, media.join("Harbor 2.mkv"))?;
    received(&requests);
    Ok(())
}

#[test]
fn returning_root_catches_up_then_resumes_native_notifications() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Library::open(&dir.path().join("profile"))?;
    let usb = dir.path().join("removable");
    let offline = dir.path().join("away");
    fs::create_dir(&offline)?;
    fs::write(offline.join("Already here.mkv"), [])?;
    db.set_folders(&[folder(&usb)])?;
    let (watch, requests) = FolderWatch::spawn(
        db.clone(),
        Duration::from_millis(75),
        Duration::from_millis(100),
    );
    watch.request_scan();
    received(&requests);
    fs::rename(&offline, &usb)?;
    received(&requests);
    assert_eq!(
        db.scan_with_progress(ScanMode::Automatic, |_, _| true)?
            .added,
        1
    );
    quiet(&requests);
    fs::write(usb.join("New.mkv"), [])?;
    received(&requests);
    assert_eq!(
        db.scan_with_progress(ScanMode::Automatic, |_, _| true)?
            .added,
        1
    );
    quiet(&requests);
    Ok(())
}
