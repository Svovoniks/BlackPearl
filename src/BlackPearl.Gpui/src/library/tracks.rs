use super::names::{extension, stem};
use super::*;
use std::process::Stdio;

pub(super) mod container;

pub(crate) fn language(s: &str) -> Option<&'static str> {
    use isolang::Language;
    let input = s.trim().split(['-', '_']).next()?.to_lowercase();
    let canonical = match input.as_str() {
        "fre" => "fra",
        "ger" => "deu",
        "arm" => "hye",
        "chi" => "zho",
        "cze" => "ces",
        "dut" => "nld",
        "gre" => "ell",
        "rum" => "ron",
        "slo" => "slk",
        "wel" => "cym",
        "alb" => "sqi",
        "baq" => "eus",
        "bur" => "mya",
        "geo" => "kat",
        "ice" => "isl",
        "mac" => "mkd",
        "may" => "msa",
        "per" => "fas",
        "tib" => "bod",
        "nob" | "nb" => "no",
        "und" | "zxx" | "mul" | "mis" => return None,
        other => other,
    };
    let lang = if canonical.len() == 2 {
        Language::from_639_1(canonical)
    } else if canonical.len() == 3 {
        Language::from_639_3(canonical)
    } else {
        {
            let mut english = canonical.to_owned();
            english.get_mut(..1)?.make_ascii_uppercase();
            Language::from_name(&english)
        }
    }?;
    Some(lang.to_639_1().unwrap_or_else(|| lang.to_639_3()))
}

pub(crate) fn subtitle_language(file: &Path) -> Option<&'static str> {
    for token in stem(file)
        .split(['.', '_'])
        .skip(1)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        let word = token.trim().to_lowercase();
        if word.chars().all(|c| c.is_ascii_digit())
            || matches!(
                word.as_str(),
                "forced"
                    | "sdh"
                    | "cc"
                    | "hi"
                    | "default"
                    | "full"
                    | "signs"
                    | "songs"
                    | "sub"
                    | "subs"
                    | "subtitle"
                    | "subtitles"
                    | "dialog"
                    | "dialogue"
                    | "commentary"
                    | "foreign"
            )
        {
            continue;
        }
        return language(&word);
    }
    None
}

fn is_subtitle(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "idx"
            | "sub"
            | "srt"
            | "ssa"
            | "ass"
            | "smi"
            | "utf"
            | "utf8"
            | "utf-8"
            | "rt"
            | "aqt"
            | "txt"
            | "usf"
            | "jss"
            | "cdg"
            | "psb"
            | "mpsub"
            | "mpl2"
            | "pjs"
            | "dks"
            | "stl"
            | "vtt"
            | "sbv"
            | "ttml"
    )
}

fn subtitles_in(folder: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            (is_subtitle(&path) && entry.file_type().is_ok_and(|ty| ty.is_file())).then_some(path)
        })
}

pub(crate) fn subtitle_files(file: &Path) -> Vec<PathBuf> {
    let Some(dir) = file.parent() else {
        return vec![];
    };
    let prefix = normalized(stem(file));
    let mut files = Vec::new();
    for folder in [dir.to_owned(), dir.join("Subtitles"), dir.join("Subs")] {
        files.extend(
            subtitles_in(&folder).filter(|path| normalized(stem(path)).starts_with(&prefix)),
        );
    }
    // Pair only siblings. A DVD index can use a different letter case
    // from its .sub data, even on a case-sensitive filesystem.
    let key = |path: &Path| path.with_file_name(stem(path).to_lowercase());
    let indexes = files
        .iter()
        .filter(|path| extension(path) == "idx")
        .map(|path| key(path))
        .collect::<std::collections::HashSet<_>>();
    files.retain(|path| extension(path) != "sub" || !indexes.contains(&key(path)));
    files.sort();
    files
}

#[derive(Default)]
pub(super) struct Sidecars(HashMap<PathBuf, Vec<(String, Option<&'static str>)>>);

impl Sidecars {
    pub(super) fn list(&mut self, file: &Path, mut files: Option<&mut local::Files>) -> String {
        let Some(dir) = file.parent() else {
            return String::new();
        };
        let names = self.0.entry(dir.to_owned()).or_insert_with(|| {
            let mut names = Vec::new();
            for folder in [dir.to_owned(), dir.join("Subtitles"), dir.join("Subs")] {
                let name = |p: &Path| (normalized(stem(p)), subtitle_language(p));
                if let Some(files) = files.as_deref_mut() {
                    names.extend(
                        files
                            .entries(&folder)
                            .iter()
                            .filter(|p| is_subtitle(p))
                            .map(|p| name(p)),
                    );
                } else {
                    // Backfill has no scan listing to reuse. Skip parsing
                    // episode numbers and unrelated filenames in this pass.
                    names.extend(subtitles_in(&folder).map(|p| name(&p)));
                }
            }
            names.sort_unstable();
            names
        });
        let prefix = normalized(stem(file));
        let start = names.partition_point(|(key, _)| key < &prefix);
        let mut result = Vec::new();
        for (_, language) in names[start..]
            .iter()
            .take_while(|(key, _)| key.starts_with(&prefix))
        {
            let code = language.unwrap_or("und");
            if !result.contains(&code) {
                result.push(code);
            }
        }
        result.join(";")
    }
}

pub(super) fn key_for(path: &str, size: i64, ticks: i64) -> String {
    hash(&format!("{}|{size}|{ticks}|5", path.to_uppercase()))[..24].to_owned()
}

pub(super) fn file_key(item: &MediaItem) -> Option<String> {
    Some(key_for(&item.path, item.file_size?, item.file_write_time?))
}

fn current_file(path: &Path) -> Result<String> {
    let metadata = path.metadata()?;
    Ok(key_for(
        &path.to_string_lossy(),
        metadata.len() as i64,
        scan::ticks(metadata.modified()?),
    ))
}

// The player numbers audio and subtitles separately from one. The desktop
// database uses zero-based stream indexes in the whole container. Never guess
// a stream ID when a media header has not been read yet.
fn embedded_track(list: &str, prefix: char, ordinal: i64) -> Option<(&str, &str)> {
    let index = usize::try_from(ordinal.checked_sub(1)?).ok()?;
    list.split(';')
        .filter_map(|s| s.split_once('='))
        .filter(|(id, _)| id.starts_with(prefix))
        .nth(index)
}

// Old Rust scans stored FFmpeg's implied English in trackList. Keep the
// existing file key so that migrating a list preserves the detections.
pub(super) fn needs_headers(path: &Path, key: &str, settings: &HashMap<String, String>) -> bool {
    container::version(path).is_some_and(|version| {
        settings
            .get(&format!("trackHeader:{key}"))
            .map(String::as_str)
            != Some(version)
    })
}

pub(super) fn save_list(db: &Connection, path: &str, key: &str, list: &str) -> Result<()> {
    store::put(db, &format!("trackList:{key}"), list)?;
    store::put(db, &format!("trackLanguageFile:{key}"), path)?;
    if let Some(version) = container::version(Path::new(path)) {
        store::put(db, &format!("trackHeader:{key}"), version)?;
    }
    Ok(())
}

// Called only by background workers. A file can be played or opened in
// Details before the post-startup pass has reached its old cache entry.
pub(super) fn refresh_headers(db: &mut Connection, path: &Path, key: &str) -> Result<bool> {
    let Some(version) = container::version(path) else {
        return Ok(false);
    };
    if store::setting(db, &format!("trackHeader:{key}"))?.as_deref() == Some(version) {
        return Ok(false);
    }
    let Some(tags) = container::read(path) else {
        return Ok(false);
    };
    if current_file(path).as_deref().ok() != Some(key) {
        return Ok(false);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    save_list(&tx, &path.to_string_lossy(), key, &tags.list())?;
    tx.commit()?;
    Ok(true)
}

// Phone conversions already know FFmpeg's absolute stream indexes. The old
// desktop stored detections under container positions, even before a track
// list was cached. New detections can also precede a scan and use ordinals.
#[derive(Default)]
pub(crate) struct ConversionLanguages {
    headers: container::Headers,
    detected: HashMap<String, String>,
    ordinals: BTreeMap<String, String>,
}

impl ConversionLanguages {
    pub(crate) fn get<'a>(
        &'a self,
        audio: bool,
        count: usize,
        index: usize,
        stream: u64,
        probe: Option<&'a str>,
    ) -> Option<&'a str> {
        let (id, tag) = self
            .headers
            .track(audio, count, index)
            .map_or((stream, probe), |track| {
                (track.position, track.language.as_deref())
            });
        if tag.and_then(language).is_some() {
            return tag;
        }
        let prefix = if audio { 'a' } else { 's' };
        self.detected
            .get(&format!("{prefix}{id}"))
            .or_else(|| self.ordinals.get(&format!("{prefix}{}", index + 1)))
            .and_then(|s| language(s))
    }
}

impl Library {
    pub(crate) fn conversion_languages(&self, path: &Path) -> ConversionLanguages {
        let mut result = ConversionLanguages {
            headers: container::read(path).unwrap_or_default(),
            ..Default::default()
        };
        // Read one file's cache in one connection, without trusting the file
        // size, timestamp or ffprobe language defaults from an earlier scan.
        if let (Ok(key), Ok(db)) = (current_file(path), self.connect()) {
            result.ordinals =
                store::get_json(&db, &format!("trackOrdinals:{key}")).unwrap_or_default();
            let prefix = format!("trackLanguage:{key}:");
            if let Ok(mut query) = db.prepare("SELECT key,value FROM settings WHERE key GLOB ?1")
                && let Ok(rows) = query.query_map([format!("{prefix}*")], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
            {
                for (name, code) in rows.flatten() {
                    if let Some(id) = name.strip_prefix(&prefix) {
                        result.detected.insert(id.to_owned(), code);
                    }
                }
            }
        }
        result
    }

    pub fn cache_track_language(
        &self,
        path: &Path,
        audio: bool,
        ordinal: i64,
        detected: Option<&str>,
    ) -> Result<()> {
        ensure!(ordinal > 0, "Embedded track positions start at 1");
        let key = current_file(path)?;
        let mut db = self.connect()?;
        refresh_headers(&mut db, path, &key)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prefix = if audio { 'a' } else { 's' };
        let list = store::setting(&tx, &format!("trackList:{key}"))?.unwrap_or_default();
        let value = detected.and_then(language).unwrap_or_default();
        if let Some((id, _)) = embedded_track(&list, prefix, ordinal) {
            store::put(&tx, &format!("trackLanguage:{key}:{id}"), value)?;
        } else {
            let field = format!("trackOrdinals:{key}");
            let mut saved = store::get_json::<BTreeMap<String, String>>(&tx, &field)?;
            saved.insert(format!("{prefix}{ordinal}"), value.to_owned());
            store::put(&tx, &field, &serde_json::to_string(&saved)?)?;
        }
        store::put(
            &tx,
            &format!("trackLanguageFile:{key}"),
            &path.to_string_lossy(),
        )?;
        Ok(tx.commit()?)
    }

    pub fn track_language(&self, path: &Path, audio: bool, ordinal: i64) -> Result<Option<String>> {
        ensure!(ordinal > 0, "Embedded track positions start at 1");
        let key = current_file(path)?;
        let mut db = self.connect()?;
        refresh_headers(&mut db, path, &key)?;
        let prefix = if audio { 'a' } else { 's' };
        if let Some(list) = store::setting(&db, &format!("trackList:{key}"))?
            && let Some((id, tag)) = embedded_track(&list, prefix, ordinal)
        {
            if !tag.is_empty() {
                return Ok(Some(tag.to_owned()));
            }
            if let Some(detected) = store::setting(&db, &format!("trackLanguage:{key}:{id}"))? {
                return Ok(Some(detected));
            }
        }
        let saved =
            store::get_json::<BTreeMap<String, String>>(&db, &format!("trackOrdinals:{key}"))?;
        Ok(saved.get(&format!("{prefix}{ordinal}")).cloned())
    }
}

pub(super) fn resolve(item: &mut MediaItem, settings: &HashMap<String, String>) {
    if item.is_music() || item.is_virtual {
        return;
    }
    let binding = settings.get(&format!("trackIndex:{}", item.id));
    item.track_file_missing =
        binding.and_then(|s| s.strip_prefix("missing:")) == Some(item.path.as_str());
    if item.track_file_missing {
        // Search could not stat this file. An old list (even an empty one)
        // cannot tell us anything about the tracks present on disk now.
        return;
    }
    let append = |list: &mut Vec<String>, lang: &str| {
        if !lang.is_empty() && lang != "und" && !list.iter().any(|v| v == lang) {
            list.push(lang.to_owned());
        }
    };
    let stamp = file_key(item);
    let indexed = binding
        .and_then(|s| s.split_once(':'))
        .filter(|(source, key)| {
            *source == stamp.as_deref().unwrap_or_default()
                && settings.get(&format!("trackLanguageFile:{key}")) == Some(&item.path)
        })
        .map(|(_, key)| key.to_owned());
    let key = indexed.or(stamp).or_else(|| {
        settings
            .get(&format!("trackFileByPath:{}", item.path))
            .filter(|s| !s.is_empty())
            .cloned()
    });
    let sidecars = settings.get(&format!("sidecars:{}", item.id));
    let path = Path::new(&item.path);
    // A checked file can have no track reader (e.g. AVI). Core still
    // resolves its subtitle filter from the completed directory listing.
    item.sidecars_checked = sidecars.is_some();
    item.needs_track_headers = sidecars.is_none()
        || key.as_ref().map_or_else(
            || container::version(path).is_some(),
            |key| needs_headers(path, key, settings),
        );
    // Other formats contribute only sidecar names to Search. A scan can
    // retain their ffprobe data for playback separately from Search.
    if let Some(key) = key.filter(|_| container::version(path).is_some()) {
        let ordinals = settings
            .get(&format!("trackOrdinals:{key}"))
            .and_then(|raw| serde_json::from_str::<BTreeMap<String, String>>(raw).ok())
            .unwrap_or_default();
        let mut add = |prefix, value: &str| match prefix {
            'a' => append(&mut item.audio_languages, value),
            's' => {
                item.has_subtitles = true;
                append(&mut item.subtitle_languages, value);
            }
            _ => (),
        };
        if let Some(tracks) = settings.get(&format!("trackList:{key}")) {
            item.tracks_known = true;
            let (mut audio, mut subtitles) = (0, 0);
            for entry in tracks.split(';') {
                let Some((track, tag)) = entry.split_once('=') else {
                    continue;
                };
                let (prefix, number) = match track.chars().next() {
                    Some('a') => ('a', &mut audio),
                    Some('s') => ('s', &mut subtitles),
                    _ => continue,
                };
                *number += 1;
                let value = if tag.is_empty() {
                    settings
                        .get(&format!("trackLanguage:{key}:{track}"))
                        .or_else(|| ordinals.get(&format!("{prefix}{number}")))
                        .map(String::as_str)
                        .unwrap_or_default()
                } else {
                    tag
                };
                add(prefix, value);
            }
        } else {
            for (track, value) in ordinals {
                if let Some(prefix) = track.chars().next() {
                    add(prefix, &value);
                }
            }
        }
    }
    if let Some(sidecars) = sidecars.filter(|v| !v.is_empty()) {
        item.has_subtitles = true;
        for language in sidecars.split(';') {
            append(&mut item.subtitle_languages, language);
        }
    }
}

/// Probe local media on the scan or backfill worker. Restrict ffprobe to
/// local containers and files, never playlist URLs or network protocols.
pub(super) fn probe(item: &mut MediaItem) -> Option<String> {
    if item.file_size.unwrap_or_default() < 512 {
        return None;
    }
    let mut command = crate::media_tools::command("ffprobe");
    let output = command
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            "matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,flv,avi,mpeg,mpegts,asf,ogg",
            "-probesize",
            "3000000",
            "-analyzeduration",
            "3000000",
            "-of",
            "json",
            "-show_entries",
            "format=duration:stream=index,codec_type,width,height:stream_tags=language:stream_disposition=attached_pic",
            "-i",
        ])
        .arg(&item.path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let data: Value = serde_json::from_slice(&output.stdout).ok()?;
    let duration = data["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s > 0.);
    item.file_runtime_minutes = Some(duration.map_or(0, |s| (s / 60.).round().max(1.) as i32));
    if let Some(seconds) = duration {
        item.duration_seconds = Some(seconds.round().max(1.) as i32);
    }
    let mut encoded = Vec::new();
    for stream in data["streams"].as_array()? {
        let prefix = match stream["codec_type"].as_str() {
            Some("video") => {
                if item.file_video_width.is_none()
                    && stream["disposition"]["attached_pic"].as_i64() != Some(1)
                    && let (Some(width), Some(height)) =
                        (stream["width"].as_i64(), stream["height"].as_i64())
                    && width > 0
                    && height > 0
                {
                    item.file_video_width = Some(width.min(i32::MAX as i64) as i32);
                    item.file_video_height = Some(height.min(i32::MAX as i64) as i32);
                }
                continue;
            }
            Some("audio") => 'a',
            Some("subtitle") => 's',
            _ => continue,
        };
        let lang = stream["tags"]["language"]
            .as_str()
            .and_then(language)
            .unwrap_or_default();
        let id = stream["index"].as_i64()?;
        encoded.push(format!("{prefix}{id}={lang}"));
    }
    // A readable container with no video is different from an offline file.
    item.file_video_width.get_or_insert(0);
    item.file_video_height.get_or_insert(0);
    Some(
        container::read(Path::new(&item.path))
            .map_or_else(|| encoded.join(";"), |tags| tags.list()),
    )
}
