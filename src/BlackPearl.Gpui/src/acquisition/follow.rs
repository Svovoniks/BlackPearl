//! Persistent episode following. A check only searches. Approval atomically
//! claims the releases the user saw, then sends their IDs to the same plugin.
use super::{
    plugin::{Plugin, Stop},
    rank,
    request::{Choice, Episode, Options, Request, content_type, date, members},
};
use crate::library::{Library, LibraryFolder, MediaItem, store};
use anyhow::{Context, Result, ensure};
use chrono::{NaiveDate, Utc};
use regex::Regex;
use rusqlite::TransactionBehavior;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    path::{Path, PathBuf},
    sync::LazyLock,
};

const HOUR: i64 = 3_600_000;
pub(super) fn now() -> i64 {
    Utc::now().timestamp_millis()
}
fn today() -> NaiveDate {
    Utc::now().date_naive()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Settings {
    pub enabled: bool,
    pub countdown: bool,
    countdown_minutes: i32,
    pub desktop_icon: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            countdown: false,
            countdown_minutes: 5,
            desktop_icon: false,
        }
    }
}
impl Settings {
    fn delay(&self) -> i64 {
        if !self.countdown {
            return 0;
        }
        i64::from(match self.countdown_minutes {
            2 | 15 => self.countdown_minutes,
            _ => 5,
        }) * 60_000
    }
}
pub(super) fn settings(lib: &Library) -> Result<Settings> {
    Ok(lib
        .setting("follow-settings")?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Release {
    pub id: String,
    pub title: String,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Listing {
    pub season: i32,
    pub episode: i32,
    pub air_date: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Tracked {
    pub season: i32,
    pub episode: i32,
    pub air_date: Option<String>,
    pub status: String,
    seen_at: i64,
    next_check_at: i64,
    attempts: u32,
    pub releases: Option<Vec<Release>>,
    options: Option<Options>,
    pub token: Option<String>,
    notified_at: i64,
    pub start_at: i64,
    sent_at: i64,
    target: Option<PathBuf>,
    pub message: Option<String>,
    pub updated_at: i64,
    // Preserve the source across a change to the show's default provider.
    plugin_id: Option<String>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Show {
    pub key: String,
    pub title: String,
    kind: String,
    year: Option<i32>,
    pub plugin_id: String,
    options: Option<Options>,
    since: String,
    backlog_season: Option<i32>,
    added_at: i64,
    pub episodes: Vec<Tracked>,
    pub listing: Option<Vec<Listing>>,
    listing_provider: Option<String>,
    listed_at: i64,
    pub problem: Option<String>,
    checked_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct EpisodeRef {
    key: String,
    season: i32,
    episode: i32,
    pub token: Option<String>,
}
impl EpisodeRef {
    #[cfg(any(test, all(windows, feature = "stable-desktop")))]
    pub(super) fn coordinates(&self) -> (&str, i32, i32) {
        (&self.key, self.season, self.episode)
    }
    fn matches(&self, e: &Tracked) -> bool {
        self.season == e.season && self.episode == e.episode && self.token == e.token
    }
}
impl Tracked {
    pub fn code(&self) -> String {
        format!("S{:02}E{:02}", self.season, self.episode)
    }
    pub fn reference(&self, show: &Show) -> EpisodeRef {
        EpisodeRef {
            key: show.key.clone(),
            season: self.season,
            episode: self.episode,
            token: self.token.clone(),
        }
    }
    fn request(&self) -> Episode {
        Episode {
            season: self.season,
            episode: self.episode,
            air_date: self.air_date.clone(),
            ..Default::default()
        }
    }
    pub fn retryable(&self) -> bool {
        matches!(
            self.status.as_str(),
            "skipped" | "stalled" | "not-found" | "failed"
        )
    }
    fn interrupt(&mut self) {
        self.status = "pending".into();
        self.start_at = 0;
        self.updated_at = now();
        self.message =
            Some("The download was interrupted before it started. Choose Download again.".into());
    }
    fn reset(&mut self) {
        *self = Self {
            season: self.season,
            episode: self.episode,
            air_date: self.air_date.clone(),
            status: "waiting".into(),
            seen_at: now(),
            updated_at: now(),
            ..Default::default()
        };
    }
}

pub(super) fn shows(lib: &Library) -> Result<Vec<Show>> {
    let db = lib.connect()?;
    let mut statement = db.prepare("SELECT value FROM settings WHERE key GLOB 'follow:*'")?;
    let mut shows = vec![];
    for value in statement.query_map([], |row| row.get::<_, String>(0))? {
        if let Ok(show) = serde_json::from_str::<Show>(&value?)
            && !show.key.is_empty()
        {
            shows.push(show)
        }
    }
    shows.sort_by_key(|s| s.title.to_lowercase());
    Ok(shows)
}

fn update(lib: &Library, key: &str, change: impl FnOnce(&mut Show)) -> Result<Option<Show>> {
    let mut db = lib.connect()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let k = format!("follow:{key}");
    // A notification can outlive a follow. Do not recreate the show or
    // abandon the other shows in the same notification when that happens.
    let Some(value) = store::setting(&tx, &k)? else {
        return Ok(None);
    };
    let mut show: Show = serde_json::from_str(&value)?;
    change(&mut show);
    store::put(&tx, &k, &serde_json::to_string(&show)?)?;
    tx.commit()?;
    Ok(Some(show))
}
pub(super) fn remove(lib: &Library, key: &str) -> Result<()> {
    lib.connect()?.execute(
        "DELETE FROM settings WHERE key=?1",
        [format!("follow:{key}")],
    )?;
    Ok(())
}

pub(super) fn save(
    lib: &Library,
    key: &str,
    kind: &str,
    r: &Request,
    plugin: &Plugin,
    backlog: bool,
) -> Result<()> {
    let k = format!("follow:{key}");
    let mut db = lib.connect()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let previous = store::setting(&tx, &k)?;
    let mut s = if let Some(value) = previous.as_deref() {
        serde_json::from_str::<Show>(value)?
    } else {
        Show {
            key: key.into(),
            title: r.title.clone(),
            kind: kind.into(),
            year: r.year,
            since: today().to_string(),
            added_at: now(),
            backlog_season: if backlog { r.season } else { None },
            ..Default::default()
        }
    };
    for e in &mut s.episodes {
        if matches!(e.status.as_str(), "waiting" | "not-found") {
            e.reset()
        } else if e.status == "pending" && e.plugin_id.is_none() {
            e.plugin_id = Some(s.plugin_id.clone());
        }
    }
    s.plugin_id = plugin.id.clone();
    s.options = r.options.clone();
    s.problem = None;
    store::put(&tx, &k, &serde_json::to_string(&s)?)?;
    store::put(
        &tx,
        &r.preference(&plugin.id),
        &serde_json::to_string(&r.options)?,
    )?;
    store::put(&tx, &r.provider(), &plugin.id)?;
    if previous.is_none() {
        let mut settings: Settings = store::setting(&tx, "follow-settings")?
            .map(|v| serde_json::from_str(&v))
            .transpose()?
            .unwrap_or_default();
        settings.enabled = true;
        store::put(&tx, "follow-settings", &serde_json::to_string(&settings)?)?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn setup_season(item: &MediaItem, items: &[MediaItem]) -> i32 {
    let key = item.show_key();
    let positive = |x: &&MediaItem| x.season.is_some_and(|s| s > 0);
    members(items, &key)
        .filter(positive)
        .filter(|x| !x.is_virtual || date(&x.air_date).is_some_and(|d| d <= today()))
        .filter_map(|x| x.season)
        .max()
        .or_else(|| {
            members(items, &key)
                .filter(positive)
                .filter_map(|x| x.season)
                .min()
        })
        .unwrap_or(1)
}

fn arrived(e: &Tracked) -> bool {
    let (Some(dir), Some(releases)) = (&e.target, &e.releases) else {
        return false;
    };
    walkdir::WalkDir::new(dir)
        .max_depth(4)
        .into_iter()
        .flatten()
        .filter(|x| x.file_type().is_file())
        .any(|x| {
            let p = x.path();
            if !p.extension().and_then(|s| s.to_str()).is_some_and(|s| {
                matches!(
                    s.to_ascii_lowercase().as_str(),
                    "mkv"
                        | "mp4"
                        | "avi"
                        | "mov"
                        | "m4v"
                        | "ts"
                        | "wmv"
                        | "webm"
                        | "mpg"
                        | "mpeg"
                        | "m2ts"
                        | "flv"
                        | "ogv"
                        | "vob"
                )
            }) {
                return false;
            }
            let Ok(meta) = x.metadata() else { return false };
            let recent = [meta.created(), meta.modified()]
                .into_iter()
                .flatten()
                .any(|t| chrono::DateTime::<Utc>::from(t).timestamp_millis() >= e.sent_at - HOUR);
            let stem = p.file_stem().unwrap_or_default().to_string_lossy();
            recent
                && rank::episode_in_name(&stem).is_none_or(|s| s == e.code())
                && releases.iter().any(|r| {
                    rank::distance(&r.title, &stem) == 0
                        || rank::distance(&r.title, &x.file_name().to_string_lossy()) == 0
                })
        })
}

fn reconcile(s: &mut Show, files: &[&MediaItem], at: i64, day: NaiveDate) {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d{2,4}").unwrap());
    let listing = s.listing.as_deref().unwrap_or_default();
    let listed: HashSet<_> = listing
        .iter()
        .map(|l| (Some(l.season), l.episode))
        .collect();
    let mut disk = HashSet::new();
    let mut unread = HashSet::new();
    let mut misfits = 0;
    let mut regular = 0;
    for x in files {
        let mut fits = true;
        if let Some(first) = x.episode {
            let last = x
                .episode_end
                .unwrap_or(first)
                .clamp(first, first.saturating_add(1000));
            for n in first..=last {
                disk.insert((x.season, n));
                fits &= listed.contains(&(x.season, n));
            }
        } else {
            fits = false;
            let name = Path::new(&x.path)
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy();
            for m in NUMBER.find_iter(&name) {
                if !name[..m.start()].ends_with(|c: char| c == '.' || c.is_ascii_digit())
                    && !name[m.end()..]
                        .starts_with(|c: char| c == '.' || c == 'p' || c.is_ascii_digit())
                    && let Ok(n) = m.as_str().parse::<i32>()
                {
                    unread.insert(n);
                }
            }
        }
        if x.season != Some(0) {
            regular += 1;
            if !fits {
                misfits += 1;
            }
        }
    }
    let here =
        |season, episode| disk.contains(&(Some(season), episode)) || unread.contains(&episode);
    let mut known = HashSet::new();
    for e in &mut s.episodes {
        known.insert((e.season, e.episode));
        match e.status.as_str() {
            "downloading" => {
                if at - e.updated_at > 2 * HOUR {
                    e.interrupt()
                }
            }
            "arrived" | "skipped" => {}
            status
                if here(e.season, e.episode)
                    || (matches!(status, "sent" | "stalled") && arrived(e)) =>
            {
                e.status = "arrived".into();
                e.token = None;
                e.message = None;
                e.updated_at = at;
            }
            "sent" if at - e.sent_at > 72 * HOUR => {
                e.status = "stalled".into();
                e.updated_at = at;
                e.message =
                    Some("Sent to the plugin 3 days ago and not in your library yet.".into());
            }
            _ => {}
        }
    }
    if misfits > (regular / 20).max(1) {
        if !listing.is_empty() && s.problem.is_none() {
            s.problem=Some("Your files are numbered differently from the episode list, so BlackPearl can't tell which episodes are new.".into())
        }
        return;
    }
    let since = s.since.parse().unwrap_or(day);
    for l in listing {
        if l.season <= 0
            || here(l.season, l.episode)
            || !date(&l.air_date)
                .is_some_and(|d| d <= day && (d >= since || Some(l.season) == s.backlog_season))
            || !known.insert((l.season, l.episode))
        {
            continue;
        }
        s.episodes.push(Tracked {
            season: l.season,
            episode: l.episode,
            air_date: l.air_date.clone(),
            status: "waiting".into(),
            seen_at: at,
            updated_at: at,
            ..Default::default()
        });
    }
    s.episodes.sort_by_key(|e| (e.season, e.episode));
}

impl Show {
    fn plugin<'a>(&self, id: &str, plugins: &'a [Plugin]) -> Option<&'a Plugin> {
        plugins.iter().find(|p| {
            p.interactive && p.id.eq_ignore_ascii_case(id) && p.supports(content_type(&self.kind))
        })
    }
    fn options(&self, lib: &Library, plugin: &Plugin, r: &Request) -> Options {
        r.saved(lib, &plugin.id).unwrap_or_else(|| {
            let mut options = self.options.clone().unwrap_or_default();
            if options.query.as_deref().is_none_or(|q| q.trim().is_empty()) {
                options.query = Some(r.title.clone());
            }
            options.source_url = None;
            options.episode_offset = None;
            if options.provider_season.is_some() {
                options.provider_season = r.season
            }
            options
        })
    }
}

fn pick(choices: &[Choice], due: &[&Tracked]) -> BTreeMap<i32, Release> {
    static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^s(\d+)e(\d+)$").unwrap());
    let mut picks = BTreeMap::new();
    for c in choices.iter().filter(|c| c.matches && !c.assignable) {
        let code = c
            .episode
            .clone()
            .or_else(|| rank::episode_in_name(&c.title))
            .unwrap_or_default();
        let episode = if let Some(m) = CODE.captures(&code) {
            due.iter().find(|x| {
                Some(x.season) == m[1].parse().ok() && Some(x.episode) == m[2].parse().ok()
            })
        } else if let Ok(n) = code.parse::<i32>() {
            due.iter().find(|x| x.episode == n)
        } else if due.len() == 1 {
            due.first()
        } else {
            None
        };
        if let Some(e) = episode {
            picks.entry(e.episode).or_insert_with(|| Release {
                id: c.id.clone(),
                title: c.title.clone(),
            });
        }
    }
    picks
}

pub(super) struct Engine {
    pub lib: Library,
    pub root: PathBuf,
    pub plugins: Vec<Plugin>,
    pub stop: Stop,
}

#[derive(Default)]
pub(super) struct Outcome {
    pub message: String,
    pub rescan: bool,
    pub ready: Vec<EpisodeRef>,
    pub attention: Vec<String>,
    pub failed_shows: usize,
    pub downloads: Vec<DownloadResult>,
}

pub(super) struct DownloadResult {
    pub success: bool,
    pub line: String,
}

impl Outcome {
    pub fn attention_heading(&self) -> Option<String> {
        match self.attention.len() {
            0 => None,
            1 => Some("An episode needs your attention".into()),
            n => Some(format!("{n} episodes need your attention")),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Action {
    Skip,
    Pause,
    Retry,
    Approve,
    Countdown,
}

impl Engine {
    pub fn check(&self, key: &str) -> Result<Outcome> {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join("follow-check.lock"))?;
        lock.try_lock()
            .map_err(|_| anyhow::anyhow!("Another check is already running."))?;
        let result = self.check_locked(key);
        // A concurrent plugin spawn can briefly hold a duplicate of this
        // descriptor until exec. Release the lock before a new manual check.
        lock.unlock()?;
        result
    }

    fn check_locked(&self, key: &str) -> Result<Outcome> {
        let settings = settings(&self.lib)?;
        let shows = shows(&self.lib)?;
        ensure!(settings.enabled, "Auto-download is off.");
        ensure!(!shows.is_empty(), "No shows are followed.");
        let items = self.lib.all()?;
        let folders = self.lib.folders()?;
        let token = uuid::Uuid::new_v4().simple().to_string();
        let mut failed = 0;
        for show in &shows {
            self.stop.check()?;
            if !self::settings(&self.lib)?.enabled {
                break;
            }
            if let Err(e) = self.check_one(show.clone(), &items, &folders, key, &token) {
                self.stop.check()?;
                failed += 1;
                let _ = update(&self.lib, &show.key, |s| {
                    s.problem = Some(format!("The last check failed. {e}"));
                    s.checked_at = now();
                });
            }
        }
        let count = shows.len() - failed;
        let checked_at = now();
        self.lib
            .set_setting("follow-checked", &checked_at.to_string())?;
        let mut result = Outcome {
            message: format!("Checked {count} show{}", if count == 1 { "" } else { "s" }),
            failed_shows: failed,
            ..Default::default()
        };
        if failed > 0 {
            result.message.push_str(&format!(" · {failed} failed"))
        }
        // Compare the committed state, not the plugin's tentative picks. An
        // episode may have arrived or been retried during the check, and
        // yesterday's stalled episodes should not trigger hourly reminders.
        let previous = shows
            .iter()
            .map(|s| ((s.key.as_str(), s.added_at), s))
            .collect::<BTreeMap<_, _>>();
        let prefs = self::settings(&self.lib)?;
        let deadline = if prefs.enabled && prefs.countdown && settings.countdown {
            checked_at + prefs.delay()
        } else {
            0
        };
        let ready = |e: &Tracked| e.status == "pending" && e.token.as_ref() == Some(&token);
        let fresh = |e: &Tracked| ready(e) && e.notified_at == 0;
        for mut s in self::shows(&self.lib)? {
            // Searches can take longer than the entire countdown. Start one
            // timer for the notification, rechecking each claim under lock.
            if s.episodes.iter().any(fresh) {
                let Some(current) = update(&self.lib, &s.key, |show| {
                    for e in &mut show.episodes {
                        if fresh(e) {
                            e.notified_at = checked_at;
                            e.start_at = deadline;
                        }
                    }
                })?
                else {
                    continue;
                };
                s = current;
            }
            let Some(before) = previous.get(&(s.key.as_str(), s.added_at)) else {
                continue;
            };
            let known = before
                .episodes
                .iter()
                .filter(|e| matches!(e.status.as_str(), "stalled" | "not-found"))
                .map(|e| (e.season, e.episode, e.status.as_str()))
                .collect::<HashSet<_>>();
            for e in &s.episodes {
                if ready(e) {
                    result.ready.push(e.reference(&s));
                }
                let reason = match e.status.as_str() {
                    "stalled" => "hasn't arrived yet",
                    "not-found" => "no release found",
                    _ => continue,
                };
                if !known.contains(&(e.season, e.episode, e.status.as_str())) {
                    result
                        .attention
                        .push(format!("{} {} · {reason}", s.title, e.code()));
                }
            }
        }
        if !result.ready.is_empty() {
            result
                .message
                .push_str(&format!(" · {} ready to download", result.ready.len()))
        }
        if let Some(heading) = result.attention_heading() {
            result.message.push_str(&format!(" · {heading}"));
        }
        Ok(result)
    }

    fn check_one(
        &self,
        mut s: Show,
        items: &[MediaItem],
        folders: &[LibraryFolder],
        key: &str,
        token: &str,
    ) -> Result<()> {
        let all: Vec<_> = members(items, &s.key).collect();
        let files: Vec<_> = all
            .iter()
            .copied()
            .filter(|x| !x.is_virtual && !x.is_extra && !x.is_bonus)
            .collect();
        let member = *files
            .first()
            .or_else(|| all.first())
            .context("This show isn't in your library any more.")?;
        s.problem = None;
        if s.listing.is_none() || now() - s.listed_at > 3 * HOUR {
            match self.listing(member, &all, key) {
                Ok(Some((provider, entries))) => {
                    s.listing_provider = Some(provider);
                    s.listing = Some(entries);
                    s.listed_at = now();
                }
                Ok(None) if s.listing.is_some() => s.listed_at = now(),
                Ok(None) => {
                    s.problem = Some(
                        "Match this show with TMDB or TVmaze using Find artwork / fix match."
                            .into(),
                    )
                }
                Err(e) => s.problem = Some(format!("Couldn't read the show's episode list. {e}")),
            }
        }
        self.stop.check()?;
        // Directory walks may be slow. Do them before taking a write transaction.
        let previous = s.episodes.clone();
        reconcile(&mut s, &files, now(), today());
        let refreshed = update(&self.lib, &s.key, |current| {
            if current.added_at != s.added_at {
                return;
            }
            current.problem = s.problem;
            current.listing = s.listing;
            current.listing_provider = s.listing_provider;
            current.listed_at = s.listed_at;
            current.checked_at = now();
            for e in s.episodes {
                let same = |x: &&Tracked| x.season == e.season && x.episode == e.episode;
                if let Some(old) = previous.iter().find(same) {
                    if let Some(slot) = current.episodes.iter_mut().find(|x| {
                        x.season == old.season
                            && x.episode == old.episode
                            && x.status == old.status
                            && x.updated_at == old.updated_at
                    }) {
                        *slot = e
                    }
                } else if !current.episodes.iter().any(|x| same(&x)) {
                    current.episodes.push(e)
                }
            }
            current.episodes.sort_by_key(|e| (e.season, e.episode));
        })?;
        let Some(s) = refreshed else { return Ok(()) };
        let plugin = s
            .plugin(&s.plugin_id, &self.plugins)
            .context("The plugin isn't installed. Choose Change source to pick another.")?;
        let mut seasons = BTreeMap::<i32, Vec<_>>::new();
        for e in &s.episodes {
            if e.status == "waiting" && e.next_check_at <= now() {
                seasons.entry(e.season).or_default().push(e);
            }
        }
        for (season, due) in seasons {
            self.stop.check()?;
            let mut r = Request::batch(
                member,
                season,
                due.iter().map(|e| e.request()).collect(),
                items,
                folders,
            )?;
            let options = s.options(&self.lib, plugin, &r);
            r.action = Some(
                if options
                    .source_url
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty())
                {
                    "search"
                } else {
                    "releases"
                },
            );
            r.options = Some(options.clone());
            let names = r.existing(items);
            let result = plugin.browse(&mut r, true, &names, &self.stop);
            self.stop.check()?;
            let mut picks = BTreeMap::new();
            let reason = match result {
                Ok(reply) if !reply.success => reply.message,
                Ok(reply) if reply.stage.as_deref() == Some("shows") => {
                    "Several provider titles could be this show. Choose one with Change source."
                        .into()
                }
                Ok(reply) => {
                    if reply.stage.as_deref() == Some("releases") {
                        picks = pick(&reply.choices, &due)
                    }
                    "No matching release yet.".into()
                }
                Err(e) => e.to_string(),
            };
            let settings = settings(&self.lib)?;
            if !settings.enabled {
                break;
            }
            if !picks.is_empty() && r.options.as_ref() != Some(&options) {
                self.lib.set_setting(
                    &r.preference(&plugin.id),
                    &serde_json::to_string(&r.options)?,
                )?;
            }
            let at = now();
            update(&self.lib, &s.key, |current| {
                if current.plugin_id != s.plugin_id
                    || current.options != s.options
                    || current.added_at != s.added_at
                {
                    return;
                }
                for e in &mut current.episodes {
                    if e.status != "waiting"
                        || e.season != season
                        || !due
                            .iter()
                            .any(|x| x.episode == e.episode && x.updated_at == e.updated_at)
                    {
                        continue;
                    }
                    e.attempts = e.attempts.saturating_add(1);
                    e.updated_at = at;
                    if let Some(pick) = picks.remove(&e.episode) {
                        e.status = "pending".into();
                        e.releases = Some(vec![pick]);
                        e.options = r.options.clone();
                        e.plugin_id = Some(plugin.id.clone());
                        e.token = Some(token.into());
                        e.notified_at = 0;
                        e.start_at = 0;
                        e.message = None;
                    } else {
                        let aired = date(&e.air_date)
                            .and_then(|d| d.and_hms_opt(0, 0, 0))
                            .map(|d| d.and_utc().timestamp_millis())
                            .unwrap_or(e.seen_at);
                        if at - e.seen_at.max(aired) > 7 * 24 * HOUR {
                            e.status = "not-found".into();
                            e.message = Some(format!(
                                "No release found in the week after it aired. {reason}"
                            ));
                        } else {
                            e.next_check_at = at + HOUR * (1i64 << (e.attempts - 1).min(3)).min(6);
                            e.message = Some(reason.clone());
                        }
                    }
                }
            })?;
        }
        Ok(())
    }

    pub fn act(&self, action: Action, refs: Vec<EpisodeRef>) -> Result<Outcome> {
        let mut groups = BTreeMap::<String, Vec<EpisodeRef>>::new();
        for r in refs {
            groups.entry(r.key.clone()).or_default().push(r);
        }
        let download = matches!(action, Action::Approve | Action::Countdown);
        let mut outcome = Outcome::default();
        let (items, folders) = if download {
            (self.lib.all()?, self.lib.folders()?)
        } else {
            Default::default()
        };
        for (key, refs) in groups {
            self.stop.check()?;
            if action == Action::Countdown {
                let settings = settings(&self.lib)?;
                if !settings.enabled || !settings.countdown {
                    break;
                }
            }
            let mut batches: Vec<Vec<Tracked>> = vec![];
            let Some(show) = update(&self.lib, &key, |s| {
                for e in &mut s.episodes {
                    if !refs.iter().any(|r| r.matches(e)) {
                        continue;
                    }
                    if action == Action::Retry && e.retryable() {
                        e.reset();
                        continue;
                    }
                    if e.status != "pending" {
                        continue;
                    }
                    match action {
                        Action::Skip => {
                            e.status = "skipped".into();
                            e.token = None;
                        }
                        Action::Pause => {}
                        Action::Retry => continue,
                        Action::Approve | Action::Countdown => {
                            if action == Action::Countdown
                                && (e.start_at == 0 || e.start_at > now())
                            {
                                continue;
                            }
                            if e.releases.as_ref().is_none_or(|r| r.is_empty()) {
                                continue;
                            }
                            e.status = "downloading".into();
                            if let Some(batch) = batches.iter_mut().find(|b| {
                                b[0].season == e.season
                                    && b[0].options == e.options
                                    && b[0].plugin_id == e.plugin_id
                            }) {
                                batch.push(e.clone())
                            } else {
                                batches.push(vec![e.clone()]);
                            }
                        }
                    }
                    e.updated_at = now();
                    // An action in Downloads while a search is still running
                    // takes precedence over that search's eventual countdown.
                    if e.notified_at == 0 {
                        e.notified_at = e.updated_at;
                    }
                    e.start_at = 0;
                }
            })?
            else {
                continue;
            };
            for batch in batches {
                let result = self.send(&show, &batch, &items, &folders);
                let (success, message, target) = match result {
                    Ok((success, message, target)) => (success, message, Some(target)),
                    Err(e) => (false, e.to_string(), None),
                };
                outcome.rescan |= success;
                let name = if batch.len() == 1 {
                    format!("{} {}", show.title, batch[0].code())
                } else {
                    format!(
                        "{} S{:02} · {} episodes",
                        show.title,
                        batch[0].season,
                        batch.len()
                    )
                };
                outcome.downloads.push(DownloadResult {
                    success,
                    line: format!("{name} · {message}"),
                });
                update(&self.lib, &key, |s| {
                    for e in &mut s.episodes {
                        if e.status != "downloading"
                            || !batch.iter().any(|x| {
                                x.season == e.season && x.episode == e.episode && x.token == e.token
                            })
                        {
                            continue;
                        }
                        if self.stop.cancelled() && !success {
                            e.interrupt();
                            continue;
                        }
                        e.updated_at = now();
                        e.message = Some(message.clone());
                        e.token = None;
                        if success {
                            e.status = "sent".into();
                            e.sent_at = now();
                            e.target = target.clone()
                        } else {
                            e.status = "failed".into();
                        }
                    }
                })?;
            }
        }
        outcome.message = outcome
            .downloads
            .iter()
            .map(|d| d.line.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        Ok(outcome)
    }

    fn send(
        &self,
        s: &Show,
        batch: &[Tracked],
        items: &[MediaItem],
        folders: &[LibraryFolder],
    ) -> Result<(bool, String, PathBuf)> {
        let first = &batch[0];
        let plugin = s
            .plugin(
                first.plugin_id.as_ref().unwrap_or(&s.plugin_id),
                &self.plugins,
            )
            .context("The plugin it downloads with isn't installed.")?;
        let member = members(items, &s.key)
            .min_by_key(|x| x.is_virtual)
            .context("This show isn't in your library any more.")?;
        let mut request = Request::batch(
            member,
            first.season,
            batch.iter().map(Tracked::request).collect(),
            items,
            folders,
        )?;
        request.options = Some(
            first
                .options
                .clone()
                .unwrap_or_else(|| s.options(&self.lib, plugin, &request)),
        );
        let mut seen = HashSet::new();
        let ids = batch
            .iter()
            .flat_map(|x| x.releases.iter().flatten())
            .map(|r| r.id.clone())
            .filter(|id| seen.insert(id.clone()))
            .collect();
        request.selected_releases = Some(ids);
        request.action = Some("acquire");
        let reply = plugin.run(&request, &self.stop)?;
        Ok((
            reply.success,
            reply.message,
            request.season_directory.unwrap_or(request.target_directory),
        ))
    }
}
