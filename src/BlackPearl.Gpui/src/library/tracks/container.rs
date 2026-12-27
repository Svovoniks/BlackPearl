//! Read only the language fields FFmpeg loses. Matroska defaults an absent
//! language to English. QuickTime language zero has the same ambiguity.
//! Either container may have a BCP 47 tag in addition to the legacy field.
use super::{Path, extension};
use std::{
    fs::File,
    io::{BufReader, Read, Seek},
    ops::Range,
};

pub(super) struct Tag {
    pub position: u64,
    pub language: Option<String>,
}

#[derive(Default)]
pub(crate) struct Headers {
    pub(super) audio: Vec<Tag>,
    pub(super) subtitles: Vec<Tag>,
}

impl Headers {
    pub(super) fn track(&self, audio: bool, count: usize, index: usize) -> Option<&Tag> {
        let tracks = if audio { &self.audio } else { &self.subtitles };
        // Count each kind separately. Never apply a tag to a different
        // stream when a decoder omits a track it cannot play.
        if tracks.len() != count {
            return None;
        }
        tracks.get(index)
    }

    pub(crate) fn language<'a>(
        &'a self,
        audio: bool,
        count: usize,
        index: usize,
        fallback: &'a str,
    ) -> &'a str {
        self.track(audio, count, index)
            .map_or(fallback, |t| t.language.as_deref().unwrap_or_default())
    }

    pub(in crate::library) fn list(&self) -> String {
        let mut tracks = Vec::new();
        for (prefix, tags) in [('a', &self.audio), ('s', &self.subtitles)] {
            for tag in tags {
                let id = tag.position;
                let lang = tag
                    .language
                    .as_deref()
                    .and_then(super::language)
                    .unwrap_or_default();
                tracks.push((id, format!("{prefix}{id}={lang}")));
            }
        }
        tracks.sort_unstable_by_key(|t| t.0);
        tracks
            .into_iter()
            .map(|(_, t)| t)
            .collect::<Vec<_>>()
            .join(";")
    }
}

struct Reader {
    file: BufReader<File>,
    budget: usize,
}

impl Reader {
    fn bytes<const N: usize>(&mut self) -> Option<[u8; N]> {
        let mut bytes = [0; N];
        self.file.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }

    fn text(&mut self, size: u64) -> Option<String> {
        let mut bytes = [0; 64];
        let text = bytes.get_mut(..usize::try_from(size).ok()?)?;
        self.file.read_exact(text).ok()?;
        Some(
            std::str::from_utf8(text)
                .ok()?
                .trim_end_matches('\0')
                .to_owned(),
        )
    }

    // Each element consumes budget before we follow its size. Keep unknown
    // or malformed fields inside their parent and skip media data by seeking.
    fn seek(&mut self, position: u64) -> Option<()> {
        self.budget = self.budget.checked_sub(1)?;
        // Traversal is forward only. Preserve the buffer for adjacent fields.
        let delta = position.checked_sub(self.file.stream_position().ok()?)?;
        self.file.seek_relative(i64::try_from(delta).ok()?).ok()
    }

    fn vint(&mut self, id: bool) -> Option<u64> {
        let [first] = self.bytes()?;
        let extra = first.leading_zeros();
        if extra >= if id { 4 } else { 8 } {
            return None;
        }
        let mut value = u64::from(if id { first } else { first ^ (0x80 >> extra) });
        for _ in 0..extra {
            value = (value << 8) | u64::from(self.bytes::<1>()?[0]);
        }
        if !id && value == (1 << (7 * (extra + 1))) - 1 {
            return Some(u64::MAX);
        }
        Some(value)
    }

    fn element(&mut self, parent: &mut Range<u64>) -> Option<(u64, Range<u64>)> {
        if parent.is_empty() {
            return None;
        }
        self.seek(parent.start)?;
        let id = self.vint(true)?;
        let size = self.vint(false)?;
        let start = self.file.stream_position().ok()?;
        let end = if id == 0x18538067 && size == u64::MAX {
            parent.end
        } else {
            start.checked_add(size)?
        };
        if start > end || end > parent.end {
            return None;
        }
        parent.start = end;
        Some((id, start..end))
    }

    fn matroska(&mut self, mut file: Range<u64>) -> Option<Headers> {
        if self.element(&mut file)?.0 != 0x1a45dfa3 {
            return None;
        }
        let (0x18538067, mut segment) = self.element(&mut file)? else {
            return None;
        };
        let mut entries = loop {
            match self.element(&mut segment)? {
                (0x1654ae6b, tracks) => break tracks,
                (0x1f43b675, _) => return None,
                _ => (),
            }
        };
        let mut result = Headers::default();
        let mut position = 0;
        while !entries.is_empty() {
            let (0xae, mut entry) = self.element(&mut entries)? else {
                continue;
            };
            let (mut kind, mut legacy, mut extended) = (0, None, None);
            while !entry.is_empty() {
                let (field, bytes) = self.element(&mut entry)?;
                let size = bytes.end - bytes.start;
                match field {
                    0x83 if size == 1 => kind = self.bytes::<1>()?[0],
                    0x22b59c => legacy = self.text(size),
                    0x22b59d => extended = self.text(size),
                    _ => (),
                }
            }
            let tag = Tag {
                position,
                language: extended.or(legacy),
            };
            match kind {
                2 => result.audio.push(tag),
                0x11 => result.subtitles.push(tag),
                _ => (),
            }
            position += 1;
        }
        Some(result)
    }

    fn mp4_box(&mut self, parent: &mut Range<u64>) -> Option<([u8; 4], Range<u64>)> {
        self.seek(parent.start)?;
        let size = u32::from_be_bytes(self.bytes()?);
        let name = self.bytes()?;
        let end = match size {
            0 => parent.end,
            1 => parent
                .start
                .checked_add(u64::from_be_bytes(self.bytes()?))?,
            _ => parent.start.checked_add(u64::from(size))?,
        };
        let start = self.file.stream_position().ok()?;
        if start > end || end > parent.end {
            return None;
        }
        parent.start = end;
        Some((name, start..end))
    }

    fn find(&mut self, mut boxes: Range<u64>, name: &[u8; 4]) -> Option<Range<u64>> {
        while !boxes.is_empty() {
            let (id, part) = self.mp4_box(&mut boxes)?;
            if &id == name {
                return Some(part);
            }
        }
        None
    }

    fn mp4_media(&mut self, mut media: Range<u64>) -> Option<([u8; 4], Option<String>)> {
        let (mut handler, mut legacy, mut extended) = ([0; 4], None, None);
        while !media.is_empty() {
            let (field, part) = self.mp4_box(&mut media)?;
            let size = part.end - part.start;
            match &field {
                b"hdlr" if size >= 12 => {
                    self.seek(part.start + 8)?;
                    handler = self.bytes()?;
                }
                b"elng" if size > 4 => {
                    self.seek(part.start + 4)?;
                    extended = self.text(size - 4).filter(|s| !s.is_empty());
                }
                b"mdhd" if size > 0 => {
                    let offset = if self.bytes::<1>()?[0] == 1 { 32 } else { 20 };
                    if size < offset + 2 {
                        return None;
                    }
                    self.seek(part.start + offset)?;
                    let code = u16::from_be_bytes(self.bytes()?);
                    if (0x400..0x7fff).contains(&code) {
                        legacy = Some(
                            [10, 5, 0]
                                .into_iter()
                                .map(|n| char::from(((code >> n) & 31) as u8 + 0x60))
                                .collect(),
                        );
                    }
                }
                _ => (),
            }
        }
        Some((handler, extended.or(legacy)))
    }

    fn mp4(&mut self, file: Range<u64>) -> Option<Headers> {
        let mut boxes = self.find(file, b"moov")?;
        let mut result = Headers::default();
        let mut position = 0;
        let mut chapters = std::collections::HashSet::new();
        let mut subtitles = Vec::new();
        while !boxes.is_empty() {
            let (name, mut track) = self.mp4_box(&mut boxes)?;
            if &name != b"trak" {
                continue;
            }
            let mut number = None;
            let (mut handler, mut language) = ([0; 4], None);
            while !track.is_empty() {
                let (id, part) = self.mp4_box(&mut track)?;
                let size = part.end - part.start;
                match &id {
                    b"tkhd" if size >= 16 => {
                        let offset = if self.bytes::<1>()?[0] == 1 { 20 } else { 12 };
                        if size >= offset + 4 {
                            self.seek(part.start + offset)?;
                            number = Some(u32::from_be_bytes(self.bytes()?));
                        }
                    }
                    b"tref" => {
                        if let Some(ids) = self.find(part, b"chap") {
                            // Core reads up to 64 bytes of chapter track IDs.
                            for _ in 0..((ids.end - ids.start) / 4).min(16) {
                                chapters.insert(u32::from_be_bytes(self.bytes()?));
                            }
                        }
                    }
                    b"mdia" => (handler, language) = self.mp4_media(part)?,
                    _ => (),
                }
            }
            let tag = Tag { position, language };
            match &handler {
                b"soun" => result.audio.push(tag),
                b"sbtl" | b"subt" | b"text" => subtitles.push((number, tag)),
                _ => (),
            }
            position += 1;
        }
        // A text track can carry chapter titles. References use tkhd IDs
        // and can come after the target. Preserve the original positions
        // for language-cache keys, even when a chapter precedes subtitles.
        result.subtitles = subtitles
            .into_iter()
            .filter(|(number, _)| !number.is_some_and(|id| chapters.contains(&id)))
            .map(|(_, tag)| tag)
            .collect();
        Some(result)
    }
}

enum Format {
    Matroska,
    Mp4,
}
fn format(path: &Path) -> Option<Format> {
    match extension(path).as_str() {
        "mkv" | "mka" | "mks" | "webm" => Some(Format::Matroska),
        "mp4" | "m4a" | "m4v" | "mov" | "3gp" | "3g2" => Some(Format::Mp4),
        _ => None,
    }
}

pub(in crate::library) fn version(path: &Path) -> Option<&'static str> {
    match format(path)? {
        Format::Matroska => Some("1"),
        // The first MP4 reader included QuickTime chapter-title tracks.
        Format::Mp4 => Some("2"),
    }
}

pub(crate) fn read(path: &Path) -> Option<Headers> {
    let format = format(path)?;
    if path.to_string_lossy().contains("://") {
        return None;
    }
    let file = File::open(path).ok()?;
    let range = 0..file.metadata().ok()?.len();
    let mut reader = Reader {
        file: BufReader::new(file),
        budget: 4096,
    };
    match format {
        Format::Matroska => reader.matroska(range),
        Format::Mp4 => reader.mp4(range),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Library, current_file};
    use std::fs;

    #[test]
    fn matroska_missing_tags_use_desktop_stream_ids_and_never_shadow_explicit_tags()
    -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let db = Library::open(root.path())?;
        let path = root.path().join("example.mkv");
        // EBML header, open-ended Segment and four TrackEntry elements.
        // Video, untagged audio, subtitle marked und, then BCP 47 audio.
        let bytes = b"\x1a\x45\xdf\xa3\x80\x18\x53\x80\x67\xff\
                      \x16\x54\xae\x6b\xa4\
                      \xae\x83\x83\x81\x01\
                      \xae\x83\x83\x81\x02\
                      \xae\x8a\x83\x81\x11\x22\xb5\x9c\x83und\
                      \xae\x8c\x83\x81\x02\x22\xb5\x9d\x85ja-JP";
        fs::write(&path, bytes)?;
        let key = current_file(&path)?;
        let initial = db.conversion_languages(&path);
        assert_eq!(initial.get(true, 2, 0, 1, Some("eng")), None);
        assert_eq!(initial.get(true, 2, 1, 3, Some("eng")), Some("ja-JP"));
        // The original desktop cache can be present without a trackList.
        for (id, code) in [("a1", "fr"), ("s2", "en"), ("a3", "it")] {
            db.set_setting(&format!("trackLanguage:{key}:{id}"), code)?;
        }
        let saved = db.conversion_languages(&path);
        assert_eq!(saved.get(true, 2, 0, 1, Some("eng")), Some("fr"));
        assert_eq!(saved.get(false, 1, 0, 2, None), Some("en"));
        assert_eq!(saved.get(true, 2, 1, 3, Some("eng")), Some("ja-JP"));
        // A mismatched list keeps the probe tag. A truncated replacement
        // neither reuses the old file's cache nor prevents conversion.
        assert_eq!(saved.get(true, 1, 0, 1, Some("eng")), Some("eng"));
        fs::write(&path, &bytes[..20])?;
        let changed = db.conversion_languages(&path);
        assert_eq!(changed.get(true, 2, 0, 1, None), None);
        assert_eq!(changed.get(true, 2, 1, 3, Some("eng")), Some("eng"));
        Ok(())
    }

    fn atom(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let size = ((body.len() + 8) as u32).to_be_bytes();
        [size.as_slice(), name, body].concat()
    }

    #[test]
    fn quicktime_chapter_ids_skip_only_referenced_tracks_without_renumbering() -> anyhow::Result<()>
    {
        fn track(id: u32, version: u8, kind: &[u8; 4], refs: &[u32]) -> Vec<u8> {
            let mut header = vec![0; if version == 1 { 20 } else { 12 }];
            header[0] = version;
            header.extend(id.to_be_bytes());
            let mut track = atom(b"tkhd", &header);
            let mut handler = vec![0; 8];
            handler.extend(kind);
            track.extend(atom(b"mdia", &atom(b"hdlr", &handler)));
            if !refs.is_empty() {
                let numbers = refs
                    .iter()
                    .flat_map(|n| n.to_be_bytes())
                    .collect::<Vec<_>>();
                track.extend(atom(b"tref", &atom(b"chap", &numbers)));
            }
            atom(b"trak", &track)
        }
        let root = tempfile::tempdir()?;
        let path = root.path().join("chapters.mp4");
        let entries = [
            track(31, 1, b"text", &[]),
            track(44, 0, b"soun", &[31, 99]),
            track(7, 0, b"text", &[]),
            track(99, 0, b"sbtl", &[]),
            track(8, 1, b"subt", &[]),
        ]
        .concat();
        fs::write(&path, atom(b"moov", &entries))?;
        assert_eq!(super::read(&path).unwrap().list(), "a1=;s2=;s4=");
        let db = Library::open(root.path())?;
        let key = current_file(&path)?;
        db.set_setting(&format!("trackList:{key}"), "s0=;a1=;s2=;s3=;s4=")?;
        db.set_setting(&format!("trackHeader:{key}"), "1")?;
        db.set_setting(&format!("trackLanguage:{key}:s4"), "fr")?;
        assert_eq!(db.track_language(&path, false, 2)?.as_deref(), Some("fr"));
        let tags = db.conversion_languages(&path);
        assert_eq!(tags.get(false, 2, 0, 2, Some("eng")), None);
        assert_eq!(tags.get(false, 2, 1, 4, Some("eng")), Some("fr"));
        Ok(())
    }

    #[test]
    fn quicktime_zero_is_unknown_and_extended_tags_win_over_packed_codes() -> anyhow::Result<()> {
        fn audio(code: u16, extended: &[u8]) -> Vec<u8> {
            let mut media = atom(b"hdlr", b"\0\0\0\0\0\0\0\0soun");
            let mut header = [0; 22];
            header[20..].copy_from_slice(&code.to_be_bytes());
            media.extend(atom(b"mdhd", &header));
            if !extended.is_empty() {
                media.extend(atom(b"elng", extended));
            }
            atom(b"trak", &atom(b"mdia", &media))
        }
        let root = tempfile::tempdir()?;
        let path = root.path().join("example.mov");
        let tracks = [
            audio(0, b""),
            audio(0x15c7, b""),
            audio(0x15c7, b"\0\0\0\0pt-BR\0"),
        ]
        .concat();
        fs::write(&path, atom(b"moov", &tracks))?;
        let db = Library::open(root.path())?;
        let tags = db.conversion_languages(&path);
        assert_eq!(tags.get(true, 3, 0, 0, Some("eng")), None);
        assert_eq!(tags.get(true, 3, 1, 1, None), Some("eng"));
        assert_eq!(tags.get(true, 3, 2, 2, Some("eng")), Some("pt-BR"));
        Ok(())
    }
}
