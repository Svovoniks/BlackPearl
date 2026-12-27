use super::*;

#[test]
fn reconnect_after_stream_expiry_preserves_the_first_viewing() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    let media = &f.host.media;
    let db = &f.host.db;
    let watch = || {
        assert_eq!(
            f.ask(json!({"type":"watch","id":"film","quality":"original"}))["kind"],
            "file"
        );
    };
    watch();
    assert_eq!(
        f.ask(json!({"type":"mark-watched","id":"film","level":"movie","watched":true}))["type"],
        "done"
    );
    media.disconnected("device");
    media.expire_at(Instant::now() + Duration::from_secs(120));
    media.connected("device");
    assert!(media.read("device", "file/film", 0, 1).is_none());
    watch();
    f.ask(json!({"type":"progress","id":"film","positionMs":27000,"durationMs":120000}));
    assert!(db.setting("played:film")?.is_some());
    assert_eq!(db.setting("rewatch:film")?, None);
    Ok(())
}

#[test]
fn short_disconnect_keeps_reads_and_the_six_hour_gap_starts_after_grace() -> Result<()> {
    let f = Fixture::new()?;
    f.save("episode", Some(1), "")?;
    let media = &f.host.media;
    let watch = || {
        let reply = f.ask(json!({"type":"watch","id":"episode","quality":"original"}));
        assert_eq!(reply["kind"], "file");
        media.progress("device", "episode", false, None)
    };
    assert_eq!(watch(), Some(false));
    f.host.db.mark_watched("episode", true)?;

    let before = Instant::now();
    media.disconnected("device");
    media.expire_at(before + Duration::from_secs(119));
    media.connected("device");
    media.expire_at(before + Duration::from_secs(120));
    assert!(media.read("device", "file/episode", 0, 1).is_some());

    let before = Instant::now();
    media.disconnected("device");
    media.expire_at(before + Duration::from_secs(120 + 6 * 3600 - 1));
    media.connected("device");
    assert!(media.read("device", "file/episode", 0, 1).is_none());
    assert_eq!(watch(), Some(false));

    media.disconnected("device");
    let drop = Instant::now();
    media.expire_at(drop + Duration::from_secs(120));
    media.expire_at(drop + Duration::from_secs(120 + 6 * 3600));
    media.connected("device");
    assert_eq!(watch(), Some(true));
    Ok(())
}

#[test]
fn only_a_new_watch_can_resume_an_expired_rewatch() -> Result<()> {
    let f = Fixture::new()?;
    f.save("film", None, "")?;
    let media = &f.host.media;
    f.host.db.mark_watched("film", true)?;
    let watch = json!({"type":"watch","id":"film","quality":"original"});
    f.ask(watch.clone());
    media.disconnected("device");
    media.expire_at(Instant::now() + Duration::from_secs(120));
    media.connected("device");
    assert_eq!(media.progress("device", "film", true, Some("old")), None);
    f.ask(json!({"type":"progress","id":"film","positionMs":24000}));
    assert_eq!(f.host.db.setting("rewatch:film")?, None);
    // The viewing began watched. Temporarily unmarking it must not
    // change which viewing the replacement watch belongs to.
    f.host.db.mark_watched("film", false)?;
    f.ask(watch.clone());
    assert_eq!(media.progress("device", "film", false, None), Some(true));
    f.host.db.mark_watched("film", true)?;
    f.ask(json!({"type":"progress","id":"film","positionMs":32000}));
    assert_eq!(f.host.db.setting("rewatch:film")?.as_deref(), Some("32000"));

    f.ask(json!({"type":"progress","id":"film","positionMs":120000,"ended":true}));
    media.disconnected("device");
    media.expire_at(Instant::now() + Duration::from_secs(120));
    media.connected("device");
    f.ask(watch);
    f.ask(json!({"type":"progress","id":"film","positionMs":45000}));
    assert_eq!(f.host.db.setting("rewatch:film")?.as_deref(), Some("0"));
    Ok(())
}

#[test]
fn expired_viewings_are_per_device_and_end_on_a_stop_or_different_video() -> Result<()> {
    let f = Fixture::new()?;
    f.save("first", Some(1), "")?;
    f.save("second", Some(2), "")?;
    let media = &f.host.media;
    let watch = |phone: &str, id: &str| {
        let msg = json!({"type":"watch","id":id,"quality":"original"});
        assert_eq!(
            catalog::request(&f.host, phone, &msg).unwrap()["kind"],
            "file"
        );
        media.progress(phone, id, false, None)
    };
    for phone in ["stop", "switch", "stay"] {
        assert_eq!(watch(phone, "first"), Some(false));
        media.disconnected(phone);
    }
    f.host.db.mark_watched("first", true)?;
    media.expire_at(Instant::now() + Duration::from_secs(120));
    for phone in ["stop", "switch", "stay"] {
        media.connected(phone);
    }
    catalog::request(&f.host, "stop", &json!({"type":"stream-stop"}));
    assert_eq!(watch("stop", "first"), Some(true));
    assert_eq!(watch("switch", "second"), Some(false));
    assert_eq!(watch("switch", "first"), Some(true));
    assert_eq!(watch("stay", "first"), Some(false));
    Ok(())
}
