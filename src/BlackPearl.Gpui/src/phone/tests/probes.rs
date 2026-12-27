use super::*;

#[test]
fn sized_original_uses_library_picture_then_conversion_uses_the_file() -> Result<()> {
    if !has_conversion_tools(&[])? {
        return Ok(());
    }
    let f = Fixture::new()?;
    f.video(&[
        "-f",
        "lavfi",
        "-i",
        "color=gray:s=320x180:r=8:d=1",
        "-c:v",
        "mpeg4",
        "-threads",
        "1",
        "picture.mkv",
    ])?;
    let mut movie = f.host.db.all()?.remove(0);
    // Deliberately distinct so the source of the answer is observable.
    movie.file_video_width = Some(1920);
    movie.file_video_height = Some(800);
    movie.duration_seconds = Some(60);
    f.host.db.save(&movie)?;
    f.host.db.set_setting("audioLanguages", "ja,en")?;
    let original = |quality, network| {
        let reply =
            f.ask(json!({"type":"watch","id":"picture.mkv","quality":quality,"network":network}));
        assert_eq!(reply["kind"], "file");
        assert_eq!(reply["quality"], "original");
        assert_eq!(reply["convertible"], false);
        assert!(reply["note"].is_null());
        assert_eq!(reply["tracks"]["audio"], json!(["ja", "en"]));
        assert_eq!(reply["width"], 1920);
        assert_eq!(reply["height"], 800);
        assert_eq!(reply["durationMs"], 60000);
        assert_eq!(
            reply["qualities"],
            json!(["original", "1080p", "720p", "480p"])
        );
    };
    original("original", "away");
    original("auto", "home");

    let mut request = json!({"type":"watch","id":"picture.mkv","quality":"720p"});
    let fallback = f.ask(request.clone());
    assert_eq!(fallback["kind"], "file");
    assert_eq!(fallback["convertible"], true);
    request["convertAnyway"] = json!(true);
    let conversion = f.watch("device", request);
    assert_eq!(conversion["quality"], "480p");
    assert_eq!(conversion["durationMs"], 1000);
    original("auto", "home");
    Ok(())
}

#[test]
fn unsized_original_uses_the_probe_and_picks_up_a_replaced_file() -> Result<()> {
    if !has_conversion_tools(&[])? {
        return Ok(());
    }
    let f = Fixture::new()?;
    for (size, width, height) in [("320x180", 320, 180), ("640x360", 640, 360)] {
        f.video(&[
            "-y",
            "-f",
            "lavfi",
            "-i",
            &format!("color=gray:s={size}:r=8:d=1"),
            "-c:v",
            "mpeg4",
            "-threads",
            "1",
            "next.mkv",
        ])?;
        let reply = f.ask(json!({"type":"watch","id":"next.mkv","network":"home"}));
        assert_eq!(reply["kind"], "file");
        assert_eq!(reply["width"], width);
        assert_eq!(reply["height"], height);
        assert_eq!(reply["durationMs"], 1000);
        assert_eq!(reply["qualities"], json!(["original", "480p"]));
        f.ask(json!({"type":"stream-stop"}));
    }
    Ok(())
}
