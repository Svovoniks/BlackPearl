//! No sockets or discovery. All input here is synthetic or from the public
//! protocol's test vectors, and every database is created in a tempdir.
use super::{protocol::*, *};

struct Fixture {
    root: tempfile::TempDir,
    host: Host,
    events: ui::Receiver<PhoneEvent>,
}
impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let db = Library::open(root.path())?;
        db.set_setting("phoneRemote", "on")?;
        db.set_setting("server", "https://rooms.example.com/path")?;
        let (tx, events) = ui::sync_channel(64);
        let host = Host::load(db, root.path().to_path_buf(), tx)?;
        Ok(Self { root, host, events })
    }
    fn save(&self, id: &str, episode: Option<i32>, release: &str) -> Result<()> {
        let path = self.root.path().join(format!("Test {id} {release}.mkv"));
        std::fs::write(&path, [11, 22, 33, 44])?;
        self.host.db.save(&MediaItem {
            id: id.into(),
            path: path.to_string_lossy().into_owned(),
            title: "Local Movie".into(),
            kind: if episode.is_some() { "Show" } else { "Movie" }.into(),
            series: episode.map(|_| "Night Signal".into()),
            season: episode.map(|_| 1),
            episode,
            episode_title: episode.map(|n| format!("Title {n}")),
            duration_seconds: Some(1200),
            ..Default::default()
        })
    }
    fn ask(&self, msg: Value) -> Value {
        catalog::request(&self.host, "device", &msg).unwrap_or_default()
    }
}

#[test]
fn phone_progress_changes_the_main_film_copy_just_like_a_fresh_snapshot() -> Result<()> {
    use crate::browse::catalog::Catalog;
    let f = Fixture::new()?;
    for id in ["HD", "UHD"] {
        f.host.db.save(&MediaItem {
            id: id.into(),
            path: format!("Film - {id}.mkv"),
            title: "Film".into(),
            kind: "Movie".into(),
            available: true,
            provider_ids: std::collections::HashMap::from([("tmdb".into(), "123".into())]),
            ..Default::default()
        })?;
    }
    let mut catalog = Catalog::new(f.host.db.all()?);
    assert_eq!(catalog.titles.len(), 1);
    assert_eq!(catalog.items[catalog.titles[0].main].id, "HD");
    f.ask(json!({"type":"progress","id":"UHD","positionMs":60000,"durationMs":240000}));
    let PhoneEvent::Progress(update) = f.events.try_recv()? else {
        panic!("expected progress")
    };
    catalog.update_progress(&update).unwrap();
    let fresh = Catalog::new(f.host.db.all()?);
    let title = &catalog.titles[0];
    assert_eq!(catalog.items[title.next.unwrap()].id, "UHD");
    assert_eq!(
        catalog.items[title.main].id,
        fresh.items[fresh.titles[0].main].id
    );
    assert_eq!(title.members, fresh.titles[0].members);
    Ok(())
}

#[test]
fn progress_reports_do_not_trigger_library_or_queue_reloads() -> Result<()> {
    let f = Fixture::new()?;
    f.save("phone", None, "")?;
    let mut db = f.host.db.connect()?;
    let tx = db.transaction()?;
    for i in 1..2000 {
        store::write(
            &tx,
            MediaItem {
                id: format!("other-{i}"),
                path: format!("movie-{i}.mkv"),
                title: format!("Movie {i}"),
                kind: "Movie".into(),
                ..Default::default()
            },
            None,
        )?;
    }
    tx.commit()?;
    let mut loading = f.host.db.all()?;
    assert_eq!(loading.len(), 2000);
    let mut pending = PendingProgress::default();
    pending.start();
    let mut catalog = crate::browse::catalog::Catalog::new(loading.clone());
    assert_eq!(catalog.titles.len(), 2000);
    let phone_index = catalog.by_id["phone"];
    f.host
        .state
        .send_replace(json!({"mediaId":"other","playing":true}));
    for i in 1..=10 {
        f.ask(json!({"type":"progress","id":"phone","positionMs":i*12000,"durationMs":240000}));
    }
    let reports = f.events.try_iter().collect::<Vec<_>>();
    assert_eq!(reports.len(), 10);
    assert_eq!(
        reports
            .iter()
            .filter(|event| matches!(event, PhoneEvent::Reload))
            .count(),
        0
    );
    for report in reports {
        let PhoneEvent::Progress(update) = report else {
            panic!("expected a progress update")
        };
        pending.record(&update);
        catalog.update_progress(&update).unwrap();
    }
    pending.finish(&mut loading);
    assert_eq!(loading[phone_index].position_ms, 120000);
    assert_eq!(loading.iter().filter(|m| m.position_ms > 0).count(), 1);
    let title = catalog.title("phone").unwrap();
    assert_eq!(title.progress, 0.5);
    assert_eq!(catalog.items[title.next.unwrap()].position_ms, 120000);
    f.ask(json!({"type":"progress","id":"phone","positionMs":240000,"durationMs":240000,"ended":true}));
    let PhoneEvent::Progress(finished) = f.events.try_recv()? else {
        panic!("expected completion")
    };
    catalog.update_progress(&finished).unwrap();
    let title = catalog.title("phone").unwrap();
    assert!(title.watched && title.next.is_none());
    let stored = f.host.db.all()?.remove(phone_index);
    let item = &catalog.items[title.main];
    assert_eq!(item.last_played, stored.last_played);
    assert_eq!(item.position_ms, stored.position_ms);
    assert_eq!(item.duration_ms, stored.duration_ms);
    assert_eq!(item.rewatch_finished, stored.rewatch_finished);
    Ok(())
}

#[cfg(feature = "desktop-interop")]
#[test]
#[ignore = "run scripts/check-gpui-interop.py with .NET 10"]
fn desktop_interop_pair_browse_and_control() -> Result<()> {
    use crate::interop;
    assert_eq!(std::env::var("BLACKPEARL_PHONE_LAN").as_deref(), Ok("off"));
    let root = tempfile::tempdir()?;
    let db = Library::open(root.path())?;
    let path = root.path().join("phone.mkv");
    std::fs::write(&path, interop::movie())?;
    db.save(&MediaItem {
        id: "test".into(),
        kind: "Movie".into(),
        title: "Harbour".into(),
        path: path.to_string_lossy().into_owned(),
        available: true,
        ..Default::default()
    })?;
    db.set_setting("server", &interop::server())?;
    db.set_setting("phoneRemote", "on")?;
    let mut phone = Phone::new(db, root.path().to_owned());
    let state = |playing| {
        json!({"type":"state","media":true,"title":"Harbour",
        "playing":playing,"canControl":true,"durationMs":60000,"volume":40})
    };
    phone.publish(state(false));
    let start = Instant::now();
    let link = loop {
        if let Ok(link) = phone.pair() {
            break link;
        }
        ensure!(
            phone.active() && start.elapsed() < Duration::from_secs(10),
            "{}",
            phone.status()
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut peer = interop::Desktop::start("phone", root.path(), &link);
    let mut actions = Vec::new();
    while !peer.done() {
        ensure!(
            start.elapsed() < Duration::from_secs(70),
            "Phone test timed out. {}",
            phone.status()
        );
        while let Some(event) = phone.poll() {
            if let PhoneEvent::Command { action, value } = event {
                if action == "toggle" {
                    phone.publish(state(true));
                }
                actions.push((action, value));
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!phone.pairing());
    assert_eq!(
        actions,
        [
            ("seek-by".to_owned(), Some(-10000)),
            ("toggle".to_owned(), None)
        ]
    );
    phone.stop();
    Ok(())
}

#[test]
fn off_creates_no_identity_or_worker() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Library::open(dir.path())?;
    for value in ["", "true", "off", "ON"] {
        db.set_setting("phoneRemote", value)?;
        let phone = Phone::new(db.clone(), dir.path().to_path_buf());
        assert!(!phone.active());
        assert!(phone.pair().is_err());
        assert!(db.setting("phoneRemoteHostKey")?.is_none());
        assert!(!dir.path().join("phone-remote.lock").exists());
    }
    Ok(())
}

#[test]
fn server_and_pairing_uri() {
    assert_eq!(
        server(" https://example.com/room/ ").unwrap(),
        "https://example.com/room"
    );
    assert_eq!(server("http://[::1]:8000").unwrap(), "http://[::1]:8000");
    for invalid in [
        "http://example.com",
        "file:///tmp",
        "https://user@example.com",
        "https://example.com/?key=2",
        "https://example.com/#code",
    ] {
        assert!(server(invalid).is_err());
    }
    let link = link("pc", "123", "https://example.com/room", "Café & Co.");
    assert_eq!(
        link,
        "blackpearl://pair?v=1&pc=pc&code=123&server=https%3A%2F%2Fexample.com%2Froom&name=Caf%C3%A9%20%26%20Co."
    );
    let code = image::load_from_memory(&qr_png(&link).unwrap())
        .unwrap()
        .into_luma8();
    assert_eq!(code.width(), code.height());
    assert_eq!(code[(0, 0)][0], 255);
    assert!(code.as_raw().contains(&0));
}

#[test]
fn wire_vectors_match_both_paths() {
    let key = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    let mut offer = Signal {
        phone: "a1b2c3d4e5f60718a1b2c3d4e5f60718".into(),
        session: "0123456789abcdef0123456789abcdef".into(),
        kind: "sdp".into(),
        payload: r#"{"type":"offer","sdp":"v=0"}"#.into(),
        auth: "AHCUPPyOcWPNmRtEBJ6D5PQUJwF9CV5-GHlhUpfTkX8".into(),
    };
    assert!(offer.verify(key, false));
    assert!(!offer.verify(key, true));
    offer.session = "0011223344556677d1e4a9c03b5f7e28".into();
    offer.auth = "GdkJyJCxBUGJpiHHL2urH73n_M2RuZIlVaNTYTYwyhU".into();
    assert!(offer.verify(key, true));
    assert!(!offer.verify(key, false));
    let lan = lan_session(key);
    offer.session = lan.clone();
    assert!(offer.appropriate(key, Some(&lan)));
    assert!(!offer.appropriate(key, None));
    assert!(!offer.appropriate(key, Some(&lan_session(key))));
    assert_eq!(pc_id("abc"), "BA7816BF8F01CFEA414140DE5DAE2223");
    offer.phone = "pair".into();
    offer.session = "0123456789abcdef0123456789abcdef".into();
    let answer=offer.answer("ffeeddccbbaa99887766554433221100",false,"ice",json!({"candidate":"candidate:1 1 UDP 2122317823 192.168.1.20 50000 typ host","mid":"0"})).unwrap();
    assert_eq!(answer.auth, "bIGb4K6s3ztFQAOUL2Q3Oof397tsk3TiGq_W2ZB3I_I");
}

#[test]
fn only_one_pairing_and_no_revival_after_removal() -> Result<()> {
    let f = Fixture::new()?;
    let h = &f.host;
    let original = h.pair();
    let code = h.code().unwrap();
    assert!(original.contains(&code));
    assert!(!original.contains(&h.key));
    h.pair();
    assert!(h.greet("pair", &code, "Phone").is_err());
    let live = h.code().unwrap();
    let device = h.greet("pair", &live, "  My phone ")?;
    assert_eq!(device.name, "My phone");
    assert_eq!(h.secret(&device.id).unwrap(), device.secret);
    assert!(h.greet("pair", &live, "Phone").is_err());
    assert!(h.greet(&device.id, &device.secret, "").is_ok());
    h.db.set_setting("phoneRemotePhones", "[]")?;
    assert!(h.greet(&device.id, &device.secret, "").is_err());
    assert!(h.secret(&device.id).is_none());
    *h.pairing.lock().unwrap() = Some((code.clone(), Instant::now()));
    assert!(h.code().is_none());
    assert!(h.greet("pair", &code, "Phone").is_err());
    assert_eq!(h.db.setting("phoneRemotePhones")?.as_deref(), Some("[]"));
    Ok(())
}

#[test]
fn controls_use_live_permissions_and_seek_limits() {
    let state = json!({"media":true,"canControl":false,"canChangeTracks":false});
    for action in [
        "play",
        "pause",
        "toggle",
        "stop",
        "loop",
        "shuffle",
        "previous",
        "next",
        "seek-to",
        "seek-by",
        "audio-track",
        "subtitle-track",
    ] {
        assert!(
            matches!(command(&state,&json!({"action":action,"value":1})),Err(v) if v["code"]=="not-allowed")
        );
    }
    for action in ["mute", "volume", "fullscreen"] {
        assert!(matches!(
            command(&state, &json!({"action":action,"value":1})),
            Ok(Some(_))
        ));
    }
    assert!(
        matches!(command(&json!({"media":false}),&json!({"action":"pause"})),Err(v) if v["code"]=="nothing-playing")
    );
    let state = json!({"media":true,"canControl":true,"durationMs":1234,"canChangeTracks":true,"audioTracks":[{"id":7}]});
    assert!(matches!(
        command(&state, &json!({"action":"seek-to","value":99999})),
        Ok(Some(PhoneEvent::Command {
            value: Some(1234),
            ..
        }))
    ));
    assert!(matches!(
        command(&state, &json!({"action":"audio-track","value":5})),
        Ok(None)
    ));
    assert!(matches!(
        command(&state, &json!({"action":"audio-track","value":7})),
        Ok(Some(_))
    ));
    let mut state = json!({"positionMs":1000,"playing":true});
    let old = state.clone();
    state["positionMs"] = json!(2000);
    assert!(!peer::state_changed(&old, &state, Duration::from_secs(1)));
    assert!(peer::state_changed(&old, &state, Duration::from_secs(5)));
    state["positionMs"] = json!(8000);
    assert!(peer::state_changed(&old, &state, Duration::from_secs(1)));
}

#[test]
fn room_state_does_not_expose_a_local_handoff_target() {
    let mut local = json!({"shown":false, "mediaId":"m", "queue":{"id":"q", "index":3}});
    assert_eq!(phone_state(local.clone()), local);
    local["room"] = json!({"name":"Movie night","people":2});
    let shared = phone_state(local);
    assert!(shared["mediaId"].is_null());
    assert!(shared["queue"].is_null());
    assert_eq!(shared["shown"], false);
}

#[test]
fn queues_preserve_duplicate_places_and_hide_paths() -> Result<()> {
    let f = Fixture::new()?;
    f.save("movie", None, "")?;
    f.save("ep1", Some(1), "")?;
    f.save("ep2", Some(2), "")?;
    f.host.db.set_queues(&[SavedQueue {
        id: "q".into(),
        name: "Tonight".into(),
        media_ids: ["gone", "ep2", "movie", "ep2"].map(String::from).to_vec(),
    }])?;
    let card = f.ask(json!({"type":"queues","request":41}));
    assert_eq!(card["queues"][0]["count"], 3);
    assert_eq!(card["queues"][0]["upNext"], 1);
    let list = f.ask(json!({"type":"browse","queue":"q","page":99}));
    assert_eq!(list["page"], 0);
    assert_eq!(list["entries"][2]["index"], 3);
    let stream =
        f.ask(json!({"type":"watch","queue":"q","queueIndex":3,"id":"ep2","network":"home"}));
    assert_eq!(stream["previous"]["id"], "movie");
    assert_eq!(stream["first"]["queueIndex"], 1);
    assert!(stream["next"].is_null());
    assert_eq!(stream["length"], 4);
    assert_eq!(stream["extension"], ".mkv");
    assert!(!list.to_string().contains(f.root.path().to_str().unwrap()));
    assert!(!stream.to_string().contains(f.root.path().to_str().unwrap()));
    let response =
        f.ask(json!({"type":"play","id":"ep2","queue":"q","queueIndex":3,"positionMs":13000}));
    assert_eq!(response["type"], "done");
    assert!(matches!(
        f.events.try_recv(),
        Ok(PhoneEvent::Play {
            queue: Some((queue_id, 3)),
            position_ms: 13000,
            ..
        }) if queue_id == "q"
    ));
    assert!(f.host.media.read("device", "file/ep2", 0, 1).is_none());
    Ok(())
}

#[test]
fn only_active_resource_is_readable_and_frames_match_wire() -> Result<()> {
    let f = Fixture::new()?;
    f.save("a", None, "")?;
    f.save("b", None, "")?;
    let resources = &f.host.media;
    assert!(resources.read("device", "file/a", 0, 4).is_none());
    f.ask(json!({"type":"watch","id":"a"}));
    assert_eq!(
        resources.read("device", "file/a", 1, 1000),
        Some((4, vec![22, 33, 44]))
    );
    assert_eq!(resources.read("device", "file/a", 99, 4), Some((4, vec![])));
    assert!(resources.read("someone", "file/a", 0, 4).is_none());
    assert!(resources.read("device", "file/a", 0, 262145).is_none());
    assert!(resources.read("device", "file/b", 0, 4).is_none());
    assert!(resources.read("device", "file/a/../b", 0, 4).is_none());
    f.ask(json!({"type":"watch","id":"b"}));
    assert!(resources.read("device", "file/a", 0, 4).is_none());
    f.ask(json!({"type":"stream-stop"}));
    assert!(resources.read("device", "file/b", 0, 4).is_none());
    let bytes = vec![42; 16385];
    let frame = media::frame(123, 16384, 10_000_000_000, &bytes);
    assert_eq!(
        &frame[..16],
        &[123, 0, 0, 0, 0, 64, 0, 0, 1, 64, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(&frame[16..24], &10_000_000_000u64.to_le_bytes());
    assert_eq!(&frame[24..], &[42]);
    assert_eq!(media::frame(7, 0, 0, &[]).len(), 24);
    let picture = f.root.path().join("synthetic.png");
    image::RgbImage::new(192, 96).save(&picture)?;
    let token = resources.artwork(picture.to_str()).unwrap();
    let (_, jpeg) = resources
        .read("device", &format!("art/{token}/64"), 0, 262144)
        .unwrap();
    assert_eq!(image::load_from_memory(&jpeg)?.width(), 64);
    Ok(())
}

#[test]
fn takeover_keeps_the_desktop_viewing_even_after_marking_watched() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    let db = &f.host.db;
    let first = db.all()?.remove(0);
    let mut desktop = store::PlaybackProgress::default();
    assert!(desktop.report(22_500, false));
    desktop.save(db, &first, 22_500, 120_000, false, false)?;
    db.mark_watched("film", true)?;
    let take = |rewatch: bool| {
        f.host
            .state
            .send_replace(json!({"media":true,"mediaId":"film",
            "playing":true,"positionMs":22500,"desktopRewatch":rewatch}));
        let stream = f.ask(json!({"type":"watch","id":"film","takeOver":true}));
        assert_eq!(stream["positionMs"], 22_500);
        f.host.state.send_replace(json!({"media":false}));
    };
    let progress = |at: i64| {
        f.ask(json!({"type":"progress","id":"film","positionMs":at,"durationMs":120000}));
    };
    assert!(!desktop.rewatching(&first));
    take(desktop.rewatching(&first));
    progress(32_000);
    assert!(db.setting("rewatch:film")?.is_none());
    // A quality switch retains the phone viewing, but an explicit handoff
    // replaces even an existing stream for the very same file.
    f.ask(json!({"type":"watch","id":"film","quality":"original"}));
    progress(37_000);
    assert!(db.setting("rewatch:film")?.is_none());
    let watched = db.all()?.remove(0);
    let mut replay = store::PlaybackProgress::default();
    assert!(replay.rewatching(&watched));
    take(replay.rewatching(&watched));
    progress(43_000);
    assert_eq!(db.setting("rewatch:film")?.as_deref(), Some("43000"));
    progress(120_000);
    progress(45_000);
    assert_eq!(db.setting("rewatch:film")?.as_deref(), Some("0"));
    replay.save(db, &watched, 120_000, 120_000, false, true)?;
    assert!(!replay.rewatching(&watched));
    take(replay.rewatching(&watched));
    progress(48_000);
    assert_eq!(db.setting("rewatch:film")?.as_deref(), Some("0"));
    Ok(())
}

#[test]
fn undoing_a_watch_mark_restores_the_paused_place_once() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    let db = &f.host.db;
    let item = db.all()?.remove(0);
    let mut desktop = store::PlaybackProgress::default();
    assert!(desktop.report(21_000, true));
    let mut save = || desktop.save(db, &item, 21_000, 120_000, true, false);
    save()?;
    db.mark_watched("film", true)?;
    save()?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("0"));
    assert!(db.setting("rewatch:film")?.is_none());
    db.mark_watched("film", false)?;
    save()?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("21000"));
    f.ask(json!({"type":"progress","id":"film","positionMs":65000,"durationMs":120000}));
    let phone = db.all()?.remove(0);
    assert_eq!(phone.position_ms, 65_000);
    assert!(save()?.is_none());
    assert!(save()?.is_none());
    assert_eq!(db.all()?.remove(0), phone);
    // A phone can also save after the mark was undone but before the
    // desktop has seen that undo. Its newer place must still win.
    db.mark_watched("film", true)?;
    save()?;
    db.mark_watched("film", false)?;
    f.ask(json!({"type":"progress","id":"film","positionMs":72000,"durationMs":120000}));
    save()?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("72000"));
    Ok(())
}

#[test]
fn paused_desktop_close_preserves_phone_progress_and_watched_marks() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    let db = &f.host.db;
    let item = db.all()?.remove(0);
    let mut desktop = crate::library::store::PlaybackProgress::default();
    assert!(desktop.report(20_000, false));
    desktop.save(db, &item, 20_000, 120_000, false, false)?;
    // A pause at the last throttled sample must flush it once.
    assert!(!desktop.report(21_000, false));
    assert!(desktop.report(21_000, true));
    desktop.save(db, &item, 21_000, 120_000, true, false)?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("21000"));
    f.host
        .state
        .send_replace(json!({"media":true,"mediaId":"film","playing":false}));
    f.ask(json!({"type":"progress","id":"film","positionMs":65000,"durationMs":120000}));
    let phone = db.all()?.remove(0);
    assert_eq!(phone.position_ms, 65_000);
    // Navigation, a duration correction and close all consult the decoder.
    assert!(!desktop.report(21_000, true));
    for duration in [120_000, 120_001] {
        assert!(
            desktop
                .save(db, &item, 21_000, duration, true, false)?
                .is_none()
        );
    }
    assert_eq!(db.all()?.remove(0), phone);
    // A deliberate seek flushed before the next decoder event still wins.
    desktop.seek();
    desktop.save(db, &item, 17_000, 120_000, true, false)?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("17000"));
    f.ask(json!({"type":"mark-watched","id":"film","level":"movie","watched":true}));
    desktop.save(db, &item, 17_000, 120_000, true, false)?;
    let marked = db.all()?.remove(0);
    assert!(marked.watched && marked.position_ms == 0);
    // Continuing a video just marked watched is not a new rewatch session.
    desktop.save(db, &item, 24_000, 120_000, false, false)?;
    assert!(db.setting("rewatch:film")?.is_none());
    Ok(())
}

#[test]
fn phone_progress_racing_the_final_paused_sample_wins() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    let db = &f.host.db;
    let item = db.all()?.remove(0);
    let mut desktop = crate::library::store::PlaybackProgress::default();
    assert!(desktop.report(31_000, false));
    desktop.save(db, &item, 31_000, 120_000, false, false)?;
    f.host
        .state
        .send_replace(json!({"media":true,"mediaId":"film","playing":false}));
    f.ask(json!({"type":"progress","id":"film","positionMs":76000,"durationMs":120000}));
    assert!(desktop.report(31_325, true));
    desktop.save(db, &item, 31_325, 120_000, true, false)?;
    desktop.save(db, &item, 31_325, 120_000, true, false)?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("76000"));
    // Resume, then explicitly finish at the same point as the last save.
    desktop.save(db, &item, 37_000, 120_000, false, false)?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("37000"));
    desktop.save(db, &item, 37_000, 120_000, false, true)?;
    let finished = db.all()?.remove(0);
    assert!(finished.watched && finished.position_ms == 0);
    let mut replay = crate::library::store::PlaybackProgress::default();
    assert!(replay.report(34_000, false));
    replay.save(db, &finished, 34_000, 120_000, false, true)?;
    assert!(!replay.report(39_000, true));
    replay.save(db, &finished, 39_000, 120_000, true, false)?;
    assert!(db.all()?.remove(0).rewatch_finished);
    Ok(())
}

#[test]
fn pages_watched_progress_and_takeover() -> Result<()> {
    let mut f = Fixture::new()?;
    f.save("first", Some(1), "")?;
    f.save("second", Some(2), "")?;
    let shows = f.ask(json!({"type":"browse","category":2}));
    assert_eq!(shows["entries"][0]["level"], "series");
    let seasons = f.ask(json!({"type":"browse","parentId":"first"}));
    assert_eq!(seasons["entries"][0]["level"], "season");
    let entries = f.ask(json!({"type":"browse","parentId":"first","season":1}));
    assert_eq!(entries["entries"][1]["id"], "second");
    f.host
        .state
        .send_replace(json!({"media":true,"mediaId":"first","positionMs":64000,"playing":true}));
    let stream = f.ask(json!({"type":"watch","id":"first","takeOver":true}));
    assert_eq!(stream["positionMs"], 64000);
    assert!(matches!(
        f.events.try_recv(),
        Ok(PhoneEvent::TakeOver { .. })
    ));
    let report = json!({"type":"progress","positionMs":100000,"durationMs":1200000,"ended":true,"id":"first"});
    f.ask(report.clone());
    assert!(f.host.db.setting("position:first")?.is_none());
    f.host.state.send_replace(json!({"media":false}));
    f.ask(report);
    assert_eq!(
        f.host.db.setting("position:first")?.as_deref(),
        Some("100000")
    );
    let home = f.ask(json!({"type":"browse","home":true}));
    assert_eq!(home["entries"][0]["homeSection"], "continue");
    f.ask(json!({"type":"hide-continue","id":"first"}));
    assert_eq!(f.ask(json!({"type":"browse","unwatched":true}))["total"], 1);
    f.ask(json!({"type":"progress","id":"first","positionMs":1100000,"durationMs":1200000,"final":true}));
    assert_eq!(f.host.db.setting("watched:first")?.as_deref(), Some("true"));
    assert!(f.host.db.setting("rewatch:first")?.is_none());
    f.ask(json!({"type":"mark-watched","id":"second","level":"season","season":1,"watched":true}));
    assert_eq!(
        f.ask(json!({"type":"browse"}))["entries"][0]["watched"],
        true
    );
    f.host.state.send_replace(json!({"room":{"name":"Room"}}));
    assert_eq!(
        f.ask(json!({"type":"play","id":"first"}))["code"],
        "in-room"
    );
    f.host.can_start = false;
    assert_eq!(
        f.ask(json!({"type":"play","id":"second"}))["code"],
        "not-allowed"
    );
    Ok(())
}

#[test]
fn subtitles_off_works_when_player_has_no_explicit_off_track() {
    let state =
        json!({"media":true,"canChangeTracks":true,"subtitleTracks":[{"id":4,"name":"English"}]});
    let off = json!({"action":"subtitle-track","value":-1});
    assert!(matches!(
        command(&state, &off),
        Ok(Some(PhoneEvent::Command {
            value: Some(-1),
            ..
        }))
    ));
}

#[test]
fn converted_media_and_subtitles_when_ffmpeg_is_present() -> Result<()> {
    use std::process::Command;
    if ["ffmpeg", "ffprobe"]
        .iter()
        .any(|name| Command::new(name).arg("-version").output().is_err())
    {
        return Ok(());
    }
    let f = Fixture::new()?;
    let video = f.root.path().join("silent.mkv");
    let sub = f.root.path().join("text.srt");
    std::fs::write(&sub, "1\n00:00:00,000 --> 00:00:02,000\nNight Signal\n\n")?;
    let output = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=gray:s=320x180:r=24",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=cl=stereo:r=48000",
            "-i",
        ])
        .arg(sub)
        .args([
            "-t",
            "6",
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-map",
            "2:s:0",
            "-metadata:s:a:0",
            "language=eng",
            "-metadata:s:s:0",
            "language=fra",
            "-c:v",
            "mpeg4",
            "-threads",
            "1",
            "-c:a",
            "aac",
            "-c:s",
            "srt",
        ])
        .arg(&video)
        .output()?;
    ensure!(
        output.status.success(),
        "Could not create the silent test video"
    );
    f.host.db.save(&MediaItem {
        id: "silent".into(),
        path: video.to_string_lossy().to_string(),
        title: "Local".into(),
        ..Default::default()
    })?;
    f.host.db.set_setting("subtitleLanguages", "fr")?;
    let original = f.ask(json!({"type":"watch","id":"silent","quality":"auto","network":"away"}));
    assert_eq!(original["kind"], "file");
    if original["convertible"] != true {
        let encoders = Command::new("ffmpeg")
            .args(["-v", "error", "-encoders"])
            .output()?;
        assert!(
            !String::from_utf8_lossy(&encoders.stdout)
                .split_whitespace()
                .any(|s| s == "libx264")
        );
        return Ok(());
    }
    let stream = f.ask(json!({"type":"watch","id":"silent","quality":"720p","convertAnyway":true}));
    assert_eq!(stream["kind"], "hls");
    assert_eq!(stream["quality"], "480p");
    assert_eq!(stream["segments"], 2);
    assert_eq!(stream["audioTrack"], 0);
    assert_eq!(stream["subtitleTrack"], 0);
    let id = stream["streamId"].as_str().unwrap();
    let resources = &f.host.media;
    assert!(resources.read("device", "file/silent", 0, 10).is_none());
    assert!(
        resources
            .read("device", &format!("stream/{id}/2"), 0, 10)
            .is_none()
    );
    assert!(
        resources
            .read("different", &format!("stream/{id}/0"), 0, 10)
            .is_none()
    );
    for i in 0..=1 {
        let (length, bytes) = resources
            .read("device", &format!("stream/{id}/{i}"), 0, 262144)
            .unwrap();
        assert_eq!(length as usize, bytes.len());
        assert_eq!(bytes.len() % 188, 0);
        let path = f.root.path().join(format!("part-{i}.ts"));
        std::fs::write(&path, bytes)?;
        let result = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_name,start_time,width,height",
                "-of",
                "json",
                "-i",
            ])
            .arg(path)
            .output()?;
        let probe: Value = serde_json::from_slice(&result.stdout)?;
        let video = &probe["streams"][0];
        assert_eq!(video["codec_name"], "h264");
        assert_eq!(video["width"], 320);
        assert_eq!(video["height"], 180);
        assert_eq!(probe["streams"][1]["codec_name"], "aac");
        let timestamp = video["start_time"].as_str().unwrap().parse::<f64>()?;
        assert!(
            (timestamp - (10. + 4. * i as f64)).abs() < 0.05,
            "Unexpected start time {timestamp}"
        );
    }
    let (_, bytes) = resources
        .read("device", &format!("subtitle/{id}/0"), 0, 262144)
        .unwrap();
    assert!(String::from_utf8(bytes)?.contains("Night Signal"));
    Ok(())
}

#[test]
fn settings_changes_are_checked_before_takeover() -> Result<()> {
    let f = Fixture::new()?;
    assert!(f.host.current_phones()?.is_empty());
    assert_eq!(host_key(&f.host.db)?, f.host.key);
    f.host.db.set_setting("phoneRemoteCanStart", "off")?;
    assert!(f.host.current_phones().is_err());
    f.host.db.set_setting("phoneRemoteCanStart", "on")?;
    f.host
        .db
        .set_setting("server", "https://rooms.example.com/other")?;
    assert!(f.host.current_phones().is_err());
    f.host.db.set_setting("server", &f.host.server)?;
    assert!(f.host.current_phones().is_ok());
    f.host.db.set_setting("phoneRemote", "off")?;
    assert!(f.host.current_phones().is_err());
    assert!(host_key(&f.host.db).is_err());
    Ok(())
}

#[test]
fn versions_and_placeholder_cards_follow_the_catalog() -> Result<()> {
    let f = Fixture::new()?;
    f.save("copyA", Some(1), "1080p")?;
    f.save("copyB", Some(1), "720p")?;
    f.host.db.save(&MediaItem {
        id: "future".into(),
        path: "virtual:future".into(),
        title: "Local Movie".into(),
        kind: "Show".into(),
        series: Some("Night Signal".into()),
        season: Some(1),
        episode: Some(2),
        is_virtual: true,
        available: false,
        air_date: Some("2100-01-01".into()),
        ..Default::default()
    })?;
    let releases = f.ask(json!({"type":"versions","id":"copyA","season":1}));
    let options = releases["versions"].as_array().unwrap();
    assert_eq!(options.len(), 2);
    let hd = options
        .iter()
        .find(|x| x.as_str().unwrap().contains("720p"))
        .unwrap();
    let result = f.ask(json!({"type":"choose-version","id":"copyA","version":hd}));
    assert_eq!(result["type"], "done");
    assert_eq!(
        f.ask(json!({"type":"choose-version","id":"copyA","version":"removed"}))["code"],
        "gone"
    );
    let list = f.ask(json!({"type":"browse","parentId":"copyA","season":1}));
    assert_eq!(list["total"], 1);
    assert_eq!(list["entries"][0]["id"], "copyB");
    let full = f.ask(json!({"type":"browse","parentId":"copyA","season":1,"missing":true}));
    assert_eq!(full["total"], 2);
    assert_eq!(full["entries"][1]["placeholder"], true);
    assert_eq!(full["entries"][1]["playable"], false);
    assert_eq!(f.ask(json!({"type":"watch","id":"future"}))["code"], "gone");
    Ok(())
}

#[test]
fn pages_stay_bounded_with_long_unicode_summaries() -> Result<()> {
    let f = Fixture::new()?;
    for n in 0..41 {
        let id = format!("title-{n:02}");
        f.host.db.save(&MediaItem {
            id: id.clone(),
            title: format!("Title {n:02} {}", "夜".repeat(90)),
            overview: Some("🌕".repeat(700)),
            path: f
                .root
                .path()
                .join(format!("{id}.mkv"))
                .to_string_lossy()
                .to_string(),
            ..Default::default()
        })?;
    }
    let first = f.ask(json!({"type":"browse","page":0}));
    assert!(first.to_string().len() < 60000);
    assert_eq!(first["entries"].as_array().unwrap().len(), 40);
    let last = f.ask(json!({"type":"browse","page":80}));
    assert_eq!(last["entries"].as_array().unwrap().len(), 1);
    assert_eq!(last["page"], 1);
    assert_eq!(last["total"], 41);
    assert_eq!(
        f.ask(json!({"type":"browse","query":"TITLE 34"}))["total"],
        1
    );
    assert_eq!(
        f.ask(json!({"type":"browse","query":"a".repeat(101)}))["code"],
        "browse"
    );
    Ok(())
}
