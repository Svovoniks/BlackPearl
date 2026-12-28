//! Translate local cards to the mobile wire format. Construct each response
//! explicitly so paths, provider settings and unrecognised database fields
//! cannot cross the data channel.
use super::{protocol::error, *};
use crate::browse::catalog::{
    Card, Catalog, Level, Location, episode_art, playback_candidates, playback_order, version_label,
};
use crate::{browse::BrowsePage, library::store};
use sha2::{Digest, Sha256};
use std::{cmp::Reverse, collections::HashMap, path::Path};

const PAGE_SIZE: usize = 40;

fn limit(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}
fn ready(item: &MediaItem) -> bool {
    item.available && !item.is_virtual && !item.path.is_empty()
}
fn detail(item: &MediaItem) -> String {
    if item.is_music() {
        return item.caption();
    }
    if item.series.is_none() {
        return item.year.map(|v| v.to_string()).unwrap_or_default();
    }
    let episode = item.episode_display_title();
    item.season
        .map_or_else(|| episode.clone(), |s| format!("Season {s} · {episode}"))
}
fn missing() -> Value {
    error("gone", "That title is no longer available on the PC.")
}
fn invalid() -> Value {
    error("invalid", "That request isn't valid.")
}
fn done() -> Value {
    json!({"type":"done"})
}
fn number(msg: &Value, field: &str) -> Option<i32> {
    msg[field].as_i64()?.try_into().ok()
}

#[cfg(test)]
pub(super) fn request(host: &Host, phone: &str, msg: &Value) -> Option<Value> {
    request_for(host, phone, msg, None)
}

#[cfg(test)]
pub(super) fn request_for(
    host: &Host,
    phone: &str,
    msg: &Value,
    tv_session: Option<&str>,
) -> Option<Value> {
    queued(
        host,
        phone,
        msg,
        tv_session,
        &host
            .media
            .accept(phone, msg["type"].as_str().unwrap_or_default()),
    )
}

fn replaced() -> Value {
    error("replaced", "The phone asked for another video.")
}

pub(super) fn queued(
    host: &Host,
    phone: &str,
    msg: &Value,
    tv_session: Option<&str>,
    watch: &media::Watch,
) -> Option<Value> {
    if host.stopped.load(Ordering::Acquire) {
        return None;
    }
    let mut response = match handle(host, phone, msg, tv_session, watch) {
        Ok(value) => value?,
        Err(_) if matches!(msg["type"].as_str(), Some("progress" | "stream-stop")) => return None,
        Err(_) => error("failed", "The PC couldn't do that. Try again."),
    };
    response["request"] = json!(msg["request"].as_i64().unwrap_or_default());
    if let Some(field) = match response["type"].as_str() {
        Some("page") => Some("entries"),
        Some("queues") => Some("queues"),
        _ => None,
    } {
        let mut limit = 200;
        while response.to_string().len() >= 60000 {
            let rows = response[field].as_array_mut()?;
            if rows.is_empty() {
                break;
            }
            if field == "entries" && limit > 0 {
                for entry in rows {
                    for key in ["overview", "caption"] {
                        if let Some(text) = entry[key].as_str() {
                            entry[key] = json!(text.chars().take(limit).collect::<String>())
                        }
                    }
                }
                limit /= 2;
            } else {
                rows.pop();
            }
        }
    }
    Some(response)
}

fn handle(
    host: &Host,
    phone: &str,
    msg: &Value,
    tv_session: Option<&str>,
    watch: &media::Watch,
) -> Result<Option<Value>> {
    if watch.replaced() {
        return Ok(Some(replaced()));
    }
    let kind = msg["type"].as_str().unwrap_or_default();
    if tv_session.is_some_and(|s| !host.tv.allowed(phone, s, msg)) {
        return Ok(Some(error(
            "not-allowed",
            "This action isn't allowed for this TV.",
        )));
    }
    if matches!(kind, "prepare-stream" | "discard-stream") && tv_session.is_none() {
        return Ok(Some(missing()));
    }
    if kind == "discard-stream" {
        host.media.discard(phone);
        return Ok(None);
    }
    if kind == "stream-stop" {
        host.media.end_stream(phone);
        return Ok(None);
    }
    if kind == "progress" {
        progress(host, phone, msg, tv_session)?;
        return Ok(None);
    }
    if kind == "play" {
        if !host.can_start {
            return Ok(Some(error(
                "not-allowed",
                "This PC doesn't let phones start videos. Turn it on in Settings › Profile on the PC.",
            )));
        }
        if !host.state.borrow()["room"].is_null() {
            return Ok(Some(error(
                "in-room",
                "Leave the room on the PC to play this there.",
            )));
        }
    }
    if kind == "camera" {
        if tv_session.is_none() {
            return Ok(Some(missing()));
        }
        return Ok(Some(
            host.media
                .cameras
                .browse(&host.db, phone, msg)
                .unwrap_or_else(|_| {
                    error("gone", "This folder is unavailable. Check it on the PC.")
                }),
        ));
    }
    let mut items = if let Some(id) = msg["id"].as_str().filter(|id| id.starts_with("cam-")) {
        if tv_session.is_none() || !matches!(kind, "watch" | "prepare-stream") {
            return Ok(Some(missing()));
        }
        let Some(video) = host.media.cameras.video(&host.db, phone, id) else {
            return Ok(Some(missing()));
        };
        vec![video]
    } else {
        host.db.all()?
    };
    let db = if kind == "browse" && !msg["queue"].is_string() && !msg["episodesOf"].is_string() {
        if msg["home"] == true || msg["unwatched"] == true {
            // Home needs the viewing history of disconnected copies too.
            // The catalog only chooses playable files as continuation targets.
            items.retain(|m| !m.is_extra && !m.is_virtual && !m.is_music());
            Catalog::new(items)
        } else {
            let playable_shows = (msg["missing"] == true).then(|| {
                items
                    .iter()
                    .filter(|m| ready(m) && m.series.is_some())
                    .map(MediaItem::show_key)
                    .collect::<std::collections::HashSet<_>>()
            });
            Catalog::for_listing(items, |m| {
                !m.is_extra
                    && (ready(m)
                        || (m.is_virtual
                            && playable_shows
                                .as_ref()
                                .is_some_and(|shows| m.wanted || shows.contains(&m.show_key()))))
            })
        }
    } else {
        Catalog::new(items)
    };
    let queues = host.db.queues()?;
    let ctx = Listing {
        host,
        db: &db,
        queues: &queues,
    };
    if kind == "browse" {
        return Ok(Some(ctx.browse(msg)));
    }
    if kind == "queues" {
        return Ok(Some(ctx.queues()?));
    }
    let Some(&index) = msg["id"].as_str().and_then(|id| db.by_id.get(id)) else {
        return Ok(Some(missing()));
    };
    let item = &db.items[index];
    if item.is_music() && !matches!(kind, "watch" | "play") {
        return Ok(Some(missing()));
    }
    let result = match kind {
        "play" | "watch" | "prepare-stream" => ctx.stream(phone, index, msg, tv_session, watch)?,
        "hide-continue" => {
            let Some(hidden) = msg.get("hidden").map_or(Some(true), Value::as_bool) else {
                return Ok(Some(invalid()));
            };
            host.db.hide_continue(&item.id, hidden)?;
            host.event(PhoneEvent::Reload);
            done()
        }
        "mark-watched" => {
            let Some(watched) = msg["watched"].as_bool() else {
                return Ok(Some(invalid()));
            };
            let indices = match msg["level"].as_str() {
                Some("episode" | "movie") => db.marked(index, Level::File, watched),
                Some(level @ ("season" | "series")) if item.series.is_some() => {
                    let season = number(msg, "season").unwrap_or(-1);
                    db.title(&item.id)
                        .into_iter()
                        .flat_map(|c| c.members.iter().copied())
                        .filter(|&i| {
                            !db.items[i].is_virtual
                                && (level == "series" || db.items[i].season.unwrap_or(-1) == season)
                        })
                        .collect()
                }
                _ => return Ok(Some(invalid())),
            };
            host.db
                .mark_many_watched(indices.iter().map(|&i| db.items[i].id.as_str()), watched)?;
            host.event(PhoneEvent::Reload);
            done()
        }
        "versions" | "choose-version" => ctx.versions(item, msg)?,
        _ => return Ok(None),
    };
    Ok(Some(result))
}

fn progress(host: &Host, phone: &str, msg: &Value, tv_session: Option<&str>) -> Result<()> {
    let (Some(id), Some(position)) = (msg["id"].as_str(), msg["positionMs"].as_i64()) else {
        return Ok(());
    };
    let playing = {
        let state = host.state.borrow();
        state["mediaId"] == id && state["playing"] == true
    };
    if playing || position < 0 {
        return Ok(());
    }
    let duration = msg["durationMs"].as_i64().unwrap_or_default().max(0);
    let ended = if duration == 0 {
        msg["ended"] == true
    } else {
        position >= duration - 2000
            || (msg["ended"] == true && position >= duration - 60000)
            || (msg["final"] == true && position >= duration - duration / 10)
    };
    let mut db = host.db.connect()?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let video:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM media WHERE id=?1 AND COALESCE(json_extract(json,'$.kind'),'Movie')<>'Music' AND NOT COALESCE(json_extract(json,'$.isVirtual'),0))",[id],|r|r.get(0))?;
    if !video || host.stopped.load(Ordering::Acquire) {
        return Ok(());
    }
    let watched = store::setting(&tx, &format!("watched:{id}"))?.as_deref() == Some("true");
    let expected_stream = if let Some(session) = tv_session {
        let Some(stream) = msg["streamId"]
            .as_str()
            .filter(|_| host.tv.current(phone, session))
        else {
            return Ok(());
        };
        Some(stream)
    } else {
        None
    };
    let Some(rewatch) = host.media.progress(phone, id, ended, expected_stream) else {
        return Ok(());
    };
    let resume = if ended || watched { 0 } else { position };
    store::put(&tx, &format!("position:{id}"), &resume.to_string())?;
    if position >= 10000 || ended {
        store::put(
            &tx,
            &format!("played:{id}"),
            &chrono::Utc::now().timestamp_millis().to_string(),
        )?;
        if ended && !watched {
            store::put(&tx, &format!("watched:{id}"), "true")?;
            tx.execute(
                "DELETE FROM settings WHERE key=?1",
                [format!("rewatch:{id}")],
            )?;
        } else if watched && rewatch {
            let time = if ended { 0 } else { position };
            store::put(&tx, &format!("rewatch:{id}"), &time.to_string())?;
        }
    }
    if duration > 0 {
        store::put(&tx, &format!("duration:{id}"), &duration.to_string())?
    }
    let watched = watched || ended;
    let rewatch = if watched {
        store::setting(&tx, &format!("rewatch:{id}"))?
    } else {
        None
    };
    // The phone host can run in another process. Commit the revision and
    // position together, even when the position is identical to the last one.
    let revision = tx.query_row(
        "INSERT INTO settings(key,value) VALUES(?1,1)
         ON CONFLICT(key) DO UPDATE SET value=value+1 RETURNING CAST(value AS INTEGER)",
        [format!("phone-progress:{id}")],
        |row| row.get(0),
    )?;
    let progress = PhoneProgress {
        revision,
        id: id.to_owned(),
        watched,
        rewatch_finished: rewatch.as_deref() == Some("0"),
        position_ms: rewatch
            .and_then(|s| s.parse().ok())
            .unwrap_or(resume)
            .max(0),
        duration_ms: duration,
        last_played: store::setting(&tx, &format!("played:{id}"))?
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or_default()
            .max(0),
    };
    tx.commit()?;
    host.event(PhoneEvent::Progress(progress));
    Ok(())
}

pub(super) fn title_entry(host: &Host, db: &Catalog, id: &str) -> Value {
    db.title(id)
        .map(|card| {
            Listing {
                host,
                db,
                queues: &[],
            }
            .entry(card, None)
        })
        .unwrap_or(Value::Null)
}

struct Listing<'a> {
    host: &'a Host,
    db: &'a Catalog,
    queues: &'a [SavedQueue],
}
type Places = Vec<(usize, usize)>;

impl Listing<'_> {
    fn places(&self, q: &SavedQueue) -> Places {
        q.media_ids
            .iter()
            .enumerate()
            .filter_map(|(place, id)| Some((place, *self.db.by_id.get(id)?)))
            .collect()
    }
    fn episode_candidates(&self, id: &str) -> Vec<usize> {
        let Some(card) = self.db.title(id) else {
            return vec![];
        };
        let anchor = &self.db.items[self.db.by_id[id]];
        if anchor.series.is_none() || anchor.season.is_none() || anchor.episode.is_none() {
            return vec![];
        }
        // Follow the release currently playing, even if the season page
        // normally leads with a different version of these episodes.
        // Compare all copies to identify the release, including offline ones.
        // Only return files that are available, plus the current episode.
        let members: Vec<_> = card
            .members
            .iter()
            .copied()
            .filter(|&i| {
                let episode = &self.db.items[i];
                !episode.is_virtual
                    && episode.season.is_some()
                    && episode.episode.is_some()
                    && (episode.id == id || episode.numbering_conflict.is_none())
            })
            .collect();
        playback_candidates(&self.db.items, &members, anchor)
    }
    fn episodes(&self, candidates: Vec<usize>) -> Places {
        playback_order(&self.db.items, candidates)
            .into_iter()
            .enumerate()
            .collect()
    }
    fn queues(&self) -> Result<Value> {
        let active = self.host.db.setting("activeQueue")?;
        let cursor = self
            .host
            .db
            .setting("queuePosition")?
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or_default();
        let mut queues = vec![];
        let mut bytes = 0;
        for q in self.queues {
            let places = self.places(q);
            let current = active.as_ref() == Some(&q.id);
            let offset = if current { cursor } else { 0 };
            let next = places
                .iter()
                .skip(offset)
                .chain(places.iter().take(offset))
                .find(|&&(_, i)| {
                    let m = &self.db.items[i];
                    ready(m) && !m.watched
                });
            let cover = next
                .or_else(|| places.first())
                .and_then(|&(_, i)| episode_art(&self.db.items[i]));
            let card = json!({"id":q.id,"name":limit(&q.name,120),"count":places.len(),"upNext":next.map(|p|p.0),
                "active":current,"artwork":self.host.media.artwork(cover)});
            bytes += card.to_string().len() + 1;
            if bytes > 59000 {
                break;
            }
            queues.push(card);
        }
        Ok(json!({"type":"queues","queues":queues}))
    }

    fn home(&self, msg: &Value) -> Vec<(&Card, &'static str)> {
        let mut ongoing = vec![];
        let mut unseen = vec![];
        let mut removed = vec![];
        for card in &self.db.titles {
            let m = &self.db.items[card.main];
            if m.is_music() || !ready(m) {
                continue;
            }
            if !card.started {
                unseen.push(card)
            } else if card.next.is_some_and(|i| ready(&self.db.items[i])) {
                if !card.hidden {
                    ongoing.push(card)
                } else if card.home_unwatched {
                    removed.push(card)
                }
            }
        }
        let newest = |c: &&Card| Reverse(c.added);
        unseen.sort_by_key(newest);
        let mut result = Vec::new();
        if msg["unwatched"] != true {
            ongoing.sort_by_key(|c| Reverse(c.last_played));
            result.extend(ongoing.into_iter().take(20).map(|c| (c, "continue")));
            let seed = msg["seed"].as_i64().unwrap_or_default();
            for kind in ["Anime", "Show", "Movie"] {
                let mut row: Vec<_> = unseen
                    .iter()
                    .copied()
                    .filter(|c| self.db.items[c.main].kind == kind)
                    .collect();
                row.sort_by_cached_key(|c| {
                    Sha256::digest(format!(
                        "{seed}:suggestions:{}",
                        self.db.items[c.main].title_key()
                    ))
                });
                result.extend(row.into_iter().take(7).map(|c| (c, "suggestions")));
            }
            if let Some(&pick) = unseen.iter().min_by_key(|c| {
                Sha256::digest(format!("{seed}:draw:{}", self.db.items[c.main].title_key()))
            }) {
                result.push((pick, "mystery"));
            }
            unseen.truncate(30);
        }
        unseen.extend(removed);
        unseen.sort_by_key(newest);
        result.extend(unseen.into_iter().map(|c| (c, "unwatched")));
        result
    }
    fn browse(&self, msg: &Value) -> Value {
        let page = msg["page"].as_i64().unwrap_or(0);
        let category = msg["category"].as_i64().unwrap_or(0);
        let query = msg["query"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        if !(0..=100000).contains(&page)
            || !matches!(category, 0..=3 | 6)
            || query.chars().count() > 100
        {
            return error("browse", "Invalid library search.");
        }
        let page = page as usize;
        if msg["queue"].is_string() || msg["episodesOf"].is_string() {
            let (places, location) =
                if let Some(q) = self.queues.iter().find(|q| msg["queue"] == q.id) {
                    (self.places(q), q.name.as_str())
                } else if let Some(id) = msg["episodesOf"].as_str()
                    && let Some(c) = self.db.title(id)
                {
                    (self.episodes(self.episode_candidates(id)), c.title.as_str())
                } else {
                    return error("browse", "This list is no longer available.");
                };
            return page_of(page, location, &places, |&(index, i)| self.file(i, index));
        }
        if msg["home"] == true || msg["unwatched"] == true {
            let rows = self.home(msg);
            return page_of(
                page,
                if msg["unwatched"] == true {
                    "Unwatched"
                } else {
                    "Home"
                },
                &rows,
                |&(c, section)| self.entry(c, Some(section)),
            );
        }
        let mut location = "All titles".to_string();
        let children;
        let mut cards: Vec<_> = if let Some(id) = msg["parentId"].as_str() {
            let Some(parent) = self.db.title(id) else {
                return error(
                    "browse",
                    "This title is no longer available. Return to all titles.",
                );
            };
            let mut loc = Location::new(BrowsePage::Library);
            loc.series = Some(id.to_owned());
            loc.season = number(msg, "season");
            location = parent.title.clone();
            if let Some(season) = loc.season {
                location.push_str(&format!(" · Season {season}"))
            }
            children = self.db.browse(&loc);
            children.iter().collect()
        } else {
            self.db
                .titles
                .iter()
                .filter(|card| {
                    let m = &self.db.items[card.main];
                    match category {
                        1 => m.kind == "Movie",
                        2 => m.kind == "Show",
                        3 => m.kind == "Anime",
                        6 => m.is_music(),
                        _ => !m.is_music(),
                    }
                })
                .collect()
        };
        if !query.is_empty() {
            cards.retain(|card| {
                card.title.to_lowercase().contains(&query)
                    || card.members.iter().any(|&i| {
                        let item = &self.db.items[i];
                        [
                            Some(item.title.as_str()),
                            item.episode_title.as_deref(),
                            item.artist.as_deref(),
                            item.original_title.as_deref(),
                        ]
                        .into_iter()
                        .flatten()
                        .any(|s| s.to_lowercase().contains(&query))
                    })
            });
        }
        page_of(page, &location, &cards, |card| self.entry(card, None))
    }
    fn entry(&self, c: &Card, section: Option<&str>) -> Value {
        let continuing = section == Some("continue");
        let index = if continuing {
            c.next.unwrap_or(c.main)
        } else {
            c.main
        };
        let m = &self.db.items[index];
        let (level, season) = match c.level {
            Level::Title if continuing && m.series.is_some() => ("episode", m.season),
            Level::Title if m.series.is_some() => ("series", None),
            Level::Season(s) => ("season", Some(s)),
            Level::File if m.series.is_some() => ("episode", m.season),
            _ => ("movie", m.season),
        };
        let placeholder = c.members.iter().all(|&i| self.db.items[i].is_virtual);
        let file = ready(m) && (continuing || matches!(level, "movie" | "episode"));
        let watched = !continuing && c.watched;
        let episodes = if level != "series" {
            0
        } else if section.is_some() {
            c.files
                .iter()
                .filter(|&&i| ready(&self.db.items[i]))
                .count()
        } else {
            c.files.len()
        };
        let (title, caption, art) = if continuing && let Some(series) = &m.series {
            (
                limit(&format!("{series} · {}", m.episode_display_title()), 180),
                limit(&m.caption(), 240),
                episode_art(m),
            )
        } else {
            (
                limit(&c.title, 180),
                limit(&c.caption, 240),
                c.art.as_deref(),
            )
        };
        let overview = if matches!(level, "series" | "season") {
            m.overview.as_deref()
        } else {
            m.detail_overview()
        };
        json!({"id":m.id,"title":title,"caption":caption,"level":level,
            "season":season,"episode":m.episode,"overview":limit(overview.unwrap_or_default(),400),"kind":m.kind,
            "runtimeMinutes":m.runtime_minutes,"year":m.year,"episodes":episodes,
            "homeSection":section,"positionMs":if file{m.position_ms}else{0},"watched":watched,
            "artwork":self.host.media.artwork(art),"playable":file,"placeholder":placeholder,"airDate":m.air_date})
    }

    fn file(&self, i: usize, index: usize) -> Value {
        let m = &self.db.items[i];
        json!({"id":m.id,"title":limit(&m.queue_title(),180),"caption":limit(&detail(m),240),
            "level":if m.series.is_some(){"episode"}else{"movie"},"season":m.season,"episode":m.episode,
            "overview":limit(m.detail_overview().unwrap_or_default(),300),"kind":m.kind,"runtimeMinutes":m.runtime_minutes,
            "year":m.year,"episodes":0,"positionMs":m.position_ms,"watched":m.watched,"artwork":self.host.media.artwork(episode_art(m)),
            "playable":ready(m) && Path::new(&m.path).is_file(),"index":index})
    }

    fn versions(&self, item: &MediaItem, msg: &Value) -> Result<Value> {
        let Some(card) = self.db.title(&item.id).filter(|_| item.series.is_some()) else {
            return Ok(missing());
        };
        let mut counts = HashMap::<String, usize>::new();
        for &i in &card.members {
            let m = &self.db.items[i];
            if !ready(m) || number(msg, "season").is_some_and(|s| Some(s) != m.season) {
                continue;
            }
            let copies = self.db.versions(i);
            if copies.len() < 2 {
                continue;
            }
            let label = version_label(&self.db.items, i, &copies);
            *counts.entry(label).or_default() += 1;
        }
        let mut labels: Vec<_> = counts.into_iter().collect();
        labels.sort_by_key(|(name, n)| (Reverse(*n), name.to_lowercase()));
        let mut names: Vec<_> = labels.into_iter().map(|(name, _)| name).collect();
        if names.len() < 2 {
            names.clear()
        }
        if msg["type"] == "choose-version" {
            let Some(name) = names.iter().find(|name| {
                msg["version"]
                    .as_str()
                    .is_some_and(|v| name.eq_ignore_ascii_case(v))
            }) else {
                return Ok(missing());
            };
            self.host
                .db
                .set_setting(&format!("version:{}", item.title_key()), name)?;
            self.host.event(PhoneEvent::Reload);
            return Ok(done());
        }
        names.truncate(8);
        let chosen = names
            .iter()
            .find(|name| {
                item.preferred_version
                    .as_ref()
                    .is_some_and(|v| name.eq_ignore_ascii_case(v))
            })
            .or_else(|| names.first());
        Ok(json!({"type":"versions","versions":names,"chosen":chosen}))
    }
    fn stream(
        &self,
        phone: &str,
        index: usize,
        msg: &Value,
        tv_session: Option<&str>,
        watch: &media::Watch,
    ) -> Result<Value> {
        if watch.replaced() {
            return Ok(replaced());
        }
        let m = &self.db.items[index];
        if tv_session.is_some() && m.is_music() {
            return Ok(error("unsupported", "TV playback requires a video."));
        }
        if !ready(m) {
            return Ok(missing());
        }
        let Ok(file) = File::open(&m.path) else {
            return Ok(missing());
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Ok(missing());
        }
        let queue = self
            .queues
            .iter()
            .find(|q| msg["queue"] == q.id)
            .and_then(|q| {
                let places = self.places(q);
                let named = msg["queueIndex"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok());
                let cursor = places
                    .iter()
                    .position(|&(place, i)| i == index && named == Some(place))
                    .or_else(|| places.iter().position(|&(_, i)| i == index))?;
                Some((q, places, cursor))
            });
        if msg["type"] == "play" {
            if !self.host.can_start {
                return Ok(error(
                    "not-allowed",
                    "This PC doesn't let phones start videos.",
                ));
            }
            if !self.host.state.borrow()["room"].is_null() {
                return Ok(error(
                    "in-room",
                    "Leave the room on the PC to play this there.",
                ));
            }
            // An in-flight desktop save can make this snapshot obsolete
            // before the shell processes the play request.
            let position_ms = msg["positionMs"]
                .as_i64()
                .map(|ms| if m.is_music() { 0 } else { ms.max(0) });
            let queue = queue.map(|(saved, places, cursor)| (saved.id.clone(), places[cursor].0));
            if self.host.background && !self.host.reserve_open() {
                return Ok(error(
                    "opening",
                    "BlackPearl is opening on the PC. Try again in a moment.",
                ));
            }
            if !self.host.event(PhoneEvent::Play {
                id: m.id.clone(),
                position_ms,
                queue,
            }) {
                self.host.opening.lock().unwrap().take();
                return Ok(error(
                    "opening",
                    "The PC isn't ready. Ask again in a moment.",
                ));
            }
            self.host.media.end_stream(phone);
            return Ok(done());
        }
        let playable_step = |i: usize, place: Option<usize>| {
            let item = &self.db.items[i];
            (ready(item) && Path::new(&item.path).is_file()).then(||json!({
                "id":item.id,"title":limit(&item.queue_title(),180),"detail":limit(&detail(item),240),
                "queueIndex":place
            }))
        };
        let queued = queue.is_some();
        let step = |&(place, i): &(usize, usize)| playable_step(i, queued.then_some(place));
        let (queue, places, cursor, next) = if let Some((q, places, cursor)) = queue {
            let next = places.iter().skip(cursor + 1).find_map(step);
            (
                json!({"id":q.id,"name":limit(&q.name,120),"index":places[cursor].0}),
                places,
                cursor,
                next,
            )
        } else if m.series.is_some() && !m.is_music() {
            let candidates = self.episode_candidates(&m.id);
            // Check the disk only as far as the first playable file. A missing
            // combined file must not hide a shorter release in the same slot.
            let next = if m.numbering_conflict.is_none() {
                candidates
                    .iter()
                    .skip_while(|&&i| i != index)
                    .skip(1)
                    .find_map(|&i| playable_step(i, None))
            } else {
                None
            };
            let places = self.episodes(candidates);
            let cursor = places.iter().position(|&(_, i)| i == index).unwrap_or(0);
            (Value::Null, places, cursor, next)
        } else {
            (Value::Null, vec![], 0, None)
        };
        let previous = places.iter().take(cursor).rev().find_map(step);
        let first = if next.is_some() {
            None
        } else if !queue.is_null() {
            places.iter().take(cursor).find_map(step)
        } else {
            // Loop all restarts with the first regular episode. A show with
            // only specials still loops its specials.
            places
                .iter()
                .filter(|&&(_, i)| self.db.items[i].season != Some(0))
                .find_map(step)
                .or_else(|| places.iter().find_map(step))
                .filter(|entry| entry["id"] != m.id)
        };
        let extension = Path::new(&m.path)
            .extension()
            .and_then(|s| s.to_str())
            .filter(|s| s.len() <= 12 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
            .map(|s| format!(".{}", s.to_lowercase()));
        let mut position = m.position_ms;
        let mut desktop_rewatch = None;
        if tv_session.is_none() && msg["takeOver"] == true {
            let state = self.host.state.borrow();
            if state["mediaId"] == m.id
                && state["room"].is_null()
                && state["media"] == true
                && self.host.event(PhoneEvent::TakeOver { id: m.id.clone() })
            {
                desktop_rewatch = state["desktopRewatch"].as_bool();
                // A restart at zero can still have an older resume point
                // on disk until the shell handles TakeOver and flushes.
                position = state["positionMs"]
                    .as_i64()
                    .filter(|n| *n >= 0)
                    .unwrap_or(position);
            }
        }
        let tracks = preferences(&self.host.db)?;

        let mut reply = json!({"type":"stream","id":m.id,"title":limit(m.shown_title(),180),"detail":limit(&detail(m),240),
            "positionMs":position,"durationMs":m.duration_ms,"kind":"file","resource":format!("file/{}",m.id),
            "length":metadata.len(),"extension":extension,"quality":"original","qualities":["original"],"note":null,
            "convertible":false,"previous":previous,"next":next,"first":first,"tracks":tracks,"queue":queue,
            "width":null,"height":null});
        let mut conversion = convert::Conversion::plan(
            self.host,
            m,
            &metadata,
            msg,
            &mut reply,
            tv_session.is_some(),
            watch,
        );
        if watch.replaced() || self.host.stopped.load(Ordering::Acquire) {
            return Ok(replaced());
        }
        if let Some(session) = tv_session {
            // Both TV modes require a stream-scoped plan. Never grant
            // the phone's unscoped original-file resource to a TV.
            let Some(mut plan) = conversion else {
                return Ok(error(
                    "conversion",
                    "The PC could not convert this video for TV playback. Check FFmpeg and free disk space.",
                ));
            };
            if !self.host.tv.current(phone, session) {
                return Ok(missing());
            }
            if msg["type"] == "prepare-stream" {
                return Ok(if self.host.media.prepare(phone, m, file, plan, watch) {
                    reply
                } else {
                    replaced()
                });
            }
            if let Some(token) = msg["prepared"].as_str()
                && self.host.media.matches_prepared(phone, &m.id, token, &plan)
            {
                plan.id = token.to_owned();
                reply["streamId"] = json!(token);
            }
            conversion = Some(plan);
        }
        if self
            .host
            .media
            .start(phone, m, file, conversion, desktop_rewatch, watch)
        {
            Ok(reply)
        } else {
            Ok(replaced())
        }
    }
}

pub(super) fn preferences(db: &Library) -> Result<Value> {
    use crate::library::language;

    fn codes(text: &str, subtitles: bool) -> Option<Vec<&'static str>> {
        let mut result = Vec::new();
        for value in text
            .split([',', ';', '\r', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let code = if subtitles && value.eq_ignore_ascii_case("off") {
                "off"
            } else {
                language(value)?
            };
            if !result.contains(&code) {
                result.push(code);
                if result.len() == 32 {
                    break;
                }
            }
        }
        Some(result)
    }

    fn rules(text: &str) -> Option<Vec<Value>> {
        let saved: Vec<Value> = serde_json::from_str(text).ok()?;
        let mut rules = Vec::<Value>::new();
        for rule in saved.iter().take(32) {
            let audio = language(
                rule.get("audioLanguage")
                    .or_else(|| rule.get("AudioLanguage"))?
                    .as_str()?,
            )?;
            if rules.iter().any(|r| r["audio"] == audio) {
                return None;
            }
            let list = rule
                .get("languages")
                .or_else(|| rule.get("Languages"))?
                .as_array()?
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<_>>>()?;
            let languages = codes(&list.join(","), true)?;
            rules.push(json!({"audio":audio,"languages":languages}));
        }
        Some(rules)
    }

    let audio =
        codes(&db.setting("audioLanguages")?.unwrap_or_default(), false).unwrap_or_default();
    let subtitles =
        codes(&db.setting("subtitleLanguages")?.unwrap_or_default(), true).unwrap_or_default();
    let rules =
        rules(&db.setting("subtitleLanguageRules")?.unwrap_or_default()).unwrap_or_default();
    Ok(json!({"audio":audio,"subtitles":subtitles,"rules":rules}))
}

fn page_of<T>(page: usize, location: &str, items: &[T], entry: impl FnMut(&T) -> Value) -> Value {
    let page = page.min(items.len().saturating_sub(1) / PAGE_SIZE);
    let entries: Vec<_> = items
        .iter()
        .skip(page * PAGE_SIZE)
        .take(PAGE_SIZE)
        .map(entry)
        .collect();
    json!({"type":"page","entries":entries,"total":items.len(),"page":page,"pageSize":PAGE_SIZE,"location":limit(location,240)})
}
