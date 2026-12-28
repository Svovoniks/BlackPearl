use super::*;

#[test]
fn preparation_is_private_temporary_and_cannot_record_a_viewing() -> Result<()> {
    if !has_conversion_tools(&[])? {
        return Ok(());
    }
    let f = Fixture::new()?;
    let _out = f.host.test_tv("tv", "first");
    let ask =
        |msg: Value| catalog::request_for(&f.host, "tv", &msg, Some("first")).unwrap_or_default();
    let source = "clip.mp4";
    let len = f.video(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=640x360:rate=24:d=4",
        "-f",
        "lavfi",
        "-i",
        "sine=d=4",
        "-c:v",
        "libx264",
        "-threads",
        "1",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
        source,
    ])?;
    let bytes = std::fs::read(f.root.path().join(source))?;
    let request = json!({"type":"prepare-stream","id":source,"directAvc":true});
    assert_eq!(f.ask(request.clone())["type"], "error");
    let prepared = ask(request.clone());
    assert_eq!(prepared["kind"], "direct", "{prepared}");
    assert_eq!(prepared["audioOnly"], false);
    assert_eq!(prepared["length"], len);
    assert!(prepared.get("resource").is_none());
    let id = prepared["streamId"].as_str().unwrap();
    let block = format!("stream/{id}/b1");
    let media = &f.host.media;
    assert_eq!(
        media.read("tv", &block, 15, 128).unwrap().1,
        bytes[262144 + 15..262144 + 143]
    );
    assert!(media.read("other", &block, 0, 128).is_none());
    assert!(
        media
            .read("tv", &format!("stream/{id}/0"), 0, 128)
            .is_none()
    );
    assert!(
        media
            .read("tv", &format!("stream/{id}/b18446744073709551615"), 0, 128)
            .is_none()
    );
    assert!(media.progress("tv", source, false, Some(id)).is_none());
    assert!(f.host.db.setting("position:clip.mp4")?.is_none());

    let watch = json!({"type":"watch","id":source,"directAvc":true,"prepared":id});
    assert_eq!(ask(watch.clone())["streamId"], id);
    assert_eq!(media.progress("tv", source, false, Some(id)), Some(false));
    assert!(media.read("tv", "file/clip.mp4", 0, 128).is_none());
    for stop in ["discard", "expire", "disconnect"] {
        let next = ask(request.clone());
        let token = next["streamId"].as_str().unwrap();
        let read = || media.read("tv", &format!("stream/{token}/b0"), 0, 32);
        assert!(read().is_some());
        assert!(media.read("tv", &block, 0, 128).is_some());
        match stop {
            "discard" => {
                ask(json!({"type":"discard-stream"}));
            }
            "expire" => media.expire_at(Instant::now() + Duration::from_secs(31)),
            _ => media.disconnected("tv"),
        }
        assert!(read().is_none());
        assert!(media.read("tv", &block, 0, 128).is_some());
    }
    // A legacy TV or a decoder retry cannot promote an incompatible plan.
    let pending = ask(request);
    let fallback = ask(json!({"type":"watch","id":source,"prepared":pending["streamId"]}));
    assert_eq!(fallback["kind"], "hls");
    assert_ne!(fallback["streamId"], pending["streamId"]);
    assert!(media.read("tv", &block, 0, 1).is_none());
    assert!(
        media
            .read(
                "tv",
                &format!("stream/{}/b0", fallback["streamId"].as_str().unwrap()),
                0,
                1
            )
            .is_none()
    );
    Ok(())
}

#[test]
fn tv_copies_video_and_only_converts_the_selected_incompatible_audio() -> Result<()> {
    if !has_conversion_tools(&[("-encoders", "ac3")])? {
        return Ok(());
    }
    let f = Fixture::new()?;
    let _out = f.host.test_tv("tv", "first");
    f.video(&[
        "-f",
        "lavfi",
        "-i",
        "color=gray:size=320x180:rate=24:d=6",
        "-f",
        "lavfi",
        "-i",
        "sine=d=6",
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-map",
        "1:a",
        "-c:v",
        "libx264",
        "-threads",
        "1",
        "-c:a:0",
        "aac",
        "-c:a:1",
        "ac3",
        "tracks.mkv",
    ])?;
    let ask =
        |msg: Value| catalog::request_for(&f.host, "tv", &msg, Some("first")).unwrap_or_default();
    let prepared =
        ask(json!({"type":"prepare-stream","id":"tracks.mkv","audio":0,"directAvc":true}));
    assert_eq!(prepared["audioOnly"], false);
    let changed = ask(
        json!({"type":"watch","id":"tracks.mkv","directAvc":true,"audio":1,"prepared":prepared["streamId"]}),
    );
    assert_ne!(prepared["streamId"], changed["streamId"]);
    assert_eq!(changed["kind"], "direct");
    assert_eq!(changed["audioOnly"], true);
    let id = changed["streamId"].as_str().unwrap();
    for index in 0..2 {
        let (_, audio) = f
            .host
            .media
            .read("tv", &format!("stream/{id}/{index}"), 0, 128)
            .unwrap();
        assert_eq!((audio[0], audio[1] & 0xf0), (0xff, 0xf0)); // ADTS, not a video segment.
    }
    assert!(
        f.host
            .media
            .read("tv", &format!("stream/{id}/b0"), 0, 128)
            .is_some()
    );
    Ok(())
}
