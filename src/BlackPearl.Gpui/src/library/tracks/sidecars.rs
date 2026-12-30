//! One subtitle lookup for the scanner, Search, Details and the player.
//! List a season once and open only the requested episode's subfolder.
use super::*;
use names::{name, stem, subtitle_key};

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

fn read_subtitles(folder: &Path) -> local::Listing {
    // Match the scanner even when the marker itself is a link.
    if folder.join(".nomedia").is_file() {
        return local::Listing::default();
    }
    local::Listing::read(folder)
}

fn subtitle_folder(path: &Path) -> bool {
    name(path).eq_ignore_ascii_case("subs") || name(path).eq_ignore_ascii_case("subtitles")
}

fn descriptor(word: &str) -> bool {
    matches!(
        word,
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
}

// A language suffix alone is not enough to assign Other.fr.srt to a film.
// Require a whole track label, e.g. 2_English, English-SDH or Spanish.spa.
fn label_language(file: &Path) -> Option<&'static str> {
    let label = stem(file).to_lowercase();
    // Only the pack convention "2_English" carries a track number.
    // "2.en" can belong to a different episode even with one video present.
    let label = label
        .split_once('_')
        .filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .map_or(label.as_str(), |(_, rest)| rest);
    let mut parts = label.split(['.', '_', ' ']).filter(|p| !p.is_empty());
    let mut tokens = parts.next()?.split('-');
    let base = tokens.next()?;
    let code = language(base)?;
    for token in tokens {
        let region =
            base.len() == 2 && token.len() == 2 && token.bytes().all(|b| b.is_ascii_alphabetic());
        if !region && !descriptor(token) {
            return None;
        }
    }
    if !parts.all(|part| descriptor(part) || language(part) == Some(code)) {
        return None;
    }
    Some(code)
}

pub(crate) fn subtitle_language(file: &Path) -> Option<&'static str> {
    // A bare title beside a video (e.g. It.srt) isn't a language tag.
    if (file.parent().is_some_and(subtitle_folder)
        || file
            .parent()
            .and_then(Path::parent)
            .is_some_and(subtitle_folder)
        || stem(file).starts_with(|c: char| c.is_ascii_digit()))
        && let Some(language) = label_language(file)
    {
        return Some(language);
    }
    let mut words = stem(file).split(['.', '_']);
    words.next();
    for token in words.rev() {
        let word = token.trim().to_lowercase();
        if !word.bytes().all(|c| c.is_ascii_digit()) && !descriptor(&word) {
            return language(&word);
        }
    }
    None
}

// A following number can extend an episode (1 -> 10 or 1.5). A release
// token like 1080p after a separator is still a valid subtitle suffix.
fn matches_stem(key: &str, prefix: &str) -> bool {
    let Some(suffix) = key.strip_prefix(prefix) else {
        return false;
    };
    if suffix.is_empty() {
        return true;
    }
    let Some(suffix) = suffix.strip_prefix('.') else {
        return false;
    };
    let next = suffix.split('.').next().unwrap_or_default();
    !(prefix.ends_with(char::is_numeric) && next.chars().all(char::is_numeric))
}

fn dot_prefix(track: &str, video: &str) -> bool {
    track
        .strip_prefix(video)
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('.'))
}

#[derive(Default)]
struct Index {
    // Sorted for prefix lookups even when hundreds of videos share a folder.
    named: Vec<(String, PathBuf)>,
    video_keys: HashMap<String, usize>,
    shared: Vec<PathBuf>,
    folders: HashMap<String, Vec<PathBuf>>,
}

impl Index {
    fn new(listing: &local::Listing) -> Self {
        let mut index = Self::default();
        for path in listing.files.iter().filter(|p| is_subtitle(p)) {
            index.named.push((subtitle_key(stem(path)), path.clone()));
        }
        for folder in listing.folders.iter().filter(|p| subtitle_folder(p)) {
            let subs = read_subtitles(folder);
            for dir in subs.folders {
                index
                    .folders
                    .entry(subtitle_key(name(&dir)))
                    .or_default()
                    .push(dir);
            }
            for path in subs.files.into_iter().filter(|p| is_subtitle(p)) {
                index.named.push((subtitle_key(stem(&path)), path));
            }
        }
        index.named.sort_unstable();
        if index.named.is_empty() && index.folders.is_empty() {
            return index;
        }

        // Both loose tracks and episode folders need to disambiguate siblings.
        let mut videos = listing.files.iter().filter(|p| names::video(p)).peekable();
        let Some(video) = videos.next() else {
            return index;
        };
        let single = videos.peek().is_none();
        if !single {
            for path in std::iter::once(video).chain(videos.clone()) {
                *index
                    .video_keys
                    .entry(subtitle_key(stem(path)))
                    .or_default() += 1;
            }
        }
        if index.named.is_empty() {
            return index;
        }
        // A shared track label is ambiguous in a season or multi-film folder.
        // Multiple releases may share it only with the same title and year.
        if !single {
            let Some(film) = names::movie_release(stem(video)) else {
                return index;
            };
            if !videos.all(|p| names::movie_release(stem(p)).as_ref() == Some(&film)) {
                return index;
            }
        }
        let key = subtitle_key(stem(video));
        let numeric_video = key.chars().all(|c| c.is_numeric() || c == '.');
        let variant = names::without_dual_tag(&key);
        for (key, path) in &index.named {
            if extension(path) == "txt" {
                continue;
            }
            let in_subs = path.parent() != video.parent();
            let numbered = stem(path).starts_with(|c: char| c.is_ascii_digit());
            let label = (in_subs || numbered)
                && !(numeric_video && numbered)
                && label_language(path).is_some();
            // A DUAL audio tag is sometimes present only on the video.
            let matches_variant = single
                && in_subs
                && variant
                    .as_ref()
                    .is_some_and(|prefix| matches_stem(key, prefix));
            if label || matches_variant {
                index.shared.push(path.clone());
            }
        }
        index
    }

    // Check whole tokens from longest to shortest. Sharing may reject a
    // punctuation variant, but that doesn't give a shorter title its file.
    fn belongs_to(&self, key: &str, prefix: &str) -> bool {
        if !matches_stem(key, prefix) {
            return false;
        }
        let mut candidate = key;
        while candidate.len() > prefix.len() {
            if self.video_keys.contains_key(candidate) {
                return false;
            }
            let Some((shorter, _)) = candidate.rsplit_once('.') else {
                break;
            };
            candidate = shorter;
        }
        true
    }

    fn files(&self, file: &Path) -> Vec<PathBuf> {
        let prefix = subtitle_key(stem(file));
        if prefix.is_empty() {
            return Vec::new();
        }
        // If folding punctuation makes two siblings look identical (1-5
        // and 1.5), only the original spelling identifies the right video.
        let ambiguous = self.video_keys.get(&prefix).is_some_and(|&n| n > 1);
        let start = self.named.partition_point(|(key, _)| key < &prefix);
        let mut files = self.shared.clone();
        for (key, path) in self.named[start..]
            .iter()
            .take_while(|(key, _)| key.starts_with(&prefix))
        {
            if self.belongs_to(key, &prefix) && (!ambiguous || dot_prefix(stem(path), stem(file))) {
                files.push(path.clone());
            }
        }
        if let Some(folders) = self.folders.get(&prefix) {
            for dir in folders {
                if ambiguous && name(dir) != stem(file) {
                    continue;
                }
                files.extend(
                    read_subtitles(dir)
                        .files
                        .into_iter()
                        .filter(|p| is_subtitle(p) && extension(p) != "txt"),
                );
            }
        }
        files.sort();
        files.dedup();
        // Pair only siblings. A DVD index can use a different letter case
        // from its .sub data, even on a case-sensitive filesystem.
        let key = |path: &Path| path.with_file_name(stem(path).to_lowercase());
        let indexes = files
            .iter()
            .filter(|path| extension(path) == "idx")
            .map(|path| key(path))
            .collect::<std::collections::HashSet<_>>();
        files.retain(|path| extension(path) != "sub" || !indexes.contains(&key(path)));
        files
    }
}

pub(crate) fn subtitle_files(file: &Path) -> Vec<PathBuf> {
    let Some(dir) = file.parent() else {
        return vec![];
    };
    Index::new(&local::Listing::read(dir)).files(file)
}

// Keep the room's stricter dot-delimited filename rule for loose files.
// Punctuation variants accepted locally don't authorize sharing a file.
pub(crate) fn shareable_subtitles(file: &Path) -> Vec<PathBuf> {
    let Some(dir) = file.parent() else {
        return vec![];
    };
    let listing = local::Listing::read(dir);
    let mut index = Index::new(&listing);
    let video = stem(file).to_lowercase();
    index
        .named
        .retain(|(_, path)| dot_prefix(&stem(path).to_lowercase(), &video));
    if !names::video(file) || !listing.files.iter().any(|p| p == file) {
        index.shared.clear();
        index.folders.clear();
    }
    let mut files = index.files(file);
    // VobSub packets need a separate index and cannot travel as one asset.
    files.retain(|p| matches!(extension(p).as_str(), "srt" | "ssa" | "ass"));
    // Keep early track numbers ahead of 10, 11, ... under the room limit.
    files.sort_by_key(|p| {
        stem(p)
            .split_once('_')
            .and_then(|(n, _)| n.parse::<u32>().ok())
    });
    files
}

#[derive(Default)]
pub(in crate::library) struct Sidecars(HashMap<PathBuf, Index>);

impl Sidecars {
    pub(in crate::library) fn list(
        &mut self,
        file: &Path,
        files: Option<&mut local::Files>,
    ) -> String {
        let Some(dir) = file.parent() else {
            return String::new();
        };
        let index = self.0.entry(dir.to_owned()).or_insert_with(|| match files {
            Some(files) => Index::new(files.listing(dir)),
            None => Index::new(&local::Listing::read(dir)),
        });
        let mut codes = Vec::new();
        for path in index.files(file) {
            let code = subtitle_language(&path).unwrap_or("und");
            if !codes.contains(&code) {
                codes.push(code);
            }
        }
        codes.join(";")
    }
}
