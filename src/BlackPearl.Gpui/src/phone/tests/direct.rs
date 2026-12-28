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
    let last = format!("stream/{id}/b{}", (len - 1) / 262144);
    let tail = (len - 1) % 262144 + 1;
    assert_eq!(media.read("tv", &last, tail, 8), Some((tail, vec![])));
    assert_eq!(media.read("tv", &last, tail + 1, 8), Some((tail, vec![])));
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
    // Messages are accepted on receipt, before the worker drains either.
    for action in ["discard-stream", "prepare-stream"] {
        for first in [true, false] {
            let mut messages = [watch.clone(), json!({"type":action, "id":source})];
            if !first {
                messages.reverse();
            }
            let tokens = messages
                .each_ref()
                .map(|m| media.accept("tv", m["type"].as_str().unwrap()));
            for (msg, token) in messages.iter().zip(tokens) {
                let reply = catalog::queued(&f.host, "tv", msg, Some("first"), &token);
                if msg["type"] == "watch" {
                    assert_eq!(reply.unwrap()["kind"], "direct");
                } else if !first && action == "prepare-stream" {
                    assert!(token.replaced());
                }
            }
        }
    }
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
        "color=gray:size=320x180:rate=24:d=9",
        "-f",
        "lavfi",
        "-i",
        "sine=d=7",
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
    assert_eq!(changed["segments"], 3);
    for index in 0..3 {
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
    let hls = ask(json!({"type":"watch", "id":"tracks.mkv", "audio":0}));
    assert_eq!(hls["kind"], "hls");
    let piece = format!("stream/{}/2", hls["streamId"].as_str().unwrap());
    let (_, data) = f.host.media.read("tv", &piece, 0, 262144).unwrap();
    std::fs::write(f.root.path().join("tail.ts"), data)?;
    let samples = f.ffmpeg(&[
        "-i", "tail.ts", "-map", "0:a:0", "-ac", "1", "-f", "s16le", "pipe:1",
    ])?;
    assert!(
        (95000..105000).contains(&samples.len()),
        "{}",
        samples.len()
    );
    assert!(samples.iter().all(|s| *s == 0));
    Ok(())
}

#[test]
fn delayed_tv_audio_keeps_the_first_video_piece_playable() -> Result<()> {
    if !has_conversion_tools(&[])? {
        return Ok(());
    }
    let f = Fixture::new()?;
    let _out = f.host.test_tv("tv", "first");
    f.video(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=24:d=8",
        "-itsoffset",
        "1.5",
        "-f",
        "lavfi",
        "-i",
        "sine=d=8",
        "-c:v",
        "libx264",
        "-threads",
        "2",
        "-g",
        "48",
        "-c:a",
        "aac",
        "delayed.mkv",
    ])?;
    let prepared = catalog::request_for(
        &f.host,
        "tv",
        &json!({"type":"prepare-stream", "id":"delayed.mkv","directAvc":true}),
        Some("first"),
    )
    .unwrap();
    assert_eq!(prepared["kind"], "direct");
    assert_eq!(prepared["audioOnly"], true);
    let stream = f.watch("tv", json!({"type":"watch", "id":"delayed.mkv"}));
    let tail = format!("stream/{}/2", stream["streamId"].as_str().unwrap());
    let (_, last) = f
        .host
        .media
        .read("tv", &tail, 0, 262144)
        .expect("TV audio tail");
    assert!(last.len() > 376);
    let piece = format!("stream/{}/0", stream["streamId"].as_str().unwrap());
    let (_, data) = f
        .host
        .media
        .read("tv", &piece, 0, 262144)
        .expect("first TV segment");
    std::fs::write(f.root.path().join("first.ts"), data)?;
    let samples = f.ffmpeg(&[
        "-i", "first.ts", "-map", "0:a:0", "-ac", "1", "-f", "s16le", "pipe:1",
    ])?;
    assert!(samples.len() >= 3 * 96000);
    assert!(samples[..96000].iter().all(|s| *s == 0));
    assert!(samples[2 * 96000..].iter().any(|s| *s != 0));
    Ok(())
}

#[test]
fn only_compatible_sdr_hevc_at_source_quality_uses_direct_video() -> Result<()> {
    if !has_conversion_tools(&[("-encoders", "libx265")])? {
        return Ok(());
    }
    let f = Fixture::new()?;
    let _out = f.host.test_tv("tv", "first");
    f.video(&[
        "-f",
        "lavfi",
        "-i",
        "color=size=1280x720:r=8:d=1",
        "-c:v",
        "libx265",
        "-preset",
        "ultrafast",
        "-x265-params",
        "pools=1:frame-threads=1:log-level=error",
        "video.mkv",
    ])?;
    for (advertised, quality, expected) in [
        (true, "auto", "direct"),
        (false, "auto", "hls"),
        (true, "480p", "hls"),
    ] {
        let stream = catalog::request_for(
            &f.host,
            "tv",
            &json!({"type":"watch","id":"video.mkv","directHevc":advertised,"quality":quality}),
            Some("first"),
        )
        .unwrap();
        assert_eq!(stream["kind"], expected);
    }
    Ok(())
}

#[test]
fn cold_phone_never_offers_missing_encoder() -> Result<()> {
    const CLIP: &str = "BLACKPEARL_TEST_NO_ENCODER_CLIP";
    const QUALITY: &str = "BLACKPEARL_TEST_NO_ENCODER_QUALITY";
    let f = Fixture::new()?;
    if let Some(path) = std::env::var_os(CLIP) {
        f.host.db.save(&MediaItem {
            id: "tiny".into(),
            path: path.to_string_lossy().into_owned(),
            title: "Tiny".into(),
            ..Default::default()
        })?;
        let quality = std::env::var(QUALITY)?;
        let reply = f.ask(json!({"type":"watch","id":"tiny","quality":quality, "network":"home"}));
        assert_eq!(reply["kind"], "file");
        assert_eq!(reply["convertible"], false);
        assert_eq!(reply["qualities"], json!(["original"]));
        let _out = f.host.test_tv("tv", "first");
        let direct = catalog::request_for(
            &f.host,
            "tv",
            &json!({"type":"watch","id":"tiny","directAvc":true}),
            Some("first"),
        )
        .unwrap();
        assert_eq!(direct["kind"], "direct");
    } else if has_conversion_tools(&[])? {
        f.video(&[
            "-f",
            "lavfi",
            "-i",
            "color=size=320x180:d=2",
            "-c:v",
            "libx264",
            "-threads",
            "1",
            "tiny.mp4",
        ])?;
        // A fresh host sees an executable but no libx264. Keep the process-wide
        // encoder cache and environment isolated from parallel tests.
        let exe = std::env::current_exe()?;
        for quality in ["auto", "480p"] {
            let status = std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "phone::tests::direct::cold_phone_never_offers_missing_encoder",
                ])
                .env(CLIP, f.root.path().join("tiny.mp4"))
                .env(QUALITY, quality)
                .env("BLACKPEARL_FFMPEG", &exe)
                .status()?;
            assert!(status.success());
        }
    }
    Ok(())
}
