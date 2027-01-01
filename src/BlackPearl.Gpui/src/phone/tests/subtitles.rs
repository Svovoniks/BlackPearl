//! Watch replies and the media pieces a phone or TV actually receives.
use super::*;
use std::fs;

#[test]
fn advertised_tail_remains_readable_when_the_last_frame_is_in_the_previous_piece() -> Result<()> {
    if !has_conversion_tools(&[])? {
        return Ok(());
    }
    let f = Fixture::new()?;
    let _out = f.host.test_tv("tv", "first");
    let mut packet = [0xff; 188];
    packet[..4].copy_from_slice(&[0x47, 0x1f, 0xff, 0x10]);
    let padding = packet.repeat(2);
    for (name, seconds, ms) in [("tail.mp4", "12.010", 12010), ("short.mp4", "7.6", 12000)] {
        f.video(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=24:duration=12",
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=460:sample_rate=48000:duration={seconds}"),
            "-c:v",
            "libx264",
            "-threads",
            "1",
            "-preset",
            "ultrafast",
            "-crf",
            "1",
            "-c:a",
            "aac",
            name,
        ])?;
        let last = (ms - 1) / 4000;
        for client in ["device", "tv"] {
            let response = f.watch(
                client,
                json!({"type":"watch","id":name,"quality":"480p","convertAnyway":true}),
            );
            let id = response["streamId"].as_str().unwrap();
            assert_eq!(response["segments"], last + 1);
            let read = |index| {
                f.host
                    .media
                    .read(client, &format!("stream/{id}/{index}"), 0, 262144)
            };
            assert!(read(last + 1).is_none());
            let (length, bytes) = read(last).expect("advertised video piece");
            if name == "tail.mp4" {
                assert_eq!(length, 376);
                assert_eq!(bytes, padding);
            } else {
                // The picture can still be playing after the audio ends.
                assert!(length > 376);
            }
            for i in 0..last {
                assert!(read(i).expect("video before the tail").0 > 376);
            }
        }
        let sound = &f.host.sound;
        let notices = watch::channel(None).0;
        sound.sync(
            Some((f.root.path().join(name), Some(0), ms, 100, true)),
            false,
        );
        sound.listen("device", "Phone", 1, true, &notices);
        let response = notices.borrow().clone().unwrap();
        let id = response["stream"]["streamId"].as_str().unwrap();
        let read = |n| sound.read("device", &format!("stream/{id}/{n}"), 0, 262144);
        assert!(read(last + 1).is_none());
        assert_eq!(read(last).expect("advertised audio piece").1, padding);
        assert_eq!(notices.borrow().as_ref().unwrap()["on"], true);
        for i in 0..last {
            assert!(read(i).expect("audio before the tail").0 > 376);
        }
    }
    Ok(())
}

#[test]
fn transport_stream_has_no_gaps_between_independently_requested_pieces() -> Result<()> {
    if !has_conversion_tools(&[])? {
        return Ok(());
    }
    let f = Fixture::new()?;
    f.video(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=24",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=460:sample_rate=48000",
        "-t",
        "24",
        "-c:v",
        "libx264",
        "-threads",
        "1",
        "-preset",
        "veryfast",
        "-g",
        "120",
        "-c:a",
        "aac",
        "source.ts",
    ])?;
    let _out = f.host.test_tv("tv", "first");
    for client in ["device", "tv"] {
        let reply = f.watch(
            client,
            json!({"type":"watch","id":"source.ts","quality":"480p","convertAnyway":true}),
        );
        let id = reply["streamId"].as_str().unwrap();
        let mut frames = [0; 6];
        let mut starts = [0.; 6];
        let mut pieces = vec![Vec::new(); 6];
        // Sequential playback, then seeks beyond the decoder lead-in.
        for i in [0, 1, 2, 5, 3, 4] {
            let resource = format!("stream/{id}/{i}");
            let mut bytes = Vec::new();
            loop {
                let (length, chunk) = f
                    .host
                    .media
                    .read(client, &resource, bytes.len() as u64, 262144)
                    .unwrap();
                assert!(!chunk.is_empty());
                bytes.extend(chunk);
                if bytes.len() as u64 >= length {
                    break;
                }
            }
            let path = f.root.path().join("piece.ts");
            fs::write(&path, &bytes)?;
            pieces[i] = bytes;
            let result = crate::media_tools::command("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "v:0",
                    "-count_frames",
                    "-show_entries",
                    "stream=start_time,nb_read_frames",
                    "-of",
                    "json",
                ])
                .arg(path)
                .output()?;
            let probe: Value = serde_json::from_slice(&result.stdout)?;
            let video = &probe["streams"][0];
            frames[i] = video["nb_read_frames"].as_str().unwrap().parse::<u32>()?;
            starts[i] = video["start_time"].as_str().unwrap().parse::<f64>()?;
        }
        assert_eq!(frames, [96; 6], "{client} starts {starts:?}");
        crate::media_tools::check_tone(&pieces)?;
        for pair in starts.windows(2) {
            assert!(
                (pair[1] - pair[0] - 4.).abs() < 0.001,
                "{client} starts {starts:?}"
            );
        }
    }
    Ok(())
}

// FFmpeg only decodes PGS. Write one display set for a 32 x 16 white
// rectangle at (144, 132) on a 320 x 180 canvas, followed by a clear.
fn picture() -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut segment = |second: u32, kind, data: &[u8]| {
        bytes.extend(b"PG");
        let time = (second * 90_000).to_be_bytes();
        bytes.extend(time);
        bytes.extend(time);
        bytes.push(kind);
        bytes.extend((data.len() as u16).to_be_bytes());
        bytes.extend(data);
    };
    segment(
        1,
        0x16,
        &[
            1, 64, 0, 180, 16, 0, 1, 128, 0, 0, 1, 0, 0, 0, 0, 0, 144, 0, 132,
        ],
    );
    segment(1, 0x17, &[1, 0, 0, 144, 0, 132, 0, 32, 0, 16]);
    segment(1, 0x14, &[0, 0, 1, 235, 128, 128, 255]);
    let mut object = vec![0, 0, 0, 192, 0, 0, 84, 0, 32, 0, 16];
    object.extend([0, 0xa0, 1, 0, 0].repeat(16)); // One opaque run per row.
    segment(1, 0x15, &object);
    segment(1, 0x80, &[]);
    segment(7, 0x16, &[1, 64, 0, 180, 16, 0, 2, 0, 0, 0, 0]);
    segment(3, 0x80, &[]);
    bytes
}

// Every source frame is black. Decode the actual transport stream and
// count bright pixels in a frame 1.5 seconds into the requested piece.
fn ink(f: &Fixture, client: &str, id: &str, piece: u32) -> Result<usize> {
    let (length, bytes) = f
        .host
        .media
        .read(client, &format!("stream/{id}/{piece}"), 0, 262144)
        .unwrap();
    assert_eq!(length as usize, bytes.len());
    fs::write(f.root.path().join("piece.ts"), bytes)?;
    let frame = f.ffmpeg(&[
        "-i",
        "piece.ts",
        "-ss",
        "1.5",
        "-frames:v",
        "1",
        "-pix_fmt",
        "gray",
        "-threads",
        "1",
        "-f",
        "rawvideo",
        "pipe:1",
    ])?;
    assert_eq!(frame.len(), 320 * 180);
    Ok(frame.into_iter().filter(|&p| p > 128).count())
}

#[test]
fn picture_before_subrip_preserves_indexes_and_burns_only_when_selected() -> Result<()> {
    if !has_conversion_tools(&[("-decoders", "pgssub"), ("-demuxers", "sup")])? {
        return Ok(());
    }
    let f = Fixture::new()?;
    fs::write(f.root.path().join("sign.sup"), picture())?;
    fs::write(
        f.root.path().join("text.srt"),
        "1\n00:00:01,000 --> 00:00:03,000\nBonjour\n\n",
    )?;
    f.video(&[
        "-f",
        "lavfi",
        "-i",
        "color=black:s=320x180:r=12:d=8",
        "-f",
        "sup",
        "-i",
        "sign.sup",
        "-i",
        "text.srt",
        "-map",
        "0:v",
        "-map",
        "1:s",
        "-map",
        "2:s",
        "-metadata:s:s:0",
        "language=deu",
        "-metadata:s:s:0",
        "title=Signs",
        "-disposition:s:0",
        "forced",
        "-metadata:s:s:1",
        "language=fra",
        "-metadata:s:s:1",
        "title=Full",
        "-disposition:s:1",
        "default",
        "-c:v",
        "mpeg4",
        "-threads",
        "1",
        "-g",
        "12",
        "-c:s",
        "copy",
        "mixed.mkv",
    ])?;
    let _out = f.host.test_tv("tv", "first");
    for client in ["device", "tv"] {
        let watch = |subtitle| {
            f.watch(client, json!({"type":"watch","id":"mixed.mkv","quality":"480p","convertAnyway":true,"subtitle":subtitle}))
        };
        let stream = watch(0);
        let tracks = stream["subtitleTracks"].as_array().unwrap();
        assert_eq!(tracks.len(), 2, "{client}: {stream}");
        for (index, (codec, language, title, burn)) in [
            ("hdmv_pgs_subtitle", "deu", "Signs", true),
            ("subrip", "fra", "Full", false),
        ]
        .into_iter()
        .enumerate()
        {
            let track = &tracks[index];
            assert_eq!(track["index"], index);
            assert_eq!(track["codec"], codec);
            assert_eq!(track["language"], language);
            assert_eq!(track["title"], title);
            assert_eq!(track["burn"], burn);
        }
        assert_eq!(tracks[0]["forced"], true);
        assert_eq!(tracks[1]["default"], true);
        assert_eq!(stream["subtitleTrack"], 0);
        let id = stream["streamId"].as_str().unwrap();
        assert!(
            f.host
                .media
                .read(client, &format!("subtitle/{id}/0"), 0, 1024)
                .is_none()
        );
        // Request the middle of a long cue first, like a seek into it.
        assert_eq!(ink(&f, client, id, 1)?, 32 * 16);
        assert_eq!(ink(&f, client, id, 0)?, 32 * 16);

        let file = watch(1);
        assert_eq!(file["subtitleTrack"], 1);
        let id = file["streamId"].as_str().unwrap();
        let (_, bytes) = f
            .host
            .media
            .read(client, &format!("subtitle/{id}/1"), 0, 1024)
            .unwrap();
        let text = String::from_utf8(bytes)?;
        assert!(
            text.contains("00:00:01,000 --> 00:00:03,000") && text.contains("Bonjour"),
            "{text}"
        );
        assert_eq!(ink(&f, client, id, 0)?, 0);

        let off = watch(-1);
        assert_eq!(off["subtitleTrack"], Value::Null);
        assert_eq!(ink(&f, client, off["streamId"].as_str().unwrap(), 0)?, 0);
    }
    Ok(())
}

#[test]
fn ass_with_attached_font_burns_in_the_second_piece_and_plain_ass_is_a_file() -> Result<()> {
    if !has_conversion_tools(&[("-filters", "subtitles")])? {
        return Ok(());
    }
    let f = Fixture::new()?;
    let fonts = [
        (
            PathBuf::from(std::env::var_os("WINDIR").unwrap_or_default()).join("Fonts/arial.ttf"),
            "Arial",
        ),
        (
            PathBuf::from("/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf"),
            "Noto Sans",
        ),
        (
            PathBuf::from("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
            "DejaVu Sans",
        ),
        (
            PathBuf::from("/System/Library/Fonts/Supplemental/Arial.ttf"),
            "Arial",
        ),
    ];
    let (font, family) = fonts
        .iter()
        .find(|(path, _)| path.is_file())
        .expect("a system TrueType font");
    fs::copy(font, f.root.path().join("local.ttf"))?;
    fs::write(f.root.path().join("sign.ass"), format!("[Script Info]
ScriptType: v4.00+
PlayResX: 320
PlayResY: 180

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,{family},28,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1,0,2,10,10,10,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:04.25,0:00:05.75,Default,,0,0,0,,Night Signal
"))?;
    f.video(&[
        "-f",
        "lavfi",
        "-i",
        "color=black:s=320x180:r=12:d=6",
        "-i",
        "sign.ass",
        "-map",
        "0:v",
        "-map",
        "1:s",
        "-metadata:s:s:0",
        "language=jpn",
        "-c:v",
        "mpeg4",
        "-threads",
        "1",
        "-c:s",
        "copy",
        "plain.mkv",
    ])?;
    f.video(&[
        "-i",
        "plain.mkv",
        "-map",
        "0",
        "-c",
        "copy",
        "-attach",
        "local.ttf",
        "-metadata:s:t",
        "mimetype=application/x-truetype-font",
        "Film's [signs], styled.mkv",
    ])?;
    let _out = f.host.test_tv("tv", "first");
    for client in ["device", "tv"] {
        let watch = |id: &str| {
            f.watch(
                client,
                json!({"type":"watch","id":id,"quality":"480p","convertAnyway":true,"subtitle":0}),
            )
        };
        let styled = watch("Film's [signs], styled.mkv");
        assert_eq!(styled["subtitleTracks"][0]["codec"], "ass");
        assert_eq!(styled["subtitleTracks"][0]["burn"], true);
        assert_eq!(styled["subtitleTrack"], 0, "{styled}");
        let id = styled["streamId"].as_str().unwrap();
        assert!(
            f.host
                .media
                .read(client, &format!("subtitle/{id}/0"), 0, 1024)
                .is_none()
        );
        assert!(ink(&f, client, id, 1)? > 0);
        assert_eq!(ink(&f, client, id, 0)?, 0);

        let plain = watch("plain.mkv");
        assert_eq!(plain["subtitleTracks"][0]["burn"], false);
        assert_eq!(plain["subtitleTrack"], 0);
        let id = plain["streamId"].as_str().unwrap();
        let (_, bytes) = f
            .host
            .media
            .read(client, &format!("subtitle/{id}/0"), 0, 65536)
            .unwrap();
        let text = String::from_utf8(bytes)?;
        assert!(text.contains("[Script Info]") && text.contains("Night Signal"));
        assert_eq!(ink(&f, client, id, 1)?, 0);
    }
    Ok(())
}

#[test]
fn text_extraction_and_video_read_work_across_quality_changes() -> Result<()> {
    if !has_conversion_tools(&[])? {
        return Ok(());
    }
    let f = Fixture::new()?;
    fs::write(
        f.root.path().join("cue.srt"),
        "1\n00:00:01,000 --> 00:00:03,000\nExample text\n\n",
    )?;
    f.video(&[
        "-f",
        "lavfi",
        "-i",
        "color=black:s=1280x720:r=12:d=4",
        "-i",
        "cue.srt",
        "-map",
        "0:v",
        "-map",
        "1:s",
        "-c:v",
        "mpeg4",
        "-threads",
        "1",
        "-c:s",
        "srt",
        "source.mkv",
    ])?;
    let watch = |quality: &str| {
        let reply = f.watch(
            "device",
            json!({"type":"watch","id":"source.mkv","quality":quality,"convertAnyway":true}),
        );
        assert_eq!(reply["quality"], quality);
        reply["streamId"].as_str().unwrap().to_owned()
    };
    let media = &f.host.media;
    let first = watch("480p");
    let text = |id: &str| {
        media.subtitle(
            "device",
            &format!("subtitle/{id}/0"),
            0,
            4096,
            &f.host.stopped,
        )
    };
    std::thread::scope(|scope| {
        let started = Instant::now();
        let extracting = scope.spawn(|| text(&first));
        // Before switching streams, let the reader acquire the first one.
        while !media.has_subtitle_job() && !extracting.is_finished() {
            std::thread::sleep(Duration::from_millis(1));
        }
        let clock = Instant::now();
        let data = media
            .read("device", &format!("stream/{first}/0"), 0, 188)
            .unwrap();
        eprintln!("First video piece after {:?}", clock.elapsed());
        assert!(data.0 > 0);
        let next = watch("720p");
        let pending = text(&next);
        let (_, bytes) = extracting.join().unwrap().unwrap().unwrap();
        eprintln!(
            "Text available after {:?} ({} bytes)",
            started.elapsed(),
            bytes.len()
        );
        assert!(String::from_utf8_lossy(&bytes).contains("Example text"));
        let (_, cached) = pending.unwrap_or_else(|_| text(&next).unwrap()).unwrap();
        assert_eq!(cached, bytes);
        assert!(text(&first).unwrap().is_none());
    });
    Ok(())
}

#[test]
fn subtitle_pack_reaches_phone_and_tv_after_embedded_tracks() -> Result<()> {
    if !has_conversion_tools(&[])? {
        return Ok(());
    }
    let f = Fixture::new()?;
    let root = f.root.path();
    let folder = root.join("Subs/Harbor.S01E02");
    fs::create_dir_all(&folder)?;
    fs::write(folder.join("empty.srt"), [])?;
    fs::File::create(folder.join("oversize.srt"))?.set_len(8_388_609)?;
    let cue = "1\n00:00:00,000 --> 00:00:01,000\n";
    fs::write(root.join("source.srt"), format!("{cue}Embedded\n\n"))?;
    fs::write(
        folder.join("2_English.srt"),
        format!("{cue}Second episode\n\n"),
    )?;
    fs::create_dir_all(root.join("Subs/Harbor.S01E01"))?;
    fs::write(
        root.join("Subs/Harbor.S01E01/2_English.srt"),
        format!("{cue}First episode\n\n"),
    )?;
    f.video(&[
        "-f",
        "lavfi",
        "-i",
        "color=s=160x90:r=1:d=2",
        "-i",
        "source.srt",
        "-c:v",
        "mpeg4",
        "-threads",
        "1",
        "-c:s",
        "srt",
        "-metadata:s:s:0",
        "language=deu",
        "Harbor.S01E02.mkv",
    ])?;
    f.host.db.set_setting("subtitleLanguages", "en")?;
    let _out = f.host.test_tv("tv", "first");
    for client in ["device", "tv"] {
        let reply = f.watch(
            client,
            json!({"type":"watch","id":"Harbor.S01E02.mkv",
            "quality":"480p","convertAnyway":true}),
        );
        assert_eq!(reply["subtitleTracks"].as_array().unwrap().len(), 2);
        assert_eq!(reply["subtitleTrack"], 1);
        assert_eq!(reply["subtitleTracks"][1]["title"], "2_English.srt");
        assert_eq!(reply["subtitleTracks"][1]["language"], "en");
        let id = reply["streamId"].as_str().unwrap();
        for (index, line) in ["Embedded", "Second episode"].into_iter().enumerate() {
            let resource = format!("subtitle/{id}/{index}");
            let (_, bytes) = f.host.media.read(client, &resource, 0, 1024).unwrap();
            assert!(String::from_utf8(bytes)?.contains(line));
        }
    }
    Ok(())
}

#[test]
fn downloaded_subtitle_is_selected_by_file_even_after_reordering_or_fallback() -> Result<()> {
    if !has_conversion_tools(&[])? {
        return Ok(());
    }
    let f = Fixture::new()?;
    let root = f.root.path();
    f.video(&[
        "-f",
        "lavfi",
        "-i",
        "color=s=160x90:r=1:d=2",
        "-c:v",
        "mpeg4",
        "-threads",
        "1",
        "Film.mkv",
    ])?;
    let _out = f.host.test_tv("tv", "first");
    let cue = "1\n00:00:00,000 --> 00:00:01,000\n";
    fs::write(root.join("Film.en.srt"), format!("{cue}Original\n\n"))?;
    let fallback = crate::lookup::subs::fallback_dir(root, &root.join("Film.mkv"));
    fs::create_dir_all(&fallback)?;
    let watch = |key: &str| {
        f.watch(
            "tv",
            json!({"type":"watch","id":"Film.mkv","quality":"480p",
        "convertAnyway":true,"subtitle":0,"subtitleKey":key}),
        )
    };
    for (folder, suffix) in [(root, "fr"), (fallback.as_path(), "es")] {
        let path = folder.join(format!("Film.{suffix}.srt"));
        fs::write(&path, format!("{cue}Downloaded {suffix}\n\n"))?;
        let reply = watch(&convert::subtitle_key(&path));
        let index = reply["subtitleTrack"].as_u64().expect("downloaded track") as usize;
        assert_eq!(reply["subtitleTracks"][index]["language"], suffix);
        let id = reply["streamId"].as_str().unwrap();
        let (_, bytes) = f
            .host
            .media
            .read("tv", &format!("subtitle/{id}/{index}"), 0, 1024)
            .unwrap();
        assert!(String::from_utf8(bytes)?.contains(&format!("Downloaded {suffix}")));
    }
    assert!(watch("unknown")["subtitleTrack"].is_null());
    Ok(())
}
