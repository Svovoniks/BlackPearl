//! Send real request builders to a scripted responder. Nothing leaves the process.
use super::*;
use crate::{library::Library, lookup::http::Resource};
use tokio_tungstenite::tungstenite::http;

const SEARCH: &str = "https://api.themoviedb.org/3/search/tv?query=A%26B&language=en-US";
const ART: &str = "https://image.tmdb.org/t/p/w500/fixture.png";
const MARK: &str = "X-BlackPearl-Relay";

fn fixture() -> Result<(tempfile::TempDir, Library, Network)> {
    let dir = tempfile::tempdir()?;
    let db = Library::open(dir.path())?;
    let mut net = Network::new(
        &db,
        Default::default(),
        "fixture".into(),
        false,
        String::new(),
    )?;
    net.key = Some(Key::Bundled("fixture".into()));
    Ok((dir, db, net))
}

fn reply(status: u16, relay: bool) -> Response {
    let mut response = http::Response::builder().status(status);
    if relay {
        response = response.header(MARK, "tmdb");
    }
    response.body("body").unwrap().into()
}

#[test]
fn refused_api_request_keeps_query_and_auth_then_images_share_the_hour() -> Result<()> {
    let (_dir, db, mut net) = fixture()?;
    let state = db.tmdb_relay.subscribe();
    assert!(db.tmdb_relay.hint().is_none());
    let key = "a".repeat(32);
    net.key = Some(Key::Bundled(key.clone()));
    let before = Instant::now();
    let mut calls = Vec::new();
    let data = net.fetch_with(Url::parse(SEARCH)?, Resource::Metadata, |builder| {
        let request = builder.build().unwrap();
        calls.push(request.url().to_string());
        assert!(!request.headers().contains_key("Authorization"));
        if calls.len() == 1 {
            Err(Failure::Connection)
        } else {
            Ok(reply(200, true))
        }
    })?;
    assert_eq!(
        calls,
        [
            format!("{SEARCH}&api_key={key}"),
            format!(
                "{}/tmdb/3/search/tv?query=A%26B&language=en-US&api_key={key}",
                settings::DEFAULT_SERVER
            )
        ]
    );
    assert_eq!(data, b"body");
    assert_eq!(*state.borrow(), Status::Relayed);
    let until = net.relay.route.lock().unwrap().prefer_until.unwrap();
    assert!((before + STICK..=Instant::now() + STICK).contains(&until));

    // A preview in a new client sees the same route but never sends credentials.
    let preview = Network::new(
        &db,
        Default::default(),
        "personal".into(),
        false,
        String::new(),
    )?;
    let mut attempts = 0;
    preview.fetch_with(Url::parse(ART)?, Resource::Artwork, |builder| {
        let request = builder.build().unwrap();
        assert_eq!(
            request.url().as_str(),
            format!("{}/tmdb/t/p/w500/fixture.png", settings::DEFAULT_SERVER)
        );
        assert!(!request.headers().contains_key("Authorization"));
        attempts += 1;
        if attempts == 1 {
            let mut answer = reply(429, true);
            answer
                .headers_mut()
                .insert("Retry-After", "0".parse().unwrap());
            return Ok(answer);
        }
        Ok(reply(200, true))
    })?;
    assert_eq!(attempts, 2);
    assert_eq!(net.relay.route.lock().unwrap().prefer_until, Some(until));
    net.relay.route.lock().unwrap().prefer_until = Some(Instant::now());
    preview.fetch_with(Url::parse(ART)?, Resource::Artwork, |builder| {
        assert_eq!(builder.build().unwrap().url().as_str(), ART);
        Ok(reply(200, false))
    })?;
    assert_eq!(*state.borrow(), Status::Direct);
    Ok(())
}

#[test]
fn direct_answers_and_other_providers_never_trigger_a_relay() -> Result<()> {
    let (_dir, _db, net) = fixture()?;
    let mut calls = 0;
    let err = net
        .fetch_with(Url::parse(SEARCH)?, Resource::Metadata, |builder| {
            let request = builder.build().unwrap();
            assert_eq!(request.url().as_str(), SEARCH);
            assert_eq!(request.headers()["Authorization"], "Bearer fixture");
            calls += 1;
            Ok(reply(401, false))
        })
        .unwrap_err();
    assert!(err.to_string().contains("401"));
    assert_eq!(calls, 1);
    for (url, kind) in [
        ("https://api.tvmaze.com/shows/2", Resource::Episodes),
        ("https://ru.wikipedia.org/w/api.php", Resource::Metadata),
        ("https://static.tvmaze.com/a.png", Resource::Artwork),
    ] {
        let err = net
            .fetch_with(Url::parse(url)?, kind, |builder| {
                let request = builder.build().unwrap();
                assert_eq!(request.url().as_str(), url);
                assert!(!request.headers().contains_key("Authorization"));
                Err(Failure::Connection)
            })
            .unwrap_err();
        assert_eq!(err.to_string(), "Could not reach the provider.");
    }
    net.fetch_with(Url::parse(ART)?, Resource::Artwork, |builder| {
        assert_eq!(builder.build().unwrap().url().as_str(), ART);
        Err(Failure::Other)
    })
    .unwrap_err();
    assert!(net.relay.hint().is_none());
    Ok(())
}

#[test]
fn relay_failure_preserves_direct_error_and_rests_before_trying_again() -> Result<()> {
    let (_dir, db, net) = fixture()?;
    let state = db.tmdb_relay.subscribe();
    let mut calls = 0;
    let before = Instant::now();
    let error = net
        .fetch_with(Url::parse(SEARCH)?, Resource::Episodes, |builder| {
            let request = builder.build().unwrap();
            assert_eq!(request.headers()["Authorization"], "Bearer fixture");
            calls += 1;
            if calls == 1 {
                Err(Failure::Timeout)
            } else {
                Ok(reply(404, false))
            }
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "The provider took too long to answer.");
    assert_eq!(calls, 2);
    assert_eq!(*state.borrow(), Status::Unreachable);
    let rest = net.relay.route.lock().unwrap().rest_until.unwrap();
    assert!((before + REST..=Instant::now() + REST).contains(&rest));
    net.fetch_with(Url::parse(ART)?, Resource::Artwork, |builder| {
        assert_eq!(builder.build().unwrap().url().as_str(), ART);
        Err(Failure::Connection)
    })
    .unwrap_err();
    net.relay.route.lock().unwrap().rest_until = Some(Instant::now());
    let missing = net.fetch_with(Url::parse(SEARCH)?, Resource::Episodes, |builder| {
        if builder.build().unwrap().url().as_str() == SEARCH {
            Err(Failure::Timeout)
        } else {
            Ok(reply(404, true))
        }
    })?;
    assert_eq!(missing, b"null");
    assert_eq!(*state.borrow(), Status::Relayed);

    // A previously useful relay now says even it can't reach TMDB.
    let mut paths = Vec::new();
    net.fetch_with(Url::parse(ART)?, Resource::Artwork, |builder| {
        paths.push(builder.build().unwrap().url().path().to_string());
        if paths.len() == 1 {
            let mut answer = reply(502, false);
            answer
                .headers_mut()
                .insert(MARK, "unreachable".parse().unwrap());
            Ok(answer)
        } else {
            Ok(reply(200, false))
        }
    })?;
    assert_eq!(
        paths,
        ["/tmdb/t/p/w500/fixture.png", "/t/p/w500/fixture.png"]
    );
    assert_eq!(*state.borrow(), Status::Direct);
    assert!(net.relay.route.lock().unwrap().rest_until.is_some());
    Ok(())
}

#[test]
fn only_builtin_https_relay_accepts_the_app_key_and_personal_keys_are_direct() -> Result<()> {
    let (_dir, db, net) = fixture()?;
    db.set_setting("server", "https://rooms.example/base/")?;
    net.fetch_with(Url::parse(ART)?, Resource::Artwork, |builder| {
        let request = builder.build().unwrap();
        assert!(!request.headers().contains_key("Authorization"));
        if request.url().as_str() == ART {
            Err(Failure::Connection)
        } else {
            assert_eq!(
                request.url().as_str(),
                "https://rooms.example/base/tmdb/t/p/w500/fixture.png"
            );
            Ok(reply(200, true))
        }
    })?;
    assert_eq!(*net.relay.status.borrow(), Status::Relayed);
    // This custom relay is preferred for artwork, but the API must stay direct.
    net.fetch_with(Url::parse(SEARCH)?, Resource::Metadata, |builder| {
        assert_eq!(builder.build().unwrap().url().as_str(), SEARCH);
        Err(Failure::Connection)
    })
    .unwrap_err();

    db.set_setting("server", settings::DEFAULT_SERVER)?;
    assert!(net.relay.hint().is_none());
    for key in ["personal-token".to_string(), "b".repeat(32)] {
        let personal = Network::new(&db, Default::default(), key.clone(), false, String::new())?;
        personal.relay.route.lock().unwrap().prefer_until = Some(Instant::now() + STICK);
        let mut count = 0;
        let error = personal
            .fetch_with(Url::parse(SEARCH)?, Resource::Episodes, |builder| {
                let request = builder.build().unwrap();
                count += 1;
                assert_eq!(request.url().host_str(), Some("api.themoviedb.org"));
                Err(Failure::Connection)
            })
            .unwrap_err();
        assert_eq!(count, 1);
        assert!(!format!("{error:#}").contains(&key));
        assert_eq!(*net.relay.status.borrow(), Status::DirectOnly);
    }
    Ok(())
}

#[test]
fn cancellation_and_live_settings_changes_stop_pending_fallbacks() -> Result<()> {
    let (dir, db, net) = fixture()?;
    let mut calls = 0;
    net.fetch_with(Url::parse(ART)?, Resource::Artwork, |_| {
        calls += 1;
        db.set_setting("tmdb-relay", "false").unwrap();
        Err(Failure::Timeout)
    })
    .unwrap_err();
    assert_eq!(calls, 1);
    assert!(net.relay.hint().is_none());
    let reopened = Library::open(dir.path())?;
    assert!(reopened.tmdb_relay.route.lock().unwrap().server.is_none());
    net.fetch_with(Url::parse(ART)?, Resource::Artwork, |_| {
        calls += 1;
        Err(Failure::Timeout)
    })
    .unwrap_err();
    assert_eq!(calls, 2);
    assert_eq!(*net.relay.status.borrow(), Status::DirectOnly);
    db.set_setting("tmdb-relay", "true")?;
    assert!(net.relay.hint().is_none());
    let cancelled = net
        .fetch_with(Url::parse(ART)?, Resource::Artwork, |_| {
            net.stop.cancel();
            calls += 1;
            Err(Failure::Connection)
        })
        .unwrap_err();
    assert_eq!(cancelled.to_string(), "Cancelled");
    assert_eq!(calls, 3);
    assert!(net.relay.hint().is_none());
    Ok(())
}

#[test]
fn relay_rejects_redirects_bad_headers_and_out_of_scope_destinations() -> Result<()> {
    for address in [
        "http://localhost:8080",
        "https://example.org?key=abc",
        "https://example.org/#room",
        "https://user@example.org",
        "invalid",
    ] {
        assert!(settings::relay_server(address).is_none());
    }
    for image in [
        "https://image.tmdb.org/t/p/a?x=1",
        "https://image.tmdb.org/t/p/...",
        "https://image.tmdb.org/t/p/a%2Fb",
        "https://image.tmdb.org:8443/t/p/a",
        "https://image.tmdb.org/3/list",
        "https://image.tmdb.org.example/t/p/a",
    ] {
        assert!(target(settings::DEFAULT_SERVER, &Url::parse(image)?, None).is_none());
    }
    let mut answer = reply(200, true);
    answer.headers_mut().append(MARK, "unreachable".parse()?);
    assert!(!marked(&answer));

    let (_dir, _db, net) = fixture()?;
    let mut calls = 0;
    net.fetch_with(Url::parse(SEARCH)?, Resource::Metadata, |_| {
        calls += 1;
        if calls == 1 {
            return Err(Failure::Connection);
        }
        let mut answer = reply(302, true);
        answer
            .headers_mut()
            .insert("Location", "/3/other".parse().unwrap());
        Ok(answer)
    })
    .unwrap_err();
    assert_eq!(calls, 2);

    for (url, kind) in [(SEARCH, Resource::Metadata), (ART, Resource::Artwork)] {
        let mut count = 0;
        net.fetch_with(Url::parse(url)?, kind, |_| {
            count += 1;
            let mut answer = reply(302, false);
            answer
                .headers_mut()
                .insert("Location", "https://static.tvmaze.com/a".parse().unwrap());
            Ok(answer)
        })
        .unwrap_err();
        assert_eq!(count, 1);
    }
    Ok(())
}
