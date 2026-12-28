use super::*;
use std::{
    collections::HashSet,
    fs,
    time::{SystemTime, UNIX_EPOCH},
};
use walkdir::WalkDir;

mod watch;
pub(crate) use watch::FolderWatch;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ScanMode {
    Manual,
    Automatic,
}

#[derive(PartialEq)]
pub(super) struct Plan {
    pub(super) folders: Vec<LibraryFolder>,
    excluded: Vec<String>,
    mixed_music: bool,
    legacy_names: bool,
}

// Both the scanner and live folder changes use the deepest configured root.
pub(super) fn owner<'a>(folders: &'a [LibraryFolder], path: &Path) -> Option<&'a LibraryFolder> {
    folders.iter().find(|r| within(path, Path::new(&r.path)))
}

impl Plan {
    pub(super) fn read(db: &Connection) -> Result<Self> {
        let mut folders: Vec<LibraryFolder> = store::get_json(db, "folders")?;
        for folder in &mut folders {
            ensure!(
                !folder.path.is_empty(),
                "An empty folder path cannot be scanned"
            );
            let path = Path::new(&folder.path);
            ensure!(
                path.is_absolute() || import::foreign(&folder.path),
                "Library folder is not an absolute path on this platform: {}",
                folder.path
            );
            folder.path = path.to_string_lossy().into_owned();
        }
        folders.sort_by_key(|f| std::cmp::Reverse(f.path.len()));
        Ok(Self {
            folders,
            excluded: store::get_json(db, "exclusions")?,
            legacy_names: store::setting(db, "filename-reader-version")?.as_deref()
                == Some("pending"),
            mixed_music: store::setting(db, "mixedMusic")?.as_deref() == Some("true"),
        })
    }

    pub(super) fn owner(&self, path: &Path) -> Option<&LibraryFolder> {
        owner(&self.folders, path)
    }

    // Resolve aliases before the filename/size and title fallbacks can attach
    // a camera file to a movie. Keep direct gallery paths intact so validation
    // still rejects links within the gallery.
    fn camera_path(&self, path: &Path) -> Result<Option<PathBuf>> {
        let camera = |p: &Path| self.owner(p).is_some_and(LibraryFolder::camera);
        if camera(path)
            && !path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return Ok(Some(path.to_owned()));
        }
        if !self.folders.iter().any(LibraryFolder::camera) {
            return Ok(None);
        }
        let target = path.canonicalize()?;
        for folder in self.folders.iter().filter(|f| f.camera()) {
            let root = Path::new(&folder.path);
            // Compare like forms (including Windows verbatim paths), then
            // reapply ownership and exclusions using the configured spelling.
            let Ok(resolved) = root.canonicalize() else {
                continue;
            };
            if let Ok(relative) = target.strip_prefix(resolved) {
                let candidate = root.join(relative);
                if camera(&candidate) {
                    return Ok(Some(candidate));
                }
            }
        }
        Ok(None)
    }

    pub(super) fn excluded(&self, path: &Path) -> bool {
        self.excluded
            .iter()
            .any(|x| !x.is_empty() && within(path, Path::new(x)))
            || path
                .components()
                .any(|c| c.as_os_str().eq_ignore_ascii_case("node_modules"))
    }

    fn lists(&self, root: &LibraryFolder, path: &Path) -> bool {
        if names::audio(path) {
            root.kind == "Music" || (root.kind == "Mixed" && self.mixed_music)
        } else {
            root.video_library() && names::video(path)
        }
    }
}

pub(crate) fn within(path: &Path, root: &Path) -> bool {
    if !cfg!(windows) && import::foreign(&root.to_string_lossy()) {
        let windows =
            |p: &Path| PathBuf::from(p.to_string_lossy().replace('\\', "/").to_lowercase());
        return windows(path).starts_with(windows(root));
    }
    if cfg!(windows) {
        Path::new(&path_key(&path.to_string_lossy())).starts_with(path_key(&root.to_string_lossy()))
    } else {
        path.starts_with(root)
    }
}

pub(super) fn ticks(time: SystemTime) -> i64 {
    let offset = match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => (duration.as_nanos() / 100) as i64,
        Err(e) => -((e.duration().as_nanos() / 100) as i64),
    };
    621_355_968_000_000_000_i64.saturating_add(offset)
}

pub(crate) enum Opened {
    Media(Box<MediaItem>),
    Camera(camera::Entry),
}

struct Found {
    parsed: MediaItem,
    added_at: Option<i64>,
    tracks: Option<String>,
    sidecars: String,
    previous: Option<String>,
}

#[derive(Default)]
struct Scan {
    found: Vec<Found>,
    hidden: Vec<PathBuf>,
    rejected: HashSet<String>,
    seen: HashSet<String>,
    report: ScanReport,
}

impl Library {
    #[cfg(test)]
    pub fn scan(&self) -> Result<ScanReport> {
        self.scan_with_progress(ScanMode::Manual, |_, _| true)
    }

    pub fn scan_with_progress(
        &self,
        mode: ScanMode,
        mut progress: impl FnMut(usize, &Path) -> bool,
    ) -> Result<ScanReport> {
        let mut db = self.connect()?;
        self.expire_metadata(&mut db)?;
        let snapshot = db.transaction()?;
        let plan = Plan::read(&snapshot)?;
        let old = store::read_catalog(&snapshot)?;
        let settings = store::playback(&snapshot)?;
        let configured = store::setting(&snapshot, "folders")?.is_some();
        snapshot.commit()?;
        if !configured {
            return Ok(ScanReport {
                updated: self.restore_wanted_cards(&mut db)?,
                ..Default::default()
            });
        }
        let by_path: HashMap<_, _> = old
            .iter()
            .filter(|item| !item.is_virtual)
            .map(|item| (path_key(&item.path), item))
            .collect();
        let mut files = local::Files::default();
        let mut subtitles = tracks::Sidecars::default();
        let mut scan = Scan::default();
        let mut roots = HashSet::new();
        let mut listed = HashSet::new();
        let mut offline_video = false;
        let mut unreadable = Vec::new();
        for folder in plan.folders.iter().filter(|folder| !folder.camera()) {
            let root = Path::new(&folder.path);
            if !roots.insert(path_key(&folder.path)) {
                continue;
            }
            ensure!(progress(scan.report.scanned, root), "Scan cancelled");
            let identity = (!import::foreign(&folder.path))
                .then(|| watch::root_id(root))
                .flatten();
            if identity.is_none() {
                offline_video |= folder.video_library();
                if mode == ScanMode::Automatic {
                    unreadable.push(root.to_owned());
                }
                scan.report
                    .warnings
                    .push(format!("Folder unavailable: {}", root.display()));
                continue;
            }
            let walk = WalkDir::new(root)
                .follow_links(false)
                .follow_root_links(false)
                .into_iter()
                .filter_entry(|entry| {
                    let path = entry.path();
                    if plan.excluded(path) || path == self.root || entry.file_type().is_symlink() {
                        return false;
                    }
                    if entry.file_type().is_dir() {
                        if path != root && plan.owner(path) != Some(folder) {
                            return false;
                        }
                        if path.join(".nomedia").is_file() {
                            scan.hidden.push(path.to_owned());
                            return false;
                        }
                    }
                    true
                });
            for entry in walk {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        offline_video |= folder.video_library();
                        unreadable.push(error.path().unwrap_or(root).to_owned());
                        scan.report.warnings.push(error.to_string());
                        continue;
                    }
                };
                let path = entry.path();
                if entry.file_type().is_dir() {
                    ensure!(progress(scan.report.scanned, path), "Scan cancelled");
                    continue;
                }
                if !entry.file_type().is_file() || !plan.lists(folder, path) {
                    continue;
                }
                let Some(path_text) = path.to_str() else {
                    scan.report.warnings.push(format!(
                        "Skipped a non-UTF-8 file name in {}",
                        root.display()
                    ));
                    continue;
                };
                let key = path_key(path_text);
                if !listed.insert(key.clone()) {
                    continue;
                }
                ensure!(progress(scan.report.scanned, path), "Scan cancelled");
                let old = by_path.get(&key).copied();
                let metadata = match entry.metadata() {
                    Ok(metadata) => metadata,
                    Err(err) => {
                        offline_video |= folder.video_library();
                        if let Some(previous) = old {
                            scan.seen.insert(previous.id.clone());
                        }
                        scan.report.warnings.push(err.to_string());
                        continue;
                    }
                };
                let size = Some(metadata.len() as i64);
                let mut write_time = metadata.modified().ok().map(ticks);
                let unchanged = old.filter(|old| {
                    old.file_size == size
                        && write_time.is_some()
                        && old.file_write_time == write_time
                });
                if names::extension(path) == "ts" && unchanged.is_none() {
                    match names::transport_stream(path) {
                        Some(false) => {
                            scan.rejected.insert(key);
                            continue;
                        }
                        None => write_time = None,
                        Some(true) => {}
                    }
                }
                let music = names::audio(path);
                let mut parsed = if music {
                    files.music(path, Some(root), &self.root, unchanged)
                } else {
                    names::parse(path, Some(root), &folder.kind, &mut files)
                };
                parsed.file_size = size;
                parsed.file_write_time = write_time;
                let sidecars = if music {
                    String::new()
                } else {
                    subtitles.list(path, Some(&mut files))
                };
                if parsed.is_extra && old.is_none() {
                    continue;
                }
                let cached = tracks::file_key(&parsed).filter(|key| {
                    unchanged.is_some_and(|item| item.file_runtime_minutes.is_some())
                        && settings.contains_key(&format!("trackList:{key}"))
                });
                let tracks = if music || parsed.is_extra || write_time.is_none() {
                    None
                } else if let Some(key) = cached {
                    if tracks::needs_headers(path, &key, &settings) {
                        tracks::container::read(path).map(|tags| tags.list())
                    } else {
                        None
                    }
                } else {
                    tracks::probe(&mut parsed)
                };
                let added_at = metadata
                    .created()
                    .or_else(|_| metadata.modified())
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .filter(|&t| t >= 315_532_800_000);
                if let Some(previous) = old {
                    scan.seen.insert(previous.id.clone());
                }
                scan.found.push(Found {
                    parsed,
                    added_at,
                    sidecars,
                    tracks,
                    previous: old.map(|o| o.id.clone()),
                });
                scan.report.scanned += 1;
            }
            if watch::root_id(root) != identity {
                offline_video |= folder.video_library();
                unreadable.push(root.to_owned());
                scan.report
                    .warnings
                    .push(format!("Folder disconnected: {}", root.display()));
            }
        }
        // A failed enumeration is not a deletion. Exclude affected records
        // from both move recovery and missing/replacement handling, otherwise
        // an unrelated new file can inherit an offline file's ID and history.
        if !unreadable.is_empty() {
            for item in &old {
                let path = Path::new(&item.path);
                if !item.is_virtual
                    && !scan.seen.contains(&item.id)
                    && unreadable.iter().any(|dir| within(path, dir))
                    && plan
                        .owner(path)
                        .is_some_and(|folder| plan.lists(folder, path))
                    && !plan.excluded(path)
                {
                    scan.seen.insert(item.id.clone());
                }
            }
        }
        scan.recover_moves(&old);
        let missing = old
            .iter()
            .filter(|i| {
                !i.is_virtual
                    && !import::foreign(&i.path)
                    && i.episode.is_some()
                    && !scan.seen.contains(&i.id)
                    && plan
                        .owner(Path::new(&i.path))
                        .is_some_and(|f| Path::new(&f.path).is_dir())
                    && Path::new(&i.path).try_exists().ok() == Some(false)
            })
            .map(|i| i.id.clone())
            .collect::<HashSet<_>>();
        ensure!(progress(scan.report.scanned, &self.root), "Scan cancelled");
        if plan.legacy_names {
            repair::backup(self, &db, repair::BACKUPS[2])?;
        }
        // Metadata reads, tag parsing and probing above never hold the write lock.
        // Re-read each row here so an edit made during a scan survives the merge.
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            plan == Plan::read(&tx)?,
            "Folder settings changed during the scan. Scan again."
        );
        if plan.legacy_names {
            tx.execute("DELETE FROM settings WHERE key GLOB 'metadata-retry:*' OR key GLOB 'metadata-retry-gpui:*'", [])?;
        }
        let mut reserved: HashSet<String> = old.iter().map(|item| item.id.clone()).collect();
        for found in scan.found {
            let mut parsed = found.parsed;
            let prior = match found.previous {
                Some(id) => {
                    let Some(previous) = store::raw_item(&tx, &id)? else {
                        continue;
                    };
                    parsed.id = id;
                    Some(previous)
                }
                None => {
                    if reserved.contains(&parsed.id) {
                        parsed.id = hash(&uuid::Uuid::new_v4().to_string());
                    }
                    reserved.insert(parsed.id.clone());
                    None
                }
            };
            let item = match &prior {
                Some(old)
                    if plan.legacy_names && repair::can_regroup(old) && !parsed.is_music() =>
                {
                    let rebased = repair::reread(old, &parsed)?;
                    merge(&rebased, parsed)
                }
                Some(old) => merge(old, parsed),
                None => parsed,
            };
            if let Some(added) = found
                .added_at
                .filter(|_| !item.is_music() && !item.is_extra)
            {
                let key = format!("added:{}", item.id);
                if !settings.contains_key(&key) {
                    tx.prepare_cached("INSERT OR IGNORE INTO settings(key,value) VALUES(?1,?2)")?
                        .execute(params![key, added.to_string()])?;
                }
            }
            if let (Some(list), Some(file_key)) = (found.tracks, tracks::file_key(&item)) {
                tracks::save_list(&tx, &item.path, &file_key, &list)?;
            }
            // A scan has recorded the current signature on the media row.
            // Drop any Search override, including when an old copy returns.
            let binding = format!("trackIndex:{}", item.id);
            if settings.get(&binding).is_some_and(|value| {
                item.file_write_time.is_some() || value.starts_with("missing:")
            }) {
                tx.execute("DELETE FROM settings WHERE key=?1", [&binding])?;
            }
            let sidecar_key = format!("sidecars:{}", item.id);
            if !item.is_music() && settings.get(&sidecar_key) != Some(&found.sidecars) {
                store::put(&tx, &sidecar_key, &found.sidecars)?;
            }
            if prior.as_ref() != Some(&item) {
                if prior.is_some() {
                    scan.report.updated += 1;
                } else {
                    scan.report.added += 1;
                }
                store::write(&tx, item, prior.as_ref())?;
            }
        }
        for old in old
            .iter()
            .filter(|item| !item.is_virtual && !scan.seen.contains(&item.id))
        {
            let path = Path::new(&old.path);
            let owner = plan.owner(path);
            let rejected = scan.rejected.contains(&path_key(&old.path))
                || owner.is_some_and(|root| {
                    scan.hidden
                        .iter()
                        .any(|dir| within(path, dir) && within(dir, Path::new(&root.path)))
                });
            let Some(mut item) = store::raw_item(&tx, &old.id)? else {
                continue;
            };
            if item.path != old.path {
                continue;
            }
            if rejected || plan.excluded(path) || !owner.is_some_and(|root| plan.lists(root, path))
            {
                store::remove(&tx, &old.id, rejected)?;
                scan.report.removed += 1;
            } else if item.available {
                item.available = false;
                store::write(&tx, item, Some(old))?;
                scan.report.missing += 1;
            }
        }
        scan.report.updated += wanted::reconcile(&tx, &self.root)?;
        let options: Value = store::get_json(&tx, "metadata-options")?;
        scan.report.updated += grouping::settle(&tx, options["combineShowFolders"] != false, true)?;
        let dropped = grouping::replaced(&tx, &missing)?;
        scan.report.removed += dropped.len();
        let dropped = dropped.into_iter().collect::<HashSet<_>>();
        let newly_missing = old
            .iter()
            .filter(|i| i.available && dropped.contains(&i.id))
            .count();
        scan.report.missing = scan.report.missing.saturating_sub(newly_missing);
        if plan.legacy_names && !offline_video {
            store::put(&tx, "filename-reader-version", "1")?;
        }
        if scan.report.removed > 0 || scan.report.updated > 0 || plan.legacy_names {
            store::clean_hierarchy(&tx)?;
        }
        tx.commit()?;
        Ok(scan.report)
    }

    pub fn resolve_opened(&self, path: &Path) -> Result<Opened> {
        let path = std::path::absolute(path)?;
        // The file picker and OS file associations both use this route.
        // Camera clips must never borrow a film's ID or write its progress.
        let plan = Plan::read(&self.connect()?)?;
        if let Some(path) = plan.camera_path(&path)? {
            return Ok(Opened::Camera(camera::Entry::opened(self, path, &plan)?));
        }
        Ok(Opened::Media(Box::new(self.match_opened(path)?)))
    }

    fn match_opened(&self, path: PathBuf) -> Result<MediaItem> {
        let text = path
            .to_str()
            .context("This file name cannot be stored as UTF-8")?;
        let size = fs::metadata(&path).ok().map(|m| m.len() as i64);
        let catalog = self.all()?;
        let known = |item: &MediaItem| MediaItem {
            path: text.into(),
            available: true,
            is_virtual: false,
            ..item.clone()
        };
        let candidates = || catalog.iter().filter(|item| !item.is_extra);
        if let Some(item) =
            candidates().find(|i| !i.is_virtual && path_key(&i.path) == path_key(text))
        {
            return Ok(known(item));
        }
        if size.is_some() {
            let mut copies = candidates().filter(|item| {
                !item.is_virtual
                    && item.file_size == size
                    && path_key(names::name(Path::new(&item.path))) == path_key(names::name(&path))
            });
            if let Some(copy) = copies.next().filter(|_| copies.next().is_none()) {
                return Ok(known(copy));
            }
        }
        let mut files = local::Files::default();
        let mut parsed = if names::audio(&path) {
            files.music(&path, None, &self.root, None)
        } else {
            names::parse(&path, None, "Mixed", &mut files)
        };
        parsed.file_size = size;
        if parsed.is_extra || parsed.is_music() {
            return Ok(parsed);
        }
        let title = normalized(parsed.series.as_deref().unwrap_or(&parsed.title));
        let mut same: Vec<_> = candidates()
            .filter(|item| {
                if item.series.is_some() != parsed.series.is_some() {
                    return false;
                }
                let is_title = [
                    item.series.as_deref(),
                    Some(&item.title),
                    item.original_title.as_deref(),
                    item.series_path
                        .as_deref()
                        .map(|p| names::name(Path::new(p))),
                ]
                .into_iter()
                .flatten()
                .any(|v| !title.is_empty() && normalized(v) == title);
                if !is_title {
                    return false;
                }
                if parsed.series.is_none() {
                    return parsed.year.is_some() && parsed.year == item.year;
                }
                !item.is_bonus
                    && ((parsed.season.is_some()
                        && parsed.episode.is_some()
                        && item.season == parsed.season
                        && item.episode == parsed.episode)
                        || (parsed.absolute_episode.is_some()
                            && parsed.absolute_episode == item.absolute_episode))
            })
            .collect();
        if let Some(first) = same.first()
            && same.iter().all(|item| item.show_key() == first.show_key())
        {
            same.sort_by_key(|item| (item.is_virtual, !item.available, &item.path));
            return Ok(known(same[0]));
        }
        Ok(parsed)
    }
}

impl Scan {
    fn recover_moves(&mut self, old: &[MediaItem]) {
        // Only unambiguous moves in both directions inherit an ID. In
        // particular, two equal-sized releases cannot steal each other's history.
        let mut names: HashMap<String, Vec<&MediaItem>> = HashMap::new();
        let mut folders: HashMap<(String, i64), Vec<&MediaItem>> = HashMap::new();
        let name = |item: &MediaItem| path_key(names::name(Path::new(&item.path)));
        let folder = |item: &MediaItem| {
            path_key(
                &Path::new(&item.path)
                    .parent()
                    .unwrap_or(Path::new(""))
                    .to_string_lossy(),
            )
        };
        for item in old.iter().filter(|i| {
            !i.is_virtual
                && !i.is_extra
                && !import::foreign(&i.path)
                && !self.seen.contains(&i.id)
                && Path::new(&i.path).try_exists().ok() == Some(false)
        }) {
            names.entry(name(item)).or_default().push(item);
            if let Some(size) = item.file_size {
                folders.entry((folder(item), size)).or_default().push(item);
            }
        }
        let mut counts = HashMap::<&str, usize>::new();
        let mut moves = Vec::new();
        for (index, found) in self
            .found
            .iter()
            .enumerate()
            .filter(|(_, f)| f.previous.is_none())
        {
            let item = &found.parsed;
            let mut candidates = HashSet::new();
            for old in names
                .get(&name(item))
                .into_iter()
                .flatten()
                .filter(|old| old.file_size.is_none() || old.file_size == item.file_size)
                .chain(
                    folders
                        .get(&(folder(item), item.file_size.unwrap_or(-1)))
                        .into_iter()
                        .flatten(),
                )
            {
                if old.is_music() == item.is_music() {
                    candidates.insert(old.id.as_str());
                }
            }
            for id in &candidates {
                *counts.entry(id).or_default() += 1;
            }
            if candidates.len() == 1 {
                moves.push((index, *candidates.iter().next().unwrap()));
            }
        }
        for (index, id) in moves {
            if counts[id] == 1 {
                self.found[index].previous = Some(id.to_owned());
                self.seen.insert(id.to_owned());
            }
        }
    }
}

impl local::Files {
    /// Reuse the scanner's merge rules so a late sidecar never bypasses a
    /// field lock. Offline and foreign paths keep their previous local data.
    pub(crate) fn refresh_nfo(&mut self, old: &MediaItem) -> Option<MediaItem> {
        if old.metadata_locked || old.is_virtual || !old.available {
            return None;
        }
        let path = Path::new(&old.path);
        let folder = path.parent()?;
        if import::foreign(&old.path)
            || !path.is_absolute()
            || self.find(folder, names::name(path)).is_none()
        {
            return None;
        }
        let mut parsed = old.clone();
        parsed.local_metadata_fields.clear();
        parsed.local_poster_url = None;
        parsed.local_season_poster_url = None;
        parsed.local_episode_poster_url = None;
        if !self.nfo(&mut parsed, folder) {
            return None;
        }
        let mut item = merge(old, parsed);
        for (name, url) in [
            ("Poster", &mut item.local_poster_url),
            ("SeasonPoster", &mut item.local_season_poster_url),
            ("EpisodePoster", &mut item.local_episode_poster_url),
        ] {
            if !item
                .local_metadata_fields
                .iter()
                .any(|s| s.eq_ignore_ascii_case(name))
            {
                *url = None;
            }
        }
        Some(item)
    }
}

fn merge(old: &MediaItem, mut parsed: MediaItem) -> MediaItem {
    parsed.id = old.id.clone();
    let manual = |key: &str| {
        old.metadata_locked
            || old
                .locked_fields
                .iter()
                .any(|s| s.eq_ignore_ascii_case(key))
    };
    if parsed.is_music() {
        parsed.metadata_locked = old.metadata_locked;
        parsed.locked_fields.clone_from(&old.locked_fields);
        parsed.matched = old.matched;
        parsed.extra.clone_from(&old.extra);
        if manual("Title") {
            parsed.title.clone_from(&old.title);
            parsed.series.clone_from(&old.series);
        }
        if manual("Poster") {
            parsed.poster.clone_from(&old.poster);
            parsed.series_poster.clone_from(&old.series_poster);
            parsed.poster_source.clone_from(&old.poster_source);
        }
        if manual("ShowId") {
            parsed.show_id.clone_from(&old.show_id);
        }
        if manual("Season") {
            parsed.season = old.season;
        }
        if manual("Episode") {
            parsed.episode = old.episode;
        }
        parsed.ensure_identity();
        return parsed;
    }
    let mut item = old.clone();
    item.available = true;
    let replaced =
        item.file_size != parsed.file_size || item.file_write_time != parsed.file_write_time;
    item.path.clone_from(&parsed.path);
    item.file_size = parsed.file_size;
    item.file_write_time = parsed.file_write_time;
    if replaced || parsed.file_runtime_minutes.is_some() {
        item.file_runtime_minutes = parsed.file_runtime_minutes;
        item.file_video_width = parsed.file_video_width;
        item.file_video_height = parsed.file_video_height;
        item.duration_seconds = parsed.duration_seconds;
    }
    if !old.metadata_locked {
        let local = |key: &str| {
            parsed
                .local_metadata_fields
                .iter()
                .any(|s| s.eq_ignore_ascii_case(key))
        };
        let identified =
            old.matched || old.metadata_type.is_some() || old.metadata_provider.is_some();
        if !manual("Title") && (!identified || local("Title")) {
            item.title.clone_from(&parsed.title);
            item.series.clone_from(&parsed.series);
        }
        if !manual("Year") && (!identified || local("Year")) {
            item.year = parsed.year;
        }
        if !manual("Kind") && !identified {
            item.kind.clone_from(&parsed.kind);
        }
        if !manual("ShowId") && item.show_id.is_none() {
            item.show_id.clone_from(&parsed.show_id);
        }
        let provider_order =
            old.numbering_order == "dvd" || old.numbering_order.starts_with("group:");
        let explicit = matches!(
            parsed.numbering_source.as_deref(),
            Some("filename" | "season-folder")
        );
        let restore = explicit
            && !old.matched
            && !(old.metadata_id.is_some()
                && old.absolute_episode.is_some()
                && old.absolute_episode == parsed.absolute_episode.or(parsed.episode))
            && !provider_order
            && old.metadata_type.as_deref() != Some("movie")
            && !old.locked("Title")
            && !old.locked("Kind")
            && !old.locked("ShowId");
        if !identified || local("Season") || local("Episode") || restore {
            if !manual("Season") {
                item.season = parsed.season;
            }
            if !manual("Episode") {
                item.episode = parsed.episode;
                item.episode_end = parsed.episode_end;
                item.absolute_episode = parsed.absolute_episode;
                item.absolute_episode_end = parsed.absolute_episode_end;
                if !manual("NumberingOrder") && !provider_order {
                    item.numbering_order.clone_from(&parsed.numbering_order);
                }
                item.numbering_source.clone_from(&parsed.numbering_source);
                item.numbering_conflict
                    .clone_from(&parsed.numbering_conflict);
            }
        }
        if !manual("Episode")
            && old.absolute_episode.is_none()
            && explicit
            && old.season == parsed.season
            && old.episode == parsed.episode
            && parsed.episode_end.is_none()
        {
            item.episode_end = None;
        }
        if !manual("Episode") && parsed.source_part.is_some() {
            item.source_part = parsed.source_part;
            item.source_part_episode = parsed.source_part_episode;
            item.source_part_episode_end = parsed.source_part_episode_end;
        }
        if !manual("AirDate") && parsed.air_date.is_some() {
            item.air_date.clone_from(&parsed.air_date);
        }
        let from_provider = item.tmdb_fields.get("episodeTitle").is_some()
            || item
                .episode_source
                .as_ref()
                .is_some_and(|s| !s.contains("themoviedb.org"));
        if !manual("EpisodeTitle")
            && (item.series.is_some() || parsed.series.is_none())
            && (local("EpisodeTitle")
                || item.episode_title.is_none()
                || !from_provider && !item.matched)
        {
            item.episode_title.clone_from(&parsed.episode_title);
        }
        if !manual("Poster") && (local("Poster") || !identified || old.poster.is_none()) {
            item.poster.clone_from(&parsed.poster);
            item.poster_source.clone_from(&parsed.poster_source);
            if parsed.series_poster.is_some() {
                item.series_poster.clone_from(&parsed.series_poster);
            }
        }
        macro_rules! copy {
            ($field:ident,$key:literal) => {
                if !manual($key) && local($key) {
                    item.$field.clone_from(&parsed.$field);
                }
            };
        }
        copy!(numbering_order, "NumberingOrder");
        copy!(overview, "Overview");
        copy!(episode_overview, "EpisodeOverview");
        copy!(season_title, "SeasonTitle");
        copy!(season_overview, "SeasonOverview");
        copy!(original_title, "OriginalTitle");
        copy!(air_date, "AirDate");
        copy!(genres, "Genres");
        copy!(cast, "Cast");
        copy!(rating, "Rating");
        copy!(runtime_minutes, "RuntimeMinutes");
        copy!(local_poster_url, "Poster");
        copy!(local_season_poster_url, "SeasonPoster");
        copy!(local_episode_poster_url, "EpisodePoster");
        if !manual("SeasonPoster") && parsed.season_poster.is_some() {
            item.season_poster.clone_from(&parsed.season_poster);
        }
        if !manual("EpisodePoster") && parsed.episode_poster.is_some() {
            item.episode_poster.clone_from(&parsed.episode_poster);
        }
        if !manual("ProviderIds") {
            item.provider_ids.extend(parsed.provider_ids.clone());
        }
        item.local_metadata_fields
            .clone_from(&parsed.local_metadata_fields);
        item.metadata_locked = parsed.metadata_locked;
        for field in &parsed.locked_fields {
            if !item.locked_fields.contains(field) {
                item.locked_fields.push(field.clone());
            }
        }
        if !identified {
            item.metadata_type.clone_from(&parsed.metadata_type);
        }
        if !old.matched && !manual("Episode") && old.metadata_type.as_deref() != Some("movie") {
            if parsed.is_bonus {
                item.airs_after_season = parsed.airs_after_season.or(item.airs_after_season);
            }
            item.is_bonus = parsed.is_bonus;
            item.extra_of.clone_from(&parsed.extra_of);
            item.bonus_kind.clone_from(&parsed.bonus_kind);
        }
    }
    item.is_extra = parsed.is_extra;
    item.source_library_kind = parsed.source_library_kind;
    item.series_path = if item.series.is_some() {
        parsed.series_path.or(item.series_path)
    } else {
        None
    };
    item.ensure_identity();
    item
}
