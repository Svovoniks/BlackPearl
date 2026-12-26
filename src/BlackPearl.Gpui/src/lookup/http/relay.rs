//! One route per open profile, shared by lookups, previews, phone and episode checks.
//! Keep credentials out of route state and never pass a reqwest error (which can
//! contain the full URL) through to diagnostics or the user.
use super::{Network, https};
use crate::settings;
use anyhow::Result;
use reqwest::blocking::{RequestBuilder, Response};
use std::{
    io::ErrorKind,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::sync::watch;
use url::Url;

const STICK: Duration = Duration::from_secs(60 * 60);
const REST: Duration = Duration::from_secs(5 * 60);

pub(super) enum Key {
    Bundled(String),
    Personal(String),
}

impl Key {
    pub(super) fn value(&self) -> &str {
        match self {
            Self::Bundled(s) | Self::Personal(s) => s,
        }
    }

    fn authorize(&self, request: RequestBuilder) -> RequestBuilder {
        let key = self.value();
        if key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()) {
            request.query(&[("api_key", key)])
        } else {
            request.bearer_auth(key)
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Failure {
    Timeout,
    Connection,
    Other,
}

impl From<reqwest::Error> for Failure {
    fn from(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else if error.is_connect() || connection_lost(&error) {
            Self::Connection
        } else {
            Self::Other
        }
    }
}

// A connection can be reset after the TLS handshake, before response
// headers arrive. reqwest's is_connect() only covers connection setup.
fn connection_lost(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut cause = error.source();
    while let Some(e) = cause {
        if let Some(io) = e.downcast_ref::<std::io::Error>()
            && matches!(
                io.kind(),
                ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe
            )
        {
            return true;
        }
        cause = e.source();
    }
    false
}

impl Failure {
    fn message(self) -> anyhow::Error {
        match self {
            Self::Timeout => anyhow::anyhow!("The provider took too long to answer."),
            _ => anyhow::anyhow!("Could not reach the provider."),
        }
    }
}

#[derive(Default)]
struct Route {
    server: Option<String>,
    generation: u64,
    prefer_until: Option<Instant>,
    rest_until: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Status {
    Direct,
    Relayed,
    Unreachable,
    DirectOnly,
}

pub(crate) struct Relay {
    route: Mutex<Route>,
    status: watch::Sender<Status>,
}

impl std::fmt::Debug for Relay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.status.borrow().fmt(f)
    }
}

impl Default for Relay {
    fn default() -> Self {
        Self {
            route: Default::default(),
            status: watch::Sender::new(Status::Direct),
        }
    }
}

impl Relay {
    pub fn configure(&self, address: &str, allowed: bool) {
        let server = allowed.then(|| settings::relay_server(address)).flatten();
        let mut route = self.route.lock().unwrap();
        if route.server != server {
            *route = Route {
                server,
                generation: route.generation + 1,
                ..Default::default()
            };
            self.set(Status::Direct);
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<Status> {
        self.status.subscribe()
    }

    pub fn hint(&self) -> Option<&'static str> {
        match *self.status.borrow() {
            Status::Direct => None,
            Status::Relayed => Some("BlackPearl reached TMDB through the room server."),
            Status::Unreachable => {
                Some("TMDB is unavailable directly and through the room server.")
            }
            Status::DirectOnly => Some("This network couldn't reach TMDB directly."),
        }
    }

    fn set(&self, status: Status) {
        self.status.send_if_modified(|old| {
            let changed = *old != status;
            *old = status;
            changed
        });
    }
}

// The server accepts a deliberately narrow subset of GETs. An image is
// credential-free. Only the built-in service may receive the bundled key.
fn target(server: &str, url: &Url, key: Option<&Key>) -> Option<Url> {
    if !https(url) || url.fragment().is_some() {
        return None;
    }
    let path = url.path();
    match (url.host_str()?, key) {
        ("api.themoviedb.org", Some(Key::Bundled(_)))
            if server == settings::DEFAULT_SERVER && path.starts_with("/3/") => {}
        ("image.tmdb.org", None) if path.starts_with("/t/p/") && url.query().is_none() => {}
        _ => return None,
    }
    if !path[1..].split('/').all(|part| {
        !part.trim_matches('.').is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    }) {
        return None;
    }
    Url::parse(&format!(
        "{server}/tmdb{}",
        &url[url::Position::BeforePath..]
    ))
    .ok()
}

fn marked(response: &Response) -> bool {
    !response.status().is_redirection()
        && response
            .headers()
            .get_all("X-BlackPearl-Relay")
            .iter()
            .map(|h| h.as_bytes())
            .eq([b"tmdb".as_slice()])
}

impl Network {
    pub(super) fn send(
        &self,
        url: &Url,
        key: Option<&Key>,
        mut execute: impl FnMut(RequestBuilder) -> Result<Response, Failure>,
    ) -> Result<Response> {
        let mut request = |to: Url| {
            let req = self.http.get(to);
            let req = if let Some(k) = key {
                k.authorize(req)
            } else {
                req
            };
            execute(req)
        };
        let stop = &self.stop;
        stop.check()?;
        if !matches!(
            url.host_str(),
            Some("api.themoviedb.org" | "image.tmdb.org")
        ) {
            let response = request(url.clone());
            stop.check()?;
            return response.map_err(Failure::message);
        }

        let relay = &self.relay;
        let (generation, destination, prefer) = {
            let route = relay.route.lock().unwrap();
            let destination = route
                .server
                .as_deref()
                .and_then(|server| target(server, url, key));
            (
                route.generation,
                destination,
                route.prefer_until.is_some_and(|t| t > Instant::now()),
            )
        };
        // No mutex is held during I/O. A change of server or switch invalidates
        // both pending fallbacks and state updates from earlier requests.
        let mut direct_error = None;
        for through_server in [prefer, !prefer] {
            stop.check()?;
            if through_server {
                let Some(to) = destination.as_ref() else {
                    continue;
                };
                {
                    let route = relay.route.lock().unwrap();
                    if route.generation != generation
                        || route.rest_until.is_some_and(|t| t > Instant::now())
                    {
                        continue;
                    }
                }
                let response = request(to.clone());
                stop.check()?;
                let mut route = relay.route.lock().unwrap();
                if route.generation != generation {
                    continue;
                }
                if let Ok(answer) = response
                    && marked(&answer)
                {
                    if !prefer {
                        route.prefer_until = Some(Instant::now() + STICK);
                    }
                    route.rest_until = None;
                    relay.set(Status::Relayed);
                    return Ok(answer);
                }
                route.prefer_until = None;
                route.rest_until = Some(Instant::now() + REST);
            } else {
                let response = request(url.clone());
                stop.check()?;
                match response {
                    Ok(answer) => {
                        let route = relay.route.lock().unwrap();
                        if route.generation == generation {
                            relay.set(Status::Direct);
                        }
                        return Ok(answer);
                    }
                    Err(Failure::Other) => return Err(Failure::Other.message()),
                    Err(failure) => direct_error = Some(failure),
                }
            }
        }
        let route = relay.route.lock().unwrap();
        if route.generation == generation {
            relay.set(if destination.is_some() {
                Status::Unreachable
            } else {
                Status::DirectOnly
            });
        }
        Err(direct_error.unwrap_or(Failure::Connection).message())
    }
}

#[cfg(test)]
mod tests;
