//! No sockets or discovery. All input here is synthetic or from the public
//! protocol's test vectors, and every database is created in a tempdir.
use super::{protocol::*, *};

mod direct;
mod languages;
mod probes;
mod subtitles;
mod viewing;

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
    fn ffmpeg(&self, args: &[&str]) -> Result<Vec<u8>> {
        let output = crate::media_tools::command("ffmpeg")
            .current_dir(self.root.path())
            .args(["-nostdin", "-v", "error"])
            .args(args)
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(output.stdout)
    }
    fn video(&self, args: &[&str]) -> Result<u64> {
        self.ffmpeg(args)?;
        let name = *args.last().unwrap();
        let path = self.root.path().join(name);
        self.host.db.save(&MediaItem {
            id: name.into(),
            path: path.to_string_lossy().into_owned(),
            title: "Local Movie".into(),
            ..Default::default()
        })?;
        Ok(path.metadata()?.len())
    }
    fn watch(&self, client: &str, msg: Value) -> Value {
        let session = (client == "tv").then_some("first");
        let stream = catalog::request_for(&self.host, client, &msg, session).unwrap();
        assert_eq!(stream["kind"], "hls", "{client}: {stream}");
        stream
    }
    fn save_film_copies(&self) -> Result<()> {
        for id in ["HD", "UHD"] {
            self.host.db.save(&MediaItem {
                id: id.into(),
                path: format!("Film - {id}.mkv"),
                title: "Film".into(),
                kind: "Movie".into(),
                available: true,
                provider_ids: std::collections::HashMap::from([("tmdb".into(), "123".into())]),
                ..Default::default()
            })?;
        }
        Ok(())
    }
    fn continuing(&self) -> Option<Value> {
        self.ask(json!({"type":"browse","home":true}))["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["homeSection"] == "continue")
            .cloned()
    }

    fn ask(&self, msg: Value) -> Value {
        catalog::request(&self.host, "device", &msg).unwrap_or_default()
    }
}

#[test]
fn phone_browse_music_can_start_on_pc_without_writing_video_progress() -> Result<()> {
    let mut f = Fixture::new()?;
    f.save("song", Some(1), "")?;
    let mut song = f.host.db.all()?.remove(0);
    song.kind = "Music".into();
    f.host.db.save(&song)?;
    let album = f.ask(json!({"type":"browse","category":6}));
    assert_eq!(album["entries"][0]["id"], "song");
    let tracks = f.ask(json!({"type":"browse","parentId":"song","category":6,"season":1}));
    assert_eq!(tracks["entries"][0]["playable"], true);
    let play = json!({"type":"play","id":"song","positionMs":19000});
    assert_eq!(f.ask(play.clone())["type"], "done");
    assert!(matches!(f.events.try_recv(), Ok(PhoneEvent::Play {
        id, position_ms: Some(0), queue: None
    }) if id == "song"));
    f.host.db.set_queues(&[SavedQueue {
        id: "q".into(),
        name: "Album".into(),
        media_ids: vec!["unavailable".into(), "song".into()],
    }])?;
    let queued = json!({"type":"play","id":"song","queue":"q","queueIndex":1,"positionMs":32000});
    assert_eq!(f.ask(queued.clone())["type"], "done");
    assert!(matches!(f.events.try_recv(), Ok(PhoneEvent::Play {
        id, position_ms: Some(0), queue: Some((queue_id, 1))
    }) if id == "song" && queue_id == "q"));
    f.ask(json!({"type":"progress","id":"song","positionMs":15000,"durationMs":120000}));
    assert_eq!(
        f.ask(json!({"type":"mark-watched","id":"song","level":"movie","watched":true}))["code"],
        "gone"
    );
    assert!(f.host.db.setting("position:song")?.is_none());
    assert!(f.host.db.setting("watched:song")?.is_none());
    f.host.state.send_replace(json!({"room":{"name":"Room"}}));
    assert_eq!(f.ask(queued)["code"], "in-room");
    f.host.state.send_replace(json!({"media":false}));
    f.host.can_start = false;
    assert_eq!(f.ask(play)["code"], "not-allowed");
    assert!(f.events.try_recv().is_err());
    Ok(())
}

#[test]
fn phone_browse_missing_requires_a_playable_show_or_a_wanted_title() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.host.db;
    f.save("offline", Some(1), "")?;
    let mut episode = db.all()?.remove(0);
    episode.available = false;
    db.save(&episode)?;
    let key = episode.show_key();
    db.save(&MediaItem {
        id: "future".into(),
        path: "virtual:future".into(),
        episode: Some(2),
        is_virtual: true,
        ..episode.clone()
    })?;
    let missing = || f.ask(json!({"type":"browse","missing":true,"category":2}));
    assert_eq!(missing()["total"], 0);
    assert_eq!(
        f.ask(json!({"type":"browse","missing":true,"parentId":"future"}))["type"],
        "error"
    );
    db.set_setting(&format!("wanted:{key}"), &json!({"id":key,"type":"tv","title":"Night Signal","kind":"Show","provider":"tmdb","providerId":42}).to_string())?;
    let page = missing();
    assert_eq!(page["total"], 1);
    assert_eq!(page["entries"][0]["id"], "future");
    assert_eq!(page["entries"][0]["placeholder"], true);
    assert_eq!(page["entries"][0]["playable"], false);
    assert_eq!(f.ask(json!({"type":"browse"}))["total"], 0);
    db.save(&MediaItem {
        id: "wanted-film".into(),
        path: "virtual:wanted-film".into(),
        title: "Film".into(),
        kind: "Movie".into(),
        is_virtual: true,
        available: false,
        ..Default::default()
    })?;
    let movies = || f.ask(json!({"type":"browse","missing":true,"category":1}));
    assert_eq!(movies()["total"], 0);
    db.set_setting("wanted:wanted-film", r#"{"id":"wanted-film","type":"movie","kind":"Movie","title":"Film","provider":"tmdb","providerId":42}"#)?;
    assert_eq!(movies()["entries"][0]["id"], "wanted-film");
    Ok(())
}

#[test]
fn a_delayed_desktop_save_cannot_undo_a_later_phone_hide() -> Result<()> {
    for action in [
        "pause",
        "exit",
        "busy pause",
        "busy exit",
        "busy retry",
        "newer sample",
    ] {
        let f = Fixture::new()?;
        f.save("film", None, "")?;
        let db = &f.host.db;
        db.save_progress("film", 31_000, 120_000, false)?;
        let item = db.all()?.remove(0);
        let mut desktop = store::PlaybackProgress::begin(db, Some(&item));
        let mut job = None;
        desktop.playing(db, &item, 31_000, 120_000, |save| job = Some(save))?;
        if action.starts_with("busy") {
            let writer = db.connect()?;
            writer.execute_batch("BEGIN IMMEDIATE")?;
            job.take().unwrap()();
            writer.execute_batch("ROLLBACK")?;
        }
        let position = if action == "newer sample" {
            // The decoder can advance again while the first job is still pending.
            desktop.playing(db, &item, 31_250, 120_000, |_| panic!("second worker"))?;
            31_250
        } else {
            31_000
        };
        let paused = !action.ends_with("exit");
        if paused && action != "busy retry" {
            assert!(desktop.report(position, true));
        }
        let sampled_by = chrono::Utc::now().timestamp_millis();
        assert_eq!(f.continuing().unwrap()["id"], "film");
        assert_eq!(
            f.ask(json!({"type":"hide-continue","id":"film"}))["type"],
            "done"
        );
        assert!(f.continuing().is_none());
        // Make a commit-time timestamp distinguishable from the sample.
        std::thread::sleep(Duration::from_millis(20));
        if let Some(save) = job {
            save();
        }
        if action == "busy retry" {
            desktop.playing(db, &item, position, 120_000, |save| save())?;
        }
        for _ in 0..2 {
            desktop.save(db, &item, position, 120_000, paused, false)?;
            let saved = db.all()?.remove(0);
            assert_eq!(saved.position_ms, position, "{action}");
            assert!(
                f.continuing().is_none(),
                "{action}: title returned, played {} ms after removal",
                saved.last_played - saved.hidden_at
            );
            assert!(saved.last_played <= sampled_by, "{action}");
        }
        // Genuine playback after removal should bring it back, even when
        // the new decoder starts at exactly the same position.
        let current = db.all()?.remove(0);
        let mut replay = store::PlaybackProgress::begin(db, Some(&current));
        replay.playing(db, &current, position, 120_000, |save| save())?;
        assert_eq!(f.continuing().unwrap()["id"], "film");
    }
    Ok(())
}

#[test]
fn phone_hidden_resume_does_not_return_a_finished_film_to_unwatched() -> Result<()> {
    let f = Fixture::new()?;
    f.save_film_copies()?;
    let db = &f.host.db;
    db.mark_watched("HD", true)?;
    db.set_setting("position:UHD", "42000")?;
    db.set_setting("played:UHD", "7")?;
    assert_eq!(f.continuing().unwrap()["id"], "UHD");
    db.set_setting("continue-hidden:UHD", "8")?;
    assert!(f.continuing().is_none());
    let unwatched = || f.ask(json!({"type":"browse","unwatched":true}))["total"].clone();
    assert_eq!(unwatched(), 0);
    db.mark_watched("HD", false)?;
    assert_eq!(unwatched(), 1);
    Ok(())
}

#[test]
fn phone_home_follows_the_next_episode_instead_of_an_older_rewatch() -> Result<()> {
    use crate::browse::catalog::Catalog;
    let f = Fixture::new()?;
    f.save("first", Some(1), "")?;
    f.save("second", Some(2), "")?;
    let db = &f.host.db;
    let mut second = db.all()?.into_iter().find(|m| m.id == "second").unwrap();
    second.available = false;
    db.save(&second)?;
    let unseen = f.ask(json!({"type":"browse","unwatched":true}));
    assert_eq!(unseen["entries"][0]["episodes"], 1);
    second.available = true;
    db.save(&second)?;
    db.mark_watched("first", true)?;
    db.set_setting("rewatch:first", "34000")?;
    db.set_setting("played:first", "30")?;
    let desktop = Catalog::new(db.all()?);
    assert_eq!(desktop.items[desktop.titles[0].next.unwrap()].id, "second");
    let entry = f.continuing().unwrap();
    assert_eq!(entry["id"], "second");
    assert_eq!(entry["positionMs"], 0);
    assert_eq!(entry["level"], "episode");
    assert_eq!(entry["title"], "Night Signal · Episode 2 · Title 2");
    assert_eq!(entry["caption"], "Night Signal · S01 E02");
    assert_eq!(entry["season"], 1);
    assert_eq!(entry["episode"], 2);
    assert_eq!(entry["episodes"], 0);
    assert_eq!(entry["playable"], true);
    db.mark_watched("second", true)?;
    db.set_setting("played:second", "40")?;
    assert!(Catalog::new(db.all()?).titles[0].next.is_none());
    assert!(f.continuing().is_none());
    // Disconnecting the disk containing the newer viewing must not revive E1.
    second.available = false;
    db.save(&second)?;
    assert!(f.continuing().is_none());
    second.available = true;
    db.save(&second)?;
    db.set_setting("played:first", "50")?;
    let replay = f.continuing().unwrap();
    assert_eq!(replay["id"], "first");
    assert_eq!(replay["positionMs"], 34_000);
    assert_eq!(replay["watched"], false);
    db.set_setting("rewatch:first", "0")?;
    assert_eq!(f.continuing().unwrap()["id"], "second");
    Ok(())
}

#[test]
fn phone_home_and_player_follow_the_selected_episode_release() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.host.db;
    for n in 1..=2 {
        for release in ["BW", "Color"] {
            let id = format!("{release}-{n}");
            let dir = f.root.path().join(format!("S01 {release}"));
            std::fs::create_dir_all(&dir)?;
            let path = dir.join(format!("Example.S01E{n:02}.mkv"));
            std::fs::write(&path, [1, 2, 3])?;
            let item = MediaItem {
                id: id.clone(),
                path: path.to_string_lossy().into_owned(),
                kind: "Show".into(),
                title: "Example".into(),
                series: Some("Example".into()),
                season: Some(1),
                episode: Some(n),
                episode_title: Some(id.clone()),
                episode_overview: Some(format!("About {id}")),
                series_poster: Some("show.jpg".into()),
                episode_poster: Some(format!("{id}.jpg")),
                ..Default::default()
            };
            db.save(&item)?;
            // One watched copy also covers the preferred cut of this episode.
            if release == "Color" {
                db.mark_watched(&id, true)?;
            }
            db.set_setting(&format!("version:{}", item.title_key()), "BW")?;
        }
    }
    db.set_setting("rewatch:Color-1", "42000")?;
    db.set_setting("played:Color-1", "80")?;
    let season = f.ask(json!({"type":"browse","parentId":"BW-1","season":1}));
    assert_eq!(season["entries"][0]["id"], "BW-1");
    assert_eq!(season["entries"][0]["watched"], true);
    let entry = f.continuing().unwrap();
    assert_eq!(entry["id"], "Color-1");
    assert_eq!(entry["level"], "episode");
    assert_eq!(entry["title"], "Example · Episode 1 · Color-1");
    assert_eq!(entry["overview"], "About Color-1");
    assert_eq!(
        entry["artwork"],
        f.host.media.artwork(Some("Color-1.jpg")).unwrap()
    );
    assert_eq!(entry["positionMs"], 42_000);
    let list = f.ask(json!({"type":"browse","episodesOf":"Color-1"}));
    assert_eq!(list["entries"][0]["id"], "Color-1");
    assert_eq!(list["entries"][1]["id"], "Color-2");
    let stream = f.ask(json!({"type":"watch","id":"Color-1","quality":"original"}));
    assert_eq!(stream["next"]["id"], "Color-2");
    let stream = f.ask(json!({"type":"watch","id":"Color-2","quality":"original"}));
    assert_eq!(stream["previous"]["id"], "Color-1");
    assert_eq!(stream["first"]["id"], "Color-1");
    std::fs::remove_file(f.root.path().join("S01 Color/Example.S01E02.mkv"))?;
    let fallback = f.ask(json!({"type":"watch","id":"Color-1","network":"home"}));
    assert_eq!(fallback["next"]["id"], "BW-2");
    Ok(())
}

#[test]
fn phone_next_follows_a_chosen_release_when_its_other_copy_goes_offline() -> Result<()> {
    let f = Fixture::new()?;
    for n in 1..=2 {
        for release in ["BW", "Color"] {
            f.save(&format!("s01e{n}-{release}"), Some(n), release)?;
        }
    }
    let db = &f.host.db;
    let mut bw = db.all()?.into_iter().find(|m| m.id == "s01e1-BW").unwrap();
    db.set_setting(&format!("version:{}", bw.title_key()), "BW")?;
    let watch = || f.ask(json!({"type":"watch","id":"s01e1-Color","network":"home"}));
    assert_eq!(watch()["next"]["id"], "s01e2-Color");
    bw.available = false;
    db.save(&bw)?;
    assert_eq!(watch()["next"]["id"], "s01e2-Color");
    Ok(())
}

#[test]
fn watch_history_survives_clearing_a_different_film_copy() -> Result<()> {
    use crate::browse::catalog::{Catalog, Level};
    let f = Fixture::new()?;
    let db = &f.host.db;
    f.save_film_copies()?;
    db.save_progress("UHD", 61_000, 240_000, false)?;
    let played = db.setting("played:UHD")?;
    for phone in [true, false] {
        db.mark_watched("HD", true)?;
        db.set_setting("rewatch:HD", "29000")?;
        if phone {
            let reply =
                f.ask(json!({"type":"mark-watched","id":"HD","level":"movie","watched":false}));
            assert_eq!(reply["type"], "done");
        } else {
            let catalog = Catalog::new(db.all()?);
            let ids = catalog.marked(catalog.by_id["HD"], Level::File, false);
            db.mark_many_watched(ids.iter().map(|&i| catalog.items[i].id.as_str()), false)?;
        }
        assert_eq!(db.setting("position:UHD")?.as_deref(), Some("61000"));
        assert_eq!(db.setting("played:UHD")?, played);
        assert_eq!(db.setting("rewatch:HD")?, None);
        assert!(db.all()?.iter().all(|m| !m.watched));
        let next = f.continuing().unwrap();
        assert_eq!(next["id"], "UHD");
        assert_eq!(next["positionMs"], 61_000);
    }
    Ok(())
}

#[test]
fn watch_history_distinguishes_card_marks_from_details_and_start_over() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    let db = &f.host.db;
    db.save_progress("film", 61_000, 240_000, false)?;
    for watched in [true, false] {
        let reply =
            f.ask(json!({"type":"mark-watched","id":"film","level":"movie","watched":watched}));
        assert_eq!(reply["type"], "done");
        assert_eq!(db.setting("position:film")?.as_deref(), Some("61000"));
        let film = db.all()?.remove(0);
        assert_eq!(film.watched, watched);
        assert_eq!(film.position_ms, if watched { 0 } else { 61_000 });
    }
    db.mark_selected_watched(["film"], [])?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("0"));
    db.mark_watched("film", false)?;
    db.save_progress("film", 61_000, 240_000, false)?;
    db.restart_video("film")?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("0"));
    // Starting over on a watched video clears just the rewatch place.
    db.save_progress("film", 61_000, 240_000, false)?;
    db.mark_watched("film", true)?;
    db.set_setting("rewatch:film", "30000")?;
    db.restart_video("film")?;
    assert_eq!(db.setting("rewatch:film")?, None);
    assert_eq!(db.setting("position:film")?.as_deref(), Some("61000"));
    assert!(db.all()?.remove(0).watched);
    Ok(())
}

#[test]
fn watch_history_bulk_selection_resets_direct_files_only() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.host.db;
    f.save("film", None, "")?;
    f.save("episode", Some(1), "")?;
    f.save("grouped", Some(2), "")?;
    for id in ["film", "episode", "grouped"] {
        db.save_progress(id, 61_000, 240_000, false)?;
        db.set_setting(&format!("rewatch:{id}"), "32000")?;
    }
    db.mark_selected_watched(["film", "episode"], ["grouped"])?;
    for item in db.all()? {
        assert!(item.watched && item.position_ms == 0);
        assert_eq!(db.setting(&format!("rewatch:{}", item.id))?, None);
    }
    db.mark_many_watched(["film", "episode", "grouped"], false)?;
    for item in Library::open(f.root.path())?.all()? {
        assert!(!item.watched);
        assert_eq!(
            item.position_ms,
            if item.id == "grouped" { 61_000 } else { 0 }
        );
    }
    Ok(())
}

#[test]
fn watch_history_of_disconnected_episodes_counts_without_listing_them() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.host.db;
    f.save("BW", Some(1), "BW")?;
    f.save("Color", Some(1), "Color")?;
    let mut offline = db.all()?.into_iter().find(|m| m.id == "Color").unwrap();
    offline.available = false;
    offline.episode_title = Some("Invisible cut".into());
    db.save(&offline)?;
    db.mark_watched("Color", true)?;
    let series = || f.ask(json!({"type":"browse","category":2}));
    let seasons = || f.ask(json!({"type":"browse","parentId":"BW"}));
    let episodes = || f.ask(json!({"type":"browse","parentId":"BW","season":1}));
    for page in [episodes(), seasons(), series()] {
        assert_eq!(page["total"], 1);
        assert_eq!(page["entries"][0]["id"], "BW");
        assert_eq!(page["entries"][0]["watched"], true);
        for hidden in ["Color", "Invisible cut", ".mkv"] {
            assert!(!page.to_string().contains(hidden));
        }
    }
    assert_eq!(
        f.ask(json!({"type":"browse","query":"Invisible cut"}))["total"],
        0
    );
    assert_eq!(
        f.ask(json!({"type":"browse","parentId":"Color"}))["type"],
        "error"
    );
    // A distinct episode still counts towards the season even while absent.
    offline.id = "away".into();
    offline.path = "unmounted/episode2.mkv".into();
    offline.episode = Some(2);
    db.save(&offline)?;
    assert_eq!(episodes()["total"], 1);
    assert_eq!(episodes()["entries"][0]["watched"], true);
    assert_eq!(seasons()["entries"][0]["watched"], false);
    assert_eq!(series()["entries"][0]["watched"], false);
    assert_eq!(series()["entries"][0]["episodes"], 1);
    db.mark_watched("away", true)?;
    assert_eq!(seasons()["entries"][0]["watched"], true);
    assert_eq!(series()["entries"][0]["watched"], true);
    Ok(())
}

#[test]
fn watch_history_of_a_disconnected_film_yields_to_the_visible_copys_place() -> Result<()> {
    let f = Fixture::new()?;
    f.save_film_copies()?;
    let db = &f.host.db;
    let mut hd = db.all()?.into_iter().find(|m| m.id == "HD").unwrap();
    hd.available = false;
    db.save(&hd)?;
    db.mark_watched("HD", true)?;
    for position in [0, 9_999, 10_000, 61_000] {
        db.set_setting("position:UHD", &position.to_string())?;
        let page = f.ask(json!({"type":"browse","category":1}));
        assert_eq!(page["total"], 1);
        let entry = &page["entries"][0];
        assert_eq!(entry["id"], "UHD");
        assert_eq!(entry["positionMs"], position);
        assert_eq!(entry["watched"], position < 10_000);
        assert!(!entry["caption"].as_str().unwrap().contains("version"));
    }
    Ok(())
}

#[test]
fn phone_unwatch_clears_combined_files_covering_the_episode() -> Result<()> {
    let f = Fixture::new()?;
    f.save("second", Some(2), "")?;
    f.save("third", Some(3), "")?;
    let db = &f.host.db;
    db.save(&MediaItem {
        id: "combined".into(),
        path: "Night Signal S01E01-E02.mkv".into(),
        title: "Local Movie".into(),
        kind: "Show".into(),
        series: Some("Night Signal".into()),
        season: Some(1),
        episode: Some(1),
        episode_end: Some(2),
        ..Default::default()
    })?;
    db.mark_many_watched(["combined", "third"], true)?;
    db.set_setting("rewatch:combined", "24000")?;
    db.set_setting("position:second", "61000")?;
    let reply =
        f.ask(json!({"type":"mark-watched","id":"second","level":"episode","watched":false}));
    assert_eq!(reply["type"], "done");
    assert_eq!(db.setting("watched:combined")?.as_deref(), Some("false"));
    assert_eq!(db.setting("rewatch:combined")?, None);
    assert_eq!(db.setting("position:second")?.as_deref(), Some("61000"));
    assert_eq!(db.setting("watched:third")?.as_deref(), Some("true"));
    Ok(())
}

#[test]
fn phone_home_uses_the_played_film_copy_even_with_a_different_copy_pinned() -> Result<()> {
    let f = Fixture::new()?;
    let db = &f.host.db;
    f.save_film_copies()?;
    db.set_setting(&format!("version:{}", db.all()?[0].title_key()), "HD")?;
    db.set_setting("position:UHD", "45000")?;
    let mut uhd = db.all()?.into_iter().find(|m| m.id == "UHD").unwrap();
    uhd.available = false;
    db.save(&uhd)?;
    assert!(f.continuing().is_none());
    uhd.available = true;
    db.save(&uhd)?;
    assert_eq!(f.continuing().unwrap()["id"], "UHD");
    db.mark_watched("UHD", true)?;
    db.set_setting("rewatch:UHD", "42000")?;
    db.set_setting("played:UHD", "30")?;
    let entry = f.continuing().unwrap();
    assert_eq!(entry["id"], "UHD");
    assert_eq!(entry["level"], "movie");
    assert_eq!(entry["positionMs"], 42_000);
    assert_eq!(entry["watched"], false);
    assert_eq!(f.ask(json!({"type":"browse"}))["entries"][0]["id"], "HD");
    db.set_setting("rewatch:UHD", "0")?;
    assert!(f.continuing().is_none());
    Ok(())
}

#[test]
fn phone_progress_changes_the_main_film_copy_just_like_a_fresh_snapshot() -> Result<()> {
    use crate::browse::catalog::Catalog;
    let f = Fixture::new()?;
    f.save_film_copies()?;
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
            position_ms: Some(13000),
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
fn takeover_uses_zero_even_when_the_first_desktop_save_was_busy() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    let db = &f.host.db;
    db.save_progress("film", 31_000, 120_000, false)?;
    let item = db.all()?.remove(0);
    let mut desktop = store::PlaybackProgress::begin(db, Some(&item));
    let writer = db.connect()?;
    writer.execute_batch("BEGIN IMMEDIATE")?;
    desktop.playing(db, &item, 0, 120_000, |save| save())?;
    writer.execute_batch("ROLLBACK")?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("31000"));

    // The stream reply goes out before the shell receives TakeOver and
    // flushes the desktop position. Only a valid live position takes priority.
    for (position, expected) in [(None, 31_000), (Some(-1), 31_000), (Some(0), 0)] {
        let mut state = json!({"media":true,"mediaId":"film","playing":true});
        if let Some(ms) = position {
            state["positionMs"] = json!(ms);
        }
        f.host.state.send_replace(state);
        let stream =
            f.ask(json!({"type":"watch","id":"film","takeOver":true,"quality":"original"}));
        assert_eq!(stream["positionMs"], expected, "{position:?}");
        assert!(matches!(
            f.events.try_recv(),
            Ok(PhoneEvent::TakeOver { id }) if id == "film"
        ));
    }
    desktop.save(db, &item, 0, 120_000, false, false)?;
    assert_eq!(db.all()?[0].position_ms, 0);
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
fn watch_history_phone_undo_keeps_the_desktop_pause_and_its_next_sample() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    let db = &f.host.db;
    let item = db.all()?.remove(0);
    let mut desktop = store::PlaybackProgress::default();
    let mark = |watched: bool| {
        assert_eq!(
            f.ask(json!({"type":"mark-watched","id":"film","level":"movie","watched":watched}))["type"],
            "done"
        );
    };
    assert!(desktop.report(21_000, true));
    desktop.save(db, &item, 21_000, 120_000, true, false)?;
    mark(true);
    desktop.save(db, &item, 21_000, 120_000, true, false)?;
    mark(false);
    desktop.save(db, &item, 21_000, 120_000, true, false)?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("21000"));
    // Resume and pause before another throttled save has updated the checkpoint.
    desktop.report(35_000, false);
    assert!(desktop.report(36_000, true));
    desktop.save(db, &item, 36_000, 120_000, true, false)?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("36000"));
    mark(true);
    desktop.save(db, &item, 36_000, 120_000, true, false)?;
    mark(false);
    f.ask(json!({"type":"progress","id":"film","positionMs":71000,"durationMs":120000}));
    desktop.save(db, &item, 36_000, 120_000, true, false)?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("71000"));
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
    db.mark_selected_watched(["film"], [])?;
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
    db.mark_selected_watched(["film"], [])?;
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
fn phone_progress_before_a_queued_desktop_write_survives_the_next_pause() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    let db = &f.host.db;
    db.save_progress("film", 31_000, 120_000, false)?;
    let item = db.all()?.remove(0);
    f.host
        .state
        .send_replace(json!({"media":true,"mediaId":"film","playing":false}));

    // Resume and pause between phone broadcasts. The last published state
    // still allows the phone to save before the worker starts its transaction.
    let mut desktop = store::PlaybackProgress::default();
    let mut job = None;
    desktop.playing(db, &item, 31_100, 120_000, |save| job = Some(save))?;
    f.ask(json!({"type":"progress","id":"film","positionMs":67000,"durationMs":120000}));
    let phone = db.all()?.remove(0);
    assert_eq!(phone.position_ms, 67_000);
    job.unwrap()();
    assert_eq!(db.all()?.remove(0), phone);
    assert!(desktop.report(31_150, true));
    desktop.save(db, &item, 31_150, 120_000, true, false)?;
    assert_eq!(db.all()?.remove(0), phone);

    // A still-playing desktop with an outdated catalog can save again on
    // the next sample, without clobbering another intervening phone update.
    let mut resumed = store::PlaybackProgress::default();
    resumed.playing(db, &item, 68_000, 120_000, |save| save())?;
    assert_eq!(db.all()?.remove(0), phone);
    resumed.playing(db, &item, 68_500, 120_000, |save| save())?;
    assert_eq!(db.all()?.remove(0).position_ms, 68_500);
    Ok(())
}

#[test]
fn a_busy_desktop_retry_keeps_its_comparison_through_pause_and_close() -> Result<()> {
    for (retry, paused, newer_phone, final_ms, expected) in [
        (false, true, false, 67_250, 31_000),
        (true, true, false, 68_625, 68_625),
        (true, true, false, 68_750, 68_750),
        (true, true, true, 68_625, 42_000),
        (true, true, true, 68_750, 42_000),
        (true, false, false, 68_750, 68_750),
        (true, false, true, 68_750, 42_000),
    ] {
        let f = Fixture::new()?;
        f.save("film", None, "")?;
        let db = &f.host.db;
        db.save_progress("film", 67_000, 120_000, false)?;
        let item = db.all()?.remove(0);
        let mut desktop = store::PlaybackProgress::begin(db, Some(&item));
        let phone = |ms: i64| {
            f.ask(json!({"type":"progress","id":"film","positionMs":ms,
                "durationMs":120000,"final":true}));
        };
        f.host
            .state
            .send_replace(json!({"media":true,"mediaId":"film","playing":false}));
        phone(31_000);
        // The first sample on resume discovers the phone's newer checkpoint.
        desktop.playing(db, &item, 67_125, 120_000, |save| save())?;
        assert_eq!(db.all()?[0].position_ms, 31_000);
        if retry {
            let writer = db.connect()?;
            writer.execute_batch("BEGIN IMMEDIATE")?;
            for ms in [67_625, 68_125, 68_625] {
                desktop.playing(db, &item, ms, 120_000, |save| save())?;
            }
            writer.execute_batch("ROLLBACK")?;
        }
        if newer_phone {
            phone(42_000);
            assert_eq!(db.all()?[0].position_ms, 42_000);
        }
        if paused {
            assert!(desktop.report(final_ms, true));
        }
        for _ in 0..2 {
            desktop.save(db, &item, final_ms, 120_000, paused, false)?;
            assert_eq!(
                db.all()?[0].position_ms,
                expected,
                "retry={retry} paused={paused} newer_phone={newer_phone} final_ms={final_ms}"
            );
        }
    }
    Ok(())
}

#[test]
fn unpaused_exit_cannot_replay_a_superseded_sample() -> Result<()> {
    for action in ["exit", "continue", "seek", "end"] {
        let f = Fixture::new()?;
        f.save("film", None, "")?;
        let db = &f.host.db;
        db.save_progress("film", 31_000, 120_000, false)?;
        let item = db.all()?.remove(0);
        f.host
            .state
            .send_replace(json!({"media":true,"mediaId":"film","playing":false}));
        let mut desktop = store::PlaybackProgress::default();
        let mut job = None;
        desktop.playing(db, &item, 31_100, 120_000, |save| job = Some(save))?;
        f.ask(json!({"type":"progress","id":"film","positionMs":67000,"durationMs":120000}));
        job.unwrap()();
        assert_eq!(db.all()?.remove(0).position_ms, 67_000);
        // Stop, navigation or shutdown can flush the same sample again.
        if action == "exit" {
            for _ in 0..2 {
                desktop.save(db, &item, 31_100, 120_000, false, false)?;
                assert_eq!(db.all()?.remove(0).position_ms, 67_000);
            }
            desktop.playing(db, &item, 31_100, 120_000, |_| panic!("replayed"))?;
        } else if action == "continue" {
            desktop.save(db, &item, 31_500, 120_000, false, false)?;
            assert_eq!(db.all()?.remove(0).position_ms, 31_500);
        } else if action == "seek" {
            desktop.seek();
            desktop.save(db, &item, 31_100, 120_000, true, false)?;
            assert_eq!(db.all()?.remove(0).position_ms, 31_100);
        } else {
            desktop.save(db, &item, 31_100, 120_000, false, true)?;
            assert!(db.all()?.remove(0).watched);
        }
    }
    Ok(())
}

#[test]
fn phone_reopen_uses_the_outgoing_save_unless_a_position_was_requested() -> Result<()> {
    for queued in [true, false] {
        for busy in [true, false] {
            for requested in [None, Some(0), Some(48_000)] {
                let f = Fixture::new()?;
                f.save("film", None, "")?;
                let db = &f.host.db;
                db.save_progress("film", 31_000, 120_000, false)?;
                db.set_queues(&[SavedQueue {
                    id: "q".into(),
                    name: "Queue".into(),
                    media_ids: vec!["film".into()],
                }])?;
                let play = |position: Option<i64>| -> Result<Option<i64>> {
                    let mut message = json!({"type":"play","id":"film"});
                    if queued {
                        message["queue"] = json!("q");
                        message["queueIndex"] = json!(0);
                    }
                    if let Some(ms) = position {
                        message["positionMs"] = json!(ms);
                    }
                    assert_eq!(f.ask(message)["type"], "done");
                    let PhoneEvent::Play {
                        id,
                        position_ms,
                        queue,
                    } = f.events.try_recv()?
                    else {
                        panic!("expected a play request")
                    };
                    assert_eq!(id, "film");
                    assert_eq!(queue, queued.then(|| ("q".into(), 0)));
                    Ok(position_ms)
                };
                let first = play(Some(85_000))?.unwrap();
                let mut item = db.all()?.remove(0);
                let mut desktop = store::PlaybackProgress::begin(db, Some(&item));
                let mut job = None;
                desktop.playing(db, &item, first, 120_000, |save| job = Some(save))?;
                if busy {
                    let writer = db.connect()?;
                    writer.execute_batch("BEGIN IMMEDIATE")?;
                    job.take().unwrap()();
                    writer.execute_batch("ROLLBACK")?;
                }
                // The request arrives while the host still sees the old position.
                assert_eq!(db.all()?.remove(0).position_ms, 31_000);
                let start = play(requested)?;
                if let Some(save) = job {
                    save();
                }
                desktop.save(db, &item, first, 120_000, false, false)?;
                let mut next = store::PlaybackProgress::begin(db, Some(&item));
                next.confirmed().unwrap().apply(&mut item);
                assert_eq!(item.position_ms, first);
                let resume = start.unwrap_or(item.position_ms);
                next.playing(db, &item, resume, 120_000, |save| save())?;
                assert_eq!(
                    db.all()?.remove(0).position_ms,
                    requested.unwrap_or(first),
                    "queued={queued} busy={busy} requested={requested:?}"
                );
                assert_eq!(start, requested);
            }
        }
    }
    Ok(())
}

#[test]
fn stale_snapshot_after_a_pause_cannot_break_the_next_handoff() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    let db = &f.host.db;
    db.save_progress("film", 31_000, 120_000, false)?;
    let mut pending = PendingProgress::default();
    pending.start();
    let (mut snapshot, _) = db.all_with_tracking()?;
    let original = snapshot[0].clone();
    let mut catalog = original.clone();
    let mut desktop = store::PlaybackProgress::default();
    assert!(desktop.report(35_250, true));
    let update = desktop
        .save(db, &original, 35_250, 120_000, true, false)?
        .unwrap();
    update.apply(&mut catalog);
    assert_eq!(catalog.position_ms, 35_250);
    pending.finish(&mut snapshot);
    catalog = snapshot.remove(0);
    assert_eq!(catalog.position_ms, 31_000);
    assert!(
        desktop
            .save(db, &original, 35_250, 120_000, true, false)?
            .is_none()
    );
    // The new session can recover the saved position even while a scan
    // holds SQLite's writer, without seeing its uncommitted edits.
    let writer = db.connect()?;
    writer.execute_batch("BEGIN IMMEDIATE")?;
    store::put(&writer, "position:film", "43000")?;
    let mut next = store::PlaybackProgress::begin(db, Some(&catalog));
    writer.execute_batch("ROLLBACK")?;
    next.playing(db, &catalog, 85_000, 120_000, |save| save())?;
    assert!(next.report(85_225, true));
    for _ in 0..2 {
        next.save(db, &catalog, 85_225, 120_000, true, false)?;
        assert_eq!(db.all()?.remove(0).position_ms, 85_225);
    }
    Ok(())
}

#[test]
fn another_window_preserves_a_repeated_phone_position() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    let other = Library::open(f.root.path())?;
    other.save_progress("film", 9_950, 120_000, false)?;
    let original = other.all()?.remove(0);
    let mut desktop = store::PlaybackProgress::begin(&other, Some(&original));
    let mut job = None;
    desktop.playing(&other, &original, 10_050, 120_000, |save| job = Some(save))?;
    // Only the first window hosts the phone. The second receives no UI event.
    f.host.state.send_replace(json!({"media":false}));
    f.ask(
        json!({"type":"progress","id":"film","positionMs":9950,"durationMs":120000,"final":true}),
    );
    assert!(matches!(f.events.try_recv()?, PhoneEvent::Progress(_)));
    job.unwrap()();
    assert!(desktop.report(10_125, true));
    for _ in 0..2 {
        desktop.save(&other, &original, 10_125, 120_000, true, false)?;
        let saved = f.host.db.all()?.remove(0);
        assert_eq!(saved.position_ms, 9_950);
        assert!(!saved.can_resume());
    }
    Ok(())
}

#[test]
fn repeated_phone_position_before_a_worker_survives_pause_and_retry() -> Result<()> {
    for action in ["pause", "busy", "retry", "late event", "after commit"] {
        let f = Fixture::new()?;
        f.save("film", None, "")?;
        let db = &f.host.db;
        db.save_progress("film", 9_950, 120_000, false)?;
        let original = db.all()?.remove(0);
        let mut catalog = original.clone();
        let mut desktop = store::PlaybackProgress::begin(db, Some(&original));
        let mut job = None;
        let sample = if action == "after commit" {
            9_950
        } else {
            10_050
        };
        desktop.playing(db, &original, sample, 120_000, |save| job = Some(save))?;
        if matches!(action, "busy" | "retry") {
            let writer = db.connect()?;
            writer.execute_batch("BEGIN IMMEDIATE")?;
            job.take().unwrap()();
            writer.execute_batch("ROLLBACK")?;
        } else if action == "after commit" {
            job.take().unwrap()();
        }
        f.host
            .state
            .send_replace(json!({"media":true,"mediaId":"film","playing":false}));
        f.ask(json!({"type":"progress","id":"film","positionMs":9950,"durationMs":120000,"final":true}));
        let PhoneEvent::Progress(update) = f.events.try_recv()? else {
            panic!("expected phone progress")
        };
        if action != "late event" {
            assert!(update.apply(&mut catalog));
        }
        if let Some(save) = job {
            save();
        }
        if action == "retry" {
            desktop.playing(db, &original, sample, 120_000, |save| save())?;
        }
        if action == "busy" {
            desktop.save(db, &original, sample, 120_000, false, false)?;
        }
        let mut expected = original.clone();
        expected.phone_revision += 1;
        assert_eq!(db.all()?.remove(0), expected, "{action}");
        for _ in 0..2 {
            desktop.save(db, &original, 10_125, 120_000, true, false)?;
            assert_eq!(db.all()?.remove(0), expected, "{action}");
        }
        desktop.seek();
        desktop.save(db, &original, 23_000, 120_000, true, false)?;
        assert_eq!(db.all()?.remove(0).position_ms, 23_000);
    }
    Ok(())
}

#[test]
fn readding_a_forgotten_title_does_not_restore_delayed_phone_progress() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    f.ask(json!({"type":"progress","id":"film","positionMs":32000,"durationMs":120000}));
    let PhoneEvent::Progress(delayed) = f.events.try_recv()? else {
        panic!("expected phone progress")
    };
    let db = &f.host.db;
    store::remove(&db.connect()?, "film", true)?;
    f.save("film", None, "")?;
    let mut fresh = db.all()?.remove(0);
    assert!(!delayed.apply(&mut fresh));
    assert_eq!((fresh.position_ms, fresh.last_played), (0, 0));
    f.ask(json!({"type":"progress","id":"film","positionMs":16000,"durationMs":120000}));
    let PhoneEvent::Progress(current) = f.events.try_recv()? else {
        panic!("expected new phone progress")
    };
    assert!(current.apply(&mut fresh));
    assert_eq!(fresh.position_ms, 16_000);
    Ok(())
}

#[test]
fn delayed_phone_events_cannot_undo_a_newer_snapshot_or_desktop_write() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    let db = &f.host.db;
    let mut catalog = db.all()?;
    let mut pending = PendingProgress::default();
    pending.start();
    for position in [1_000, 2_000] {
        f.ask(json!({"type":"progress","id":"film","positionMs":position,"durationMs":120000}));
    }
    let (PhoneEvent::Progress(first), PhoneEvent::Progress(second)) =
        (f.events.try_recv()?, f.events.try_recv()?)
    else {
        panic!("expected phone progress")
    };
    pending.record(&second);
    pending.record(&first);
    pending.finish(&mut catalog);
    assert_eq!(catalog[0].position_ms, 2_000);
    assert!(!first.apply(&mut catalog[0]));
    let original = catalog[0].clone();
    let mut desktop = store::PlaybackProgress::begin(db, Some(&original));
    desktop.playing(db, &original, 3_000, 120_000, |save| save())?;
    desktop
        .save(db, &original, 3_000, 120_000, false, false)?
        .unwrap()
        .apply(&mut catalog[0]);
    assert!(!second.apply(&mut catalog[0]));
    assert_eq!(catalog[0].position_ms, 3_000);
    db.mark_watched("film", true)?;
    let mut marked = db.all()?.remove(0);
    assert!(!second.apply(&mut marked));
    assert!(marked.watched);
    Ok(())
}

#[test]
fn phone_reports_only_supersede_outstanding_samples_for_the_same_title() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    f.save("other", None, "")?;
    let db = &f.host.db;
    let film = db.all()?.into_iter().find(|m| m.id == "film").unwrap();
    let mut desktop = store::PlaybackProgress::begin(db, Some(&film));
    let mut job = None;
    desktop.playing(db, &film, 12_000, 120_000, |save| job = Some(save))?;
    f.host
        .state
        .send_replace(json!({"media":true,"mediaId":"film","playing":false}));
    f.ask(json!({"type":"progress","id":"other","positionMs":13000,"durationMs":120000}));
    job.unwrap()();
    assert_eq!(db.setting("position:other")?.as_deref(), Some("13000"));
    assert_eq!(db.setting("position:film")?.as_deref(), Some("12000"));
    f.ask(json!({"type":"progress","id":"film","positionMs":9900,"durationMs":120000}));
    assert!(
        desktop
            .save(db, &film, 12_000, 120_000, true, false)?
            .is_none()
    );
    let fresh = db.all()?.into_iter().find(|m| m.id == "film").unwrap();
    assert_eq!(fresh.position_ms, 9_900);
    let mut next = store::PlaybackProgress::begin(db, Some(&fresh));
    next.playing(db, &fresh, 12_000, 120_000, |save| save())?;
    assert_eq!(db.setting("position:film")?.as_deref(), Some("12000"));
    Ok(())
}

#[test]
fn unchanged_pause_delivers_the_checkpoint_for_the_next_handoff() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    let db = &f.host.db;
    db.save_progress("film", 31_000, 120_000, false)?;
    let mut catalog = db.all()?.remove(0);
    for (start, pause) in [(67_000, 67_000), (85_000, 85_200)] {
        let mut desktop = store::PlaybackProgress::default();
        let original = catalog.clone();
        desktop.playing(db, &original, start, 120_000, |save| save())?;
        assert!(desktop.report(pause, true));
        // A low frame rate can give the first playing and paused samples
        // exactly the same timestamp. Deliver the committed point once.
        if let Some(update) = desktop.save(db, &original, pause, 120_000, true, false)? {
            update.apply(&mut catalog);
        }
        assert!(
            desktop
                .save(db, &original, pause, 120_000, true, false)?
                .is_none()
        );
        let saved = db.all()?.remove(0);
        assert_eq!(catalog.position_ms, pause);
        assert_eq!(saved.position_ms, pause);
        assert_eq!(catalog.last_played, saved.last_played);
    }
    Ok(())
}

#[test]
fn newer_phone_progress_survives_late_desktop_delivery_and_handoff() -> Result<()> {
    for delivery in ["stop", "pause", "playing"] {
        // Include positions below ten seconds, where neither save changes
        // last_played, and a phone that returns to the original position.
        // Neither timestamps nor value comparison alone resolve that case.
        for (start, sample, phone) in [
            (31_000, 31_100, 67_000),
            (1_000, 1_100, 6_000),
            (1_000, 1_100, 1_000),
        ] {
            let f = Fixture::new()?;
            f.save("film", None, "")?;
            let db = &f.host.db;
            db.save_progress("film", start, 120_000, false)?;
            let original = db.all()?.remove(0);
            let mut catalog = original.clone();
            let mut desktop = store::PlaybackProgress::default();
            desktop.playing(db, &original, sample, 120_000, |save| save())?;
            assert_eq!(db.all()?.remove(0).position_ms, sample);
            f.host
                .state
                .send_replace(json!({"media":true,"mediaId":"film","playing":false}));
            f.ask(json!({"type":"progress","id":"film","positionMs":phone,"durationMs":120000}));
            let PhoneEvent::Progress(update) = f.events.try_recv()? else {
                panic!("expected phone progress")
            };
            assert!(update.apply(&mut catalog));
            assert_eq!(catalog.position_ms, phone);
            let late = match delivery {
                "playing" => {
                    desktop.playing(db, &original, sample, 120_000, |_| panic!("duplicate save"))?
                }
                "pause" => desktop.save(db, &original, sample, 120_000, true, false)?,
                _ => desktop.save(db, &original, sample, 120_000, false, false)?,
            };
            if let Some(update) = late {
                update.apply(&mut catalog);
            }
            assert_eq!(catalog.position_ms, phone, "{delivery}");
            let mut next = store::PlaybackProgress::default();
            next.playing(db, &catalog, 85_000, 120_000, |save| save())?;
            assert!(next.report(85_225, true));
            next.save(db, &catalog, 85_225, 120_000, true, false)?;
            next.save(db, &catalog, 85_225, 120_000, true, false)?;
            assert_eq!(db.all()?.remove(0).position_ms, 85_225);
        }
    }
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
fn tv_cannot_fall_back_to_files_take_over_the_pc_or_write_unrelated_progress() -> Result<()> {
    let f = Fixture::new()?;
    let _out = f.host.test_tv("tv", "first");
    let ask =
        |msg: Value| catalog::request_for(&f.host, "tv", &msg, Some("first")).unwrap_or_default();
    f.save("invalid", None, "")?;
    let mut song = f.host.db.all()?.remove(0);
    song.id = "song".into();
    song.kind = "Music".into();
    song.path = f.root.path().join("song.mp3").display().to_string();
    std::fs::write(&song.path, [0; 4])?;
    f.host.db.save(&song)?;
    assert_eq!(
        ask(json!({"type":"watch","id":"song"}))["code"],
        "unsupported"
    );
    for quality in ["original", "auto", "720p"] {
        let response =
            ask(json!({"type":"watch","id":"invalid","quality":quality,"network":"home"}));
        assert_eq!(response["code"], "conversion", "{response}");
        assert!(response.get("resource").is_none());
    }
    for command in [
        json!({"type":"watch","id":"invalid","takeOver":true}),
        json!({"type":"play","id":"invalid"}),
        json!({"type":"mark-watched","id":"invalid","watched":true,"level":"movie"}),
    ] {
        assert_eq!(ask(command)["code"], "not-allowed");
    }
    ask(json!({"type":"progress","id":"invalid","positionMs":18000,"ended":true}));
    assert!(f.host.db.setting("watched:invalid")?.is_none());
    assert!(f.host.db.setting("position:invalid")?.is_none());
    Ok(())
}

fn has_conversion_tools(features: &[(&str, &str)]) -> Result<bool> {
    if ["ffmpeg", "ffprobe"]
        .iter()
        .any(|tool| crate::media_tools::location(tool).is_none())
    {
        return Ok(false);
    }
    for &(list, name) in std::iter::once(&("-encoders", "libx264")).chain(features) {
        let output = crate::media_tools::command("ffmpeg")
            .args(["-hide_banner", list])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if !String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line.split_whitespace().nth(1) == Some(name))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

#[test]
fn small_xvid_converted_anyway_or_for_tv_stays_close_to_the_file_size() -> Result<()> {
    if !has_conversion_tools(&[("-encoders", "libmp3lame")])? {
        return Ok(());
    }
    let f = Fixture::new()?;
    // Leave room in the second piece for MP3 padding. The source is smaller
    // than 480p, even with the XviD encoder's B-frames and AVI overhead.
    let size = f.video(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=640x480:rate=25",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000",
        "-t",
        "7.8",
        "-c:v",
        "mpeg4",
        "-threads",
        "1",
        "-vtag",
        "XVID",
        "-bf",
        "2",
        "-b:v",
        "640k",
        "-c:a",
        "libmp3lame",
        "-b:a",
        "96k",
        "-ac",
        "1",
        "small.avi",
    ])?;
    let mut request = json!({"type":"watch","id":"small.avi","quality":"480p"});
    let original = f.ask(request.clone());
    assert_eq!(original["kind"], "file");
    assert_eq!(original["convertible"], true);

    let _out = f.host.test_tv("tv", "first");
    for client in ["device", "tv"] {
        request["convertAnyway"] = json!(client == "device");
        let stream = f.watch(client, request.clone());
        assert_eq!(stream["audioTrack"], 0);
        assert_eq!(stream["segments"], 2);
        let id = stream["streamId"].as_str().unwrap();
        let mut total = 0;
        for i in 0..2 {
            let (length, bytes) = f
                .host
                .media
                .read(client, &format!("stream/{id}/{i}"), 0, 188)
                .unwrap();
            assert_eq!(bytes.len(), 188);
            total += length;
        }
        // Allow for AAC and MPEG-TS overhead, as in the desktop phone check.
        eprintln!("{client} sent {total} bytes for a {size}-byte XviD file");
        assert!(
            total * 2 < size * 3,
            "{client} sent {total} bytes for a {size}-byte file"
        );
    }
    Ok(())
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

    // This clip is smaller than every preset. The same request that
    // returned the original file for a phone must still convert for a TV.
    let _out = f.host.test_tv("tv", "first");
    let ask =
        |msg: Value| catalog::request_for(&f.host, "tv", &msg, Some("first")).unwrap_or_default();
    let mut last = Value::Null;
    for quality in ["auto", "original", "1080p"] {
        let tv = ask(json!({"type":"watch","id":"silent","quality":quality,"network":"home"}));
        assert_eq!(tv["kind"], "hls", "{tv}");
        assert_eq!(tv["quality"], "480p");
        assert!(tv.get("resource").is_none());
        let current = tv["streamId"].as_str().unwrap();
        assert!(resources.read("tv", "file/silent", 0, 10).is_none());
        assert!(
            resources
                .read("tv", &format!("stream/{id}/0"), 0, 10)
                .is_none()
        );
        assert!(
            resources
                .read("tv", &format!("stream/{current}/0"), 0, 10)
                .is_some()
        );
        let progress = |stream: &Value, item: &str, position: i64| {
            ask(
                json!({"type":"progress","id":item,"streamId":stream,"positionMs":position,"durationMs":6000}),
            );
        };
        progress(&last, "silent", 6000);
        progress(&tv["streamId"], "other", 6000);
        assert!(f.host.db.setting("watched:silent")?.is_none());
        progress(&tv["streamId"], "silent", 1500);
        assert_eq!(
            f.host.db.setting("position:silent")?.as_deref(),
            Some("1500")
        );
        if quality == "auto" {
            resources.disconnected("tv");
            resources.expire_at(Instant::now() + Duration::from_secs(120));
            resources.connected("tv");
            assert!(
                resources
                    .read("tv", &format!("stream/{current}/0"), 0, 10)
                    .is_none()
            );
            progress(&tv["streamId"], "silent", 6000);
            assert!(f.host.db.setting("watched:silent")?.is_none());
        }
        last = tv["streamId"].clone();
    }
    ask(json!({"type":"stream-stop"}));
    ask(json!({"type":"progress","id":"silent","streamId":last,"positionMs":6000,"ended":true}));
    assert!(f.host.db.setting("watched:silent")?.is_none());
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

#[test]
fn next_after_a_single_episode_checks_playable_files_before_collapsing_ranges() -> Result<()> {
    let f = Fixture::new()?;
    for (id, n) in [("one", 1), ("two", 2), ("three", 3), ("double", 1)] {
        f.save(id, Some(n), "")?;
    }
    let db = &f.host.db;
    let mut double = db.all()?.into_iter().find(|m| m.id == "double").unwrap();
    double.episode_end = Some(2);
    db.save(&double)?;
    let watch = |id| f.ask(json!({"type":"watch","id":id,"network":"home"}));
    assert_eq!(watch("one")["next"]["id"], "two");
    assert_eq!(watch("two")["previous"]["id"], "one");
    assert_eq!(watch("double")["next"]["id"], "three");
    let episodes = f.ask(json!({"type":"browse","episodesOf":"one"}));
    assert_eq!(episodes["entries"][1]["id"], "two");
    assert_eq!(episodes["total"], 3);
    db.set_queues(&[SavedQueue {
        id: "q".into(),
        name: "Tonight".into(),
        media_ids: vec!["one".into(), "double".into()],
    }])?;
    let queued = f.ask(json!({"type":"watch","queue":"q","id":"one","network":"home"}));
    assert_eq!(queued["next"]["id"], "double");
    assert_eq!(queued["next"]["queueIndex"], 1);

    // A vanished double episode must not hide either of the two singles.
    double.episode = Some(2);
    double.episode_end = Some(3);
    db.save(&double)?;
    assert_eq!(watch("one")["next"]["id"], "double");
    std::fs::remove_file(&double.path)?;
    assert_eq!(watch("one")["next"]["id"], "two");
    Ok(())
}
