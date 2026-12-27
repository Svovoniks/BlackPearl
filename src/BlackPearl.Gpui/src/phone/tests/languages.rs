use super::*;

#[test]
fn detected_languages_follow_the_pc_into_phone_and_tv_conversions() -> Result<()> {
    if !has_conversion_tools(&[])? {
        return Ok(());
    }
    let f = Fixture::new()?;
    let library = &f.host.db;
    std::fs::write(
        f.root.path().join("short.srt"),
        "1\n00:00:00,000 --> 00:00:01,000\nShort caption\n\n",
    )?;
    f.video(&[
        "-f",
        "lavfi",
        "-i",
        "color=s=160x90:r=1",
        "-f",
        "lavfi",
        "-i",
        "anullsrc",
        "-i",
        "short.srt",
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
        "1",
        "-c:v",
        "mpeg4",
        "-threads",
        "1",
        "-c:a",
        "aac",
        "-c:s",
        "srt",
        "-metadata:s:a:0",
        "language=eng",
        "-metadata:s:s:0",
        "language=deu",
        "-metadata:s:a:1",
        "title=Original",
        "-metadata:s:s:1",
        "title=Full",
        "-disposition:a:0",
        "default",
        "-disposition:s:0",
        "default",
        "languages.mkv",
    ])?;
    let path = f.root.path().join("languages.mkv");
    library.set_setting("audioLanguages", "ja")?;
    library.set_setting("subtitleLanguages", "off")?;
    library.set_setting(
        "subtitleLanguageRules",
        r#"[{"audioLanguage":"ja","languages":["en","off"]}]"#,
    )?;
    let request =
        json!({"type":"watch","id":"languages.mkv","quality":"480p","convertAnyway":true});
    let before = f.watch("device", request.clone());
    assert_eq!(before["audioTrack"], 0);
    assert!(before["subtitleTrack"].is_null());
    assert!(before["audioTracks"][1]["language"].is_null());
    assert!(before["subtitleTracks"][1]["language"].is_null());

    library.cache_track_language(&path, true, 2, Some("ja"))?;
    library.cache_track_language(&path, false, 2, Some("en"))?;
    let _out = f.host.test_tv("tv", "first");
    for client in ["device", "tv"] {
        let stream = f.watch(client, request.clone());
        assert_eq!(stream["audioTrack"], 1, "{client}: {stream}");
        assert_eq!(stream["subtitleTrack"], 1, "{client}: {stream}");
        assert_eq!(stream["audioTracks"][0]["language"], "eng");
        assert_eq!(stream["audioTracks"][1]["language"], "ja");
        assert_eq!(stream["audioTracks"][1]["title"], "Original");
        assert_eq!(stream["subtitleTracks"][0]["language"], "deu");
        assert_eq!(stream["subtitleTracks"][1]["language"], "en");
        assert_eq!(stream["subtitleTracks"][1]["title"], "Full");
    }
    Ok(())
}
