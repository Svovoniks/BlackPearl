//! Phone access to the desktop's title picker and installed acquisition plugins.
//! Only provider results and release lists issued to this paired phone are valid.
//! The wire protocol never accepts file paths, executable names or raw release IDs.
use super::{protocol::error, *};
use crate::{
    acquisition::{
        plugin::{self, Plugin, Reply},
        rank,
        request::{Options, Request},
    },
    browse::catalog::Catalog,
    lookup::{
        catalog::Add,
        http::{Network, Stop},
        matching,
        providers::{self, Providers, Title, upcoming},
    },
};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

type Response<T = Value> = std::result::Result<T, Value>;

#[derive(Default)]
pub(super) struct State(Mutex<HashMap<String, Session>>);

#[derive(Default)]
struct Session {
    found: HashMap<String, Title>,
    details: HashMap<String, Arc<Title>>,
    posters: HashMap<String, String>,
    listed: Option<Listed>,
    lookup: Stop,
    browse: plugin::Stop,
    pictures: Stop,
}

struct Listed {
    plugin: String,
    media: String,
    scope: &'static str,
    season: Option<i32>,
    name: String,
    ids: HashMap<String, String>,
}

impl Session {
    fn remember(&mut self, title: Title) -> String {
        let key = format!("{}:{}:{}", title.provider, title.media_type(), title.id);
        self.found.insert(key.clone(), title);
        key
    }

    fn token(&mut self, key: &str) -> Option<String> {
        self.found.get(key)?.poster.as_ref()?;
        let token = format!(
            "p{}",
            &format!("{:x}", Sha256::digest(key.as_bytes()))[..23]
        );
        self.posters.insert(token.clone(), key.to_owned());
        Some(token)
    }
}

pub(super) fn supersede(host: &Host, phone: &str, kind: &str) {
    if !matches!(kind, "title-search" | "title-details" | "acquire-browse") {
        return;
    }
    let sessions = host.titles.0.lock().unwrap();
    if let Some(session) = sessions.get(phone) {
        if kind == "acquire-browse" {
            session.browse.cancel()
        } else {
            session.lookup.cancel()
        }
    }
}

pub(super) fn disconnect(host: &Host, phone: &str) {
    if let Some(session) = host.titles.0.lock().unwrap().remove(phone) {
        session.browse.cancel();
        session.lookup.cancel();
        session.pictures.cancel();
    }
}

fn authorized(host: &Host, phone: &str) -> bool {
    !host.stopped.load(Ordering::Acquire)
        && host
            .current_phones()
            .is_ok_and(|list| list.iter().any(|p| p.id == phone))
}

pub(super) fn poster(host: &Host, phone: &str, token: &str) -> Option<PathBuf> {
    if !authorized(host, phone) {
        return None;
    }
    let (url, stop) = {
        let sessions = host.titles.0.lock().unwrap();
        let s = sessions.get(phone)?;
        (
            s.found.get(s.posters.get(token)?)?.poster.clone()?,
            s.pictures.clone(),
        )
    };
    artwork(host, &url, &stop)
}

fn artwork(host: &Host, url: &str, stop: &Stop) -> Option<PathBuf> {
    Network::new(&host.db, stop.clone(), String::new(), false, String::new())
        .ok()?
        .artwork(url, false)
        .ok()
}

fn limited(s: &str, n: usize) -> String {
    let mut remaining = n;
    s.chars()
        .take_while(|c| {
            if c.len_utf16() > remaining {
                return false;
            }
            remaining -= c.len_utf16();
            true
        })
        .collect()
}
fn text<'a>(msg: &'a Value, key: &str) -> &'a str {
    msg[key].as_str().unwrap_or_default()
}
fn failed<T>(_: T) -> Value {
    error("failed", "The PC couldn't do that. Try again.")
}
fn replaced() -> Value {
    error("replaced", "The phone asked for something else.")
}
fn gone() -> Value {
    error("gone", "Search for the title again.")
}
fn stale() -> Value {
    error(
        "stale",
        "The releases changed since they were listed. Load them again.",
    )
}

pub(super) fn request(host: &Host, phone: &str, msg: &Value) -> Option<Value> {
    let kind = text(msg, "type");
    if !matches!(
        kind,
        "title-search"
            | "title-details"
            | "title-add"
            | "acquire-options"
            | "acquire-browse"
            | "acquire-start"
    ) {
        return None;
    }
    let mut response = if !authorized(host, phone) {
        error("not-allowed", "Pair this phone again.")
    } else {
        match kind {
            "title-search" => search(host, phone, msg),
            "title-details" | "title-add" => title(host, phone, msg, kind == "title-add"),
            _ => acquire(host, phone, msg, kind),
        }
        .unwrap_or_else(|e| e)
    };
    if response.to_string().len() > 65000 {
        response = failed(());
    }
    response["request"] = json!(msg["request"].as_i64().unwrap_or_default());
    Some(response)
}

fn latest(host: &Host, phone: &str) -> Stop {
    let mut sessions = host.titles.0.lock().unwrap();
    let session = sessions.entry(phone.to_owned()).or_default();
    session.lookup.cancel();
    session.lookup = Stop::default();
    session.lookup.clone()
}

fn providers(host: &Host, stop: &Stop) -> Response<Providers> {
    let (tx, rx) = ui::sync_channel(1);
    let key = if host.event(PhoneEvent::TitleKey(tx)) {
        rx.recv_timeout(Duration::from_secs(12)).unwrap_or_default()
    } else {
        String::new()
    };
    stop.check().map_err(|_| replaced())?;
    Providers::new(&host.db, stop.clone(), key, false).map_err(failed)
}

fn search(host: &Host, phone: &str, msg: &Value) -> Response {
    let query = text(msg, "query").trim();
    if !(2..=100).contains(&query.encode_utf16().count()) {
        return Err(error("query", "Type at least two letters of the title."));
    }
    let stop = latest(host, phone);
    let p = providers(host, &stop)?;
    let found = matching::search(&p, &host.db, query, None);
    stop.check().map_err(|_| replaced())?;
    let found = found.map_err(failed)?;
    // Desktop warnings include lower-level diagnostics. Only send the provider
    // names to a remote device, never transport errors or request URLs.
    let warnings: Vec<_> = p
        .options
        .order()
        .into_iter()
        .filter(|provider| found.warnings.contains(&format!("{provider} · ")))
        .take(4)
        .map(|p| format!("The PC couldn't search {p}."))
        .collect();
    let db = Catalog::new(host.db.all().map_err(failed)?);
    let mut rows = Vec::new();
    let mut sessions = host.titles.0.lock().unwrap();
    let session = sessions.get_mut(phone).ok_or_else(replaced)?;
    stop.check().map_err(|_| replaced())?;
    if session.found.len() > 600 {
        session.found.clear();
        session.details.clear();
        session.posters.clear();
    }
    for choice in found
        .choices
        .into_iter()
        .filter(|c| !c.title.tv || matches!(c.title.provider, "tmdb" | "tvmaze"))
        .take(30)
    {
        let t = choice.title;
        let key = session.remember(t.clone());
        let existing = choice
            .existing
            .map(|i| catalog::title_entry(host, &db, &i.id));
        rows.push(json!({"key":key,"title":limited(&t.name,180),"year":t.year,"kind":t.category(),
            "type":t.media_type(),"provider":t.provider,"overview":limited(t.text.as_deref().unwrap_or_default(),300),
            "upcoming":!t.tv && upcoming(t.date.as_deref()),"poster":session.token(&key),"existing":existing}));
    }
    drop(sessions);
    let mut result = json!({"type":"title-results","results":rows,"warnings":warnings});
    while result.to_string().len() >= 59950
        && result["results"].as_array_mut().unwrap().pop().is_some()
    {}
    Ok(result)
}

fn details(host: &Host, phone: &str, key: &str, stop: &Stop) -> Response<Arc<Title>> {
    let candidate = {
        let sessions = host.titles.0.lock().unwrap();
        let s = sessions.get(phone).ok_or_else(gone)?;
        if let Some(t) = s.details.get(key) {
            return Ok(t.clone());
        }
        s.found.get(key).cloned().ok_or_else(gone)?
    };
    let p = providers(host, stop)?;
    let fetched = p.details(&candidate).and_then(|mut t| {
        p.episodes(&mut t)?;
        Ok(t)
    });
    let mut sessions = host.titles.0.lock().unwrap();
    let session = sessions.get_mut(phone).ok_or_else(replaced)?;
    stop.check().map_err(|_| replaced())?;
    let title = Arc::new(fetched.map_err(|_| {
        error(
            "failed",
            "The PC couldn't reach the title's provider. Check its internet connection.",
        )
    })?);
    if let Some(url) = &title.poster {
        session.found.get_mut(key).ok_or_else(gone)?.poster = Some(url.clone());
    }
    session.details.insert(key.into(), title.clone());
    Ok(title)
}

fn entry(host: &Host, title: &Title) -> Response<Option<Value>> {
    let items = host.db.all().map_err(failed)?;
    let Some(id) = matching::existing(&items, title).map(|i| i.id.clone()) else {
        return Ok(None);
    };
    Ok(Some(catalog::title_entry(host, &Catalog::new(items), &id)))
}

fn title(host: &Host, phone: &str, msg: &Value, add: bool) -> Response {
    let key = text(msg, "key");
    let stop = if add {
        Stop::default()
    } else {
        latest(host, phone)
    };
    let title = details(host, phone, key, &stop)?;
    let existing = entry(host, &title)?;
    if !add {
        let mut seasons: Vec<_> = title.seasons.iter().collect();
        seasons.sort_by_key(|(n, _)| (**n == 0, **n));
        let summaries: Vec<_> = seasons
            .into_iter()
            .take(200)
            .map(|(n, season)| {
                let (total, aired) = season.counts();
                json!({"number":n,"episodes":total,"aired":aired})
            })
            .collect();
        let mut sessions = host.titles.0.lock().unwrap();
        stop.check().map_err(|_| replaced())?;
        let poster = sessions.get_mut(phone).ok_or_else(replaced)?.token(key);
        return Ok(
            json!({"type":"title-details","key":key,"title":limited(&title.name,180),"year":title.year,
            "kind":title.category(),"provider":title.provider,"overview":limited(title.text.as_deref().unwrap_or_default(),1200),
            "runtimeMinutes":title.runtime,"releaseDate":title.date,"movie":!title.tv,"upcoming":!title.tv && upcoming(title.date.as_deref()),
            "poster":poster,"seasons":summaries,"existing":existing}),
        );
    }
    if let Some(existing) = existing {
        return Ok(json!({"type":"title-added","entry":existing,"already":true}));
    }
    let options = providers::Options::load(&host.db).map_err(failed)?;
    let mut add = Add::new((*title).clone(), None, options);
    add.category = match text(msg, "kind") {
        "Movie" => "Movie",
        "Anime" => "Anime",
        "Show" => "Show",
        _ => title.category(),
    };
    if title.tv {
        if title.seasons.is_empty() {
            return Err(error(
                "no-episodes",
                "This source has no episode list for the show. Choose its TMDB or TVmaze result to track episodes.",
            ));
        }
        add.tracked = msg["seasons"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| i32::try_from(v.as_i64()?).ok())
            .filter(|n| title.seasons.contains_key(n))
            .collect();
        if add.tracked.is_empty() {
            return Err(error("no-seasons", "Choose at least one season to track."));
        }
        add.watched = msg["watchedThrough"]
            .as_i64()
            .unwrap_or_default()
            .clamp(0, 10000) as i32;
    } else {
        add.seen = msg["seen"] == true;
    }
    add.follow = msg["addNewSeasons"] != false;
    add.poster = title
        .poster
        .as_deref()
        .and_then(|url| artwork(host, url, &stop));
    if !authorized(host, phone) {
        return Err(replaced());
    }
    let saved = add.save(&host.db, &host.root, &stop);
    if saved.is_ok() {
        host.event(PhoneEvent::Reload);
    }
    let added = entry(host, &title)?
        .ok_or_else(|| error("failed", "The PC couldn't add it. Try again on the PC."))?;
    Ok(json!({"type":"title-added","entry":added,"already":saved.is_err()}))
}

fn options(msg: &Value) -> Response<Options> {
    let invalid = || {
        error(
            "options",
            "Check the search title, filter and episode offset.",
        )
    };
    let v = &msg["options"];
    if !v.is_object() {
        return Err(invalid());
    }
    let mut opt: Options = serde_json::from_value(v.clone()).map_err(|_| invalid())?;
    for (field, max) in [
        (&mut opt.query, 200),
        (&mut opt.source_url, 2000),
        (&mut opt.filter, 500),
    ] {
        if let Some(value) = field {
            *value = value.trim().to_owned();
            if value.encode_utf16().count() > max {
                return Err(invalid());
            }
        }
    }
    if !matches!(opt.resolution, None | Some(0 | 480 | 720 | 1080 | 2160))
        || [opt.episode_offset, opt.provider_season]
            .into_iter()
            .flatten()
            .any(|n| !(-99999..=99999).contains(&n))
    {
        return Err(invalid());
    }
    opt.source_url = opt.source_url.filter(|s| !s.is_empty());
    opt.filter.get_or_insert_default();
    Ok(opt)
}

fn acquire(host: &Host, phone: &str, msg: &Value, kind: &str) -> Response {
    let bad = |s| error("nothing-to-acquire", s);
    let items = host.db.all().map_err(failed)?;
    let id = text(msg, "id");
    let item = items
        .iter()
        .find(|i| i.id == id && !i.is_music())
        .ok_or_else(|| bad("That title is no longer in the library on the PC."))?;
    let season = match text(msg, "level") {
        "movie" | "episode" if !item.is_virtual => return Err(bad("It's on the PC already.")),
        "movie" if item.series.is_none() => None,
        "episode" if item.series.is_some() && item.episode.is_some() => None,
        "season" if item.series.is_some() => {
            let n = msg["season"]
                .as_i64()
                .filter(|n| (0..10000).contains(n))
                .map(|n| n as i32);
            if n.is_none()
                || !items.iter().any(|i| {
                    i.is_virtual
                        && i.episode.is_some()
                        && i.season == n
                        && i.show_key() == item.show_key()
                })
            {
                return Err(bad("Nothing in this season is missing any more."));
            }
            n
        }
        _ => return Err(bad("The phone asked for something the PC can't acquire.")),
    };
    let mut r=Request::manual(item,season,&items,&host.db.folders().map_err(failed)?)
        .map_err(|_|bad("The PC has no library folder to put it in. Add one in Settings › Library on the PC."))?;
    let plugins: Vec<_> = plugin::discover(&host.root)
        .into_iter()
        .filter(|p| p.supports(r.content_type))
        .collect();
    if kind == "acquire-options" {
        let last = host.db.setting(&r.provider()).map_err(failed)?;
        let chosen = plugins
            .iter()
            .find(|p| Some(&p.id) == last.as_ref())
            .or_else(|| plugins.iter().find(|p| p.interactive))
            .or_else(|| plugins.first())
            .map(|p| &p.id);
        let installed:Vec<_>=plugins.iter().map(|p|{
            let opt=r.saved(&host.db,&p.id).or_else(||p.defaults(&r)).unwrap_or_else(||Options{query:Some(r.title.clone()),..Default::default()});
            json!({"id":p.id,"name":p.name,"description":limited(p.description.as_deref().unwrap_or_default(),200),"interactive":p.interactive,"timeoutSeconds":p.timeout,"options":opt})
        }).collect();
        let episodes:Vec<_>=r.episodes.iter().take(400).map(|e|json!({"season":e.season,"episode":e.episode,"title":limited(e.title.as_deref().unwrap_or_default(),80),"airDate":e.air_date,"upcoming":e.upcoming})).collect();
        let mut reply = json!({"type":"acquire-options","name":r.name,"scope":r.scope,"title":r.title,"year":r.year,"season":r.season,"contentType":r.content_type,
            "episodes":episodes,"episodeCount":r.episodes.len(),"plugins":installed,"plugin":chosen});
        if reply.to_string().len() >= 59950 {
            reply["episodes"].as_array_mut().unwrap().truncate(40);
        }
        return Ok(reply);
    }
    let p = plugins
        .iter()
        .find(|p| p.id == text(msg, "plugin"))
        .ok_or_else(|| {
            error(
                "no-plugin",
                "That plugin isn't on the PC any more. Choose another.",
            )
        })?;
    if kind == "acquire-browse" {
        if !p.interactive {
            return Err(error(
                "not-interactive",
                &format!(
                    "{} doesn't list releases. Download sends it the request.",
                    p.name
                ),
            ));
        }
        let mut opt = options(msg)?;
        r.action = Some(match text(msg, "action") {
            "search" => {
                opt.source_url = None;
                "search"
            }
            "releases" => "releases",
            _ => return Err(error("protocol", "Unknown acquire action.")),
        });
        if opt.query.as_ref().is_none_or(String::is_empty) {
            return Err(error("options", "Enter a title to search for."));
        }
        r.options = Some(opt);
        let stop = {
            let mut sessions = host.titles.0.lock().unwrap();
            let s = sessions.entry(phone.to_owned()).or_default();
            s.browse.cancel();
            s.browse = plugin::Stop::default();
            s.listed = None;
            s.browse.clone()
        };
        let existing = r.existing(&items);
        let reply = p.browse(&mut r, false, &existing, &stop);
        let mut sessions = host.titles.0.lock().unwrap();
        let session = sessions.get_mut(phone).ok_or_else(replaced)?;
        if stop.cancelled() {
            return Err(replaced());
        }
        return Ok(results(session, p, id, &r, reply.map_err(failed)?));
    }
    if p.interactive {
        let opt = options(msg)?;
        let selected = {
            let sessions = host.titles.0.lock().unwrap();
            let listed = sessions.get(phone).and_then(|s| s.listed.as_ref());
            selection(msg, listed, p, id, &r)?
        };
        if msg["remember"] == true {
            host.db
                .set_setting(&r.preference(&p.id), &json!(opt).to_string())
                .map_err(failed)?;
            host.db.set_setting(&r.provider(), &p.id).map_err(failed)?;
        }
        r.action = Some("acquire");
        r.options = Some(opt);
        r.selected_releases = Some(selected);
    }
    if !authorized(host, phone) {
        return Err(replaced());
    }
    let reply = p.run(&r, &plugin::Stop::default()).map_err(failed)?;
    if reply.success {
        host.event(PhoneEvent::Rescan);
    }
    Ok(json!({"type":"acquire-done","success":reply.success,"message":message(&reply)}))
}

fn selection(
    msg: &Value,
    listed: Option<&Listed>,
    p: &Plugin,
    id: &str,
    r: &Request,
) -> Response<Vec<String>> {
    let mut seen = HashSet::new();
    let selected: Vec<_> = msg["selected"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 8192 && seen.insert(*s))
        .take(500)
        .collect();
    if selected.is_empty() {
        return Err(error("nothing-selected", "Tick a release to download."));
    }
    let listed = listed
        .filter(|l| {
            l.plugin == p.id
                && l.media == id
                && l.scope == r.scope
                && l.season == r.season
                && l.name == r.name
        })
        .ok_or_else(stale)?;
    let mut unique = HashSet::new();
    let mut full = Vec::new();
    for token in selected {
        let real = listed.ids.get(token).ok_or_else(stale)?;
        if unique.insert(real) {
            full.push(real.clone());
        }
    }
    Ok(full)
}

fn message(reply: &Reply) -> String {
    // Third-party executables sometimes write local paths or links on stderr.
    if reply.message.contains(['\\', '/']) || reply.message.contains("magnet:") {
        return if reply.success {
            "The plugin accepted the request."
        } else {
            "Check the plugin on the PC."
        }
        .into();
    }
    limited(&reply.message, 400)
}

fn results(session: &mut Session, p: &Plugin, id: &str, r: &Request, reply: Reply) -> Value {
    let fresh = reply.success && matches!(reply.stage.as_deref(), Some("shows" | "releases"));
    let shows = reply.stage.as_deref() == Some("shows");
    let choices = if fresh { reply.choices.as_slice() } else { &[] };
    let best = if shows {
        let query = r
            .options
            .as_ref()
            .and_then(|o| o.query.as_deref())
            .unwrap_or_default();
        rank::best_title(choices, r, query).map(|c| &c.id)
    } else {
        None
    };
    let mut listed = Listed {
        plugin: p.id.clone(),
        media: id.into(),
        scope: r.scope,
        season: r.season,
        name: r.name.clone(),
        ids: HashMap::new(),
    };
    let mut seen = HashSet::new();
    let mut picks = Vec::new();
    let mut rows = Vec::new();
    for (i, c) in choices.iter().take(300).enumerate() {
        let token = if shows {
            c.id.clone()
        } else {
            let token = format!("r{i}");
            listed.ids.insert(token.clone(), c.id.clone());
            if c.matches && seen.insert(&c.episode) {
                picks.push(token.clone());
            }
            token
        };
        let code = c
            .episode
            .clone()
            .or_else(|| rank::episode_in_name(&c.title));
        rows.push(json!({"id":token,"title":limited(&c.title,300),"detail":limited(c.detail.as_deref().unwrap_or_default(),200),
            "matches":c.matches,"episode":c.episode,"code":code,"resolution":c.resolution,"suggestedFilter":limited(c.suggested_filter.as_deref().unwrap_or_default(),300),"assignable":c.assignable}));
    }
    loop {
        let ids: HashSet<_> = rows.iter().map(|row| text(row, "id")).collect();
        picks.retain(|p| ids.contains(p.as_str()));
        let result = json!({"type":"acquire-results","success":reply.success,"message":message(&reply),"stage":if fresh{reply.stage.as_ref()}else{None},
            "choices":rows,"total":choices.len(),"picks":picks,"best":best.filter(|id|ids.contains(id.as_str()))});
        if rows.is_empty() || result.to_string().len() < 59950 {
            listed.ids.retain(|k, _| ids.contains(k.as_str()));
            session.listed = (fresh && !shows).then_some(listed);
            return result;
        }
        rows.truncate(rows.len() - (rows.len() / 8).max(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::library::LibraryFolder;
    use crate::lookup::providers::{Episode, Season};

    fn setup() -> Result<(tempfile::TempDir, Host, String)> {
        let root = tempfile::tempdir()?;
        let db = Library::open(root.path())?;
        db.set_setting("phoneRemote", "on")?;
        db.set_setting("phoneRemoteCanStart", "off")?;
        let (events, _) = ui::sync_channel(10);
        let host = Host::load(db, root.path().to_owned(), events)?;
        host.pair();
        let id = host.greet("pair", &host.code().unwrap(), "Test phone")?.id;
        Ok((root, host, id))
    }
    fn cached(host: &Host, phone: &str, t: Title) -> String {
        let mut sessions = host.titles.0.lock().unwrap();
        let s = sessions.entry(phone.into()).or_default();
        let key = s.remember(t.clone());
        s.details.insert(key.clone(), Arc::new(t));
        key
    }
    fn movie() -> Title {
        Title {
            provider: "tmdb",
            id: 7501,
            name: "Fixture".into(),
            year: Some(2022),
            ..Default::default()
        }
    }
    #[test]
    fn new_search_cancels_only_its_own_previous_lookup() -> Result<()> {
        let (_root, host, phone) = setup()?;
        let previous = latest(&host, &phone);
        supersede(&host, "other", "title-search");
        supersede(&host, &phone, "acquire-browse");
        assert!(previous.check().is_ok());
        supersede(&host, &phone, "title-search");
        assert!(previous.check().is_err());
        assert!(latest(&host, &phone).check().is_ok());
        Ok(())
    }

    #[test]
    fn only_authorized_issued_results_and_valid_options() -> Result<()> {
        let (_root, host, id) = setup()?;
        let query = json!({"type":"title-search","request":56,"query":" a "});
        assert_eq!(request(&host, &id, &query).unwrap()["code"], "query");
        assert_eq!(
            request(&host, "other", &query).unwrap()["code"],
            "not-allowed"
        );
        let details = json!({"type":"title-details","key":"tmdb:movie:7501","request":123});
        let reply = request(&host, &id, &details).unwrap();
        assert_eq!(reply["request"], 123);
        assert_eq!(reply["code"], "gone");
        let key = cached(
            &host,
            &id,
            Title {
                poster: Some("fixture".into()),
                ..movie()
            },
        );
        let token = host
            .titles
            .0
            .lock()
            .unwrap()
            .get_mut(&id)
            .unwrap()
            .token(&key)
            .unwrap();
        assert_eq!(token.len(), 24);
        assert!(token.starts_with('p'));
        assert!(poster(&host, &id, "missing").is_none());
        let prior = latest(&host, &id);
        disconnect(&host, &id);
        assert!(prior.stopped());
        assert!(poster(&host, &id, &token).is_none());
        assert_eq!(request(&host, &id, &details).unwrap()["code"], "gone");
        for bad in [
            json!({"query":"🦀".repeat(101)}),
            json!({"episodeOffset":-100000}),
            json!({"resolution":900}),
            json!({"filter":"x".repeat(501)}),
        ] {
            assert!(options(&json!({"options":bad})).is_err());
        }
        Ok(())
    }
    #[test]
    fn phone_add_checks_existing_movies_before_returning_the_entry() -> Result<()> {
        for year in [None, Some(2022)] {
            let (_root, host, phone) = setup()?;
            let mut title = movie();
            title.original = Some("Original name".into());
            let id = title.wanted_id();
            host.db.save(&crate::library::MediaItem {
                id: "existing-film".into(),
                path: "existing/film.mkv".into(),
                title: "Original name".into(),
                kind: "Movie".into(),
                year,
                available: true,
                ..Default::default()
            })?;
            let key = cached(&host, &phone, title);
            let add = json!({"type":"title-add","key":key,"seen":true});
            let result = request(&host, &phone, &add).unwrap();
            assert_eq!(result["already"], false, "{result}");
            assert!(!result["entry"].is_null());
            let (items, tracking) = host.db.all_with_tracking()?;
            if year.is_some() {
                assert!(tracking.is_empty());
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].id, "existing-film");
                assert!(items[0].watched);
            } else {
                assert_eq!(items.len(), 2);
                assert_eq!(
                    tracking[&id].candidate.as_ref().map(|c| c.key.as_str()),
                    Some("existing-film")
                );
            }
            assert_eq!(request(&host, &phone, &add).unwrap()["already"], true);
        }
        Ok(())
    }

    #[test]
    fn tracked_seasons_are_persisted_once_with_watched_progress() -> Result<()> {
        let (_root, host, id) = setup()?;
        let mut t = Title {
            provider: "tvmaze",
            tv: true,
            ..movie()
        };
        for n in [0, 1, 2] {
            let mut s = Season::default();
            s.episodes.insert(
                1,
                Episode {
                    air_date: Some("2001-02-01".into()),
                    ..Default::default()
                },
            );
            t.seasons.insert(n, s);
        }
        let key = cached(&host, &id, t);
        let details = request(&host, &id, &json!({"type":"title-details","key":key})).unwrap();
        assert_eq!(details["seasons"][2]["number"], 0);
        let mut add = json!({"type":"title-add","key":key,"watchedThrough":1,"seasons":[999]});
        assert_eq!(request(&host, &id, &add).unwrap()["code"], "no-seasons");
        add["seasons"] = json!([2, 1, 1, 999]);
        let result = request(&host, &id, &add).unwrap();
        assert_eq!(result["already"], false, "{result}");
        assert!(!result["entry"].is_null());
        assert_eq!(request(&host, &id, &add).unwrap()["already"], true);
        let items = host.db.all()?;
        assert_eq!(items.len(), 2);
        assert!(
            items
                .iter()
                .all(|i| i.is_virtual && i.watched == (i.season == Some(1)))
        );
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn picker_runs_local_plugin_and_only_accepts_issued_release_ids() -> Result<()> {
        // Never run a developer's installed plugins as part of a fixture.
        if crate::profile::setting("PLUGINS").is_some() {
            assert!(
                std::process::Command::new(std::env::current_exe()?)
                    .env_remove("BLACKPEARL_PLUGINS")
                    .env_remove("WATCHROOM_PLUGINS")
                    .arg("picker_runs_local_plugin_and_only_accepts_issued_release_ids")
                    .status()?
                    .success()
            );
            return Ok(());
        }
        let (root, host, phone) = setup()?;
        let key = cached(&host, &phone, movie());
        let add = json!({"type":"title-add","key":key,"seen":true});
        assert_eq!(request(&host, &phone, &add).unwrap()["already"], false);
        let item = host.db.all()?.pop().unwrap();
        assert!(item.watched);
        host.db.set_folders(&[LibraryFolder {
            path: root.path().to_string_lossy().to_string(),
            kind: "Movie".into(),
        }])?;
        let dir = root.path().join("plugins/demo");
        std::fs::create_dir_all(&dir)?;
        let script = r#"cat > request.json
case "$(cat request.json)" in
    *selectedReleases*private-id*) echo '{"success":true,"message":"ok"}';;
    *) echo '{"success":true,"stage":"releases","choices":[{"id":"private-id","matches":true,"title":"Fixture 1080p","resolution":1080}]}';;
esac"#;
        std::fs::write(dir.join("plugin.json"),json!({"id":"local","name":"Local","command":"/bin/sh","arguments":["-c",script],"interactive":true,"contentTypes":["movie"]}).to_string())?;
        let mut msg = json!({"type":"acquire-options","level":"movie","id":item.id,"plugin":"local","action":"search","options":{"query":"Fixture","sourceUrl":"discard"}});
        let info = request(&host, &phone, &msg).unwrap();
        assert_eq!(info["plugin"], "local", "{info}");
        assert!(!info.to_string().contains(&*dir.to_string_lossy()));
        msg["type"] = json!("acquire-browse");
        let list = request(&host, &phone, &msg).unwrap();
        assert_eq!(list["picks"], json!(["r0"]), "{list}");
        assert!(!list.to_string().contains("private-id"));
        assert!(!std::fs::read_to_string(dir.join("request.json"))?.contains("discard"));
        msg["type"] = json!("acquire-start");
        msg["selected"] = json!(["private-id"]);
        assert_eq!(request(&host, &phone, &msg).unwrap()["code"], "stale");
        msg["selected"] = json!(["r0", "r0"]);
        let done = request(&host, &phone, &msg).unwrap();
        assert_eq!(done["message"], "ok", "{done}");
        let received: Value = serde_json::from_slice(&std::fs::read(dir.join("request.json"))?)?;
        assert_eq!(received["selectedReleases"], json!(["private-id"]));
        disconnect(&host, &phone);
        assert_eq!(request(&host, &phone, &msg).unwrap()["code"], "stale");
        Ok(())
    }
}
