//! AniDB's compressed public index is a fallback for unresolved anime. The
//! title lookup itself is local. One ambiguous spelling cannot select a show.
use super::normalize;
use crate::lookup::http::{Stop, atomic, limited};
use anyhow::{Result, bail, ensure};
use flate2::read::MultiGzDecoder;
use quick_xml::{Reader, events::Event};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufReader, Read},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, SystemTime},
};

type Index = HashMap<String, Option<Arc<[String]>>>;
type Stamp = (u64, SystemTime);
const MAX_XML: u64 = 100_000_000;
const DUMP: &str = "anidb-titles.xml.gz";
const ATTEMPT: &str = "anidb-titles-attempt.txt";

fn parse(data: &[u8], stop: &Stop) -> Result<Index> {
    let gzip = MultiGzDecoder::new(data).take(MAX_XML + 1);
    let mut xml = Reader::from_reader(BufReader::new(gzip));
    let mut buf = Vec::new();
    let mut index = Index::new();
    let mut titles = HashSet::new();
    let mut aliases = Vec::new();
    let mut text = String::new();
    let mut en = false;
    let mut stack = Vec::<Vec<u8>>::new();
    let mut root = false;
    loop {
        stop.check()?;
        let event = xml.read_event_into(&mut buf)?;
        ensure!(
            xml.buffer_position() <= MAX_XML,
            "AniDB title index too large."
        );
        match event {
            Event::Start(e) => {
                ensure!(stack.len() < 32, "AniDB title index too deep.");
                let name = e.local_name();
                if stack.is_empty() {
                    ensure!(
                        !root && name.as_ref() == b"animetitles",
                        "Invalid AniDB title index."
                    );
                    root = true;
                }
                if name.as_ref() == b"title" {
                    text.clear();
                    en = e
                        .try_get_attribute("xml:lang")?
                        .is_some_and(|a| a.value.as_ref() == b"en");
                }
                stack.push(name.as_ref().to_vec());
            }
            Event::DocType(_) => bail!("Unsupported AniDB document type."),
            Event::Text(t) if stack.last().is_some_and(|s| s == b"title") => {
                text.push_str(&t.xml_content()?)
            }
            Event::CData(t) if stack.last().is_some_and(|s| s == b"title") => {
                text.push_str(&t.xml_content()?)
            }
            Event::GeneralRef(r) if stack.last().is_some_and(|s| s == b"title") => {
                if let Some(ch) = r.resolve_char_ref()? {
                    text.push(ch);
                } else if let Some(s) = quick_xml::escape::resolve_predefined_entity(&r.decode()?) {
                    text.push_str(s);
                } else {
                    bail!("Unsupported AniDB text reference.");
                }
            }
            Event::End(e) => {
                stack.pop();
                let name = e.local_name();
                if name.as_ref() == b"title" && stack.last().is_some_and(|s| s == b"anime") {
                    let t = text.trim();
                    let key = normalize(t, true);
                    if !key.is_empty() {
                        titles.insert(key);
                        if en && aliases.len() < 4 && !aliases.iter().any(|a| a == t) {
                            aliases.push(t.to_owned());
                        }
                    }
                } else if name.as_ref() == b"anime" {
                    let group: Arc<[String]> = std::mem::take(&mut aliases).into();
                    for title in titles.drain() {
                        index
                            .entry(title)
                            .and_modify(|v| *v = None)
                            .or_insert_with(|| Some(group.clone()));
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    ensure!(
        root && stack.is_empty() && !index.is_empty(),
        "Incomplete AniDB title index."
    );
    Ok(index)
}

fn stamp(file: &Path) -> Option<Stamp> {
    let info = fs::symlink_metadata(file).ok()?;
    info.is_file()
        .then_some((info.len(), info.modified().ok()?))
}

type Shared = Arc<Mutex<Option<(Stamp, Index)>>>;
static CACHES: LazyLock<Mutex<HashMap<PathBuf, Shared>>> = LazyLock::new(Default::default);

pub(super) fn aliases(
    root: &Path,
    stop: &Stop,
    title: &str,
    fetch: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Vec<String>> {
    stop.check()?;
    let file = root.join(DUMP);
    let attempt = root.join(ATTEMPT);
    let cache = {
        let mut map = CACHES.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= 4 && !map.contains_key(&file) {
            map.retain(|_, slot| Arc::strong_count(slot) > 1);
        }
        map.entry(file.clone()).or_default().clone()
    };
    let mut current = cache.lock().unwrap_or_else(|e| e.into_inner());
    stop.check()?;
    if stamp(&attempt)
        .is_none_or(|(_, at)| at.elapsed().is_ok_and(|d| d > Duration::from_secs(86400)))
    {
        // Record attempts before fetching, so a failure cannot trigger an
        // unbounded retry loop across titles or the next app launch.
        let refresh = || -> Result<()> {
            atomic(&attempt, b"")?;
            let bytes = fetch()?;
            let index = parse(&bytes, stop)?;
            stop.check()?;
            atomic(&file, &bytes)?;
            *current = stamp(&file).map(|m| (m, index));
            Ok(())
        };
        let result = refresh();
        stop.check()?;
        if stamp(&file).is_none() {
            result?;
        }
    }
    let Some(m) = stamp(&file) else {
        *current = None;
        return Ok(vec![]);
    };
    if current.as_ref().is_none_or(|(cached, _)| *cached != m) {
        let data = limited(fs::File::open(&file)?, 16 * 1024 * 1024)?;
        *current = Some((m, parse(&data, stop)?));
    }
    stop.check()?;
    let key = normalize(title, true);
    Ok(current
        .as_ref()
        .and_then(|(_, map)| map.get(&key)?.as_ref())
        .map(|a| a.to_vec())
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::{
        io::Write,
        sync::atomic::{AtomicUsize, Ordering},
    };

    fn zip(xml: &str) -> Result<Vec<u8>> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(xml.as_bytes())?;
        Ok(encoder.finish()?)
    }

    #[test]
    fn shared_index_invalidates_and_keeps_ambiguity_and_last_valid_dump() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let root = scratch.path();
        let data = zip(
            r#"<animetitles><anime><title xml:lang="x-jat">Romaji</title><title xml:lang="en">English Title</title><title xml:lang="en">English.Title</title><title>Shared</title></anime><anime><title>Shared</title><title xml:lang="en">Other Title</title></anime></animetitles>"#,
        )?;
        let requests = AtomicUsize::new(0);
        let stop = Stop::default();
        let lookup = |title: &str| {
            aliases(root, &stop, title, || {
                requests.fetch_add(1, Ordering::SeqCst);
                Ok(data.clone())
            })
        };
        std::thread::scope(|scope| {
            for _ in 0..12 {
                scope.spawn(|| {
                    assert_eq!(
                        lookup("Romaji").unwrap(),
                        ["English Title", "English.Title"]
                    )
                });
            }
        });
        assert!(lookup("Shared")?.is_empty());
        assert_eq!(lookup("English Title")?[0], "English Title");
        fs::write(
            root.join(DUMP),
            zip(
                r#"<animetitles><anime><title>Romaji</title><title xml:lang="en">Replacement &amp; Co</title></anime></animetitles>"#,
            )?,
        )?;
        assert_eq!(lookup("Romaji")?, ["Replacement & Co"]);
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        fs::remove_file(root.join(ATTEMPT))?;
        assert_eq!(lookup("Romaji")?[0], "English Title");
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        fs::remove_file(root.join(ATTEMPT))?;
        assert_eq!(
            aliases(root, &stop, "Romaji", || Ok(vec![1, 2, 3]))?[0],
            "English Title"
        );
        assert_eq!(fs::read(root.join(DUMP))?, data);
        assert_eq!(lookup("Romaji")?[0], "English Title");
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        assert!(parse(&zip("<!DOCTYPE bad><animetitles/>")?, &stop).is_err());
        stop.cancel();
        assert!(lookup("Romaji").is_err());
        Ok(())
    }
}
