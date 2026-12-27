//! Watch replies and the media pieces a phone or TV actually receives.
use super::*;
use std::fs;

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
    segment(3, 0x16, &[1, 64, 0, 180, 16, 0, 2, 0, 0, 0, 0]);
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
        "color=black:s=320x180:r=12:d=4",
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
