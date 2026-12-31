use super::*;
use crate::input::{InputEvent, TextInput};
use crate::library::camera::search::{self, spelling::Suggestions};

use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};

type Listing = Shared<BoxFuture<'static, Option<Arc<[Entry]>>>>;

#[derive(Default)]
pub(super) struct Search {
    pub query: String,
    pub suggestions: Suggestions,
    // Reuse the recursive listing while refining a query. Refresh, clearing
    // the input and navigating all go back to a live directory read.
    pub listing: Option<Listing>,
    pub task: Option<Task<()>>,
    pub ranked: Option<Arc<[Entry]>>,
    pub sort: Option<usize>,
    original_scroll: Option<UniformListScrollHandle>,
}

impl Search {
    // The shared future owns the background walk, even when a newer query
    // replaces the waiter. Its completed value is the cache for this scope.
    pub(super) fn list_once(
        &mut self,
        walk: impl Future<Output = Option<Arc<[Entry]>>> + Send + 'static,
    ) -> Listing {
        self.listing
            .get_or_insert_with(|| walk.boxed().shared())
            .clone()
    }
}

impl Shell {
    pub(in crate::shell) fn camera_input(
        theme: Theme,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextInput> {
        let input = cx.new(|cx| {
            let mut input = TextInput::new("Search filenames", theme, cx);
            input.set_borderless(true, cx);
            input
        });
        cx.subscribe_in(&input, w, |s, _, event: &InputEvent, w, cx| match event {
            InputEvent::Changed(query) => s.search_camera(query.trim().to_owned(), cx),
            InputEvent::Escape => {
                s.clear_camera_search(cx);
                w.focus(&s.focus, cx);
            }
            InputEvent::Submit => w.focus(&s.focus, cx),
        })
        .detach();
        input
    }

    pub(in crate::shell) fn camera_model_changed(&mut self, cx: &mut Context<Self>) {
        let model = self.settings.read(cx).camera_model();
        let active = model.is_some();
        self.camera_input.update(cx, |input, cx| {
            input.set_placeholder(
                if active {
                    "Search filenames or describe a photo or video"
                } else {
                    "Search filenames"
                },
                cx,
            );
        });
        if self.page == Page::Camera && !self.camera.search.query.is_empty() {
            self.request_camera(false, cx);
        }
        cx.notify();
    }

    fn search_camera(&mut self, query: String, cx: &mut Context<Self>) {
        let c = &mut self.camera;
        if query == c.search.query {
            return;
        }
        // Accepting the highlighted result only commits the text. Keep the
        // grid and its scroll position when this exact search already finished.
        if !c.loading && c.search.suggestions.automatic() == Some(query.as_str()) {
            c.search.query = query;
            c.search.suggestions = Suggestions::None;
            cx.notify();
            return;
        }
        if query.is_empty() {
            if let Some(scroll) = c.search.original_scroll.take() {
                c.grid = scroll;
            }
            c.search.listing = None;
            c.search.sort = None;
        } else {
            if c.search.query.is_empty() {
                c.search.original_scroll = Some(c.grid.clone());
            }
            c.grid = UniformListScrollHandle::new();
            c.selecting = false;
        }
        c.search.query = query;
        self.request_camera(true, cx);
    }

    pub(super) fn clear_camera_search(&mut self, cx: &mut Context<Self>) {
        self.camera_input
            .update(cx, |input, cx| input.set_value("", cx));
        self.search_camera(String::new(), cx);
    }

    fn apply_camera_suggestion(&self, text: &str, w: &mut Window, cx: &mut Context<Self>) {
        self.camera_input.update(cx, |input, cx| {
            input.focus(w, cx);
            let end = input.value().encode_utf16().count();
            input.replace_text_in_range(Some(0..end), text, w, cx);
        });
    }

    pub(super) fn camera_suggestions(&self, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let search = &self.camera.search;
        let completing = search.suggestions.automatic().is_some();
        let mut row = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .mb(px(10.))
            .text_size(px(13.))
            .text_color(t.muted)
            .child(div().flex_none().child(if completing {
                "Searching for"
            } else {
                "Did you mean"
            }));
        for (i, text) in search.suggestions.choices().iter().enumerate() {
            if i == 1 {
                row = row.child(div().w(px(1.)).h(px(16.)).mx(px(2.)).bg(t.line));
            }
            let revision = self.camera.revision;
            // Show the active phrase in full whenever it fits. Alternatives
            // only change the last word, so avoid repeating the same prefix.
            let label = if i == 0 {
                text
            } else {
                text.split_whitespace().next_back().unwrap_or(text)
            };
            let max_width = match (completing, i) {
                (false, _) => 0.75,
                (true, 0) => 0.30,
                _ => 0.21,
            };
            let text = text.clone();
            row = row.child(
                button(("camera-suggestion", i), t)
                    .max_w(relative(max_width))
                    .h(px(29.))
                    .when(i == 0, |b| b.bg(t.accent_soft).text_color(t.accent))
                    .when(i > 0, |b| b.text_color(t.ink))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .when(completing && i == 0, |d| d.text_ellipsis_start())
                            .child(label.to_owned()),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| {
                        if revision == s.camera.revision {
                            s.apply_camera_suggestion(&text, w, cx);
                        }
                    })),
            );
        }
        row
    }

    pub(super) fn camera_search_box(&self, w: &Window, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let focused = self.camera_input.read(cx).focus_handle(cx).is_focused(w);
        let settings = self.settings.read(cx);
        let hint = settings.camera_search_hint();
        let can_filter = hint.is_empty()
            && (self.camera.search.query.is_empty()
                || search::description(&self.camera.search.query));
        div()
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(44.))
            .mb(px(12.))
            .rounded(px(12.))
            .pl(px(14.))
            .pr(px(6.))
            .bg(t.well)
            .border_1()
            .border_color(if focused { t.accent } else { t.line })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, _, w, cx| s.camera_input.read(cx).focus_handle(cx).focus(w, cx)),
            )
            .child(icon(0xe721, 14., t.muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .on_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                        if e.keystroke.key == "tab"
                            && !e.keystroke.modifiers.modified()
                            && let Some(text) = s.camera.search.suggestions.automatic()
                        {
                            w.prevent_default();
                            cx.stop_propagation();
                            s.apply_camera_suggestion(text, w, cx);
                        }
                    }))
                    .child(self.camera_input.clone()),
            )
            .when(can_filter, |d| d.child(self.confidence_picker(cx)))
            .when(!self.camera_input.read(cx).value().is_empty(), |d| {
                d.child(
                    button("camera-search-clear", t)
                        .size(px(30.))
                        .px_0()
                        .bg(transparent_black())
                        .child(icon(0xe711, 12., t.muted))
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.clear_camera_search(cx);
                            s.camera_input.read(cx).focus_handle(cx).focus(w, cx);
                        })),
                )
            })
            .when(!hint.is_empty(), |d| {
                d.child(
                    button("camera-improve", t)
                        .h(px(30.))
                        .text_size(px(13.))
                        .text_color(t.accent)
                        .child(hint)
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.settings
                                .update(cx, |settings, cx| settings.open_camera_search(cx));
                            s.navigate(Page::Settings, w, cx);
                        })),
                )
            })
            .when_some(settings.camera_speed_action(), |d, (label, tip)| {
                d.child(
                    button("camera-speed", t)
                        .h(px(30.))
                        .text_size(px(13.))
                        .tooltip(crate::theme::hint(tip, t))
                        .child(label)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.settings
                                .update(cx, |settings, cx| settings.toggle_camera_speed(cx));
                            cx.notify();
                        })),
                )
            })
    }
}

pub(super) struct Results {
    pub entries: Vec<Entry>,
    pub catalog: Option<Arc<[Entry]>>,
    pub note: &'static str,
    pub ranked: bool,
    pub suggestions: Suggestions,
}

pub(super) fn catalog(db: Library, folder: Option<Entry>) -> anyhow::Result<Arc<[Entry]>> {
    let roots = match folder {
        Some(folder) => vec![folder],
        None => db.camera_entries(None)?,
    };
    Ok(db.camera_slides(&roots)?.into())
}

pub(super) fn lookup(
    db: Library,
    folder: Option<Entry>,
    query: &str,
    files: Option<Arc<[Entry]>>,
) -> anyhow::Result<Results> {
    if query.is_empty() {
        return Ok(Results {
            entries: db.camera_entries(folder.as_ref())?,
            catalog: None,
            note: "",
            suggestions: Suggestions::None,
            ranked: false,
        });
    }
    let files = files.ok_or_else(|| anyhow::anyhow!("Camera folder unavailable"))?;
    // An exact filename takes precedence, including names missing from
    // the dictionary. Otherwise search the same completion with or without CLIP.
    let mut entries = search::filenames(&files, query);
    let mut suggestions = Suggestions::None;
    if entries.is_empty() {
        suggestions = search::spelling::check(query);
        if let Some(completed) = suggestions.automatic() {
            entries = search::filenames(&files, completed);
        }
    }
    Ok(Results {
        suggestions,
        entries,
        catalog: Some(files),
        note: "",
        ranked: false,
    })
}

impl Results {
    pub(super) fn with_descriptions(
        mut self,
        query: &str,
        model: &search::Model,
        minimum: u8,
    ) -> Self {
        let Some(files) = &self.catalog else {
            return self;
        };
        let term = self.suggestions.automatic().unwrap_or(query);
        match model.matches(files, term, minimum) {
            Ok(matches) if matches.is_empty() => {
                if !self.entries.is_empty() {
                    self.note = "Showing filename matches";
                }
            }
            Ok(mut matches) => {
                // A video found both ways keeps its matching preview and time.
                let ids: HashSet<_> = matches.iter().map(|e| e.id.clone()).collect();
                matches.extend(self.entries.into_iter().filter(|e| !ids.contains(&e.id)));
                self.entries = matches;
                self.ranked = true;
            }
            Err(_) => self.note = "Description search unavailable · Searching filenames",
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::{Library, catalog, lookup, search};

    #[test]
    fn typing_shares_an_unfinished_listing_until_refresh() {
        use futures_util::FutureExt;
        use std::sync::Arc;
        let mut search = super::Search::default();
        let (tx, rx) = async_channel::bounded(1);
        let first = search.list_once(async move { rx.recv().await.ok() });
        // Dropping the old request must leave the same walk in progress.
        assert!(first.now_or_never().is_none());
        let next = search.list_once(async { panic!("started a second walk") });
        let files: Arc<[super::Entry]> = Arc::from([]);
        tx.try_send(Arc::clone(&files)).unwrap();
        assert!(Arc::ptr_eq(&files, &next.now_or_never().unwrap().unwrap()));
        let cached = search.list_once(async { panic!("walked again after completion") });
        assert!(Arc::ptr_eq(
            &files,
            &cached.now_or_never().unwrap().unwrap()
        ));
        search.listing = None;
        let fresh = search.list_once(async { None });
        assert!(fresh.now_or_never().unwrap().is_none());
    }

    use crate::library::LibraryFolder;
    use std::fs;

    #[test]
    fn filename_search_handles_nested_folders_exclusions_and_a_broken_model() -> anyhow::Result<()>
    {
        let dir = tempfile::tempdir()?;
        let db = Library::open(&dir.path().join("profile"))?;
        let album = dir.path().join("camera");
        for folder in ["Trips", "Skip", "Hidden"] {
            let path = album.join(folder);
            fs::create_dir_all(&path)?;
            fs::write(path.join("Кошка в дождь.MP4"), [])?;
        }
        fs::write(album.join("Hidden/.nomedia"), [])?;
        fs::write(album.join("В дождь.jpg"), [])?;
        db.set_folders(&[LibraryFolder {
            path: album.to_string_lossy().into(),
            kind: "Camera".into(),
        }])?;
        db.set_exclusions(&[album.join("Skip").to_string_lossy().into()])?;
        let search =
            |query: &str| lookup(db.clone(), None, query, Some(catalog(db.clone(), None)?));
        let found = search("КОШКА дождь")?;
        assert_eq!(found.entries.len(), 1);
        assert_eq!(found.entries[0].path, album.join("Trips/Кошка в дождь.MP4"));
        assert_eq!(search("дождь")?.entries.len(), 2);
        assert!(search("ОШК")?.entries.is_empty());
        let rain = search("дож")?;
        assert_eq!(rain.suggestions.automatic(), Some("дождь"));
        assert_eq!(rain.entries.len(), 2);
        assert_eq!(search("кошка в дож")?.entries.len(), 1);
        let typo = search("дожьд")?;
        assert!(typo.entries.is_empty());
        assert_eq!(typo.suggestions.automatic(), None);
        assert_eq!(typo.suggestions.choices(), ["дождь"]);
        let root = db.camera_entries(None)?.remove(0);
        let trips = db.camera_entries(Some(&root))?.remove(0);
        let scoped = lookup(
            db.clone(),
            None,
            "дождь",
            Some(catalog(db.clone(), Some(trips))?),
        )?;
        assert_eq!(scoped.entries.len(), 1);
        assert!(search("unrelated")?.entries.is_empty());
        assert!(search("")?.catalog.is_none());
        fs::create_dir(db.root.join("camera-search-v1"))?;
        fs::write(album.join("person.jpg"), [])?;
        fs::write(album.join("personal.png"), [])?;
        let prefix = search("pers")?.with_descriptions(
            "pers",
            &search::Model::installed(&db).unwrap(),
            search::DEFAULT_CONFIDENCE,
        );
        assert_eq!(prefix.suggestions.automatic(), Some("person"));
        assert_eq!(prefix.entries.len(), 1);
        assert_eq!(prefix.entries[0].name, "person.jpg");
        assert_eq!(search("personal")?.entries[0].name, "personal.png");
        fs::write(album.join("pers.jpg"), [])?;
        let literal = search("pers")?;
        assert_eq!(literal.entries[0].name, "pers.jpg");
        assert!(literal.suggestions.choices().is_empty());
        let fallback = search("кошка")?.with_descriptions(
            "кошка",
            &search::Model::installed(&db).unwrap(),
            search::DEFAULT_CONFIDENCE,
        );
        assert!(!fallback.ranked);
        assert_eq!(fallback.entries.len(), 1);
        assert_eq!(fallback.entries[0].id, found.entries[0].id);
        Ok(())
    }
}

#[cfg(test)]
mod benchmark;
