//! File removal, linking and tracking all act on a fresh library snapshot.
//! Keep the destructive operations separate and visible even on short windows.
use super::*;
use crate::{
    browse::{Removal, TrackingAction},
    input::{InputEvent, TextInput},
    library::{FolderLink, LibraryFolder, Wanted, store, within},
};
use anyhow::{Result, ensure};

pub(super) struct Link {
    id: String,
    title: String,
    path: PathBuf,
}

impl Link {
    pub(super) fn register(&self, db: &Library) -> Result<()> {
        ensure!(
            self.path.is_absolute() && self.path.is_dir(),
            "Choose a folder that exists."
        );
        let mut connection = db.connect()?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let title = Wanted::load(&tx, &self.id)?;
        let mut folders: Vec<LibraryFolder> = store::get_json(&tx, "folders")?;
        if !folders
            .iter()
            .any(|f| within(&self.path, Path::new(&f.path)))
        {
            folders.push(LibraryFolder {
                path: self
                    .path
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("The folder name cannot be saved."))?
                    .to_owned(),
                kind: if title.movie() {
                    "Movie"
                } else if title.kind == "Anime" {
                    "Anime"
                } else {
                    "Show"
                }
                .into(),
            });
            store::put(&tx, "folders", &serde_json::to_string(&folders)?)?;
        }
        Ok(tx.commit()?)
    }
}

enum ConfirmAction {
    Remove(Removal),
    Choose(Link, Entity<TextInput>),
    Relabel(Link),
}

pub(super) struct Confirmation {
    heading: String,
    message: String,
    label: &'static str,
    action: ConfirmAction,
    accepting: bool,
}

impl Confirmation {
    fn removal(targets: Removal) -> Self {
        let mut lines = vec![];
        let files = targets.files.len();
        let titles = targets.titles.len();
        let (heading, label) = match (titles, files) {
            (0, 1) => ("Remove unavailable video?".to_owned(), "Remove"),
            (0, n) => (format!("Remove {n} unavailable videos?"), "Remove"),
            (1, 0) => (
                format!("Stop tracking {}?", targets.titles[0].1),
                "Stop tracking",
            ),
            (_, 0) => (format!("Stop tracking {titles} titles?"), "Stop tracking"),
            _ => ("Remove from library?".to_owned(), "Remove"),
        };
        if titles > 0 {
            if files > 0 {
                lines.push(if titles == 1 {
                    format!("Stop tracking {}.", targets.titles[0].1)
                } else {
                    format!("Stop tracking {titles} selected titles.")
                });
            }
            lines.push(
                "Missing and upcoming placeholders and their watch history will be removed.".into(),
            );
        }
        if files > 0 {
            let noun = if files == 1 {
                "unavailable video"
            } else {
                "unavailable videos"
            };
            lines.push(format!("This removes {files} {noun} and saved progress. Rescan after reconnecting the drive to find the files again."));
        }
        lines.push("Files on disk stay in your library.".into());
        Self {
            heading,
            message: lines.join("\n\n"),
            label,
            action: ConfirmAction::Remove(targets),
            accepting: false,
        }
    }
}

impl Shell {
    pub(super) fn confirm_removal(
        &mut self,
        targets: Removal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty() {
            return;
        }
        if self.scan.is_some() {
            self.status = "Wait for the scan to finish before removing titles.".into();
        } else {
            self.confirmation = Some(Confirmation::removal(targets));
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    pub(super) fn tracking_action(
        &mut self,
        action: TrackingAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scan.is_some() {
            self.status = "Wait for the scan to finish, then try again.".into();
            cx.notify();
            return;
        }
        match action {
            TrackingAction::Seasons(id, None) => {
                self.dialog = true;
                self.lookup
                    .update(cx, |l, cx| l.edit_seasons(id, window, cx));
            }
            TrackingAction::Seasons(id, Some(n)) => {
                self.lookup.update(cx, |l, cx| l.track_season(id, n, cx))
            }
            TrackingAction::Candidate { id, key, accept } => {
                self.change_tracking(window, cx, move |db| {
                    if accept {
                        let n = db.link_candidate(&id, &key)?;
                        Ok(match n {
                            0 => "Those files are no longer in your library.".into(),
                            1 => "Linked one file.".into(),
                            _ => format!("Linked {n} files."),
                        })
                    } else {
                        db.reject_candidate(&id, &key)?;
                        Ok("Those files won’t be suggested for this title again.".into())
                    }
                })
            }
            TrackingAction::Folder(id, title) => {
                let answer = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(format!("Choose the folder with {title}").into()),
                });
                cx.spawn_in(window, async move |this, cx| {
                    let result = answer.await;
                    let _ = this.update_in(cx, |s, window, cx| {
                        match result {
                            Ok(Ok(Some(paths))) => {
                                if let Some(path) = paths.into_iter().next() {
                                    s.scan_folders(
                                        ScanMode::Manual,
                                        Some(Link { id, title, path }),
                                        window,
                                        cx,
                                    );
                                }
                            }
                            Ok(Ok(None)) => (),
                            _ => {
                                // Linux desktops without a file chooser portal.
                                let field =
                                    cx.new(|cx| TextInput::new("Full folder path", s.theme, cx));
                                // The input's key bindings consume Enter and Escape before
                                // the containing window receives a raw key event.
                                cx.subscribe_in(
                                    &field,
                                    window,
                                    |this, field, event: &InputEvent, w, cx| {
                                        if let Some(Confirmation {
                                            action: ConfirmAction::Choose(_, active),
                                            accepting,
                                            ..
                                        }) = &this.confirmation
                                            && active == field
                                        {
                                            match event {
                                                InputEvent::Submit => {
                                                    this.answer_confirmation(*accepting, w, cx)
                                                }
                                                InputEvent::Escape => {
                                                    this.answer_confirmation(false, w, cx)
                                                }
                                                InputEvent::Changed(_) => {}
                                            }
                                        }
                                    },
                                )
                                .detach();
                                field.update(cx, |input, cx| input.focus(window, cx));
                                s.confirmation = Some(Confirmation {
                                    heading: format!("Link a folder to {title}"),
                                    message:
                                        "A folder outside your library will be added and scanned."
                                            .into(),
                                    label: "Scan and link",
                                    accepting: true,
                                    action: ConfirmAction::Choose(
                                        Link {
                                            id,
                                            title,
                                            path: PathBuf::new(),
                                        },
                                        field,
                                    ),
                                });
                                cx.notify();
                            }
                        }
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    fn change_tracking(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        operation: impl FnOnce(&Library) -> Result<String> + Send + 'static,
    ) {
        let db = self.library.clone();
        let save = cx
            .background_executor()
            .spawn(async move { operation(&db) });
        cx.spawn_in(window, async move |this, cx| {
            let result = save.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.status = result.unwrap_or_else(|err| format!("Could not update library. {err}"));
                s.reload(false, None, w, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn link_folder(
        &mut self,
        link: Link,
        force: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let db = self.library.clone();
        let save = cx.background_executor().spawn(async move {
            // Automatic matching may have finished a wanted movie during this scan.
            let result = if db.setting(&format!("wanted:{}", link.id))?.is_none() {
                None
            } else {
                Some(db.link_folder(&link.id, &link.path, force)?)
            };
            Ok::<_, anyhow::Error>((link, result))
        });
        cx.spawn_in(window,async move |this,cx|{
            let result=save.await;
            let _=this.update_in(cx,|s,w,cx|{
                s.status=match result {
                    Ok((link,Some(FolderLink::Confirm(name))))=>{
                        let heading=format!("Link this folder to {}?",link.title);
                        let message=format!("The folder includes files that look like “{name}”. Linking will list the selected videos under “{}”.",link.title);
                        s.confirmation=Some(Confirmation{heading,message,label:"Link anyway",accepting:false,action:ConfirmAction::Relabel(link)});
                        w.focus(&s.focus,cx);
                        "Check the folder match.".to_owned()
                    }
                    Ok((link,Some(FolderLink::Linked(n))))=>format!("Linked {n} {} to {}.",if n==1{"file"}else{"files"},link.title),
                    Ok((_,Some(FolderLink::Empty)))=>"No matching videos found in this folder. Check the folder and try again.".into(),
                    Ok((link,None))=>format!("{} is no longer waiting for files.",link.title),
                    Err(e)=>format!("Could not link the folder. {e}"),
                };
                s.reload(false,None,w,cx);
                cx.notify();
            });
        }).detach();
    }

    fn answer_confirmation(&mut self, accept: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.confirmation.take() else {
            return;
        };
        w.focus(&self.focus, cx);
        cx.notify();
        if !accept {
            return;
        }
        if self.scan.is_some() {
            self.status = "The library is scanning. Try again when it finishes.".into();
            return;
        }
        match prompt.action {
            ConfirmAction::Choose(mut link, field) => {
                link.path = PathBuf::from(field.read(cx).value().trim());
                self.scan_folders(ScanMode::Manual, Some(link), w, cx);
            }
            ConfirmAction::Relabel(link) => self.link_folder(link, true, w, cx),
            ConfirmAction::Remove(targets) => self.change_tracking(w, cx, move |db| {
                let keys = targets
                    .titles
                    .into_iter()
                    .map(|(id, _)| id)
                    .collect::<Vec<_>>();
                db.remove_selection(&targets.files, &keys)?;
                Ok(if keys.is_empty() {
                    "Unavailable entries removed from the library."
                } else if targets.files.is_empty() {
                    "Stopped tracking."
                } else {
                    "Stopped tracking and removed unavailable entries."
                }
                .into())
            }),
        }
    }

    pub(super) fn confirmation_key(
        &mut self,
        e: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = &mut self.confirmation else {
            return;
        };
        match e.keystroke.key.as_str() {
            "escape" => self.answer_confirmation(false, w, cx),
            "tab" => {
                prompt.accepting = !prompt.accepting;
                cx.notify();
            }
            "enter" if !e.is_held => {
                let accept = prompt.accepting;
                self.answer_confirmation(accept, w, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    pub(super) fn confirmation_view(&self, cx: &Context<Self>) -> Option<Div> {
        let prompt = self.confirmation.as_ref()?;
        let t = self.theme;
        let button = |accept: bool, label: &'static str| {
            div()
                .id(label)
                .rounded(px(10.))
                .cursor_pointer()
                .border_1()
                .border_color(if prompt.accepting == accept {
                    t.accent
                } else {
                    gpui::transparent_black()
                })
                .bg(t.elevated)
                .hover(move |s| s.bg(t.hover))
                .text_color(
                    if accept && matches!(prompt.action, ConfirmAction::Remove(_)) {
                        t.danger
                    } else {
                        t.ink
                    },
                )
                .px(px(18.))
                .py(px(9.))
                .child(label)
                .on_click(cx.listener(move |s, _, w, cx| s.answer_confirmation(accept, w, cx)))
        };
        let mut body = div()
            .id("confirm-body")
            .min_h_0()
            .overflow_y_scroll()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(19.))
                    .line_height(px(26.))
                    .child(prompt.heading.clone()),
            )
            .child(
                div()
                    .mt(px(12.))
                    .text_color(t.muted)
                    .child(prompt.message.clone()),
            );
        if let ConfirmAction::Choose(_, input) = &prompt.action {
            body = body.child(div().mt(px(12.)).h(px(40.)).child(input.clone()));
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x00000099))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w(px(470.))
                        .max_w(relative(0.94))
                        .max_h(relative(0.93))
                        .p(px(24.))
                        .rounded(px(18.))
                        .shadow_lg()
                        .bg(t.surface)
                        .border_1()
                        .border_color(t.line)
                        .child(body)
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .justify_end()
                                .mt(px(20.))
                                .gap(px(10.))
                                .child(button(false, "Cancel"))
                                .child(button(true, prompt.label)),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Confirmation, Library, Link, Path, Removal, Result};

    #[test]
    fn bulk_removal_spells_out_tracking_and_offline_scope_and_defaults_to_cancel() {
        let prompt = Confirmation::removal(Removal {
            files: vec!["a".into(), "b".into()],
            titles: vec![("key".into(), "Example".into())],
        });
        assert!(!prompt.accepting);
        assert!(prompt.message.contains("Stop tracking Example"));
        assert!(prompt.message.contains("watch history"));
        assert!(prompt.message.contains("2 unavailable videos"));
        assert!(prompt.message.contains("Files on disk stay"));
        let single = Confirmation::removal(Removal::file("offline".into()));
        assert!(!single.message.contains("tracking"));
        assert!(!single.message.contains("placeholder"));
    }

    #[test]
    fn link_registers_only_new_roots_and_requires_a_current_tracking_record() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let media = tempfile::tempdir()?;
        let db = Library::open(profile.path())?;
        let mut link = Link {
            id: "key".into(),
            title: "Example".into(),
            path: media.path().to_owned(),
        };
        assert!(link.register(&db).is_err());
        assert!(db.folders()?.is_empty());
        db.set_setting("wanted:key",r#"{"id":"key","kind":"Anime","type":"tv","title":"Example","provider":"tmdb","providerId":1}"#)?;
        link.register(&db)?;
        link.path.push("Season One");
        std::fs::create_dir(&link.path)?;
        link.register(&db)?;
        let roots = db.folders()?;
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].kind, "Anime");
        assert_eq!(Path::new(&roots[0].path), media.path());
        Ok(())
    }
}
