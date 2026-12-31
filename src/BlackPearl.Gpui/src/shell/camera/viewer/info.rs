//! Read original file headers only while the local viewer's Info panel is open.
use super::*;
use exif::{In, Tag};
use serde_json::Value;
use std::{
    fs::File,
    io::{BufReader, Read},
    process::Stdio,
};

pub(super) type Fields = Vec<(&'static str, String)>;

#[derive(Default)]
pub(super) struct Details {
    pub file: Fields,
    pub metadata: Fields,
    pub location: Option<Location>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Location {
    pub lat: f64,
    pub lon: f64,
}

// Keep an unusually long comment or a control character out of the side panel.
fn field(fields: &mut Fields, name: &'static str, text: &str) {
    let mut value = text.trim().chars().filter(|ch| !ch.is_control());
    let mut short = value.by_ref().take(240).collect::<String>();
    if !short.is_empty() {
        if value.next().is_some() {
            short.push('…');
        }
        fields.push((name, short));
    }
}

// Some JPEGs retain GPS tags with empty directions and 0/0 for every
// component. Validate the stored fractions before EXIF formats them as NaN.
fn usable_photo_field(field: &exif::Field) -> bool {
    use exif::Value;
    match &field.value {
        Value::Rational(values) => values.iter().all(|r| r.denom != 0),
        Value::SRational(values) => values.iter().all(|r| r.denom != 0),
        _ => true,
    }
}

fn photo_coordinate(exif: &exif::Exif, field: &exif::Field) -> Option<f64> {
    use exif::Value;
    let (reference, directions, limit) = match field.tag {
        Tag::GPSLatitude => (Tag::GPSLatitudeRef, b"NS", 90.),
        Tag::GPSLongitude => (Tag::GPSLongitudeRef, b"EW", 180.),
        _ => return None,
    };
    let Value::Rational(parts) = &field.value else {
        return None;
    };
    let [degrees, minutes, seconds] = parts.as_slice() else {
        return None;
    };
    let Value::Ascii(hemisphere) = &exif.get_field(reference, In::PRIMARY)?.value else {
        return None;
    };
    let [direction] = hemisphere.first()?.as_slice() else {
        return None;
    };
    let sign = directions.iter().position(|d| d == direction)?;
    let minutes = minutes.to_f64();
    let seconds = seconds.to_f64();
    let value = degrees.to_f64() + minutes / 60. + seconds / 3600.;
    (minutes < 60. && seconds < 60. && value <= limit).then_some(if sign == 0 {
        value
    } else {
        -value
    })
}

fn photo_metadata(path: &Path) -> Option<(Fields, Option<Location>)> {
    let mut file = BufReader::new(File::open(path).ok()?);
    // Standalone TIFF stores the photo in the same container as its EXIF.
    // Avoid reading a potentially huge pixel payload to display a few tags.
    let mut header = [0; 4];
    file.read_exact(&mut header).ok()?;
    use std::io::Seek;
    file.rewind().ok()?;
    let reader = exif::Reader::new();
    let exif = if matches!(&header, b"II*\0" | b"MM\0*") {
        let mut data = Vec::new();
        file.take(4 * 1024 * 1024).read_to_end(&mut data).ok()?;
        reader.read_raw(data)
    } else {
        reader.read_from_container(&mut file)
    }
    .ok()?;
    let mut fields = Fields::new();
    let (mut lat, mut lon) = (None, None);
    for (tag, label) in [
        (Tag::DateTimeOriginal, "Date taken"),
        (Tag::Make, "Camera make"),
        (Tag::Model, "Camera model"),
        (Tag::LensModel, "Lens"),
        (Tag::FNumber, "Aperture"),
        (Tag::ExposureTime, "Exposure"),
        (Tag::PhotographicSensitivity, "ISO"),
        (Tag::FocalLength, "Focal length"),
        (Tag::Flash, "Flash"),
        (Tag::GPSLatitude, "Latitude"),
        (Tag::GPSLongitude, "Longitude"),
        (Tag::ImageDescription, "Description"),
        (Tag::Artist, "Artist"),
        (Tag::Copyright, "Copyright"),
        (Tag::Software, "Software"),
    ] {
        let Some(f) = exif
            .get_field(tag, In::PRIMARY)
            .filter(|f| usable_photo_field(f))
        else {
            continue;
        };
        if matches!(tag, Tag::GPSLatitude | Tag::GPSLongitude) {
            let Some(value) = photo_coordinate(&exif, f) else {
                continue;
            };
            if tag == Tag::GPSLatitude {
                lat = Some(value);
            } else {
                lon = Some(value);
            }
        }
        let text = match &f.value {
            exif::Value::Ascii(parts) if tag != Tag::DateTimeOriginal => {
                String::from_utf8_lossy(parts.first().map_or(&[], Vec::as_slice)).into_owned()
            }
            _ => f.display_value().with_unit(&exif).to_string(),
        };
        field(&mut fields, label, &text);
    }
    Some((fields, lat.zip(lon).map(|(lat, lon)| Location { lat, lon })))
}

fn probe(path: &Path) -> Option<Value> {
    let output = crate::media_tools::command("ffprobe")
        .args([
            "-v", "error", "-protocol_whitelist", "file",
            "-probesize", "3000000", "-analyzeduration", "3000000",
            "-of", "json", "-show_entries",
            "stream=codec_type,codec_name,width,height,avg_frame_rate,channels,sample_rate:stream_disposition=attached_pic:stream_side_data=rotation:stream_tags=creation_time,rotate:format=duration,bit_rate:format_tags=creation_time,title,artist,make,model,encoder,location,com.apple.quicktime.make,com.apple.quicktime.model,com.apple.quicktime.creationdate,com.apple.quicktime.location.ISO6709",
            "-i",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output().ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

fn display_dimensions(stream: &Value) -> Option<(u32, u32)> {
    let width = u32::try_from(stream["width"].as_u64()?).ok()?;
    let height = u32::try_from(stream["height"].as_u64()?).ok()?;
    let rotation = stream["side_data_list"]
        .as_array()
        .and_then(|items| items.iter().find_map(|item| item["rotation"].as_i64()))
        .or_else(|| stream["tags"]["rotate"].as_str()?.parse().ok())
        .unwrap_or(0);
    Some(if rotation.rem_euclid(180) == 90 {
        (height, width)
    } else {
        (width, height)
    })
}

// Phones store signed decimal degrees, sometimes followed by altitude and a
// trailing slash. Never pass an arbitrary location string to the map provider.
fn video_location(text: &str) -> Option<Location> {
    static ISO6709: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^([+-][0-9]{2}(?:\.[0-9]+)?)([+-][0-9]{3}(?:\.[0-9]+)?)(?:[+-][0-9]+(?:\.[0-9]+)?)?/?$").unwrap()
    });
    let captures = ISO6709.captures(text.trim())?;
    let lat = captures[1].parse::<f64>().ok()?;
    let lon = captures[2].parse::<f64>().ok()?;
    (lat.abs() <= 90. && lon.abs() <= 180.).then_some(Location { lat, lon })
}

fn video_metadata(data: &Value, stream: &Value) -> (Fields, Option<Location>) {
    let mut fields = Fields::new();
    let format = &data["format"];
    let tags = &format["tags"];
    if let Some(created) = tags["com.apple.quicktime.creationdate"]
        .as_str()
        .or_else(|| tags["creation_time"].as_str())
        .or_else(|| stream["tags"]["creation_time"].as_str())
    {
        let date = chrono::DateTime::parse_from_rfc3339(created)
            .map(|date| {
                date.with_timezone(&chrono::Local)
                    .format("%d %b %Y, %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_else(|_| created.to_owned());
        field(&mut fields, "Recorded", &date);
    }
    for (label, key, alt) in [
        ("Camera make", "make", "com.apple.quicktime.make"),
        ("Camera model", "model", "com.apple.quicktime.model"),
    ] {
        if let Some(value) = tags[key].as_str().or_else(|| tags[alt].as_str()) {
            field(&mut fields, label, value);
        }
    }
    let mut locations = ["com.apple.quicktime.location.ISO6709", "location"]
        .into_iter()
        .filter_map(|key| tags[key].as_str())
        .filter(|text| !text.trim().is_empty());
    let gps = locations
        .clone()
        .find_map(|text| Some((text, video_location(text)?)));
    if let Some(text) = gps.map(|(text, _)| text).or_else(|| locations.next()) {
        field(&mut fields, "Location", text);
    }
    if let Some(codec) = stream["codec_name"].as_str() {
        field(&mut fields, "Video codec", &codec.to_uppercase());
    }
    if let Some((n, d)) = stream["avg_frame_rate"]
        .as_str()
        .and_then(|s| s.split_once('/'))
        && let (Ok(n), Ok(d)) = (n.parse::<u32>(), d.parse::<u32>())
        && n > 0
        && d > 0
    {
        fields.push((
            "Frame rate",
            format!("{:.2} fps", f64::from(n) / f64::from(d)),
        ));
    }
    if let Some(rate) = format["bit_rate"]
        .as_str()
        .and_then(|s| s.parse::<u64>().ok())
    {
        fields.push(("Bit rate", format!("{} kb/s", rate / 1000)));
    }
    if let Some(audio) = data["streams"]
        .as_array()
        .and_then(|a| a.iter().find(|s| s["codec_type"] == "audio"))
        && let Some(codec) = audio["codec_name"].as_str()
    {
        let mut parts = vec![codec.to_uppercase()];
        if let Some(channels) = audio["channels"].as_u64() {
            parts.push(format!("{channels} ch"));
        }
        if let Some(rate) = audio["sample_rate"].as_str() {
            parts.push(format!("{rate} Hz"));
        }
        field(&mut fields, "Audio", &parts.join(" · "));
    }
    for (label, key) in [
        ("Title", "title"),
        ("Artist", "artist"),
        ("Encoder", "encoder"),
    ] {
        if let Some(text) = tags[key].as_str() {
            field(&mut fields, label, text);
        }
    }
    (fields, gps.map(|(_, location)| location))
}

pub(super) fn read(entry: &Entry, library: &Library) -> Option<Details> {
    entry.validate(library).ok()?;
    let meta = entry.path.metadata().ok()?;
    let mut info = Details::default();
    let fields = &mut info.file;
    if let Some(ext) = entry.path.extension() {
        fields.push(("Format", ext.to_string_lossy().to_uppercase()));
    }
    let photo = entry.kind == Kind::Photo;
    let mut dimensions = if photo {
        image::image_dimensions(&entry.path).ok()
    } else {
        None
    };
    if dimensions.is_none()
        && let Some(data) = probe(&entry.path)
    {
        let stream = data["streams"]
            .as_array()
            .and_then(|a| {
                a.iter()
                    .find(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] != 1)
            })
            .unwrap_or(&Value::Null);
        dimensions = display_dimensions(stream);
        if !photo {
            if let Some(seconds) = data["format"]["duration"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
                && seconds.is_finite()
                && seconds > 0.
            {
                fields.push((
                    "Duration",
                    crate::player::playback_time((seconds * 1000.).round() as i64),
                ));
            }
            (info.metadata, info.location) = video_metadata(&data, stream);
        }
    }
    if let Some((width, height)) = dimensions {
        fields.push(("Dimensions", format!("{width} × {height} px")));
    }
    let bytes = meta.len();
    let size = if bytes >= 1_048_576 {
        format!("{:.2} MiB", bytes as f64 / 1_048_576.)
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.)
    } else {
        format!("{bytes} bytes")
    };
    fields.push(("File size", size));
    if let Ok(date) = meta.modified() {
        fields.push((
            "Modified",
            chrono::DateTime::<chrono::Local>::from(date)
                .format("%d %b %Y, %H:%M")
                .to_string(),
        ));
    }
    if let Some(parent) = entry.path.parent() {
        fields.push(("Folder", parent.display().to_string()));
    }
    if photo {
        (info.metadata, info.location) = photo_metadata(&entry.path).unwrap_or_default();
    }
    Some(info)
}

#[cfg(test)]
mod tests {
    use super::{Location, display_dimensions, photo_metadata, video_location, video_metadata};
    use serde_json::json;

    #[test]
    fn reads_embedded_camera_model_and_handles_files_without_exif() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.tif");
        // Little-endian TIFF with a single ASCII Model entry at offset 26.
        std::fs::write(
            &path,
            b"II*\0\x08\0\0\0\x01\0\x10\x01\x02\0\x06\0\0\0\x1a\0\0\0\0\0\0\0Pearl\0",
        )
        .unwrap();
        assert_eq!(
            photo_metadata(&path).unwrap().0,
            [("Camera model", "Pearl".to_owned())]
        );
        std::fs::write(&path, b"no header").unwrap();
        assert!(photo_metadata(&path).is_none());
    }

    #[test]
    fn photo_gps_skips_invalid_tags_and_keeps_real_zero_coordinates() {
        use exif::{Field, In, Tag, Value, experimental::Writer};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gps.tif");
        let ascii = |text: &str| Value::Ascii(vec![text.as_bytes().to_vec()]);
        let dms = |d, m, s| Value::Rational(vec![(d, 1).into(), (m, 1).into(), (s, 1).into()]);
        let read = |latitude, north, longitude, east| {
            let fields = [
                (Tag::Model, ascii("Camera")),
                (Tag::GPSLatitude, latitude),
                (Tag::GPSLatitudeRef, ascii(north)),
                (Tag::GPSLongitude, longitude),
                (Tag::GPSLongitudeRef, ascii(east)),
            ]
            .map(|(tag, value)| Field {
                tag,
                ifd_num: In::PRIMARY,
                value,
            });
            let mut writer = Writer::new();
            for field in &fields {
                writer.push_field(field);
            }
            writer
                .write(&mut std::fs::File::create(&path).unwrap(), true)
                .unwrap();
            photo_metadata(&path).unwrap()
        };

        let empty = || Value::Rational(vec![(0, 0).into(); 3]);
        let model = ("Camera model", "Camera".to_string());
        for (fields, location) in [
            read(empty(), "", empty(), ""),
            read(empty(), "N", empty(), "E"),
            read(dms(1, 2, 3), "", dms(4, 5, 6), "N"),
            read(dms(90, 0, 1), "S", dms(180, 1, 0), "W"),
            read(dms(0, 60, 0), "N", dms(0, 0, 60), "E"),
        ] {
            assert_eq!(fields.as_slice(), std::slice::from_ref(&model));
            assert_eq!(location, None);
        }
        assert_eq!(read(dms(1, 2, 3), "N", empty(), "W").1, None);
        let (fields, location) = read(dms(0, 0, 0), "N", dms(120, 30, 5), "W");
        assert_eq!(
            fields,
            [
                model,
                ("Latitude", "0 deg 0 min 0 sec N".to_string()),
                ("Longitude", "120 deg 30 min 5 sec W".to_string())
            ]
        );
        assert_eq!(
            location,
            Some(Location {
                lat: 0.,
                lon: -120.5 - 5. / 3600.
            })
        );
        assert_eq!(
            read(dms(12, 30, 0), "S", dms(43, 15, 0), "E").1,
            Some(Location {
                lat: -12.5,
                lon: 43.25
            })
        );
    }

    #[test]
    fn video_gps_accepts_phone_coordinates_but_not_free_form_text() {
        for (key, value) in [
            ("location", "-33.875+151.2500/"),
            (
                "com.apple.quicktime.location.ISO6709",
                "-33.875+151.25+001.12/",
            ),
        ] {
            let data = json!({"format":{"tags":{key:value}}});
            let (fields, location) = video_metadata(&data, &json!({}));
            assert_eq!(fields, [("Location", value.to_owned())]);
            assert_eq!(
                location,
                Some(Location {
                    lat: -33.875,
                    lon: 151.25
                })
            );
        }
        assert_eq!(
            video_location("+00.00-000.0"),
            Some(Location { lat: 0., lon: 0. })
        );
        for invalid in [
            "London",
            "+90.01+010.0",
            "+10.0-181.0/",
            "+20/",
            "+02+009/bad",
        ] {
            assert_eq!(video_location(invalid), None);
        }
    }

    #[test]
    fn info_reports_display_dimensions_for_rotated_videos() {
        let mut stream = json!({"width":1920,"height":1080,"tags":{"rotate":"90"}});
        assert_eq!(display_dimensions(&stream), Some((1080, 1920)));
        for degrees in [-90, 90, 270, 180, 0] {
            stream["side_data_list"] = json!([{}, {"rotation": degrees}]);
            let expected = if matches!(degrees, 180 | 0) {
                (1920, 1080)
            } else {
                (1080, 1920)
            };
            assert_eq!(display_dimensions(&stream), Some(expected));
        }
    }

    #[test]
    fn video_fields_omit_invalid_rates_and_support_phone_tags() {
        let data = json!({"format":{"tags":{"com.apple.quicktime.model":"Phone","title":"  Home\0 "}},
            "streams":[{"codec_type":"audio","codec_name":"aac","channels":2,"sample_rate":"48000"}]});
        let mut stream = json!({"avg_frame_rate":"30000/1001","codec_name":"h264"});
        let (fields, location) = video_metadata(&data, &stream);
        assert_eq!(location, None);
        for (key, value) in [
            ("Frame rate", "29.97 fps"),
            ("Video codec", "H264"),
            ("Audio", "AAC · 2 ch · 48000 Hz"),
            ("Title", "Home"),
            ("Camera model", "Phone"),
        ] {
            assert!(fields.contains(&(key, value.to_owned())));
        }
        stream["avg_frame_rate"] = json!("0/0");
        assert!(
            !video_metadata(&data, &stream)
                .0
                .iter()
                .any(|(label, _)| *label == "Frame rate")
        );
    }
}
