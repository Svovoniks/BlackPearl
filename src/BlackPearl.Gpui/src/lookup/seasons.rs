//! Editing a tracked show uses its saved season summaries, even offline.
//! Fetching episodes for newly tracked seasons is separate from saving the edit.
use super::*;
use crate::library::WantedSeason;
use anyhow::ensure;

fn editor(library: &Library, id: &str) -> Result<Wanted> {
    let mut show = Wanted::load(&library.connect()?, id)?;
    ensure!(!show.movie(), "Only shows have seasons.");
    // Older desktop entries may have tracked numbers but no knownSeasons.
    // Keep the chips available even after the user deselects one.
    for &number in &show.seasons {
        if !show.known_seasons.iter().any(|s| s.number == number) {
            show.known_seasons.push(WantedSeason {
                number,
                episodes: 0,
                aired: 0,
            });
        }
    }
    ensure!(
        !show.known_seasons.is_empty(),
        "This show has no saved seasons. Refresh its metadata and try again."
    );
    Ok(show)
}

impl Lookup {
    pub fn edit_seasons(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.reset(Page::EditSeasons, String::new(), window, cx);
        self.status = "Loading seasons…".into();
        self.job(
            Pending::Details,
            Task::ready(Ok(())),
            false,
            move |library, _, _, _| editor(&library, &id),
            |this, show, _| {
                this.editing = Some(show);
                this.status.clear();
            },
            cx,
        );
    }

    pub fn track_season(&mut self, id: String, number: i32, cx: &mut Context<Self>) {
        self.change_seasons(id, move |db, id| db.track_wanted_season(id, number), cx);
    }

    pub(super) fn save_seasons(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = &self.editing else { return };
        if edit.seasons.is_empty() {
            return;
        }
        let seasons = edit.seasons.iter().copied().collect::<Vec<_>>();
        let follow = edit.add_new_seasons;
        self.change_seasons(
            edit.id.clone(),
            move |db, id| db.update_wanted_seasons(id, &seasons, follow),
            cx,
        );
        self.close(cx);
    }

    // Saving must survive the picker closing or another lookup opening. Do not
    // ask the keychain for a TMDB key to remove seasons or to refresh TVmaze.
    fn change_seasons(
        &self,
        id: String,
        save: impl FnOnce(&Library, &str) -> Result<bool> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let db = self.library.clone();
        cx.spawn(async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    let fetch = save(&db, &id)?;
                    anyhow::Ok((Wanted::load(&db.connect()?, &id)?, fetch))
                })
                .await;
            let _ = view.update(cx, |this, cx| match result {
                Err(error) => cx.emit(LookupEvent::Status(error.to_string())),
                Ok((show, fetch)) => {
                    cx.emit(LookupEvent::LibraryChanged);
                    if fetch {
                        this.load_episodes(show, cx);
                    } else {
                        cx.emit(LookupEvent::Status(tracking(&show)));
                    }
                }
            });
        })
        .detach();
    }

    fn load_episodes(&self, show: Wanted, cx: &mut Context<Self>) {
        cx.emit(LookupEvent::Status(format!(
            "Loading episodes · {}",
            show.title
        )));
        let db = self.library.clone();
        let stop = self.season_stop.clone();
        let key = if show.provider == "tmdb" {
            self.key(cx)
        } else {
            Task::ready(Ok(String::new()))
        };
        cx.spawn(async move |view, cx| {
            let key = key.await;
            let result = cx
                .background_spawn(async move {
                    stop.check()?;
                    let key = key.map_err(|_| {
                        anyhow::anyhow!("Could not read the TMDB key. Check the system keychain.")
                    })?;
                    let providers = Providers::new(&db, stop, key, true)?;
                    let show = catalog::refresh_wanted(&providers, &db, &show)?;
                    anyhow::Ok(tracking(&show))
                })
                .await;
            let _ = view.update(cx, |_, cx| {
                let message = match result {
                    Ok(message) => {
                        cx.emit(LookupEvent::LibraryChanged);
                        message
                    }
                    Err(error) => format!("Seasons saved. Couldn't load episodes. {error}"),
                };
                cx.emit(LookupEvent::Status(message));
            });
        })
        .detach();
    }
}

fn tracking(show: &Wanted) -> String {
    let count = show.seasons.len();
    let unit = if count == 1 { "season" } else { "seasons" };
    format!("Tracking {count} {unit} of {}.", show.title)
}

#[test]
fn season_editor_can_open_older_desktop_tracking_without_a_provider() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Library::open(dir.path())?;
    let saved = serde_json::json!({
        "id":"show-1","title":"Example","type":"tv","provider":"tmdb",
        "providerId":1,"kind":"Anime","seasons":[0,2],"knownSeasons":null,
        "addNewSeasons":true
    })
    .to_string();
    db.set_setting("wanted:show-1", &saved)?;
    let mut edit = editor(&db, "show-1")?;
    assert!(edit.add_new_seasons);
    assert_eq!(edit.seasons, [0, 2].into());
    edit.seasons.clear();
    assert_eq!(
        edit.known_seasons
            .iter()
            .map(|s| s.number)
            .collect::<Vec<_>>(),
        [0, 2]
    );
    assert_eq!(db.setting("wanted:show-1")?, Some(saved));
    assert!(editor(&db, "missing").is_err());
    Ok(())
}
