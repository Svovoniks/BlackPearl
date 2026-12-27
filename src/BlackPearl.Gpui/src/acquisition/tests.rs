//! Offline fixtures only. No account, external plugin or live library required.
use super::{
    follow::{self, Action, Engine},
    plugin::{self, Stop},
    request::{Options, Request},
};
use crate::library::{Library, LibraryFolder, MediaItem};
use anyhow::Result;
use serde_json::{Value, json};
use std::fs;

fn episode(n: i32) -> MediaItem {
    MediaItem {
        id: format!("show-{n}"),
        kind: "Show".into(),
        series: Some("Example".into()),
        show_id: Some("test-show".into()),
        title: "Example".into(),
        season: Some(1),
        episode: Some(n),
        is_virtual: true,
        available: false,
        year: Some(2022),
        air_date: Some("2022-03-10".into()),
        metadata_provider: Some("tmdb".into()),
        metadata_id: Some(99),
        ..Default::default()
    }
}

#[test]
fn targets_and_protocol_match_the_desktop() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let folders: Vec<_> = ["Music", "Mixed", "Movie", "Show"]
        .into_iter()
        .map(|kind| LibraryFolder {
            kind: kind.into(),
            path: root.join(kind).display().to_string(),
        })
        .collect();
    let show = root.join("Shows").join("Custom");
    let dir = show.join("My Season");
    fs::create_dir_all(&dir)?;
    let first = MediaItem {
        is_virtual: false,
        series_path: Some(show.display().to_string()),
        path: dir.join("Example S01E01.mkv").display().to_string(),
        ..episode(1)
    };
    let aired = episode(2);
    let future = MediaItem {
        air_date: Some("2999-12-01".into()),
        ..episode(3)
    };
    let items = vec![first.clone(), future, aired.clone()];
    let r = Request::manual(&aired, None, &items, &folders)?;
    assert_eq!(r.target_directory, dir);
    assert_eq!(r.preference("x"), "acquisition:x:show:Example:2022:1");
    assert_eq!(r.provider(), "acquisition-provider:show:Example:2022:1");
    let r = Request::manual(&first, Some(1), &items, &folders)?;
    let v = serde_json::to_value(&r)?;
    assert_eq!(v["scope"], "season");
    assert_eq!(v["targetDirectory"], json!(show));
    assert_eq!(v["targetExists"], true);
    assert_eq!(v["seasonDirectory"], json!(dir));
    assert_eq!(v["episodes"][0]["episode"], 2);
    assert_eq!(v["episodes"][1]["upcoming"], true);
    assert_eq!(v["providerIds"]["tmdb"], "99");
    assert_eq!(v["libraries"].as_array().unwrap().len(), 3);
    assert_eq!(v["libraries"][0]["kind"], "mixed");
    let film = MediaItem {
        title: "Film: Part Two".into(),
        year: Some(2020),
        is_virtual: true,
        ..Default::default()
    };
    let movie = Request::manual(&film, None, &[], &folders)?;
    assert_eq!(movie.name, "Film Part Two (2020)");
    assert_eq!(movie.target_directory, root.join("Movie"));
    assert!(Request::manual(&film, None, &[], &folders[..1]).is_err());
    let season2 = MediaItem {
        season: Some(2),
        ..episode(1)
    };
    assert_eq!(
        Request::manual(&season2, None, &items, &folders)?.target_directory,
        show.join("Season 02")
    );
    let flat = MediaItem {
        series_path: Some(dir.display().to_string()),
        ..first
    };
    assert_eq!(
        Request::manual(&season2, None, &[flat], &folders)?.target_directory,
        dir
    );
    Ok(())
}

fn followed_example(root: &std::path::Path) -> Result<(Engine, String, Request)> {
    let lib = Library::open(root)?;
    let p = root.join("plugins").join("demo");
    fs::create_dir_all(&p)?;
    // The test executable acts as the installed plugin. Running the ignored
    // helper in a new process exercises stdin, argv and both environment names.
    let command = std::env::current_exe()?;
    let args = vec!["--ignored", "--nocapture", "fixture_child"];
    fs::write(
        p.join("plugin.json"),
        serde_json::to_vec(
            &json!({"id":"demo","contentTypes":["Shows"],"command":command,"interactive":true,"arguments":args}),
        )?,
    )?;
    let bad = root.join("plugins").join("broken");
    fs::create_dir_all(&bad)?;
    fs::write(
        bad.join("plugin.json"),
        r#"{"contentTypes":["music"],"command":"no"}"#,
    )?;
    let mut m = episode(1);
    m.path = root.join("existing.mkv").display().to_string();
    m.is_virtual = false;
    m.available = true;
    lib.save(&m)?;
    let key = lib.all()?[0].show_key();
    let folders = [LibraryFolder {
        path: root.display().to_string(),
        kind: "Show".into(),
    }];
    lib.set_folders(&folders)?;
    let engine = Engine {
        lib: lib.clone(),
        root: root.to_owned(),
        // Only execute this fixture, even with a real plugin override in the environment.
        plugins: plugin::discover_in(&root.join("plugins")),
        stop: Stop::default(),
    };
    assert_eq!(engine.plugins.len(), 1);
    let plugin = &engine.plugins[0];
    let mut req = Request::batch(&m, 1, vec![], &[m.clone()], &folders)?;
    fs::write(p.join("settings.json"), r#"{"resolution":"720"}"#)?;
    assert_eq!(plugin.defaults(&req).unwrap().resolution, Some(720));
    req.options = Some(Options {
        query: Some("Example".into()),
        ..Default::default()
    });
    follow::save(&lib, &key, &m.kind, &req, plugin, true)?;
    let stored = format!("follow:{key}");
    let mut show: Value = serde_json::from_str(&lib.setting(&stored)?.unwrap())?;
    show["listing"] = json!([{"season":1,"episode":1,"airDate":"2022-03-03"},{"season":1,"episode":2,"airDate":"2022-03-10"},
        {"season":1,"episode":3,"airDate":"2022-03-17"},{"season":1,"episode":4,"airDate":"2999-01-01"}]);
    show["listedAt"] = json!(follow::now());
    lib.set_setting(&stored, &show.to_string())?;
    lib.set_setting(
        "follow-settings",
        r#"{"enabled":true,"countdown":true,"countdownMinutes":2}"#,
    )?;
    Ok((engine, key, req))
}

#[test]
fn refused_download_is_not_recorded_as_sent() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (engine, _, _) = followed_example(temp.path())?;
    fs::write(engine.plugins[0].dir.join("refuse"), "")?;
    let ready = engine.check("")?.ready;
    assert_eq!(ready.len(), 2);
    let result = engine.act(Action::Approve, ready)?;
    assert!(
        result.message.contains("Download refused"),
        "{}",
        result.message
    );
    assert!(result.downloads.iter().all(|d| !d.success));
    let shows = follow::shows(&engine.lib)?;
    assert!(shows[0].episodes.iter().all(|e| e.status == "failed"));
    Ok(())
}

#[test]
fn follows_claim_only_the_approved_releases_and_never_repeat_them() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (engine, key, req) = followed_example(temp.path())?;
    let p = temp.path().join("plugins").join("demo");
    let stored = format!("follow:{key}");
    let lib = &engine.lib;
    let ready = engine.check("")?.ready;
    assert_eq!(ready.len(), 2, "{}", lib.setting(&stored)?.unwrap());
    assert_eq!(fs::read_to_string(p.join("calls"))?, "search\nreleases\n");
    let mut shows = follow::shows(lib)?;
    let episodes = &shows.remove(0).episodes;
    assert_eq!(episodes.len(), 2);
    assert!(
        episodes
            .iter()
            .all(|e| e.status == "pending" && e.start_at > follow::now())
    );
    engine.act(Action::Pause, ready.clone())?;
    assert!(!engine.act(Action::Countdown, ready.clone())?.rescan);
    engine.act(Action::Skip, vec![ready[1].clone()])?;
    assert!(engine.act(Action::Approve, ready.clone())?.rescan);
    assert!(!engine.act(Action::Approve, ready)?.rescan);
    assert_eq!(
        fs::read_to_string(p.join("calls"))?,
        "search\nreleases\nacquire\n"
    );
    let requested: Value = serde_json::from_slice(&fs::read(p.join("approved.json"))?)?;
    assert_eq!(requested["selectedReleases"], json!(["episode-two"]));
    assert_eq!(requested["scope"], "episode");
    assert_eq!(requested["options"]["sourceUrl"], "provider-page");
    let shows = follow::shows(lib)?;
    assert_eq!(shows[0].episodes[0].status, "sent");
    assert_eq!(shows[0].episodes[1].status, "skipped");
    lib.set_setting("follow-settings", r#"{"enabled":false}"#)?;
    follow::save(lib, &key, &episode(1).kind, &req, &engine.plugins[0], false)?;
    assert!(
        !follow::settings(lib)?.enabled,
        "changing a source must respect the disabled master switch"
    );
    assert!(!std::path::Path::new(&fs::read_to_string(p.join("temp-path"))?).exists());
    Ok(())
}

#[test]
fn checks_surface_stalled_and_missing_releases_only_when_the_state_changes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (engine, key, _) = followed_example(temp.path())?;
    let stored = format!("follow:{key}");
    let mut show: Value = serde_json::from_str(&engine.lib.setting(&stored)?.unwrap())?;
    show["episodes"] = json!([
        {"season":1, "episode":2, "status":"sent", "sentAt":1},
        {"season":1, "episode":5, "status":"waiting", "seenAt":1},
        {"season":1, "episode":6, "status":"waiting", "seenAt":follow::now()}
    ]);
    engine.lib.set_setting(&stored, &show.to_string())?;
    let checked = engine.run_check("")?;
    assert_eq!(checked.ready.len(), 1);
    let current = follow::shows(&engine.lib)?;
    let statuses: Vec<_> = current[0]
        .episodes
        .iter()
        .map(|e| e.status.as_str())
        .collect();
    assert_eq!(statuses, ["stalled", "pending", "not-found", "waiting"]);
    assert_eq!(
        checked.attention,
        [
            "Example S01E02 · hasn't arrived yet",
            "Example S01E05 · no release found",
        ]
    );
    assert!(
        checked.message.contains("2 episodes need your attention"),
        "{}",
        checked.message
    );
    assert!(!engine.run_check("")?.message.contains("attention"));
    Ok(())
}

#[test]
fn all_seasons_in_a_ready_prompt_get_the_full_countdown() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (engine, key, _) = followed_example(temp.path())?;
    let stored = format!("follow:{key}");
    let mut show: Value = serde_json::from_str(&engine.lib.setting(&stored)?.unwrap())?;
    show["episodes"] = json!([{"season":2,"episode":1,"status":"waiting","seenAt":follow::now()}]);
    engine.lib.set_setting(&stored, &show.to_string())?;
    let checked = engine.run_check("")?;
    assert_eq!(checked.ready.len(), 3);
    let shows = follow::shows(&engine.lib)?;
    let episodes = &shows[0].episodes;
    let deadline = episodes[0].start_at;
    assert!(episodes.iter().all(|e| e.start_at == deadline));
    assert!(episodes.iter().all(|e| deadline >= e.updated_at + 120_000));
    Ok(())
}

#[test]
fn stale_follow_does_not_block_downloads_for_other_shows_in_the_notification() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (engine, _, _) = followed_example(temp.path())?;
    let mut ready = engine.run_check("")?.ready;
    let mut gone = follow::shows(&engine.lib)?.remove(0);
    gone.key = "!removed".into();
    ready.push(gone.episodes[0].reference(&gone));
    let sent = engine.run_action(Action::Approve, ready.clone())?;
    assert_eq!(sent.downloads.len(), 1);
    assert!(sent.downloads[0].success);
    assert_eq!(sent.message, "Example S01 · 2 episodes · Accepted");
    assert!(engine.lib.setting("follow:!removed")?.is_none());
    assert!(
        engine
            .run_action(Action::Approve, ready)?
            .downloads
            .is_empty()
    );
    Ok(())
}

#[test]
#[ignore = "spawned as a local plugin by the episode-follow fixture"]
fn fixture_child() {
    use std::io::{Read, Write};
    let Some(path) = std::env::var_os("BLACKPEARL_REQUEST_FILE") else {
        return;
    };
    let mut data = vec![];
    std::io::stdin().read_to_end(&mut data).unwrap();
    assert_eq!(data, fs::read(&path).unwrap());
    assert_eq!(
        Some(&path),
        std::env::var_os("WATCHROOM_REQUEST_FILE").as_ref()
    );
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(
        cwd,
        std::path::PathBuf::from(std::env::var_os("BLACKPEARL_PLUGIN_DIR").unwrap())
    );
    assert_eq!(
        cwd,
        std::path::PathBuf::from(std::env::var_os("WATCHROOM_PLUGIN_DIR").unwrap())
    );
    let request: Value = serde_json::from_slice(&data).unwrap();
    let action = request["action"].as_str().unwrap();
    let mut calls = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("calls")
        .unwrap();
    writeln!(calls, "{action}").unwrap();
    let response = match action {
        "search" => {
            json!({"status":"ok","stage":"shows","choices":[{"id":"wrong-page","title":"Example (2020)"},{"id":"provider-page","title":"Example (2022)"}]})
        }
        "releases" if request["season"] == 2 => {
            json!({"success":true,"stage":"releases","choices":[
            {"id":"s2","title":"Example S02E01","matches":true,"episode":"S02E01"}]})
        }
        "releases" => json!({"success":true,"stage":"releases","choices":[
            {"id":"pack","title":"All episodes","assignable":true},
            {"id":"episode-three","title":"Example S01E03","matches":true,"episode":"S01E03"},
            {"id":"episode-two","title":"Example S01E02","matches":true,"episode":"S01E02"},
            {"id":"other","title":"Example S01E04","matches":false,"episode":"S01E04"}]}),
        "acquire" if std::path::Path::new("refuse").exists() => {
            json!({"Success":false,"Message":"Download refused"})
        }
        "acquire" => {
            fs::write("approved.json", data).unwrap();
            json!({"status":"queued","message":"Accepted"})
        }
        _ => panic!(),
    };
    fs::write("temp-path", path.to_string_lossy().as_bytes()).unwrap();
    println!("\n{response}");
    std::io::stdout().flush().unwrap();
    std::process::exit(0);
}
