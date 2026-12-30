use super::*;
use crate::{
    browse::catalog::Catalog,
    library::{HeaderProbe, LibraryFolder, Wanted, store},
};
use std::collections::HashMap;
use tokio::sync::oneshot;

pub(crate) struct Startup {
    pub(super) library: Library,
    pub(super) queues: anyhow::Result<crate::queues::SavedState>,
    pub(super) phone: Phone,
    pub(super) load: oneshot::Receiver<anyhow::Result<Snapshot>>,
}

impl Startup {
    pub(crate) fn open(data: &Path) -> anyhow::Result<Self> {
        let library = Library::open(data)?;
        // Migrating a legacy queue and acquiring the phone host identity
        // both need SQLite's writer. Finish them before the metadata sweep
        // takes it, so the window never races the sweep for a write lock.
        let queues = crate::queues::load(&library);
        let phone = Phone::new(library.clone(), data.to_owned());

        // Start before platform, font and renderer initialization. Never
        // wait for a large library on the window thread.
        let db = library.clone();
        let (send, load) = oneshot::channel();
        std::thread::spawn(move || match db.prepare_startup() {
            Ok(cleanup) => {
                let _ = send.send(Snapshot::read(&db, true, true));
                cleanup();
            }
            Err(e) => {
                let _ = send.send(Err(e));
            }
        });
        Ok(Self {
            library,
            queues,
            phone,
            load,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Landing {
    page: Page,
    camera: bool,
    music: bool,
}

impl Landing {
    fn new(folders: &[LibraryFolder], has_items: bool, rooms: &str) -> Self {
        let camera = folders.iter().any(LibraryFolder::camera);
        let page = if camera && folders.iter().all(LibraryFolder::camera) {
            Page::Camera
        } else if folders.is_empty() && !has_items && matches!(rooms.trim(), "" | "[]" | "null") {
            Page::Welcome
        } else {
            Page::Browse(BrowsePage::Home)
        };
        Self {
            page,
            camera,
            music: folders.iter().any(|f| f.kind == "Music"),
        }
    }

    // A pending snapshot says nothing about whether this is a new profile.
    // A folderless profile can still have saved rooms or tracked titles.
    fn read(db: &Library) -> anyhow::Result<Self> {
        let mut connection = db.connect()?;
        let tx = connection.transaction()?;
        let folders: Vec<LibraryFolder> = store::get_json(&tx, "folders")?;
        if !folders.is_empty() {
            return Ok(Self::new(&folders, false, ""));
        }
        let has_items = tx.query_row("SELECT EXISTS(SELECT 1 FROM media)", [], |r| r.get(0))?;
        let rooms = store::setting(&tx, "rooms")?.unwrap_or_default();
        Ok(Self::new(&folders, has_items, &rooms))
    }
}

pub(super) struct Snapshot {
    landing: Landing,
    status: String,
    items: Vec<MediaItem>,
    browse: Catalog,
    queue_items: Vec<MediaItem>,
    tracking: HashMap<String, Wanted>,
    missing: Vec<HeaderProbe>,
    startup_refresh: bool,
}

impl Snapshot {
    fn read(db: &Library, initial: bool, backfill: bool) -> anyhow::Result<Self> {
        let (items, tracking) = db.all_with_tracking()?;
        let folders = db.folders()?;
        let rooms = if folders.is_empty() && items.is_empty() {
            db.setting("rooms")?.unwrap_or_default()
        } else {
            String::new()
        };
        let mut landing = Landing::new(&folders, !items.is_empty(), &rooms);
        landing.music |= items.iter().any(MediaItem::is_music);
        let available = items.iter().filter(|m| m.available).count();
        let status = format!(
            "{available} {} available · {} {}",
            if available == 1 { "video" } else { "videos" },
            folders.len(),
            if folders.len() == 1 {
                "folder"
            } else {
                "folders"
            }
        );
        let missing = if backfill {
            items
                .iter()
                .filter_map(MediaItem::missing_headers)
                .collect()
        } else {
            Vec::new()
        };
        let startup_refresh = initial
            && !items.is_empty()
            && db
                .setting("artwork")
                .is_ok_and(|value| value.as_deref() != Some("false"));
        // Build the index and independent editable copies off the UI thread.
        let (browse, queue_items) = if initial && items.len() >= 512 {
            rayon::join(|| Catalog::new(items.clone()), || items.clone())
        } else {
            (Catalog::new(items.clone()), items.clone())
        };
        Ok(Self {
            landing,
            status,
            browse,
            queue_items,
            items,
            tracking,
            missing,
            startup_refresh,
        })
    }

    fn apply_progress(&mut self, pending: &mut crate::phone::PendingProgress) {
        for progress in pending.take() {
            if let Some(&i) = self.browse.by_id.get(&progress.id) {
                progress.apply(&mut self.items[i]);
                progress.apply(&mut self.queue_items[i]);
                self.browse.update_progress(&progress);
            }
        }
    }
}

impl Shell {
    pub(super) fn show_downloads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.acquisition.update(cx, |a, cx| a.review(cx));
        self.navigate(Page::Settings, window, cx);
        self.settings.update(cx, |s, cx| {
            s.refresh_downloads(cx);
            s.open_downloads(cx);
        });
    }

    pub(super) fn start_collection(
        &mut self,
        mut load: oneshot::Receiver<anyhow::Result<Snapshot>>,
        file: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // When the snapshot won the race, use it on the very first draw.
        let ready = match load.try_recv() {
            Ok(snapshot) => Some(snapshot),
            Err(oneshot::error::TryRecvError::Empty) => None,
            Err(oneshot::error::TryRecvError::Closed) => {
                Some(Err(anyhow::anyhow!("Library worker stopped.")))
            }
        };
        let landing = match &ready {
            Some(Ok(snapshot)) => Some(snapshot.landing),
            Some(Err(_)) => None,
            None => Landing::read(&self.library).ok(),
        };
        if let Some(landing) = landing {
            self.camera.enabled = landing.camera;
            self.music = landing.music;
            self.navigate(landing.page, window, cx);
        }
        if let Some(snapshot) = ready {
            self.apply_snapshot(snapshot, file.is_some(), window, cx);
            if let Some(path) = file {
                self.open_path(path, window, cx);
            }
        } else {
            self.receive_snapshot(async move { load.await? }, file, window, cx);
        }
    }

    pub(super) fn reload(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.load_snapshot(true, window, cx);
    }

    fn load_snapshot(&mut self, backfill: bool, window: &Window, cx: &mut Context<Self>) {
        if backfill && self.page == Page::Browse(BrowsePage::Search) {
            self.search_languages_pending = true;
        }
        let db = self.library.clone();
        let load = cx.background_spawn(async move { Snapshot::read(&db, false, backfill) });
        self.receive_snapshot(load, None, window, cx);
    }

    // A scan, an edit and a metadata refresh can finish in any order.
    // The newest request must win even if an earlier snapshot takes longer.
    fn receive_snapshot(
        &mut self,
        load: impl Future<Output = anyhow::Result<Snapshot>> + 'static,
        file: Option<PathBuf>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.load_revision += 1;
        self.language_progress = None;
        self.loading_collection = true;
        self.pending_progress.start();
        let revision = self.load_revision;
        cx.spawn_in(window, async move |this, cx| {
            let snapshot = load.await;
            let _ = this.update_in(cx, |s, window, cx| {
                if revision == s.load_revision {
                    s.apply_snapshot(snapshot, file.is_some(), window, cx);
                }
                if let Some(path) = file {
                    s.open_path(path, window, cx)
                }
            });
        })
        .detach();
    }

    fn apply_snapshot(
        &mut self,
        snapshot: anyhow::Result<Snapshot>,
        opening_file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loading_collection = false;
        let mut snapshot = match snapshot {
            Ok(snapshot) => snapshot,
            Err(e) => {
                self.pending_progress.finish(&mut []);
                self.added_title = None;
                self.browse.update(cx, |b, cx| b.load_failed(cx));
                self.status = format!("Could not read library. {e}");
                cx.notify();
                return;
            }
        };
        snapshot.apply_progress(&mut self.pending_progress);
        let Snapshot {
            items,
            browse,
            queue_items,
            tracking,
            landing,
            status,
            missing,
            startup_refresh,
        } = snapshot;
        self.music = landing.music;
        self.camera.enabled = landing.camera;
        self.library_status = status;
        // A scan can supersede the first snapshot or publish its own status.
        if self.status == LOADING_LIBRARY {
            self.status = self.library_status.clone();
        }
        if startup_refresh {
            // Give a launch file or phone handoff time to start playing.
            let playing = opening_file || self.phone_play.is_some();
            cx.spawn(async move |this, cx| {
                let delay = Duration::from_secs(if playing { 10 } else { 1 });
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |s, cx| {
                    s.lookup.update(cx, |lookup, cx| lookup.refresh(4, cx));
                });
            })
            .detach();
        }
        self.items = items;
        self.backfill_headers(missing, window, cx);
        let added = self.added_title.take();
        self.browse.update(cx, |b, cx| {
            b.set_catalog(browse, tracking, cx);
            if self.page == Page::Browse(BrowsePage::Library)
                && let Some(title) = added
                && let Some(item) = crate::lookup::matching::existing(&self.items, &title)
            {
                b.open_title(&item.id, cx);
            }
        });
        self.queues.update(cx, |q, cx| q.set_items(queue_items, cx));
        self.refresh_playing_item(cx);
        if (self.page == Page::Welcome && landing.page != Page::Welcome)
            || (self.page == Page::Camera && !self.camera.enabled)
            || (self.page == Page::Browse(BrowsePage::Music) && !self.music)
        {
            self.navigate(Page::Browse(BrowsePage::Home), window, cx);
        }
        cx.notify();
    }

    // Search validates file versions and external subtitles on entry, not
    // on every keystroke. Coalesce navigation during a load or scan.
    pub(super) fn refresh_search_languages(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.search_languages_pending = true;
        if !self.loading_collection {
            self.backfill_headers(Vec::new(), window, cx);
        }
    }

    // Probe in small batches after the initial library has rendered. A
    // newer snapshot or a closed window cancels the rest of this pass.
    fn backfill_headers(
        &mut self,
        mut missing: Vec<crate::library::HeaderProbe>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.scan.is_some() {
            return;
        }
        let search = self.search_languages_pending && missing.is_empty();
        if search {
            // A second entry while this pass is running schedules one more.
            self.search_languages_pending = false;
            missing.extend(self.items.iter().filter_map(MediaItem::search_headers));
        }
        if missing.is_empty() {
            self.search_languages_pending = false;
            return;
        }
        self.loading_collection = true;
        let revision = self.load_revision;
        let library = self.library.clone();
        let total = missing.len();
        // Show progress even if the first batch is waiting for a slow disk.
        // Dropping the task on completion avoids flashing it for warm passes.
        let delayed_note = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let _ = this.update(cx, |s, cx| {
                if revision == s.load_revision && s.scan.is_none() {
                    s.language_progress.get_or_insert((0, total));
                    cx.notify();
                }
            });
        });
        cx.spawn_in(window, async move |this, cx| {
            let mut reload = false;
            let mut pass = crate::library::HeaderBackfill::default();
            let mut last = Instant::now();
            let mut done = 0;
            for chunk in missing.chunks(8) {
                if !this
                    .update(cx, |s, _| s.load_revision == revision && s.scan.is_none())
                    .unwrap_or(false)
                {
                    return;
                }
                let library = library.clone();
                let batch = chunk.to_vec();
                done += batch.len();
                let (next, result) = cx
                    .background_executor()
                    .spawn(async move {
                        let result = pass.batch(&library, &batch).and_then(|count| {
                            let publish = if done == total {
                                search
                            } else {
                                last.elapsed() >= Duration::from_secs(1)
                            };
                            let updates =
                                publish.then(|| pass.take_changes(&library)).transpose()?;
                            Ok((count, updates))
                        });
                        (pass, result)
                    })
                    .await;
                pass = next;
                let Ok((count, updates)) = result else {
                    // Reconcile any already committed batches once on failure.
                    reload = true;
                    break;
                };
                // A startup pass can also update dimensions and runtime.
                // The Search-only pass never needs a full library reload.
                reload |= !search && count > 0;
                if let Some(updates) = updates {
                    last = Instant::now();
                    let _ = this.update(cx, |s, cx| {
                        if s.load_revision == revision && s.scan.is_none() {
                            if done < total {
                                s.language_progress = Some((done, total));
                                cx.notify();
                            }
                            if !updates.is_empty() {
                                s.browse.update(cx, |b, cx| {
                                    b.update_languages(&updates, &mut s.items, cx)
                                });
                            }
                        }
                    });
                }
            }
            drop(delayed_note);
            let _ = this.update_in(cx, |s, w, cx| {
                if revision == s.load_revision {
                    s.loading_collection = false;
                    if s.language_progress.take().is_some() {
                        cx.notify();
                    }
                    if reload {
                        s.load_snapshot(false, w, cx);
                    } else if s.search_languages_pending {
                        s.backfill_headers(Vec::new(), w, cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn camera_folders_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The database transaction has committed. Invalidate any earlier load
        // and withdraw its rows from every live catalog before the scan starts.
        self.load_revision += 1;
        self.loading_collection = false;
        self.language_progress = None;
        self.pending_progress.finish(&mut self.items);
        self.rooms.update(cx, |r, cx| r.refresh_shared_library(cx));
        {
            let folders = self.library.camera_folders.borrow();
            self.camera.enabled = folders.enabled();
            folders.withdraw(&mut self.items);
            self.browse
                .update(cx, |b, cx| b.withdraw_camera_items(&folders, cx));
            if self
                .playback
                .current
                .as_ref()
                .is_some_and(|m| folders.contains(m))
            {
                self.playback.current = None;
            }
        }
        self.queues
            .update(cx, |q, cx| q.set_items(self.items.clone(), cx));
        self.publish_queues(cx);
        self.update_controls(cx);
        if self.page == Page::Camera {
            if self.camera.enabled {
                self.load_camera(cx);
            } else {
                self.navigate(Page::Browse(BrowsePage::Home), window, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn cancel_scan(&self) {
        if let Some(flag) = &self.scan {
            flag.store(true, Ordering::Release);
        }
    }

    pub(super) fn rescan(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.start_scan(ScanMode::Manual, window, cx);
    }

    pub(super) fn start_scan(&mut self, mode: ScanMode, window: &Window, cx: &mut Context<Self>) {
        self.scan_folders(mode, None, window, cx);
    }

    pub(super) fn scan_folders(
        &mut self,
        mode: ScanMode,
        folder: Option<tracking::Link>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.scan.is_some() {
            if folder.is_some() {
                self.status = "Wait for the scan to finish, then link the folder.".into();
                cx.notify();
            } else {
                self.scan_pending = true;
            }
            return;
        }
        let token = Arc::new(AtomicBool::new(false));
        let linking = folder.is_some();
        self.scan = Some(token.clone());
        self.settings.update(cx, |s, cx| s.set_scanning(true, cx));
        self.status = "Scanning folders…".into();
        cx.notify();
        let (tx, rx) = async_channel::bounded(1);
        let db = self.library.clone();
        let scan = cx.background_executor().spawn(async move {
            if let Some(link) = &folder {
                link.register(&db)?;
            }
            let mut last = Instant::now();
            db.scan_with_progress(mode, move |count, path| {
                if last.elapsed() >= Duration::from_millis(150) {
                    let file = path.file_name().unwrap_or_default().to_string_lossy();
                    let _ = tx.try_send(format!("Scanning {count} · {file}"));
                    last = Instant::now();
                }
                !token.load(Ordering::Acquire)
            })
            .map(|report| (report, folder))
        });
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(status) = rx.recv().await {
                if this
                    .update(cx, |s, cx| {
                        s.status = status;
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            let result = scan.await;
            let _ = this.update_in(cx, |s, window, cx| {
                let cancelled = s
                    .scan
                    .take()
                    .is_some_and(|flag| flag.load(Ordering::Acquire));
                s.settings.update(cx, |v, cx| v.set_scanning(false, cx));
                if linking {
                    s.folder_watch.settings_changed();
                }
                s.status = match result {
                    _ if cancelled => "Scan cancelled".into(),
                    Ok((report, folder)) => {
                        if let Some(link) = folder {
                            s.link_folder(link, false, window, cx);
                        } else if report.scanned > 0
                            && (mode == ScanMode::Manual
                                || report.added + report.updated + report.missing + report.removed
                                    > 0)
                        {
                            s.lookup.update(cx, |l, cx| l.refresh(4, cx));
                        }
                        let mut summary = format!(
                            "Scanned {} · {} added · {} updated · {} missing · {} removed",
                            report.scanned,
                            report.added,
                            report.updated,
                            report.missing,
                            report.removed
                        );
                        if let Some(warning) = report.warnings.first() {
                            summary.push_str(&format!(" · {warning}"));
                        }
                        summary
                    }
                    Err(e) => format!("Scan failed. {e}"),
                };
                s.reload(window, cx);
                if std::mem::take(&mut s.scan_pending) && !cancelled {
                    s.start_scan(ScanMode::Automatic, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn edit_metadata(
        &mut self,
        ids: Vec<String>,
        edit: crate::browse::MetadataEdit,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let library = self.library.clone();
        let save = cx
            .background_executor()
            .spawn(async move { edit.save(&library, &ids).map(|()| ids) });
        cx.spawn_in(window, async move |this, cx| {
            let saved = save.await;
            let _ = this.update_in(cx, |s, w, cx| {
                match saved {
                    Ok(ids) => {
                        s.reload(w, cx);
                        if matches!(edit, crate::browse::MetadataEdit::Numbering(_)) {
                            s.lookup
                                .update(cx, |lookup, cx| lookup.refresh_numbering(ids, cx));
                        }
                    }
                    Err(error) => s.status = format!("Could not save metadata. {error}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn store_edits(&mut self, changes: Vec<MediaItem>, window: &Window, cx: &mut Context<Self>) {
        let db = self.library.clone();
        let write = cx.background_executor().spawn(async move {
            use crate::library::store;
            let mut connection = db.connect()?;
            let tx =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for media in changes {
                let previous = store::raw_item(&tx, &media.id)?.ok_or_else(|| {
                    anyhow::anyhow!("This item was removed while you were editing it.")
                })?;
                store::write(&tx, media, Some(&previous))?;
            }
            tx.commit()?;
            anyhow::Ok(())
        });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = write.await;
            let _ = this.update_in(cx, |s, w, cx| {
                match outcome {
                    Ok(()) => s.reload(w, cx),
                    Err(e) => s.status = format!("Could not save your edits. {e}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn browse_event(
        &mut self,
        _: &Entity<Browse>,
        event: &BrowseEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use BrowseEvent::*;
        let edit = match event {
            HideContinue { id, .. } => Some(self.library.hide_continue(id, true)),
            MarkSelectedWatched { files, grouped } => Some(self.library.mark_selected_watched(
                files.iter().map(String::as_str),
                grouped.iter().map(String::as_str),
            )),
            SetWatched(ids, watched) if ids.len() == 1 => {
                Some(self.library.mark_watched(&ids[0], *watched))
            }
            SetWatched(ids, watched) => Some(
                self.library
                    .mark_many_watched(ids.iter().map(String::as_str), *watched),
            ),
            _ => None,
        };
        if let Some(result) = edit {
            match result {
                Ok(()) => {
                    if matches!(event, SetWatched(_, _) | MarkSelectedWatched { .. })
                        && self.player.read(cx).paused()
                    {
                        self.save_playback(false, cx);
                    }
                    if let HideContinue { title, .. } = event {
                        self.status = format!(
                            "Removed {title} from Continue watching. It comes back once you play it."
                        );
                    }
                    self.reload(window, cx);
                }
                Err(e) => self.status = e.to_string(),
            }
        }
        match event {
            Play(id) | Restart(id) => self.play_item(id, matches!(event, Restart(_)), window, cx),
            WatchTogether(id) => self.play_together(id, window, cx),
            AddToQueue(id) => self
                .queues
                .update(cx, |q, cx| q.offer_add(vec![id.clone()], window, cx)),
            QueueMany(ids) => self
                .queues
                .update(cx, |q, cx| q.offer_add(ids.clone(), window, cx)),
            PlayAll(ids) => self.play_all(ids.clone(), window, cx),
            OpenFolders => self.folders(window, cx),
            Rescan => self.rescan(window, cx),
            PageChanged(page) => {
                self.added_title = None;
                if matches!(self.page, Page::Browse(_)) {
                    let to = Page::Browse(*page);
                    if self.page != to && *page == BrowsePage::Search {
                        self.refresh_search_languages(window, cx);
                    }
                    self.page = to;
                }
            }
            OpenFolder(id) => {
                if let Some(item) = self.item(id) {
                    cx.reveal_path(Path::new(&item.path))
                }
            }
            JoinRoom => self.join_from_welcome(window, cx),
            AddTitle(query) => self.add_title(query.clone(), window, cx),
            BackdropChanged => {}
            EditMetadata(ids, edit) => self.edit_metadata(ids.clone(), *edit, window, cx),
            SaveItems(changes) => self.store_edits(changes.clone(), window, cx),
            Version(key, value) => match self.library.set_setting(key, value) {
                Ok(()) => self.reload(window, cx),
                Err(e) => self.status = e.to_string(),
            },
            Remove(targets) => self.confirm_removal(targets.clone(), window, cx),
            Tracking(action) => self.tracking_action(action.clone(), window, cx),
            Acquire(id, season) => {
                if let Some(item) = self.item(id).cloned() {
                    self.acquisition
                        .update(cx, |a, cx| a.acquire(item, *season, window, cx));
                }
            }
            Follow(id) => {
                if let Some(item) = self.item(id).cloned() {
                    self.acquisition
                        .update(cx, |a, cx| a.follow(item, window, cx));
                }
            }
            ExportNfo(id) => {
                if let Some(item) = self.item(id).cloned() {
                    let write = cx
                        .background_executor()
                        .spawn(async move { item.export_nfo() });
                    cx.spawn(async move |this, cx| {
                        let result = write.await;
                        let _ = this.update(cx, |s, cx| {
                            s.status = match result {
                                Ok(()) => "NFO metadata saved beside the video.".into(),
                                Err(e) => format!("Could not save NFO metadata. {e}"),
                            };
                            cx.notify();
                        });
                    })
                    .detach();
                }
            }
            FindSubtitles(id) => {
                if let Some(item) = self
                    .item(id)
                    .filter(|m| m.available && !m.is_virtual && !m.is_music())
                {
                    let path = std::path::PathBuf::from(&item.path);
                    self.dialog = true;
                    self.lookup
                        .update(cx, |lookup, cx| lookup.subtitles(path, window, cx));
                }
            }
            FixMatch(id) => {
                if let Some(m) = self.item(id).cloned() {
                    self.dialog = true;
                    self.lookup.update(cx, |l, cx| l.fix_match(m, window, cx));
                }
            }
            HideContinue { .. } | SetWatched(_, _) | MarkSelectedWatched { .. } => {}
        }
        cx.notify();
    }

    pub(super) fn queue_event(
        &mut self,
        _: &Entity<Queues>,
        event: &QueueEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            QueueEvent::Edit(edit) => self
                .rooms
                .update(cx, |r, cx| r.edit_queue(edit.clone(), cx)),
            QueueEvent::OpenFolders => self.folders(window, cx),
            QueueEvent::Status(s) => self.status = s.clone(),
            QueueEvent::Dismissed if self.page == Page::Player => {
                self.player
                    .update(cx, |player, cx| player.focus(window, cx));
            }
            QueueEvent::Dismissed => window.focus(&self.focus, cx),
            QueueEvent::Play(queue, ids, index) => {
                self.play_queue(queue.clone(), ids.clone(), *index, window, cx)
            }
            QueueEvent::Changed(ids, index) => {
                if self.playback.queue {
                    self.playback.ids = ids.clone();
                    self.playback.index = *index;
                    self.update_controls(cx);
                }
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{BrowsePage, Landing, Library, LibraryFolder, MediaItem, Page, Snapshot, Startup};

    #[test]
    fn first_frame_matches_the_loaded_library() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = Library::open(temp.path())?;
        let check = |page, camera, music| -> anyhow::Result<()> {
            let expected = Landing {
                page,
                camera,
                music,
            };
            assert_eq!(Landing::read(&db)?, expected);
            assert_eq!(Snapshot::read(&db, true, true)?.landing, expected);
            Ok(())
        };
        let home = Page::Browse(BrowsePage::Home);
        check(Page::Welcome, false, false)?;
        db.set_setting("rooms", r#"[{"name":"Movie night"}]"#)?;
        check(home, false, false)?;
        db.set_setting("rooms", "[]")?;
        let folder = |kind: &str| LibraryFolder {
            kind: kind.to_owned(),
            path: temp.path().join(kind).to_string_lossy().into_owned(),
        };
        db.set_folders(&[folder("Mixed")])?;
        check(home, false, false)?;
        db.set_folders(&[folder("Camera")])?;
        check(Page::Camera, true, false)?;
        db.set_folders(&[folder("Camera"), folder("Music")])?;
        check(home, true, true)?;
        db.set_folders(&[])?;
        db.save(&MediaItem {
            id: "tracked".into(),
            path: "missing".into(),
            title: "Tracked".into(),
            is_virtual: true,
            ..Default::default()
        })?;
        check(home, false, false)?;
        Ok(())
    }

    #[test]
    fn first_frame_does_not_have_to_decode_the_catalog() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = Library::open(temp.path())?;
        db.connect()?.execute(
            "INSERT INTO media VALUES ('bad','bad.mkv','{\"title\":42}')",
            [],
        )?;
        assert_eq!(Landing::read(&db)?.page, Page::Browse(BrowsePage::Home));
        assert!(Startup::open(temp.path())?.load.blocking_recv()?.is_err());
        Ok(())
    }

    #[test]
    fn startup_prepares_legacy_queue_and_phone_before_the_window() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        // Simulate another window owning the transport. No listener or
        // network connection is needed to initialize the phone settings.
        let transport = std::fs::File::create(temp.path().join("phone-remote.lock"))?;
        transport.lock()?;
        let db = Library::open(temp.path())?;
        db.set_setting("queue", r#"["first","second","first"]"#)?;
        db.set_setting("queuePosition", "1")?;
        db.set_setting("phoneRemote", "on")?;
        db.set_setting("server", "http://127.0.0.1:1")?;

        let startup = Startup::open(temp.path())?;
        let (saved, active, position) = startup.queues?;
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].media_ids, ["first", "second", "first"]);
        assert_eq!(active.as_ref(), Some(&saved[0].id));
        assert_eq!(position, Some(1));
        assert_eq!(db.queues()?, saved);
        assert!(startup.phone.active());
        assert!(db.setting("phoneRemoteHostKey")?.is_some());
        startup.load.blocking_recv()??;
        Ok(())
    }
}
