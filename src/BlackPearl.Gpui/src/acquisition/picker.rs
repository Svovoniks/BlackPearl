use super::*;
use request::Choice;
use std::collections::BTreeSet;

pub(super) const QUALITY: [i32; 5] = [0, 2160, 1080, 720, 480];
pub(super) const NUMBERING: [&str; 3] = [
    "Automatic",
    "Season starts at episode 1",
    "Absolute episode offset",
];

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Menu {
    Provider,
    Quality,
    Numbering,
}
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Stage {
    Idle,
    Search,
    Loading,
    Debounce,
    Titles,
    Releases,
    Failed,
}

pub(super) struct Picker {
    pub request: Request,
    pub plugins: Vec<Plugin>,
    pub index: usize,
    pub menu: Option<Menu>,
    pub quality: usize,
    pub numbering: usize,
    pub setup: bool,
    pub existing: bool,
    key: String,
    kind: String,
    names: Vec<String>,
    pub remember: bool,
    pub stage: Stage,
    pub choices: Vec<Choice>,
    pub selected: BTreeSet<usize>,
    pub message: String,
    pub picked: Option<String>,
    pub scroll: UniformListScrollHandle,
    pub cursor: usize,
    reload: bool,
}
impl Picker {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        request: Request,
        plugins: Vec<Plugin>,
        index: usize,
        names: Vec<String>,
        setup: bool,
        key: String,
        kind: String,
        existing: bool,
    ) -> Self {
        Self {
            request,
            plugins,
            index,
            names,
            setup,
            key,
            kind,
            existing,
            quality: 2,
            numbering: 0,
            menu: None,
            remember: true,
            stage: Stage::Idle,
            choices: Vec::new(),
            selected: BTreeSet::new(),
            message: String::new(),
            picked: None,
            scroll: UniformListScrollHandle::new(),
            cursor: 0,
            reload: false,
        }
    }
    pub fn plugin(&self) -> &Plugin {
        &self.plugins[self.index]
    }
    pub fn picks(&self) -> BTreeSet<usize> {
        let mut episodes = HashSet::new();
        self.choices
            .iter()
            .enumerate()
            .filter(|(_, c)| c.matches && !c.assignable && episodes.insert(&c.episode))
            .map(|(i, _)| i)
            .collect()
    }
    pub fn template(&self) -> Option<&str> {
        self.choices
            .get(*self.selected.first()?)?
            .suggested_filter
            .as_deref()
            .filter(|s| !s.is_empty())
    }
    pub fn state(&self) -> (bool, String) {
        if !self.plugin().interactive {
            return (true, self.message.clone());
        }
        if self.stage != Stage::Releases {
            return (false, self.message.clone());
        }
        if self.setup {
            return (
                true,
                format!(
                    "If these are releases of {}, choose Use for auto-download.",
                    self.picked.as_ref().unwrap_or(&self.request.title)
                ),
            );
        }
        if self.selected.is_empty() {
            return (
                false,
                if self.picks().is_empty() {
                    self.message.clone()
                } else {
                    "Tick releases, or use Select best matches.".into()
                },
            );
        }
        let mut seen = HashSet::new();
        let mut packs = 0;
        for &i in &self.selected {
            let c = &self.choices[i];
            if c.assignable {
                packs += 1;
                continue;
            }
            if !c.matches {
                return (false,"Only requested episodes, season packs and specials can be downloaded. Adjust the filter or numbering.".into());
            }
            if !seen.insert(&c.episode) {
                return (
                    false,
                    "Choose one release per episode, or use Select best matches.".into(),
                );
            }
        }
        if packs > 0 {
            return (
                true,
                format!(
                    "{packs} selected without episode numbers. Check these releases are for {}.",
                    self.request.name
                ),
            );
        }
        (
            true,
            format!(
                "{} ticked. Nothing downloads until you choose Download.",
                count(self.selected.len(), "release")
            ),
        )
    }
    fn clear(&mut self) {
        self.stage = Stage::Idle;
        self.choices.clear();
        self.selected.clear();
        self.cursor = 0;
        self.scroll = UniformListScrollHandle::new();
        self.message.clear();
        self.menu = None;
    }
}
pub(super) fn count(n: usize, label: &str) -> String {
    format!("{n} {label}{}", if n == 1 { "" } else { "s" })
}

impl Acquisition {
    pub(super) fn value(&self, index: usize, cx: &App) -> String {
        self.inputs[index].read(cx).value().trim().to_owned()
    }
    pub(super) fn set_input(&self, index: usize, value: String, cx: &mut Context<Self>) {
        self.inputs[index].update(cx, |i, cx| i.set_value(value, cx));
    }
    fn options(&self, cx: &App) -> Result<Options> {
        let p = self.picker.as_ref().context("Picker closed.")?;
        let source = self.value(1, cx);
        let offset = if p.numbering == 2 {
            Some(
                self.value(3, cx)
                    .parse::<i32>()
                    .context("Enter a whole number for the episode offset.")?,
            )
        } else {
            None
        };
        let query = self.value(0, cx);
        anyhow::ensure!(!query.is_empty(), "Enter a title to search for.");
        Ok(Options {
            query: Some(query),
            source_url: (!source.is_empty()).then_some(source),
            resolution: Some(QUALITY[p.quality]),
            filter: Some(self.value(2, cx)),
            episode_offset: offset,
            provider_season: if p.numbering == 1 {
                p.request.season
            } else {
                None
            },
        })
    }
    pub(super) fn select_provider(&mut self, index: usize, cx: &mut Context<Self>) {
        self.search.cancel();
        let Some(p) = &mut self.picker else { return };
        p.clear();
        p.index = index;
        p.reload = false;
        p.picked = None;
        let plugin = p.plugin();
        let interactive = plugin.interactive;
        let o = p
            .request
            .saved(&self.lib, &plugin.id)
            .or_else(|| plugin.defaults(&p.request))
            .unwrap_or_default();
        p.quality = QUALITY
            .iter()
            .position(|&n| n == o.resolution.unwrap_or(1080))
            .unwrap_or_default();
        p.numbering = if o.episode_offset.is_some() {
            2
        } else if o.provider_season.is_some() {
            1
        } else {
            0
        };
        let query = o.query.unwrap_or_else(|| p.request.title.clone());
        let source = o.source_url.unwrap_or_default();
        let saved = !source.trim().is_empty();
        self.set_input(0, query, cx);
        self.set_input(1, source, cx);
        self.set_input(2, o.filter.unwrap_or_default(), cx);
        self.set_input(3, o.episode_offset.unwrap_or_default().to_string(), cx);
        if interactive {
            self.browse(saved, true, false, cx)
        }
        cx.notify();
    }
    pub(super) fn invalidate(&mut self, title: bool, cx: &mut Context<Self>) {
        let Some(p) = &mut self.picker else { return };
        if !title && p.stage == Stage::Titles {
            cx.notify();
            return;
        }
        self.search.cancel();
        p.clear();
        if title {
            p.reload = false;
            p.picked = None;
            self.set_input(1, String::new(), cx);
        } else if p.plugin().interactive
            && (p.reload || !self.inputs[1].read(cx).value().trim().is_empty())
        {
            self.browse(true, false, true, cx)
        }
        cx.notify();
    }
    pub(super) fn browse(
        &mut self,
        releases: bool,
        automatic: bool,
        delay: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.picker.as_ref().is_some_and(|p| p.plugin().interactive) {
            return;
        }
        self.search.cancel();
        self.search = Stop::default();
        let stop = self.search.clone();
        let options = self.options(cx);
        if !releases {
            self.set_input(1, String::new(), cx)
        }
        let p = self.picker.as_mut().unwrap();
        p.clear();
        cx.notify();
        let mut options = match options {
            Ok(o) => o,
            Err(e) => {
                p.message = e.to_string();
                return;
            }
        };
        if !releases {
            options.source_url = None;
            p.picked = None;
        }
        p.reload = releases;
        let mut r = p.request.clone();
        r.action = Some(if releases { "releases" } else { "search" });
        r.options = Some(options);
        p.stage = if delay {
            Stage::Debounce
        } else if releases {
            Stage::Loading
        } else {
            Stage::Search
        };
        p.message = if releases {
            "Loading releases…"
        } else {
            "Searching…"
        }
        .into();
        let plugin = p.plugin().clone();
        let names = p.names.clone();
        cx.spawn(async move |this, cx| {
            if delay {
                cx.background_executor()
                    .timer(Duration::from_millis(600))
                    .await
            }
            if stop.cancelled() {
                return;
            }
            let cancel = stop.clone();
            let (r, result) = cx
                .background_spawn(async move {
                    let result = plugin.browse(&mut r, automatic, &names, &cancel);
                    (r, result)
                })
                .await;
            if stop.cancelled() {
                return;
            }
            let _ = this.update(cx, |s, cx| {
                cx.notify();
                let Some(p) = &mut s.picker else { return };
                let reply = match result {
                    Ok(reply) => reply,
                    Err(e) => {
                        p.stage = Stage::Failed;
                        p.message = e.to_string();
                        return;
                    }
                };
                p.message = reply.message;
                p.stage = match (reply.success, reply.stage.as_deref()) {
                    (true, Some("shows")) => Stage::Titles,
                    (true, Some("releases")) => Stage::Releases,
                    _ => Stage::Failed,
                };
                if p.stage == Stage::Failed {
                    return;
                }
                p.choices = reply.choices;
                p.reload = p.stage == Stage::Releases;
                if p.reload && !p.setup {
                    p.selected = p.picks();
                }
                if p.stage == Stage::Titles && automatic && p.choices.len() > 1 {
                    p.message =
                        "Several titles could be this one. Click the right one to see its releases."
                            .into()
                }
                if !releases
                    && r.action == Some("releases")
                    && let Some(o) = r.options
                {
                    p.picked = o.query.clone();
                    s.set_input(0, o.query.unwrap_or_default(), cx);
                    s.set_input(1, o.source_url.unwrap_or_default(), cx);
                }
            });
        })
        .detach();
    }
    pub(super) fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(p) = &mut self.picker else { return };
        let Some(choice) = p.choices.get(index) else {
            return;
        };
        p.menu = None;
        p.cursor = index;
        if p.stage == Stage::Titles {
            let (name, id) = (choice.title.clone(), choice.id.clone());
            p.picked = Some(name.clone());
            self.set_input(0, name, cx);
            self.set_input(1, id, cx);
            self.browse(true, false, false, cx);
        } else if !p.selected.insert(index) {
            p.selected.remove(&index);
        }
        cx.notify();
    }
    pub(super) fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.picker.as_ref() else {
            return;
        };
        if !p.state().0 {
            return;
        }
        let mut r = p.request.clone();
        let plugin = p.plugin().clone();
        if plugin.interactive {
            let Ok(options) = self.options(cx) else {
                return;
            };
            r.options = Some(options);
            if p.setup {
                if p.existing {
                    self.save_show(false, cx)
                } else {
                    self.dialog = Some(Dialog::Backlog);
                    cx.notify()
                }
                return;
            }
            r.action = Some("acquire");
            r.selected_releases = Some(
                p.selected
                    .iter()
                    .map(|&i| p.choices[i].id.clone())
                    .collect(),
            );
            if p.remember
                && let Err(e) = self.remember(&r, &plugin)
            {
                self.dialog = Some(Dialog::Error(format!(
                    "Couldn't save download options. {e}"
                )));
                cx.notify();
                return;
            }
        }
        self.close(cx);
        self.run(plugin, r, cx);
    }
    fn remember(&self, r: &Request, plugin: &Plugin) -> Result<()> {
        use crate::library::store;
        let mut db = self.lib.connect()?;
        let tx = db.transaction()?;
        store::put(
            &tx,
            &r.preference(&plugin.id),
            &serde_json::to_string(&r.options)?,
        )?;
        store::put(&tx, &r.provider(), &plugin.id)?;
        tx.commit()?;
        Ok(())
    }
    pub(super) fn save_show(&mut self, backlog: bool, cx: &mut Context<Self>) {
        let Some(p) = &self.picker else { return };
        let mut r = p.request.clone();
        let result = self.options(cx).and_then(|o| {
            r.options = Some(o);
            follow::save(&self.lib, &p.key, &p.kind, &r, p.plugin(), backlog)
        });
        match result {
            Ok(()) => {
                self.close(cx);
                self.reload(cx);
                cx.emit(AcquisitionEvent::Changed);
                if !self.settings.enabled {
                    status(
                        cx,
                        format!("Saved the source for {}. Auto-download is off.", r.title),
                    );
                    return;
                }
                status(cx, format!("Auto-download is on for {}.", r.title));
                if automatic() {
                    self.check_now(cx)
                }
            }
            Err(e) => {
                self.dialog = Some(Dialog::Error(e.to_string()));
                cx.notify();
            }
        }
    }
}
