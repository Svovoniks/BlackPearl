use super::*;

#[derive(Default)]
pub(super) struct Folders {
    rows: Vec<LibraryFolder>,
    selected: usize,
    counts: Vec<usize>,
    skipped: Vec<String>,
    pub scanning: bool,
    saving: bool,
    pub loaded: bool,
    pending: Option<Task<()>>,
    pub manual: Option<ManualPicker>,
}

pub(super) struct ManualPicker {
    kind: &'static str,
    parent: Option<String>,
    input: Entity<TextInput>,
    checking: Option<Task<()>>,
}

const KINDS: [(&str, &str); 6] = [
    ("Anime", "Anime"),
    ("Show", "Shows"),
    ("Movie", "Movies"),
    ("Mixed", "Mixed"),
    ("Music", "Music"),
    ("Camera", "My Camera"),
];
fn name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_owned()
}
fn normal(path: &str) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(path.to_lowercase())
    } else {
        PathBuf::from(path)
    }
}
fn inside(path: &Path, folder: &Path) -> bool {
    path != folder && path.starts_with(folder)
}
fn owner(path: &Path, folders: &[PathBuf]) -> Option<usize> {
    folders
        .iter()
        .enumerate()
        .filter(|(_, root)| inside(path, root))
        .max_by_key(|(_, root)| root.as_os_str().len())
        .map(|(i, _)| i)
}

// Nested roots show the path from the enclosing library folder, preserving the
// user's casing on file systems where comparisons are case-insensitive.
fn location(path: &str, roots: &[PathBuf]) -> String {
    let Some(parent) = Path::new(path).parent() else {
        return String::new();
    };
    let Some(i) = owner(&normal(path), roots) else {
        return parent.display().to_string();
    };
    let skip = roots[i].components().count().saturating_sub(1);
    parent
        .components()
        .skip(skip)
        .collect::<PathBuf>()
        .display()
        .to_string()
}

impl Settings {
    pub(super) fn load_folders(&mut self, cx: &mut Context<Self>) {
        self.folders.loaded = true;
        let selected = self
            .folders
            .rows
            .get(self.folders.selected)
            .map(|f| f.path.clone());
        match self.library.folders() {
            Ok(rows) => {
                self.folders.selected = rows
                    .iter()
                    .position(|f| Some(&f.path) == selected.as_ref())
                    .unwrap_or(0);
                if rows != self.folders.rows {
                    self.folders.counts.clear();
                }
                self.folders.rows = rows;
            }
            Err(e) => {
                self.message(e, cx);
                return;
            }
        }
        match serde_json::from_str(&self.values["exclusions"]) {
            Ok(skipped) => self.folders.skipped = skipped,
            Err(e) => {
                self.message(e, cx);
                return;
            }
        }
        if self.folders.rows.is_empty() {
            self.folders.pending = None;
            return;
        }
        let library = self.library.clone();
        let roots: Vec<_> = self.folders.rows.iter().map(|f| normal(&f.path)).collect();
        let counts = cx.background_executor().spawn(async move {
            let mut counts = vec![0; roots.len()];
            for item in library.all()? {
                if !item.is_virtual
                    && let Some(i) = owner(&normal(&item.path), &roots)
                {
                    counts[i] += 1;
                }
            }
            Ok::<_, anyhow::Error>(counts)
        });
        self.folders.pending = Some(cx.spawn(async move |view, cx| {
            let result = counts.await;
            let _ = view.update(cx, |s, cx| {
                match result {
                    Ok(counts) => s.folders.counts = counts,
                    Err(e) => s.message(e, cx),
                }
                cx.notify();
            });
        }));
    }
    fn save_folders(
        &mut self,
        rows: Vec<LibraryFolder>,
        selected: usize,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(
            !self.folders.scanning && !self.folders.saving,
            "Wait for the folder update to finish."
        );
        // Moving folders into My Camera can withdraw many rows. Do the
        // transaction off the UI thread, before starting the cancellable scan.
        let db = self.library.clone();
        let previous = self.folders.rows.clone();
        self.folders.saving = true;
        cx.notify();
        let save = cx.background_executor().spawn(async move {
            let camera_changed = db.replace_folders(&previous, &rows)?;
            Ok::<_, anyhow::Error>((rows, camera_changed))
        });
        cx.spawn(async move |view, cx| {
            let result = save.await;
            let _ = view.update(cx, |s, cx| {
                s.folders.saving = false;
                match result {
                    Ok((rows, camera_changed)) => {
                        if camera_changed {
                            cx.emit(SettingsEvent::CameraFoldersChanged);
                        }
                        s.folders.rows = rows;
                        s.folders.selected = selected;
                        s.folders.counts.clear();
                        s.load_folders(cx);
                        cx.emit(SettingsEvent::Rescan);
                    }
                    Err(e) => s.message(e, cx),
                }
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }
    fn save_skipped(&mut self, paths: Vec<String>, cx: &mut Context<Self>) -> Result<()> {
        ensure!(
            !self.folders.scanning && !self.folders.saving,
            "Wait for the scan to finish."
        );
        self.save("exclusions", serde_json::to_string(&paths)?, cx)?;
        self.folders.skipped = paths;
        self.refresh_camera_search(true, cx);
        Ok(())
    }
    fn add_paths(
        &mut self,
        paths: Vec<PathBuf>,
        kind: &'static str,
        parent: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let mut rows = self.folders.rows.clone();
        let mut skipped = self.folders.skipped.clone();
        let mut outside = false;
        for path in paths {
            let path = path
                .to_str()
                .ok_or_else(|| anyhow!("This folder name cannot be stored in the library."))?;
            if let Some(root) = &parent {
                if !inside(&normal(path), &normal(root)) {
                    outside = true;
                    continue;
                }
                if !skipped.iter().any(|p| normal(p) == normal(path)) {
                    skipped.push(path.to_owned());
                }
            } else if !rows.iter().any(|f| normal(&f.path) == normal(path)) {
                rows.push(LibraryFolder {
                    path: path.to_owned(),
                    kind: kind.to_owned(),
                });
            }
        }
        if rows != self.folders.rows {
            let index = rows.len() - 1;
            self.save_folders(rows, index, cx)?;
        }
        if skipped != self.folders.skipped {
            self.save_skipped(skipped, cx)?;
        }
        if outside && let Some(root) = parent {
            self.message(format!("Choose folders inside {root}. To leave out a whole library folder, remove it instead."),cx);
        }
        Ok(())
    }
    fn pick_folders(
        &mut self,
        kind: &'static str,
        parent: Option<String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let prompt = parent
            .as_ref()
            .map(|p| format!("Choose subfolders of {} to skip", name(p)))
            .unwrap_or_else(|| {
                if kind == "Camera" {
                    "Choose a photo and video folder to share with paired TVs".to_owned()
                } else {
                    "Choose a movie, show, anime or music folder".to_owned()
                }
            });
        let answer = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = answer.await;
            let _ = view.update_in(cx, |s, window, cx| {
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Err(e) = s.add_paths(paths, kind, parent, cx) {
                            s.message(e, cx);
                        }
                    }
                    Ok(Ok(None)) => return, // the user cancelled the native chooser
                    _ if s.section == Section::Folders => s.enter_path(kind, parent, window, cx),
                    _ => return,
                }
                cx.notify();
            });
        })
        .detach();
    }

    // Some Linux window managers have no desktop file chooser portal. Keep
    // folder setup usable there without requiring another external program.
    fn enter_path(
        &mut self,
        kind: &'static str,
        parent: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| TextInput::new("Full folder path", self.theme, cx));
        cx.subscribe(&input, |s, _, ev: &InputEvent, cx| {
            match ev {
                InputEvent::Escape => {
                    s.folders.manual = None;
                    s.error = None;
                }
                InputEvent::Submit => {
                    if let Err(e) = s.confirm_path(cx) {
                        s.message(e, cx);
                    }
                }
                InputEvent::Changed(_) => {
                    if let Some(manual) = &mut s.folders.manual {
                        manual.checking = None;
                    }
                    s.error = None;
                }
            }
            cx.notify();
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        self.folders.manual = Some(ManualPicker {
            kind,
            parent,
            input,
            checking: None,
        });
    }

    fn confirm_path(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let Some(manual) = &mut self.folders.manual else {
            return Ok(());
        };
        let text = manual.input.read(cx).value().trim().trim_matches('"');
        let path = PathBuf::from(text);
        ensure!(
            path.is_absolute()
                && !path
                    .components()
                    .any(|part| part == std::path::Component::ParentDir),
            "Enter the full path of a folder. Leave out any parent directory shortcuts (..)."
        );
        if let Some(root) = &manual.parent {
            ensure!(
                inside(&normal(text), &normal(root)),
                "Choose a subfolder inside {root}."
            );
        }
        let parent = manual.parent.clone();
        let kind = manual.kind;
        let check = cx.background_executor().spawn(async move {
            ensure!(
                path.is_dir(),
                "This folder is unavailable. Check its path and try again."
            );
            Ok::<_, anyhow::Error>(path)
        });
        manual.checking = Some(cx.spawn(async move |view, cx| {
            let result = check.await;
            let _ = view.update(cx, |s, cx| {
                match result.and_then(|path| s.add_paths(vec![path], kind, parent, cx)) {
                    Ok(()) => {
                        s.folders.manual = None;
                        s.error = None;
                    }
                    Err(e) => {
                        if let Some(manual) = &mut s.folders.manual {
                            manual.checking = None;
                        }
                        s.message(e, cx);
                    }
                }
                cx.notify();
            });
        }));
        Ok(())
    }

    fn manual_picker(&self, manual: &ManualPicker, cx: &Context<Self>) -> Div {
        let skip = manual.parent.is_some();
        let hint = if let Some(parent) = &manual.parent {
            format!(
                "The system folder picker couldn't open. Enter the full path of a subfolder inside {parent}."
            )
        } else if manual.kind == "Camera" {
            "Enter the full path of a photo and video folder. Paired TVs can browse it.".to_owned()
        } else {
            "The system folder picker couldn't open. Enter the full path of the folder to scan."
                .to_owned()
        };
        let busy = manual.checking.is_some();
        self.card()
            .child(title(if skip {
                "Skip a subfolder"
            } else if manual.kind == "Camera" {
                "Add camera folder"
            } else {
                "Add folder"
            }))
            .child(self.hint(hint).mb(px(10.)))
            .child(manual.input.clone())
            .child(
                row()
                    .mt(px(12.))
                    .gap(px(8.))
                    .child(self.button(
                        "apply-path",
                        if busy {
                            "Checking…"
                        } else if skip {
                            "Skip subfolder"
                        } else {
                            "Add folder"
                        },
                        !busy && !self.folders.scanning && !self.folders.saving,
                        cx,
                        |s, _, cx| s.confirm_path(cx),
                    ))
                    .child(self.button("cancel-path", "Cancel", true, cx, |s, _, _| {
                        s.folders.manual = None;
                        Ok(())
                    })),
            )
    }
    fn remove_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.folders.rows.get(self.folders.selected) else {
            return;
        };
        let path = folder.path.clone();
        let answer=window.prompt(PromptLevel::Warning,&format!("Remove {}",name(&path)),
            Some(&format!("Stop scanning {path}? Its files stay where they are, and adding the folder again brings them back.")),&["Remove folder","Cancel"],cx);
        cx.spawn(async move |view, cx| {
            if answer.await == Ok(0) {
                let _ = view.update(cx, |s, cx| {
                    let mut rows = s.folders.rows.clone();
                    if let Some(i) = rows.iter().position(|f| f.path == path) {
                        rows.remove(i);
                        if let Err(e) = s.save_folders(rows, 0, cx) {
                            s.message(e, cx);
                        }
                    }
                });
            }
        })
        .detach();
    }
    fn exclusion(&self, index: usize, label: String, cx: &Context<Self>) -> Div {
        row()
            .pl(px(12.))
            .bg(self.theme.well)
            .rounded(px(12.))
            .mb(px(6.))
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(self.glyph(
                ("restore", index),
                0xe711,
                !self.folders.scanning && !self.folders.saving,
                cx,
                move |s, _, cx| {
                    let mut skipped = s.folders.skipped.clone();
                    skipped.remove(index);
                    s.save_skipped(skipped, cx)
                },
            ))
    }
    fn count(&self, i: usize) -> String {
        if self.folders.rows[i].camera() {
            return "Photos and videos".into();
        }
        let Some(n) = self.folders.counts.get(i) else {
            return "…".into();
        };
        let noun = if self.folders.rows[i].kind == "Music" {
            "song"
        } else {
            "video"
        };
        format!("{n} {noun}{}", if *n == 1 { "" } else { "s" })
    }
    pub(super) fn folder_page(&self, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let folders = &self.folders;
        if let Some(manual) = &folders.manual {
            return self.manual_picker(manual, cx);
        }
        let enabled = !folders.scanning && !folders.saving;
        let roots: Vec<_> = folders.rows.iter().map(|f| normal(&f.path)).collect();
        let head=row().w_full().flex_wrap().mb(px(14.)).gap(px(4.))
            .child(self.hint("BlackPearl scans these folders and their subfolders. Your files stay where they are.").text_size(px(14.)).flex_1().min_w(px(160.)))
            .when(folders.scanning,|d|d.child(self.button("cancel-scan","Cancel scan",true,cx,|_,_,cx|{cx.emit(SettingsEvent::CancelScan);Ok(())})))
            .child(self.action("scan-library",enabled&&!folders.rows.is_empty(),cx,|_,_,cx|{cx.emit(SettingsEvent::Rescan);Ok(())})
                .flex().items_center().gap(px(8.)).h(px(34.)).px(px(11.)).rounded(px(12.)).hover(|d|d.bg(t.hover)).text_color(t.muted).child(icon(0xe72c,12.,t.muted)).child("Scan library"))
            .child(self.action("add-camera",enabled,cx,|s,w,cx|{s.pick_folders("Camera",None,w,cx);Ok(())})
                .flex().items_center().gap(px(8.)).h(px(34.)).px(px(11.)).rounded(px(12.)).hover(|d|d.bg(t.hover)).text_color(t.accent)
                .font_weight(FontWeight::SEMIBOLD).child(icon(0xe722,15.,t.accent)).child("Add camera folder"))
            .child(self.action("add-folder",enabled,cx,|s,w,cx|{s.pick_folders("Mixed",None,w,cx);Ok(())})
                .flex().items_center().gap(px(8.)).h(px(34.)).px(px(11.)).rounded(px(12.)).hover(|d|d.bg(t.hover)).text_color(t.accent)
                .font_weight(FontWeight::SEMIBOLD).child(icon(0xe710,12.,t.accent)).child("Add folder"));
        let mut list = col().p(px(8.)).min_h(px(136.)).flex_grow(1.);
        if folders.rows.is_empty() {
            list = list.justify_center().child(
                self.hint("No folders yet.")
                    .text_center()
                    .text_size(px(14.))
                    .line_height(px(21.))
                    .mx(px(20.)),
            );
        }
        for (i, folder) in folders.rows.iter().enumerate() {
            let parent = location(&folder.path, &roots);
            let kind = KINDS
                .iter()
                .find(|(id, _)| *id == folder.kind)
                .map(|(_, k)| *k)
                .unwrap_or(&folder.kind);
            let caption = format!("{kind} · {}", self.count(i));
            list = list.child(
                self.action(("folder", i), true, cx, move |s, _, _| {
                    s.folders.selected = i;
                    Ok(())
                })
                .flex()
                .items_center()
                .gap(px(10.))
                .rounded(px(8.))
                .px(px(11.))
                .py(px(10.))
                .my(px(1.))
                .when(i == folders.selected, |d| d.bg(t.accent_soft))
                .when(i != folders.selected, |d| d.hover(|d| d.bg(t.hover)))
                .child(
                    self.badge(
                        match kind {
                            "Music" => 0xe8d6,
                            "My Camera" => 0xe722,
                            _ => 0xe8b7,
                        },
                        32.,
                    )
                    .bg(t.elevated),
                )
                .child(
                    col()
                        .flex_1()
                        .child(
                            row()
                                .gap(px(6.))
                                .child(label_text(name(&folder.path)).truncate().max_w_full())
                                .child(
                                    self.hint(parent)
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(12.))
                                        .truncate(),
                                ),
                        )
                        .child(self.hint(caption).text_size(px(12.)).truncate()),
                ),
            );
        }
        let mut other = col().mx(px(14.)).mb(px(10.));
        let mut skipped = Vec::new();
        let mut external = false;
        for (i, path) in folders.skipped.iter().enumerate() {
            match owner(&normal(path), &roots) {
                Some(idx) if idx == folders.selected => skipped.push((i, path)),
                None => {
                    if !external {
                        other = other.child(label_text("Skipped outside these folders").mb(px(6.)));
                        external = true;
                    }
                    other = other.child(self.exclusion(i, path.clone(), cx));
                }
                _ => {}
            }
        }
        let mixed_music = col().flex_1().line_height(px(19.))
            .child("Mixed folders also list music")
            .child(self.hint("Audio files in Mixed folders appear in Music. Off keeps soundtracks and other audio saved beside videos out of your library.")
                .mt(px(2.)).text_size(px(12.)).line_height(px(21.)));
        let left = col()
            .w(relative(5. / 13.))
            .min_w(px(200.))
            .max_w_full()
            .child(list)
            .when(external, |d| d.child(other))
            .child(
                col()
                    .border_t_1()
                    .border_color(t.line)
                    .px(px(14.))
                    .py(px(12.))
                    .child(
                        self.switch_content(
                            "mixedMusic",
                            mixed_music,
                            self.checked("mixedMusic"),
                            enabled,
                            cx,
                            |s, v, cx| s.save("mixedMusic", v, cx),
                        )
                        // GPUI measures the space following the last word
                        // when wrapping. Let it use the switch's end inset
                        // for that space, inside the card's padding.
                        .py(px(4.)),
                    ),
            );
        let mut right = col()
            .flex_1()
            .min_w(px(215.))
            .border_l_1()
            .border_color(t.line)
            .px(px(20.))
            .py(px(18.));
        if let Some(folder) = folders.rows.get(folders.selected) {
            let path = folder.path.clone();
            let mut kinds = row().flex_wrap();
            for (kind, label) in KINDS {
                kinds = kinds.child(self.word(
                    kind,
                    label,
                    folder.kind == kind,
                    false,
                    enabled,
                    cx,
                    move |s, _, cx| {
                        let i = s.folders.selected;
                        let mut rows = s.folders.rows.clone();
                        if rows[i].kind == kind {
                            return Ok(());
                        }
                        rows[i].kind = kind.to_owned();
                        s.save_folders(rows, i, cx)
                    },
                ));
            }
            right = right
                .child(title(name(&path)).truncate().text_size(px(17.)))
                .child(
                    self.hint(format!("{} · {}", path, self.count(folders.selected)))
                        .text_size(px(12.)),
                )
                .child(label_text("Category").mt(px(18.)).mb(px(8.)))
                .child(kinds)
                .child(
                    self.hint(if folder.camera() { "Browse original folders here and on paired TVs. No movie matching or room sharing." } else { "A new category applies straight away and rescans your library." })
                        .text_size(px(12.)),
                )
                .child(
                    label_text(if skipped.is_empty() {
                        "Skipped subfolders".to_owned()
                    } else {
                        format!("Skipped subfolders · {}", skipped.len())
                    })
                    .mt(px(18.))
                    .mb(px(8.)),
                );
            if skipped.is_empty() {
                right = right.child(
                    self.hint("Nothing skipped. Every subfolder is scanned.")
                        .text_size(px(12.)),
                );
            }
            skipped.sort_by_key(|(_, path)| path.to_lowercase());
            for (i, skip) in skipped {
                let relative = Path::new(skip)
                    .strip_prefix(&path)
                    .unwrap_or_else(|_| Path::new(skip));
                right = right.child(self.exclusion(i, relative.display().to_string(), cx));
            }
            right = right.child(
                row()
                    .flex_wrap()
                    .gap(px(8.))
                    .mt(px(14.))
                    .child(self.button(
                        "skip",
                        "＋  Skip a subfolder",
                        enabled,
                        cx,
                        move |s, w, cx| {
                            s.pick_folders("Mixed", Some(path.clone()), w, cx);
                            Ok(())
                        },
                    ))
                    .child(self.button(
                        "browse-folder",
                        if cfg!(windows) {
                            "Open in Explorer"
                        } else {
                            "Open in file manager"
                        },
                        true,
                        cx,
                        |s, _, cx| {
                            let path = Path::new(&s.folders.rows[s.folders.selected].path);
                            ensure!(path.is_dir(), "This folder is unavailable.");
                            cx.open_with_system(path);
                            Ok(())
                        },
                    ))
                    .child(
                        self.button("remove-folder", "Remove folder", enabled, cx, |s, w, cx| {
                            s.remove_folder(w, cx);
                            Ok(())
                        })
                        .bg(transparent_black()),
                    ),
            );
        }
        col()
            .child(head)
            .child(
                self.card()
                    .p_0()
                    .flex_row()
                    .flex_wrap()
                    .child(left)
                    .child(right),
            )
            .child(self.camera_search_card(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_folder_location_starts_at_its_enclosing_library_folder() {
        let roots = vec![normal("/mnt/Movies"), normal("/mnt/Movies/Audio")];
        assert_eq!(location("/mnt/Movies/Audio", &roots), "Movies");
        assert_eq!(
            location("/mnt/Movies/Audio/Songs/Live", &roots),
            Path::new("Audio").join("Songs").display().to_string()
        );
    }
    #[test]
    fn nested_roots_count_once_and_respect_directory_boundaries() {
        let roots = vec![normal("/media"), normal("/media/audio")];
        assert_eq!(owner(Path::new("/media/audio/song.flac"), &roots), Some(1));
        assert_eq!(
            owner(Path::new("/media/audioextra/movie.mkv"), &roots),
            Some(0)
        );
        assert_eq!(owner(Path::new("/media2/song"), &roots), None);
        assert_eq!(owner(Path::new("/media"), &roots), None);
    }
}
