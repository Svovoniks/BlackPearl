//! Title-wide tracking and offline file removal have different scopes. In
//! particular a filtered card need not contain any of the offline files.
use super::*;
use crate::{library::Wanted, theme::hint};
use std::collections::HashMap;

pub(crate) type Tracking = HashMap<String, Wanted>;

#[derive(Debug, Default, Clone)]
pub(crate) struct Removal {
    pub files: Vec<String>,
    pub titles: Vec<(String, String)>,
}

impl Removal {
    pub fn file(id: String) -> Self {
        Self {
            files: vec![id],
            ..Default::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.titles.is_empty()
    }

    fn from_cards<'a>(
        db: &Catalog,
        cards: impl Iterator<Item = &'a Card>,
        whole_titles: bool,
    ) -> Self {
        let mut files = BTreeSet::new();
        let mut titles = BTreeSet::new();
        for card in cards {
            let main = &db.items[card.main];
            if whole_titles && card.level == Level::Title && main.wanted {
                titles.insert((main.show_key(), main.shown_title().to_owned()));
            }
            let group = card.level != Level::File && (main.series.is_some() || !main.available);
            let members = if group {
                db.title(&main.id).unwrap_or(card).members.as_slice()
            } else {
                std::slice::from_ref(&card.main)
            };
            for &i in members {
                let m = &db.items[i];
                if !m.available
                    && !m.is_virtual
                    && !matches!(card.level, Level::Season(n) if m.season.unwrap_or(-1) != n)
                {
                    files.insert(m.id.clone());
                }
            }
        }
        Self {
            files: files.into_iter().collect(),
            titles: titles.into_iter().collect(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum TrackingAction {
    Folder(String, String),
    Candidate {
        id: String,
        key: String,
        accept: bool,
    },
    Seasons(String, Option<i32>),
}

pub(super) struct Summary {
    heading: String,
    details: String,
    fraction: f32,
    has_files: bool,
}

impl Summary {
    fn show(db: &Catalog, title: &Card, wanted: &Wanted) -> Self {
        let mut on_disk = BTreeSet::new();
        let mut online = BTreeSet::new();
        let mut missing = 0;
        let mut upcoming = 0;
        let mut location = None;
        for &i in &title.members {
            let m = &db.items[i];
            if m.is_extra || m.is_bonus {
                continue;
            }
            if !m.is_virtual {
                location
                    .get_or_insert_with(|| m.series_path.clone().unwrap_or_else(|| m.path.clone()));
            }
            if !m.season.is_some_and(|s| wanted.seasons.contains(&s)) {
                continue;
            }
            if m.is_virtual {
                if file_status(m) == "Upcoming" {
                    upcoming += 1;
                } else {
                    missing += 1;
                }
            } else if let Some((s, start, end)) = watch::numbers(m) {
                on_disk.extend((start..=end).map(|e| (s, e)));
                if m.available {
                    online.extend((start..=end).map(|e| (s, e)));
                }
            }
        }
        let count = on_disk.len();
        let total = count + missing + upcoming;
        let mut heading = format!(
            "{count} of {total} tracked {} on disk",
            if total == 1 { "episode" } else { "episodes" }
        );
        if upcoming > 0 {
            heading.push_str(&format!(" · {upcoming} upcoming"));
        }
        let mut details = Vec::new();
        let offline = count - online.len();
        if offline > 0 {
            details.push(format!("{offline} unavailable"));
        }
        if let Some((s, e, m)) = title
            .files
            .iter()
            .filter_map(|&i| {
                let m = &db.items[i];
                let s = m.season?;
                (s > 0 && wanted.seasons.contains(&s) && !m.watched).then_some((s, m.episode?, m))
            })
            .min_by_key(|(s, e, _)| (*s, *e))
        {
            details.push(format!("Next up · S{s}E{e}"));
            if let Some(name) = &m.episode_title {
                details.push(name.clone());
            }
            if m.is_virtual {
                details.push(file_status(m).into());
            }
        }
        let has_files = location.is_some();
        details.push(location.unwrap_or_else(|| {
            "No files yet. BlackPearl looks for them when it scans your folders.".to_owned()
        }));
        Self {
            heading,
            details: details.join(" · "),
            fraction: count as f32 / total.max(1) as f32,
            has_files,
        }
    }
}

fn restore_location(loc: &mut Location, old: &Catalog, new: &Catalog, tracking: &Tracking) {
    if matches!(loc.category, Category::Missing if new.missing==0)
        || matches!(loc.category,Category::Unavailable if new.unavailable==0)
        || matches!(loc.category,Category::Unmatched if new.unmatched==0)
    {
        loc.category = Category::All;
    }
    if tracking.is_empty() {
        return;
    }
    let repair = |id: &mut String, detail: bool| {
        if new.by_id.contains_key(id) {
            return;
        }
        let Some(&i) = old.by_id.get(id) else {
            return;
        };
        let item = &old.items[i];
        let Some(wanted) = tracking.get(&item.show_key()) else {
            return;
        };
        let replacement = new.items.iter().find(|m| {
            if wanted.movie() {
                m.series.is_none()
                    && !m.is_virtual
                    && m.provider_id(&wanted.provider)
                        .is_some_and(|v| v == wanted.provider_id.to_string())
            } else {
                m.show_id.as_ref() == Some(&wanted.id)
                    && !m.is_extra
                    && (!detail || watch::episode_overlap(item, m))
            }
        });
        if let Some(m) = replacement {
            *id = m.id.clone();
        }
    };
    if let Some(id) = &mut loc.series {
        repair(id, false);
        if let Some(title) = new.title(id) {
            if let Some(category @ (Category::Missing | Category::Unavailable)) =
                loc.library_filter()
                && !new.in_category(&title.members, category, Level::Title)
            {
                loc.category = Category::All;
            }
            if let Some(number) = loc.season
                && !title
                    .members
                    .iter()
                    .any(|&i| new.items[i].season.unwrap_or(-1) == number)
            {
                loc.season = None;
            }
        }
    }
    if let Some(id) = &mut loc.detail {
        repair(id, true);
    }
}

fn short_path(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
}

impl Browse {
    pub(super) fn removal(
        &self,
        cards: impl Iterator<Item = usize>,
        whole_titles: bool,
    ) -> Removal {
        Removal::from_cards(&self.db, cards.map(|i| &self.cards[i]), whole_titles)
    }

    // A route is anchored by the first media ID, which can be a placeholder.
    // Keep the open show when a scan replaces that ID or a season is deselected.
    pub(super) fn restore_tracking_routes(&mut self, catalog: &Catalog) {
        for route in self
            .history
            .iter_mut()
            .chain(std::iter::once(&mut self.route))
        {
            restore_location(&mut route.location, &self.db, catalog, &self.tracking);
        }
    }

    pub(super) fn update_tracking_summary(&mut self) {
        let loc = &self.route.location;
        self.tracking_summary = loc
            .series
            .as_ref()
            .filter(|_| loc.season.is_none() && loc.detail.is_none())
            .and_then(|id| self.db.title(id))
            .and_then(|title| {
                self.tracking
                    .get(&self.db.items[title.main].show_key())
                    .map(|w| Summary::show(&self.db, title, w))
            });
    }

    pub(super) fn tracking_panel(&self, m: &MediaItem, cx: &Context<Self>) -> Option<Div> {
        if !m.wanted || self.mirroring() {
            return None;
        }
        let id = m.show_key();
        let w = self.tracking.get(&id)?;
        let t = self.theme;
        let mut panel = col().min_w_0().mb(px(12.)).gap(px(8.));
        let has_files;
        if w.movie() {
            has_files = false;
            let heading = if file_status(m) == "Upcoming" {
                format!(
                    "Upcoming · {} · no file yet",
                    m.air_date.as_deref().unwrap_or_default()
                )
            } else {
                "Missing · no file yet".to_owned()
            };
            panel = panel.child(semibold(heading, 14., t.ink)).child(text(
                "BlackPearl looks for the film when it scans your folders.",
                13.,
                t.muted,
            ));
        } else {
            let s = self.tracking_summary.as_ref()?;
            has_files = s.has_files;
            panel = panel.child(
                row()
                    .min_w_0()
                    .gap(px(14.))
                    .child(semibold(s.heading.clone(), 14., t.ink).flex_none())
                    .child(
                        div().rounded_full().bg(t.well).h(px(4.)).w(px(100.)).child(
                            div()
                                .rounded_full()
                                .bg(t.accent)
                                .h_full()
                                .w(relative(s.fraction)),
                        ),
                    )
                    .child(
                        text(s.details.clone(), 13., t.muted)
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .id("tracking-details")
                            .tooltip(hint(s.details.clone(), t)),
                    ),
            );
        }
        if let Some(c) = &w.candidate {
            let mut banner = row()
                .gap(px(8.))
                .bg(t.accent_soft)
                .rounded(px(10.))
                .px(px(12.))
                .py(px(8.))
                .child(
                    col()
                        .min_w_0()
                        .flex_1()
                        .child(
                            semibold(
                                format!("Found possible files · {}", short_path(&c.path)),
                                14.,
                                t.ink,
                            )
                            .truncate(),
                        )
                        .child(text(c.reason.clone(), 13., t.muted).truncate())
                        .id("possible-files")
                        .tooltip(hint(format!("{}\n{}", c.path, c.reason), t)),
                );
            for (accept, label) in [(true, "Link"), (false, "Not this")] {
                banner = banner.child(control(label, t).h(px(34.)).child(label).on_click(
                    self.emit(
                        BrowseEvent::Tracking(TrackingAction::Candidate {
                            id: id.clone(),
                            key: c.key.clone(),
                            accept,
                        }),
                        cx,
                    ),
                ));
            }
            panel = panel.child(banner);
        }
        let folder = if has_files {
            control("link-folder", t)
        } else {
            primary("link-folder", t)
        };
        let mut buttons = row().gap(px(8.)).flex_wrap().child(
            folder
                .h(px(34.))
                .child("Link a folder…")
                .on_click(self.emit(
                    BrowseEvent::Tracking(TrackingAction::Folder(id.clone(), w.title.clone())),
                    cx,
                )),
        );
        buttons = if w.movie() {
            buttons.child(
                control("rescan-now", t)
                    .h(px(34.))
                    .child("Rescan now")
                    .on_click(self.emit(BrowseEvent::Rescan, cx)),
            )
        } else {
            buttons.child(
                control("edit-seasons", t)
                    .h(px(34.))
                    .child("Edit seasons")
                    .on_click(self.emit(
                        BrowseEvent::Tracking(TrackingAction::Seasons(id.clone(), None)),
                        cx,
                    )),
            )
        };
        buttons = buttons.child(
            quiet("stop-tracking", t)
                .child(if has_files {
                    "Stop tracking"
                } else {
                    "Remove from library"
                })
                .on_click(self.emit(
                    BrowseEvent::Remove(Removal {
                        titles: vec![(id.clone(), w.title.clone())],
                        files: vec![],
                    }),
                    cx,
                )),
        );
        let mut seasons = w
            .known_seasons
            .iter()
            .filter(|s| !w.seasons.contains(&s.number))
            .collect::<Vec<_>>();
        seasons.sort_by_key(|s| (s.number == 0, s.number));
        if !seasons.is_empty() {
            buttons = buttons.child(
                row()
                    .id("track-seasons")
                    .min_w_0()
                    .flex_1()
                    .gap(px(6.))
                    .overflow_x_scroll()
                    .children(seasons.into_iter().map(|s| {
                        let name = if s.number == 0 {
                            "Specials".to_owned()
                        } else {
                            format!("Season {}", s.number)
                        };
                        quiet(("track-season", s.number as usize), t)
                            .child(format!(
                                "Track {name} · {} {}",
                                s.episodes,
                                if s.episodes == 1 {
                                    "episode"
                                } else {
                                    "episodes"
                                }
                            ))
                            .on_click(self.emit(
                                BrowseEvent::Tracking(TrackingAction::Seasons(
                                    id.clone(),
                                    Some(s.number),
                                )),
                                cx,
                            ))
                    })),
            );
        }
        Some(panel.child(buttons))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn episode(
        id: &str,
        season: i32,
        episode: i32,
        available: bool,
        placeholder: bool,
    ) -> MediaItem {
        MediaItem {
            id: id.to_owned(),
            path: format!("{id}.mkv"),
            title: "Example".into(),
            series: Some("Example".into()),
            kind: "Show".into(),
            show_id: Some("tracked".into()),
            season: Some(season),
            episode: Some(episode),
            wanted: true,
            matched: true,
            available,
            is_virtual: placeholder,
            air_date: Some("2021-02-03".into()),
            ..Default::default()
        }
    }

    fn catalog() -> Catalog {
        Catalog::new(vec![
            episode("online", 1, 1, true, false),
            episode("missing", 1, 2, false, true),
            episode("offline", 1, 3, false, false),
            MediaItem {
                watched: true,
                ..episode("watched", 2, 1, false, true)
            },
            episode("second-offline", 2, 2, false, false),
        ])
    }

    #[test]
    fn filtered_cards_only_remove_offline_files_in_the_requested_scope() {
        let db = catalog();
        let mut loc = Location::new(BrowsePage::Library);
        let show = db.browse(&loc);
        let files = Removal::from_cards(&db, show.iter(), false);
        assert_eq!(files.files, ["offline", "second-offline"]);
        assert!(files.titles.is_empty());
        let selection = Removal::from_cards(&db, show.iter().chain(show.iter()), true);
        assert_eq!(selection.files, files.files);
        assert_eq!(selection.titles, [("tracked".into(), "Example".into())]);
        loc.series = Some("online".into());
        let seasons = db.browse(&loc);
        let first = seasons
            .iter()
            .find(|c| c.level == Level::Season(1))
            .unwrap();
        let season = Removal::from_cards(&db, std::iter::once(first), true);
        assert_eq!(season.files, ["offline"]);
        assert!(season.titles.is_empty());
        loc.season = Some(1);
        let episodes = db.browse(&loc);
        assert_eq!(episodes.len(), 2);
        let missing = episodes
            .iter()
            .find(|c| db.items[c.main].is_virtual)
            .unwrap();
        assert!(Removal::from_cards(&db, std::iter::once(missing), false).is_empty());
        assert!(Removal::from_cards(&db, episodes.iter(), true).is_empty());
        loc.category = Category::Unavailable;
        let targets = Removal::from_cards(&db, db.browse(&loc).iter(), true);
        assert_eq!(targets.files, ["offline"]);
        assert!(targets.titles.is_empty());
    }

    #[test]
    fn a_movie_only_groups_offline_copies_when_viewing_an_unavailable_copy() {
        let movie = |id: &str, available: bool| MediaItem {
            id: id.to_owned(),
            path: format!("{id}.mkv"),
            title: "Example".into(),
            kind: "Movie".into(),
            matched: true,
            available,
            metadata_provider: Some("tmdb".into()),
            metadata_id: Some(12),
            ..Default::default()
        };
        let db = Catalog::new(vec![
            movie("hd", true),
            movie("sd", false),
            movie("uhd", false),
        ]);
        let mut loc = Location::new(BrowsePage::Library);
        assert!(Removal::from_cards(&db, db.browse(&loc).iter(), true).is_empty());
        loc.category = Category::Unavailable;
        let cards = db.browse(&loc);
        assert_eq!(cards.len(), 1);
        assert_eq!(
            Removal::from_cards(&db, cards.iter(), false).files,
            ["sd", "uhd"]
        );
    }

    #[test]
    fn tracking_survives_last_placeholder_arriving_and_does_not_redirect_to_another_episode() {
        let old = catalog();
        let show=Wanted::read("tracked",r#"{"id":"tracked","kind":"Show","type":"tv","provider":"tmdb","providerId":1,"title":"Example","seasons":[1,2]}"#).unwrap();
        let summary = Summary::show(&old, old.title("online").unwrap(), &show);
        assert!(summary.heading.starts_with("3 of 5"));
        assert!(summary.details.contains("2 unavailable"));
        let tracking = HashMap::from([(show.id.clone(), show)]);
        let new = Catalog::new(vec![
            episode("online", 1, 1, true, false),
            episode("arrived", 1, 2, true, false),
        ]);
        let mut loc = Location::new(BrowsePage::Library);
        loc.category = Category::Missing;
        loc.series = Some("missing".into());
        loc.detail = Some("missing".into());
        restore_location(&mut loc, &old, &new, &tracking);
        assert_eq!(loc.category, Category::All);
        assert_eq!(loc.detail.as_deref(), Some("arrived"));
        let title = new.title(loc.series.as_deref().unwrap()).unwrap();
        let summary = Summary::show(&new, title, &tracking["tracked"]);
        assert!(summary.has_files);
        assert_eq!(summary.fraction, 1.);
    }
}
