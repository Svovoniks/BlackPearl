//! A small, original PGS track for the end-to-end OCR check. FFmpeg
//! decodes PGS but does not encode it, so construct simple display sets.
use super::tool;
use std::path::Path;

fn segment(data: &mut Vec<u8>, second: u16, kind: u8, bytes: &[u8]) {
    data.extend(b"PG");
    let time = (u32::from(second) * 90_000).to_be_bytes();
    data.extend(time);
    data.extend(time);
    data.push(kind);
    data.extend(u16::try_from(bytes.len()).unwrap().to_be_bytes());
    data.extend(bytes);
}

pub(super) fn create(path: &Path, paired: bool) {
    let mut data = vec![];
    const WIDTH: u16 = 930;
    const HEIGHT: u16 = 48;
    let lines = [
        "I went to the station for the first time today",
        "I was very glad to see you there this morning",
        "The children kept walking all the way into town",
        "My sister really wants to visit us on Sunday",
        "The trees are just starting to flower in the garden",
        "The little dog ran quickly across the street",
        "The sun is setting now and we need to head home",
        "We will see you tomorrow evening at my house",
    ];
    // On the same 960x540 canvas, exercise both ordinary dialogue and
    // two objects at once (a sign at the top and dialogue at the bottom).
    let positions: &[u16] = if paired { &[20, 472] } else { &[472] };
    let count = positions.len() as u8;
    for (index, group) in lines.chunks_exact(positions.len()).enumerate() {
        let start = 3 * index as u16 + 1;
        let mut composition = vec![3, 192, 2, 28, 16, 0, start as u8, 128, 0, 0, count];
        let mut window = vec![count];
        for (id, &y) in positions.iter().enumerate() {
            let id = id as u8;
            composition.extend([0, id, id, 0, 0, 15]);
            composition.extend(y.to_be_bytes());
            window.extend([id, 0, 15]);
            window.extend(y.to_be_bytes());
            window.extend(WIDTH.to_be_bytes());
            window.extend(HEIGHT.to_be_bytes());
        }
        segment(&mut data, start, 0x16, &composition);
        segment(&mut data, start, 0x17, &window);
        // Palette index 1 is transparent and index 2 is opaque white.
        segment(
            &mut data,
            start,
            0x14,
            &[0, 0, 1, 16, 128, 128, 0, 2, 235, 128, 128, 255],
        );
        for (id, line) in group.iter().enumerate() {
            let filter = format!(
                "color=c=black:s={WIDTH}x{HEIGHT},drawtext=text={line}:fontsize=30:fontcolor=white:x=(w-tw)/2:y=(h-th)/2,format=gray"
            );
            let output = tool("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    &filter,
                    "-frames:v",
                    "1",
                    "-threads",
                    "1",
                    "-f",
                    "rawvideo",
                    "pipe:1",
                ])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            // Uncompressed runs of non-zero palette indices, 0,0 ends a row.
            let mut object = vec![0, id as u8, 0, 192];
            let length = (u32::from(WIDTH) + 2) * u32::from(HEIGHT) + 4;
            object.extend(&length.to_be_bytes()[1..]);
            object.extend(WIDTH.to_be_bytes());
            object.extend(HEIGHT.to_be_bytes());
            for row in output.stdout.chunks_exact(usize::from(WIDTH)) {
                object.extend(row.iter().map(|&v| if v > 128 { 2 } else { 1 }));
                object.extend([0, 0]);
            }
            segment(&mut data, start, 0x15, &object);
        }
        segment(&mut data, start, 0x80, &[]);
        composition.truncate(11);
        composition[6] += 1;
        composition[7] = 0;
        composition[10] = 0;
        segment(&mut data, start + 1, 0x16, &composition);
        segment(&mut data, start + 1, 0x80, &[]);
    }
    let subtitles = path.with_extension("sup");
    std::fs::write(&subtitles, data).unwrap();
    let status = tool("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=s=960x540:r=5:d=26",
            "-i",
        ])
        .arg(&subtitles)
        .args([
            "-map", "0:v", "-map", "1:s", "-threads", "1", "-c:v", "ffv1", "-c:s", "copy",
        ])
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success());
}

// FFmpeg can encode DVD subtitle packets in an MPEG program stream, but
// cannot write the companion VobSub seek index. Build it from packet offsets.
pub(super) fn create_vobsub_pair(video: &Path) {
    use std::fmt::Write;
    create(video, false);
    let sub = video.with_extension("sub");
    let output = tool("ffmpeg")
        .args(["-nostdin", "-v", "error", "-fix_sub_duration", "-i"])
        .arg(video)
        .args(["-map", "0:s", "-map", "0:s", "-c:s", "dvdsub", "-f", "vob"])
        .arg(&sub)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let packets = tool("ffprobe")
        .args([
            "-v",
            "error",
            "-f",
            "mpeg",
            "-show_entries",
            "packet=stream_index,pts_time,pos",
            "-of",
            "json",
        ])
        .arg(&sub)
        .output()
        .unwrap();
    assert!(packets.status.success());
    let probe: serde_json::Value = serde_json::from_slice(&packets.stdout).unwrap();
    let mut idx =
        String::from("# VobSub index file, v7 (do not modify this line!)\nsize: 960x540\n");
    // The first stream needs OCR. The second declares French, so its
    // language should come from the index even though its pixels match.
    for (stream, lang) in ["--", "fr"].into_iter().enumerate() {
        writeln!(idx, "id: {lang}, index: {stream}").unwrap();
        let mut count = 0;
        for packet in probe["packets"].as_array().unwrap() {
            if packet["pts_time"].is_null() || packet["stream_index"] != stream {
                continue;
            }
            let offset = packet["pos"].as_str().unwrap().parse::<u64>().unwrap() / 2048 * 2048;
            writeln!(
                idx,
                "timestamp: 00:00:{:02}:000, filepos: {offset:09x}",
                3 * count + 1
            )
            .unwrap();
            count += 1;
        }
        assert_eq!(count, 8);
    }
    std::fs::write(video.with_extension("idx"), idx).unwrap();
}
