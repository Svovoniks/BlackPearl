//! One lookup per paired TV connection. Network requests run separately from
//! watch/progress so a slow provider cannot stall playback or a channel change.
use super::*;
use crate::lookup::{http::Stop, subs};
use std::path::Path;

#[derive(Default)]
pub(super) struct Worker {
    pending: Option<watch::Sender<Option<(Value, Stop)>>>,
    stop: Stop,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Worker {
    pub fn submit(&mut self, host: &Arc<Host>, tv: &str, session: &str, msg: Value) {
        self.stop.cancel();
        if msg["type"] == "tv-subtitle-cancel" {
            return;
        }
        self.stop = Stop::default();
        let pending = self.pending.get_or_insert_with(|| {
            let (tx, mut rx) = watch::channel::<Option<(Value, Stop)>>(None);
            let host = host.clone();
            let tv = tv.to_owned();
            let session = session.to_owned();
            tokio::spawn(async move {
                let mut lookup = Lookup::default();
                while rx.changed().await.is_ok() {
                    let Some((msg, stop)) = rx.borrow_and_update().clone() else {
                        continue;
                    };
                    let host = host.clone();
                    let tv = tv.clone();
                    let session = session.clone();
                    let Ok(next) = tokio::task::spawn_blocking(move || {
                        if !stop.stopped() {
                            let mut reply = lookup
                                .request(&host, &tv, &session, &msg, &stop)
                                .unwrap_or_else(|e| {
                                    protocol::error("subtitles", &safe_message(&e))
                                });
                            reply["request"] = json!(msg["request"].as_i64().unwrap_or_default());
                            if !stop.stopped() {
                                host.tv.send(&tv, &session, reply);
                            }
                        }
                        lookup
                    })
                    .await
                    else {
                        break;
                    };
                    lookup = next;
                }
            });
            tx
        });
        pending.send_replace(Some((msg, self.stop.clone())));
    }
}

// Don't forward filesystem, database or HTTP errors (which may contain paths or links).
fn safe_message(error: &anyhow::Error) -> String {
    // anyhow also matches String contexts wrapped around lower-level errors.
    if error.source().is_none() && (error.is::<String>() || error.is::<&str>()) {
        error.to_string().chars().take(240).collect()
    } else {
        "The PC couldn't get these subtitles. Try again.".to_owned()
    }
}

#[derive(Default)]
struct Lookup {
    provider: subs::Session,
    found: Option<Found>,
}

struct Found {
    id: String,
    token: String,
    search: subs::Search,
    rows: Vec<subs::Row>,
}

impl Found {
    fn response(&mut self, languages: &[String]) -> Value {
        // Keep even escaped provider text below the control channel limit.
        let mut choices = Vec::new();
        let mut remaining = 48000usize;
        for row in self.rows.iter().take(50) {
            let entry = json!({"language":row.variant,
                "release":row.release.chars().take(180).collect::<String>(),
                "detail":row.detail.chars().take(180).collect::<String>()});
            let Some(left) = remaining.checked_sub(entry.to_string().len()) else {
                break;
            };
            remaining = left;
            choices.push(entry);
        }
        self.rows.truncate(choices.len());
        json!({"type":"tv-subtitle-results","search":self.token,"results":choices,
            "query":self.search.default_query.chars().take(160).collect::<String>(), "languages":languages})
    }

    fn selected(&self, msg: &Value, path: &Path) -> Option<&subs::Row> {
        if msg["id"] != self.id || msg["search"] != self.token || path != self.search.path {
            return None;
        }
        self.rows.get(usize::try_from(msg["index"].as_u64()?).ok()?)
    }
}

impl Lookup {
    fn request(
        &mut self,
        host: &Host,
        tv: &str,
        session: &str,
        msg: &Value,
        stop: &Stop,
    ) -> Result<Value> {
        let authorized =
            || !host.stopped.load(Ordering::Acquire) && host.tv.allowed(tv, session, msg);
        ensure!(
            authorized(),
            "Allow subtitle downloads for this TV on the PC."
        );
        let item = store::item_with_hierarchy(
            &host.db.connect()?,
            msg["id"].as_str().unwrap_or_default(),
        )?
        .filter(|m| {
            msg["id"] == m.id && m.available && !m.is_virtual && !m.is_music() && m.kind != "Camera"
        })
        .ok_or_else(|| anyhow::anyhow!("This video is no longer available on the PC."))?;
        let account = || -> Result<_> {
            stop.check()?;
            let (tx, rx) = ui::sync_channel(1);
            host.event(PhoneEvent::SubtitleAccount(tx));
            let account = rx
                .recv_timeout(Duration::from_secs(10))
                .ok()
                .flatten()
                .ok_or_else(|| anyhow::anyhow!("Check the OpenSubtitles account on the PC."))?;
            stop.check()?;
            ensure!(authorized(), "This TV no longer has permission.");
            Ok(account)
        };
        if msg["type"] == "tv-subtitle-search" {
            self.found = None;
            let search = subs::Search::new(item.path.clone().into(), Some(&item));
            let query = msg["query"].as_str().unwrap_or("").trim();
            ensure!(
                query.chars().count() <= 160,
                "Shorten the search and try again."
            );
            let codes = match msg["language"].as_str() {
                None | Some("") => subs::preferred_languages(&host.db)?,
                Some(code) if subs::languages().any(|(c, _)| c == code) => vec![code.to_owned()],
                _ => anyhow::bail!("Choose a different language."),
            };
            let rows = subs::search(
                &self.provider,
                account()?,
                &search,
                query,
                &codes,
                stop.clone(),
            )?;
            let mut found = Found {
                id: item.id,
                token: uuid::Uuid::new_v4().to_string(),
                search,
                rows,
            };
            let reply = found.response(&codes);
            self.found = Some(found);
            return Ok(reply);
        }
        // A result is good for a single download, for this file on this TV.
        let found = self.found.as_ref();
        let row = found
            .and_then(|f| f.selected(msg, Path::new(&item.path)))
            .ok_or_else(|| anyhow::anyhow!("Search again for this video."))?
            .clone();
        let search = self.found.take().unwrap().search;
        let (file, message) = subs::download(
            &self.provider,
            account()?,
            &row,
            &search,
            &host.db,
            stop.clone(),
            authorized,
        )?;
        host.event(PhoneEvent::Reload);
        let key = convert::subtitle_key(&file);
        Ok(
            json!({"type":"tv-subtitle-saved","subtitleKey":key,"message":message.chars().take(360).collect::<String>()}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitle_lookup_reads_only_the_requested_video_and_its_hierarchy() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let library = Library::open(profile.path())?;
        let db = library.connect()?;
        db.execute_batch(
            r#"INSERT INTO shows VALUES('show', '{"title":"Updated show","providerIds":{"tmdb":"123"}}');
               INSERT INTO seasons VALUES('season','show','{"title":"Premiere"}');
               INSERT INTO media VALUES('ep','ep.mkv','{"id":"ep","path":"ep.mkv","series":"Old title","showId":"show","seasonId":"season","season":1,"episode":2}');
               INSERT INTO media VALUES('film','film.mkv','{"id":"film","title":"Film","year":2024}');
               INSERT INTO media VALUES('unrelated','other.mkv','{"title":42}');"#,
        )?;
        let ep = store::item_with_hierarchy(&db, "ep")?.unwrap();
        assert_eq!(ep.series.as_deref(), Some("Updated show"));
        assert_eq!(ep.season_title.as_deref(), Some("Premiere"));
        assert_eq!(ep.provider_id("tmdb").as_deref(), Some("123"));
        let film = store::item_with_hierarchy(&db, "film")?.unwrap();
        assert_eq!(film.year, Some(2024));
        assert!(store::item_with_hierarchy(&db, "missing")?.is_none());
        Ok(())
    }

    #[test]
    fn tv_errors_hide_database_paths_and_keep_actionable_messages() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let library = Library::open(profile.path())?;
        profile.close()?;
        let error = library.setting("subtitleLanguages").unwrap_err();
        assert!(error.to_string().contains("library.db"));
        let generic = "The PC couldn't get these subtitles. Try again.";
        assert_eq!(safe_message(&error), generic);
        assert_eq!(safe_message(&error.context("Private profile")), generic);
        let message = "Choose a different language.";
        assert_eq!(safe_message(&anyhow::anyhow!(message)), message);
        Ok(())
    }

    #[test]
    fn subtitle_choices_stay_bounded_and_belong_to_one_search_and_file() {
        let path = Path::new("/private/Film.mkv");
        let mut row = subs::sample_row();
        row.release = "\u{001f}".repeat(5000);
        let mut found = Found {
            token: "current".into(),
            id: "film".into(),
            search: subs::Search::new(path.into(), None),
            rows: vec![row; 70],
        };
        let response = found.response(&["pt".into()]);
        let wire = response.to_string();
        assert!(wire.len() < 60000 && !wire.contains("/private") && !wire.contains("12001"));
        assert_eq!(response["results"][0]["language"], "pt-BR");
        assert_eq!(
            response["results"].as_array().unwrap().len(),
            found.rows.len()
        );
        let mut msg = json!({"search":"current","id":"film","index":0});
        assert!(found.selected(&msg, path).is_some());
        assert!(found.selected(&msg, Path::new("other.mkv")).is_none());
        for (field, invalid) in [
            ("search", json!("old")),
            ("id", json!("other")),
            ("index", json!(-1)),
            ("index", json!(found.rows.len())),
        ] {
            let prior = msg[field].take();
            msg[field] = invalid;
            assert!(found.selected(&msg, path).is_none());
            msg[field] = prior;
        }
    }
}
