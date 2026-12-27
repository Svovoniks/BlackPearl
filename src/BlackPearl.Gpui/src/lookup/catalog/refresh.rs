use super::*;
use crate::library::Wanted;
use std::collections::HashSet;

// A season edit needs only the tracked show's episode list. Searching by
// title or running the automatic matcher could switch providers or renumber
// the user's files. An incomplete response must not erase watch marks.
pub(in crate::lookup) fn refresh_wanted(
    p: &Providers,
    library: &Library,
    show: &Wanted,
) -> Result<Wanted> {
    let choice = wanted_choice(p, show)?;
    let mut db = library.connect()?;
    let group = Snapshot::tracked(&mut db, &library.root, &show.id, &p.options)?;
    let mut details = p.details(&choice)?;
    listing(p, &group, &mut details)?;
    group
        .write(&mut db, &p.net.stop, false, |tx| {
            reconcile(tx, p, &group, &details, &group.entries)?;
            store::clean_hierarchy(tx)?;
            Wanted::load(tx, &show.id)
        })?
        .ok_or_else(|| anyhow::anyhow!("The show changed. Refresh its metadata to retry."))
}

fn wanted_choice(p: &Providers, show: &Wanted) -> Result<Title> {
    let provider = match show.provider.as_str() {
        "tmdb" => {
            ensure!(p.net.has_tmdb(), "Add a TMDB key in Settings › Metadata.");
            "tmdb"
        }
        "tvmaze" => "tvmaze",
        _ => anyhow::bail!("This source has no episode list."),
    };
    ensure!(
        p.options.order().contains(&provider),
        "Enable the show's provider in Settings › Metadata."
    );
    Ok(Title {
        provider,
        id: show.provider_id,
        tv: true,
        ..Default::default()
    })
}

fn listing(p: &Providers, group: &Snapshot, details: &mut Title) -> Result<()> {
    numbering::listing(p, details, &group.entries)?;
    check_wanted_listing(group, details)
}

// Validate before applying *any* provider changes, including fetch dates.
// A partial list can otherwise erase the watched state of a missing episode
// or make an interrupted refresh look complete until the next refresh cycle.
fn check_wanted_listing(group: &Snapshot, details: &Title) -> Result<()> {
    let Some(raw) = group.wanted() else {
        return Ok(());
    };
    let show = Wanted::read(&group.key, raw)?;
    ensure!(
        !show.movie() && show.provider == details.provider && show.provider_id == details.id,
        "The tracked title has a different identity."
    );
    // A newly tracked season has no placeholders yet. Its cached summary
    // still tells us whether to expect dated episodes in the response.
    let missing_dates = show.known_seasons.iter().any(|s| {
        s.episodes > 0
            && show.seasons.contains(&s.number)
            && details
                .seasons
                .get(&s.number)
                .is_none_or(|v| v.counts().0 < s.episodes)
    });
    ensure!(
        !details.seasons.is_empty()
            && !missing_dates
            && show.seasons.iter().all(|n| details.seasons.contains_key(n))
            && group.entries.iter().filter(|i| i.is_virtual).all(|i| {
                coverage(i).all(|(s, e)| {
                    details
                        .seasons
                        .get(&s)
                        .and_then(|season| season.episodes.get(&e))
                        .and_then(|ep| day(ep.air_date.as_deref()))
                        .is_some()
                })
            }),
        "The provider returned an incomplete episode list."
    );
    Ok(())
}

pub(in crate::lookup) fn fix(
    providers: &Providers,
    library: &Library,
    group: &Snapshot,
    choice: &Title,
) -> Result<String> {
    ensure!(
        providers
            .options
            .order()
            .contains(&choice.provider.split(':').next().unwrap_or_default()),
        "The chosen provider was disabled. Please search again."
    );
    ensure!(
        group.wanted().is_none() || group.key == choice.wanted_id(),
        "This show is tracked under another identity. Stop tracking it before changing the match."
    );
    let mut t = providers.details(choice)?;
    let episodes_missing = if t.tv && group.wanted().is_some() {
        listing(providers, group, &mut t)?;
        false
    } else {
        t.tv && listing(providers, group, &mut t).is_err()
    };
    if episodes_missing {
        t.seasons.clear();
    }
    let art = load_art(providers, &t, &group.entries, Mode::Manual);
    let mut db = library.connect()?;
    let result=group.write(&mut db,&providers.net.stop,false,|tx|{
        // A provider change can leave its IDs on the shared show record.
        // store::write resets that record on a same-provider ID change.
        if group.entries.iter().any(|item|item.metadata_provider.as_deref().is_some_and(|p|p!=t.provider)){
            tx.execute("UPDATE shows SET json=json_remove(json,'$.providerIds','$.poster','$.overview') WHERE id=?1",[&group.key])?;
        }
        let mut updated=Vec::new();
        for entry in &group.entries {
            // Only a show changing to a film loses episode placeholders.
            // A tracked movie is itself virtual and carries its watch history.
            if entry.is_virtual && entry.series.is_some() && !t.tv && !entry.metadata_locked {
                store::remove(tx,&entry.id,true)?;
                continue;
            }
            let mut item=apply(entry,&t,&art,Mode::Manual,group.wanted().is_some());
            if episodes_missing {item.metadata_fetched_at=0;}
            if !entry.metadata_locked {store::write(tx,item.clone(),Some(entry))?;}
            updated.push(item);
        }
        if t.tv && !episodes_missing {
            reconcile(tx,providers,group,&t,&updated)?;
        }
        store::clean_hierarchy(tx)?;
        Ok(())
    })?;
    ensure!(
        result.is_some(),
        "The title changed during the search. Please try again."
    );
    let mut message = format!("Title matched with {}.", t.label());
    if art.poster.is_none()
        && !group
            .entries
            .iter()
            .any(|i| locked(i, "Poster") || i.poster_source.as_deref() == Some("Local artwork"))
    {
        message.push_str(" Poster unavailable. Use Retry missing artwork to try again.");
    }
    if episodes_missing {
        message.push_str(" Episode details were unavailable.");
    }
    if library.reconcile_wanted().is_err() {
        message.push_str(" Could not check for newly arrived files. Rescan to retry.");
    }
    Ok(message)
}

fn numbers(value: &Value) -> BTreeSet<i32> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_i64().or_else(|| n["number"].as_i64()))
        .filter_map(|n| i32::try_from(n).ok())
        .collect()
}

fn coverage(item: &MediaItem) -> impl Iterator<Item = (i32, i32)> {
    let first = item.episode.unwrap_or(1);
    let last = item
        .episode_end
        .unwrap_or(first)
        .clamp(first, first.saturating_add(99));
    (first..=last).filter_map(move |n| {
        (item.episode.is_some() && item.numbering_conflict.is_none())
            .then_some((item.season.unwrap_or(1), n))
    })
}

fn update_tracking(
    tx: &Connection,
    group: &Snapshot,
    details: &Title,
    add: &mut Add,
) -> Result<bool> {
    let Some(raw) = group.wanted() else {
        return Ok(false);
    };
    let mut tracked = serde_json::from_str::<Value>(raw)?;
    ensure!(
        tracked["id"] == group.key
            && tracked["provider"] == details.provider
            && tracked["providerId"] == details.id
            && tracked["type"] == details.media_type(),
        "The tracked title has a different identity."
    );
    let old = numbers(&tracked["knownSeasons"]);
    add.tracked = numbers(&tracked["seasons"]);
    if tracked["addNewSeasons"] == true && tracked["knownSeasons"].is_array() {
        add.tracked.extend(
            details
                .seasons
                .keys()
                .copied()
                .filter(|n| *n > 0 && !old.contains(n)),
        );
    }
    let next = add.wanted();
    for key in [
        "title",
        "originalTitle",
        "overview",
        "year",
        "poster",
        "releaseDate",
        "knownSeasons",
        "seasons",
        "fetchedAt",
    ] {
        if !next[key].is_null() {
            tracked[key] = next[key].clone();
        }
    }
    if !tracked["providerIds"].is_object() {
        tracked["providerIds"] = json!({});
    }
    for (provider, id) in &details.ids {
        tracked["providerIds"][provider] = json!(id);
    }
    store::put(tx, &format!("wanted:{}", group.key), &tracked.to_string())?;
    Ok(true)
}

// Called only after a complete provider listing. Incomplete responses leave
// virtual records and their watch marks untouched.
fn reconcile(
    tx: &Connection,
    p: &Providers,
    group: &Snapshot,
    t: &Title,
    entries: &[MediaItem],
) -> Result<usize> {
    let Some(first) = entries.first() else {
        return Ok(0);
    };
    if t.tv && (t.seasons.is_empty() || t.seasons.values().all(|s| s.episodes.is_empty())) {
        return Ok(0);
    }
    let poster = first
        .series_poster
        .as_ref()
        .or(first.poster.as_ref())
        .map(PathBuf::from);
    let mut add = Add::new(t.clone(), poster, p.options.clone());
    let wanted = update_tracking(tx, group, t, &mut add)?;
    if !t.tv || first.series.is_none() {
        return Ok(0);
    }
    // A just-identified release may still have its pre-match show key.
    // The wanted show already owns the placeholders for these episodes.
    if !wanted && store::setting(tx, &format!("wanted:{}", t.wanted_id()))?.is_some() {
        return Ok(0);
    }
    let key = first.show_key();
    let files = entries.iter().filter(|i| !i.is_virtual).collect::<Vec<_>>();
    let regular = files.iter().filter(|i| i.season != Some(0)).count();
    let mut have = HashMap::<(i32, i32), Vec<&str>>::new();
    let mut aired = HashSet::new();
    let mut misfits = 0;
    for file in files {
        if file.season != Some(0)
            && (file.episode.is_none()
                || file.numbering_conflict.is_some()
                || coverage(file).any(|(s, e)| {
                    !t.seasons
                        .get(&s)
                        .is_some_and(|season| season.episodes.contains_key(&e))
                }))
        {
            misfits += 1
        }
        for number in coverage(file) {
            have.entry(number).or_default().push(&file.id);
        }
        if let (Some(date), Some(name)) = (&file.air_date, &file.episode_title) {
            aired.insert((date, name));
        }
    }
    if !wanted
        && (misfits > (regular / 20).max(1)
            || entries.iter().any(|i| {
                i.metadata_provider
                    .as_deref()
                    .is_some_and(|v| v != t.provider)
            }))
    {
        return Ok(0);
    }
    let mut keep = HashSet::new();
    let mut added = 0;
    let virtuals = entries
        .iter()
        .filter(|i| i.is_virtual)
        .map(|i| (i.id.as_str(), i))
        .collect::<HashMap<_, _>>();
    for (&s, season) in &t.seasons {
        if !add.tracked.contains(&s) {
            continue;
        }
        for (&e, ep) in &season.episodes {
            p.net.stop.check()?;
            if day(ep.air_date.as_deref()).is_none() || have.contains_key(&(s, e)) {
                continue;
            }
            if !wanted
                && (!(if upcoming(ep.air_date.as_deref()) {
                    p.options.import_upcoming
                } else {
                    p.options.import_missing
                }) || ep
                    .air_date
                    .as_ref()
                    .zip(ep.title.as_ref())
                    .is_some_and(|pair| aired.contains(&pair)))
            {
                continue;
            }
            let id = format!("missing-{}", hash(&format!("{key}:{s}:{e}")));
            keep.insert(id.clone());
            if virtuals.contains_key(id.as_str()) {
                continue;
            }
            ensure!(
                store::raw_item(tx, &id)?.is_none(),
                "Cannot replace a library file with a missing episode."
            );
            let mut item = add.placeholder(&p.net.root, Some((s, e)));
            item.show_id = Some(key.clone());
            item.kind = first.kind.clone();
            item.series = first.series.clone();
            item.numbering_order = first.numbering_order.clone();
            item.id = id;
            item.path = p
                .net
                .root
                .join(".missing")
                .join(&item.id)
                .to_string_lossy()
                .into_owned();
            store::write(tx, item, None)?;
            added += 1;
        }
    }
    for (id, item) in virtuals {
        if item.metadata_locked || keep.contains(id) {
            continue;
        }
        // Retain a title-only card until dated episodes or a physical file arrive.
        if item.episode.is_none() && keep.is_empty() && have.is_empty() {
            continue;
        }
        if item.episode.is_some() && !id.starts_with("missing-") {
            continue;
        }
        if store::setting(tx, &format!("watched:{id}"))?.as_deref() == Some("true") {
            for target in coverage(item).filter_map(|n| have.get(&n)).flatten() {
                store::put(tx, &format!("watched:{target}"), "true")?;
            }
        }
        store::remove(tx, id, true)?;
    }
    Ok(added)
}

const DAY: i64 = 86_400_000;

fn retry_key(group: &Snapshot) -> String {
    format!("metadata-retry-gpui:{}", group.key)
}
fn fingerprint(p: &Providers, entries: &[MediaItem]) -> Result<String> {
    // Canonical JSON sorts dictionary keys. Do not store credentials or file names.
    let mut value = serde_json::to_value(entries)?;
    value.sort_all_objects();
    Ok(hash(&format!(
        "matcher-2|{}|{}|{}|{}|{value}",
        p.net.retry_scope(),
        p.options.refresh_days,
        p.options.import_missing,
        p.options.import_upcoming
    )))
}
fn deferred(db: &Connection, p: &Providers, group: &Snapshot) -> Result<bool> {
    let Some(raw) = store::setting(db, &retry_key(group))? else {
        return Ok(false);
    };
    let Ok((deadline, signature)) = serde_json::from_str::<(i64, String)>(&raw) else {
        return Ok(false);
    };
    Ok(deadline > now() && signature == fingerprint(p, &group.entries)?)
}
fn retry(
    tx: &Connection,
    p: &Providers,
    group: &Snapshot,
    entries: &[MediaItem],
    delay: i64,
) -> Result<()> {
    if delay > 0 {
        store::put(
            tx,
            &retry_key(group),
            &json!([now() + delay, fingerprint(p, entries)?]).to_string(),
        )?;
    } else {
        tx.execute("DELETE FROM settings WHERE key=?1", [retry_key(group)])?;
    }
    Ok(())
}

fn complete(i: &MediaItem) -> bool {
    !Snapshot::editable(i)
        || i.metadata_fetched_at > 0
            && (locked(i, "Poster") || usable(&i.poster) || usable(&i.series_poster))
            && (locked(i, "Overview") || i.overview.as_ref().is_some_and(|s| !s.trim().is_empty()))
            && (i.episode.is_none()
                || (locked(i, "EpisodeTitle") || i.episode_title.is_some())
                    && (locked(i, "EpisodePoster") || usable(&i.episode_poster)))
}

/// Apply local metadata before matching, even when no providers were chosen.
/// Read directories and download artwork outside SQLite write transactions.
fn sidecars(
    p: &Providers,
    db: &mut Connection,
    groups: &[Snapshot],
    automatic: bool,
) -> Result<(HashSet<String>, usize)> {
    let mut files = crate::library::Sidecars::default();
    let mut updated = HashSet::new();
    let mut images = HashMap::new();
    let mut failed = 0;
    for group in groups {
        let mut changes = Vec::new();
        for old in &group.entries {
            p.net.stop.check()?;
            let Some(mut item) = files.refresh_nfo(old) else {
                continue;
            };
            let mut poster = false;
            for (field, path, url) in [
                ("Poster", &mut item.poster, &item.local_poster_url),
                (
                    "SeasonPoster",
                    &mut item.season_poster,
                    &item.local_season_poster_url,
                ),
                (
                    "EpisodePoster",
                    &mut item.episode_poster,
                    &item.local_episode_poster_url,
                ),
            ] {
                let Some(url) = url.as_ref() else { continue };
                if usable(path)
                    || old
                        .locked_fields
                        .iter()
                        .any(|f| f.eq_ignore_ascii_case(field))
                {
                    continue;
                }
                // One series may share a single unavailable thumbnail.
                let image = images.entry(url.clone()).or_insert_with(|| {
                    p.net
                        .artwork(url, false)
                        .ok()
                        .map(|file| file.to_string_lossy().into_owned())
                });
                if image.is_some() {
                    path.clone_from(image);
                    poster |= field == "Poster";
                } else {
                    failed += 1;
                }
            }
            if poster {
                item.poster_source = Some("Local artwork".into());
                if item.series.is_some() {
                    item.series_poster.clone_from(&item.poster);
                }
            }
            if item != *old {
                changes.push((old, item));
            }
        }
        if !changes.is_empty()
            && group
                .write(db, &p.net.stop, automatic, |tx| {
                    for (old, item) in &changes {
                        store::write(tx, item.clone(), Some(old))?;
                    }
                    Ok(())
                })?
                .is_some()
        {
            updated.extend(changes.into_iter().map(|(_, item)| item.id));
        }
    }
    p.net.stop.check()?;
    Ok((updated, failed))
}

pub(in crate::lookup) fn refresh(
    providers: &Providers,
    library: &Library,
    request: usize,
    report: impl Fn(String),
) -> Result<String> {
    run(providers, library, request, None, report)
}
pub(in crate::lookup) fn refresh_numbering(
    providers: &Providers,
    library: &Library,
    ids: &[String],
    report: impl Fn(String),
) -> Result<String> {
    let ids = ids.iter().map(String::as_str).collect();
    run(providers, library, 1, Some(&ids), report)
}
fn run(
    providers: &Providers,
    library: &Library,
    request: usize,
    selected: Option<&HashSet<&str>>,
    report: impl Fn(String),
) -> Result<String> {
    let automatic = request == 4;
    let global = request != 3 && selected.is_none();
    if automatic && library.setting("artwork")?.as_deref() == Some("false") {
        return Ok(String::new());
    }
    let options = &providers.options;
    let order = options.order();
    let keyless = order.contains(&"tmdb") && !providers.net.has_tmdb();
    // A development build or locked keychain must not silently identify a
    // library through fallback providers at startup or after a folder change.
    if automatic && keyless {
        return Ok(String::new());
    }
    let locale = format!("{}|{}", options.language, options.country);
    let relocalize = matches!(request, 0 | 4)
        && !keyless
        && library
            .setting("metadata-fetched-locale")?
            .as_deref()
            .unwrap_or("en-US|US")
            != locale;
    let mut db = library.connect()?;
    let missing_state = format!(
        "2:{}:{}",
        if options.import_missing {
            "True"
        } else {
            "False"
        },
        if options.import_upcoming {
            "True"
        } else {
            "False"
        }
    );
    let recheck =
        global && library.setting("missing-episodes-checked")?.as_ref() != Some(&missing_state);
    if global && !order.is_empty() {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            Options::read(&tx)? == *options,
            "Metadata settings changed. Refresh stopped."
        );
        let mut stale = Vec::new();
        let mut stmt =
            tx.prepare("SELECT json FROM media WHERE json_extract(json,'$.isVirtual')=1")?;
        for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
            let item: MediaItem = serde_json::from_str(&row?)?;
            if !item.id.starts_with("missing-")
                || item.metadata_locked
                || store::setting(&tx, &format!("wanted:{}", item.show_key()))?.is_some()
            {
                continue;
            }
            if item.season == Some(0)
                || !(if upcoming(item.air_date.as_deref()) {
                    options.import_upcoming
                } else {
                    options.import_missing
                })
            {
                stale.push(item.id);
            }
        }
        drop(stmt);
        for id in &stale {
            store::remove(&tx, id, false)?;
        }
        if !stale.is_empty() {
            store::clean_hierarchy(&tx)?;
        }
        providers.net.stop.check()?;
        tx.commit()?;
    }
    let combine_parts = global && order.contains(&"tmdb") && providers.net.has_tmdb();
    let mut groups = Snapshot::all(library, options, None, combine_parts)?;
    let (local, mut art_errors) = if global {
        sidecars(providers, &mut db, &groups, automatic)?
    } else {
        (HashSet::new(), 0)
    };
    if order.is_empty() {
        return Ok(format!(
            "Metadata · {} local files updated · {art_errors} images unavailable · No providers enabled. Choose one in Settings › Metadata.",
            local.len()
        ));
    }
    if !local.is_empty() {
        groups = Snapshot::all(library, options, None, combine_parts)?;
    }
    let known = if order.contains(&"tmdb") && providers.net.has_tmdb() && request != 3 {
        matching::KnownShows::new(&groups)
    } else {
        matching::KnownShows::default()
    };
    if let Some(ids) = selected {
        groups.retain(|group| {
            group
                .entries
                .iter()
                .any(|item| ids.contains(item.id.as_str()))
        });
    }
    let mut updated = local.len();
    let mut unresolved = 0;
    let mut failed = 0;
    let mut warning = None;
    let mut missing = 0;
    let mut skipped = 0;
    let mut export_errors = 0usize;
    let mut issues = Vec::new();
    let report_names = selected.is_none()
        && crate::diagnostics::reports::available()
        && crate::diagnostics::reports::Policy::read(&library.root).names;
    let max_age = i64::from(options.refresh_days) * DAY;
    let total = groups.len();
    let stop = &providers.net.stop;
    for (index, group) in groups.into_iter().enumerate() {
        stop.check()?;
        let entries = &group.entries;
        let first = matching::primary(entries).unwrap_or(&entries[0]);
        let mut issue = |reason: &str| {
            let name = if report_names && reason == "unmatched" && !first.is_virtual {
                first
                    .path
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            } else {
                String::new()
            };
            issues.push((reason.to_owned(), name));
        };
        let needs_key = keyless
            && entries.iter().any(|i| {
                i.metadata_provider.as_deref() == Some("tmdb")
                    || i.provider_id("tmdb").is_some()
                    || matching::legacy(i).is_some_and(|(p, _, _)| p == "tmdb")
            });
        if needs_key {
            issue("no-tmdb-key");
        }
        let expired = max_age > 0
            && entries.iter().any(|i| {
                !i.metadata_locked
                    && i.metadata_fetched_at > 0
                    && now().saturating_sub(i.metadata_fetched_at) > max_age
            });
        let mode = match request {
            1 => Mode::Text,
            2 => Mode::Replace,
            3 => Mode::Retry,
            _ if relocalize || automatic && expired => Mode::Text,
            _ => Mode::Fill,
        };
        if mode == Mode::Retry
            && (entries
                .iter()
                .all(|i| i.metadata_id.is_none() && i.provider_ids.is_empty())
                || entries.iter().all(|i| {
                    i.metadata_locked
                        || (usable(&i.poster) || usable(&i.series_poster))
                            && (i.episode.is_none()
                                || usable(&i.episode_poster) && usable(&i.season_poster))
                }))
        {
            continue;
        }
        let tracked_show = group.wanted().is_some() && first.series.is_some();
        let recheck_show = recheck
            && !tracked_show
            && (options.import_missing || options.import_upcoming)
            && first.series.is_some();
        // The show has its own provider, ID and refresh interval. An arrived
        // file may retain a different provider even after linking by IMDb.
        let tracked = if global && tracked_show {
            group
                .wanted()
                .and_then(|raw| Wanted::read(&group.key, raw).ok())
        } else {
            None
        };
        let due = tracked
            .as_ref()
            .filter(|show| {
                request == 1
                    || relocalize
                    || now().saturating_sub(show.fetched_at) > max_age.max(DAY)
            })
            .and_then(|show| wanted_choice(providers, show).ok());
        let refresh_files = !needs_key
            && entries.iter().any(Snapshot::editable)
            && (mode != Mode::Fill || recheck_show || !entries.iter().all(complete))
            && tracked.as_ref().is_none_or(|show| {
                entries.iter().all(|i| {
                    i.metadata_provider
                        .as_ref()
                        .is_none_or(|source| source == &show.provider)
                })
            });
        if !refresh_files && due.is_none() {
            continue;
        }
        // A failed listing leaves the global missing-episode check pending.
        // Tracked shows ignore those import flags. Respect their own retry
        // deadline while the group and provider settings are unchanged.
        if automatic
            && (tracked_show || !relocalize && !recheck_show)
            && deferred(&db, providers, &group)?
        {
            continue;
        }
        report(format!(
            "Fetching metadata · {} of {total} · {}",
            index + 1,
            first.shown_title()
        ));
        let resolved = if refresh_files {
            matching::automatic(
                providers,
                entries,
                mode == Mode::Retry,
                &known.history(&group, first)?,
            )
        } else {
            Ok(None)
        };
        // Reuse an exact file match. Otherwise only reconcile the selected
        // seasons, without applying new metadata or renumbering real files.
        let (resolved, listing_only) = match (resolved, due) {
            (Ok(found), Some(choice))
                if found.as_ref().is_none_or(|t| {
                    !t.tv || t.provider != choice.provider || t.id != choice.id
                }) =>
            {
                (providers.details(&choice).map(Some), true)
            }
            (other, _) => (other, false),
        };
        let resolved = match resolved {
            Ok(None) if first.series.is_some() => {
                match shorts::prepare(providers, &db, &group, mode) {
                    Ok(Some(plan)) => {
                        let saved = group.write(&mut db, stop, automatic, |tx| {
                            let mut count = 0;
                            for (item, old) in plan.rows.iter().zip(entries) {
                                stop.check()?;
                                if item != old {
                                    store::write(tx, item.clone(), Some(old))?;
                                    count += usize::from(!local.contains(&item.id));
                                }
                            }
                            if plan.art_errors == 0 {
                                store::put(tx, &plan.key, &plan.fingerprint)?;
                            } else {
                                tx.execute("DELETE FROM settings WHERE key=?1", [&plan.key])?;
                            }
                            retry(
                                tx,
                                providers,
                                &group,
                                if plan.rows.is_empty() {
                                    entries
                                } else {
                                    &plan.rows
                                },
                                if plan.art_errors > 0 {
                                    DAY / 24
                                } else if plan.matched {
                                    0
                                } else {
                                    DAY
                                },
                            )?;
                            Ok(count)
                        })?;
                        if let Some(count) = saved {
                            updated += count;
                            art_errors += plan.art_errors;
                            if !plan.matched {
                                unresolved += 1;
                                issue("unmatched");
                            }
                            if plan.art_errors > 0 {
                                issue("artwork");
                            }
                        } else {
                            skipped += 1;
                        }
                        continue;
                    }
                    Ok(None) => Ok(None),
                    Err(e) => Err(e),
                }
            }
            result => result,
        };
        let mut details = match resolved {
            Ok(Some(t)) => t,
            result => {
                let delay = if let Err(e) = result {
                    failed += 1;
                    issue("provider-failure");
                    warning = Some(e.to_string());
                    DAY / 24
                } else {
                    unresolved += 1;
                    issue("unmatched");
                    DAY
                };
                if mode != Mode::Retry {
                    group.write(&mut db, stop, automatic, |tx| {
                        retry(tx, providers, &group, entries, delay)
                    })?;
                }
                continue;
            }
        };
        // Only a fully verified, single-season listing can turn the movie
        // snapshots into episodes. Keep the original rows for the transaction.
        let numbered = details.tv && group.numbered();
        let projected = numbered.then(|| {
            entries
                .iter()
                .enumerate()
                .map(|(index, old)| {
                    let mut file = old.clone();
                    file.series = Some(file.title.clone());
                    file.season = Some(1);
                    file.episode = Some(index as i32 + 1);
                    file.series_path = file
                        .path
                        .rsplit_once(['/', '\\'])
                        .map(|(dir, _)| dir.to_owned());
                    file.numbering_source = Some("filename".into());
                    file
                })
                .collect::<Vec<_>>()
        });
        let entries = projected.as_deref().unwrap_or(entries);
        let episode_error =
            details.tv && !numbered && listing(providers, &group, &mut details).is_err();
        if listing_only && !episode_error {
            let saved = group.write(&mut db, stop, automatic, |tx| {
                let added = reconcile(tx, providers, &group, &details, entries)?;
                retry(tx, providers, &group, entries, 0)?;
                Ok(added)
            })?;
            if let Some(added) = saved {
                missing += added;
            } else {
                skipped += 1;
            }
            continue;
        }
        let weighed = if !numbered && !episode_error && details.tv && mode != Mode::Retry {
            let marked =
                store::setting(&db, &format!("show-holds-copies:{}", group.key))?.is_some();
            match numbering::weigh(providers, &mut details, entries, marked) {
                Ok(result) => result,
                Err(e) => {
                    failed += 1;
                    warning = Some(e.to_string());
                    issue("episode-list");
                    continue;
                }
            }
        } else {
            None
        };
        let reordered = weighed
            .as_ref()
            .is_some_and(|(order, _)| order != &first.numbering_order);
        // Weighing alternate orders can replace the listing we just checked.
        if episode_error || reordered && check_wanted_listing(&group, &details).is_err() {
            failed += 1;
            issue("episode-list");
            if group.wanted().is_some() {
                group.write(&mut db, stop, automatic, |tx| {
                    retry(tx, providers, &group, entries, DAY / 24)
                })?;
                continue;
            }
            details.seasons.clear();
        }
        let mode = if reordered { Mode::Replace } else { mode };
        let art = load_art(providers, &details, entries, mode);
        let result = group.write(&mut db, stop, automatic, |tx| {
            let mut exports = Vec::new();
            let mut current = Vec::with_capacity(entries.len());
            let mut count = 0;
            for (item, original) in entries.iter().zip(&group.entries) {
                stop.check()?;
                let mut new = if item.available || item.is_virtual {
                    apply(item, &details, &art, mode, group.wanted().is_some())
                } else {
                    item.clone()
                };
                if reordered && !item.metadata_locked && (item.available || item.is_virtual) {
                    let (order, _) = weighed.as_ref().unwrap();
                    new.numbering_order.clone_from(order);
                    provenance(item, &mut new, details.provider);
                }
                if episode_error || art.failed > 0 {
                    new.metadata_fetched_at = item.metadata_fetched_at;
                }
                if numbered {
                    new.tmdb_fields.clone_from(&original.tmdb_fields);
                    provenance(original, &mut new, details.provider);
                }
                if new != *original {
                    store::write(tx, new.clone(), Some(original))?;
                    if options.save_nfo && mode != Mode::Retry && !new.is_virtual && new.available {
                        exports.push(new.clone());
                    }
                    count += usize::from(!local.contains(&item.id));
                }
                current.push(new);
            }
            if let Some((_, signature)) = &weighed {
                store::put(
                    tx,
                    &format!("episode-order-weighed:{}", group.key),
                    signature,
                )?;
            }
            let mut added = 0;
            if mode != Mode::Retry {
                if !episode_error {
                    added = reconcile(tx, providers, &group, &details, &current)?;
                }
                let delay = if episode_error || art.failed > 0 {
                    DAY / 24
                } else if current.iter().all(complete) {
                    0
                } else if max_age > 0 {
                    max_age
                } else {
                    7 * DAY
                };
                retry(tx, providers, &group, &current, delay)?;
            }
            Ok((count, added, exports))
        })?;
        if let Some((count, added, exports)) = result {
            // File writes must follow a successful commit, never a stale snapshot.
            for media in exports {
                stop.check()?;
                if media.export_nfo().is_err() {
                    export_errors += 1;
                }
            }
            if art.failed > 0 {
                issue("artwork");
            }
            updated += count;
            missing += added;
            art_errors += art.failed;
        } else {
            skipped += 1;
        }
    }
    stop.check()?;
    if global {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            Options::read(&tx)? == *options,
            "Metadata settings changed. Refresh stopped."
        );
        if !keyless && skipped == 0 && failed == 0 && (relocalize || matches!(request, 1 | 2)) {
            store::put(&tx, "metadata-fetched-locale", &locale)?;
        }
        if skipped == 0 && failed == 0 && !keyless {
            store::put(&tx, "missing-episodes-checked", &missing_state)?;
        }
        let grouped = crate::library::group_shows(&tx, options.combine_show_folders, false)?;
        if updated > 0 || missing > 0 || grouped > 0 {
            store::clean_hierarchy(&tx)?;
        }
        stop.check()?;
        tx.commit()?;
        if updated > 0 || missing > 0 {
            library.reconcile_wanted()?;
        }
    }
    if selected.is_none() {
        crate::diagnostics::metadata_run(library, total, &issues);
    }
    let plural = |count| if count == 1 { "" } else { "s" };
    let mut status = format!(
        "Metadata · {updated} file{} updated · {unresolved} unmatched",
        plural(updated)
    );
    if skipped > 0 {
        status += &format!(" · {skipped} changed title{} skipped", plural(skipped));
    }
    if missing > 0 {
        status += &format!(" · {missing} missing episode{} added", plural(missing));
    }
    if art_errors > 0 {
        status += &format!(" · {art_errors} image{} unavailable", plural(art_errors));
    }
    if export_errors > 0 {
        status += &format!(
            " · {export_errors} NFO export{} failed",
            plural(export_errors)
        );
    }
    if failed > 0 {
        status += &format!(" · {failed} provider failure{}", plural(failed));
    }
    if let Some(w) = warning {
        status += &format!(" · {w}");
    }
    if keyless {
        status.push_str(" · TMDB unavailable without a key. Existing TMDB matches were preserved.");
    }
    Ok(status)
}
