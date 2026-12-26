//! webrtc-ice 0.14 gathers TURN allocations over UDP only. Give each peer
//! connection its own loopback socket for the stream relay selected by the
//! room service. The TURN client still owns authentication and allocation.
use percent_encoding::percent_decode_str;
use std::{
    collections::VecDeque,
    io,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    task::JoinHandle,
    time::timeout_at,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, crypto::ring, pki_types::ServerName},
};
use webrtc::{
    ice::url::{ProtoType, SchemeType, Url},
    ice_transport::ice_server::RTCIceServer,
};

pub(crate) struct Bridge(JoinHandle<()>);

impl Drop for Bridge {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn parse(value: &str) -> Option<(Url, RTCIceServer)> {
    let (scheme, rest) = value.split_once(':')?;
    let scheme = scheme.to_ascii_lowercase();
    let rest = rest.trim_start_matches('/');
    let mut ice = RTCIceServer::default();
    let address = match scheme.as_str() {
        "stun" | "stuns" if !rest.contains('@') => rest,
        "turn" | "turns" => {
            let (credentials, host) = rest.rsplit_once('@')?;
            let (user, secret) = credentials.split_once(':')?;
            if user.is_empty() || secret.is_empty() {
                return None;
            }
            ice.username = percent_decode_str(user).decode_utf8().ok()?.into_owned();
            ice.credential = percent_decode_str(secret).decode_utf8().ok()?.into_owned();
            host
        }
        _ => return None,
    };
    let endpoint = format!("{scheme}:{address}");
    let url = Url::parse_url(&endpoint).ok()?;
    if url.port == 0 {
        return None;
    }
    ice.urls.push(endpoint);
    Some((url, ice))
}

pub(crate) async fn servers<'a>(
    urls: impl Iterator<Item = &'a str>,
) -> (Vec<RTCIceServer>, Option<Bridge>) {
    let mode = std::env::var("BLACKPEARL_TURN_TLS").unwrap_or_default();
    route(urls, &mode.trim().to_ascii_lowercase(), &TLS).await
}

static TLS: LazyLock<TlsConnector> = LazyLock::new(|| {
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    tls(roots)
});

// Use the same ring provider as reqwest and tokio-tungstenite, including
// on the MinGW cross-build. It supports TLS 1.2 and 1.3 without hybrid KX.
#[allow(deprecated, reason = "ring is the configured rustls provider")]
fn provider() -> Arc<tokio_rustls::rustls::crypto::CryptoProvider> {
    Arc::new(ring::default_provider())
}

fn tls(roots: RootCertStore) -> TlsConnector {
    let config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

async fn route<'a>(
    urls: impl Iterator<Item = &'a str>,
    mode: &str,
    connector: &TlsConnector,
) -> (Vec<RTCIceServer>, Option<Bridge>) {
    let mut servers: Vec<_> = urls.filter_map(parse).collect();
    // Match TurnOverTls.Route on desktop. Prefer TLS, then port 443 within
    // each transport. Preserve working UDP relays if setup is unavailable.
    let stream = servers
        .iter()
        .filter(|(url, _)| {
            url.scheme == SchemeType::Turns
                || (url.scheme == SchemeType::Turn && url.proto == ProtoType::Tcp)
        })
        .min_by_key(|(url, _)| (url.scheme != SchemeType::Turns, url.port != 443));
    if mode != "off"
        && let Some((url, server)) = stream
        && let Ok((port, bridge)) = Bridge::start(url.clone(), connector.clone()).await
    {
        let mut local = server.clone();
        local.urls = vec![format!("turn:127.0.0.1:{port}?transport=udp")];
        let udp = servers
            .iter()
            .filter(|(url, _)| url.scheme == SchemeType::Turn && url.proto == ProtoType::Udp)
            .min_by_key(|(url, _)| url.port != 443)
            .map(|(_, server)| server.clone());
        servers.retain(|(url, _)| matches!(url.scheme, SchemeType::Stun | SchemeType::Stuns));
        let mut result: Vec<_> = servers.into_iter().map(|(_, server)| server).collect();
        if mode != "only" {
            result.extend(udp);
        }
        result.push(local);
        return (result, Some(bridge));
    }
    (
        servers.into_iter().map(|(_, server)| server).collect(),
        None,
    )
}

impl Bridge {
    async fn start(url: Url, connector: TlsConnector) -> io::Result<(u16, Self)> {
        let socket = UdpSocket::bind("127.0.0.1:0").await?;
        let port = socket.local_addr()?.port();
        let task = tokio::spawn(async move {
            if run(socket, url, connector).await.is_err() {
                crate::diagnostics::record("turn-stream-closed", &[]);
            }
        });
        Ok((port, Self(task)))
    }
}

async fn run(socket: UdpSocket, url: Url, connector: TlsConnector) -> io::Result<()> {
    // ICE opens a new UDP socket per relay URL per RTCPeerConnection.
    // Don't dial a relay until ICE actually sends its first Allocate.
    let mut buf = vec![0; 65536];
    let (size, client) = socket.peek_from(&mut buf).await?;
    if !client.ip().is_loopback() || size < 20 || buf[..2] != [0, 3] {
        return Err(io::ErrorKind::InvalidData.into());
    }
    socket.connect(client).await?;
    let connection = tokio::time::Instant::now() + Duration::from_secs(10);
    let tcp = timeout_at(
        connection,
        TcpStream::connect((url.host.as_str(), url.port)),
    )
    .await??;
    tcp.set_nodelay(true)?;
    if url.scheme == SchemeType::Turns {
        let name = ServerName::try_from(url.host).map_err(|_| io::ErrorKind::InvalidInput)?;
        let stream = timeout_at(connection, connector.connect(name, tcp)).await??;
        pump(socket, stream).await
    } else {
        pump(socket, tcp).await
    }
}

// RFC 8656 stream boundaries. Only ChannelData gains padding on the wire.
fn lengths(frame: &[u8]) -> Option<(usize, usize)> {
    let header = frame.get(..4)?;
    let n = u16::from_be_bytes([header[2], header[3]]) as usize;
    let size = match header[0] >> 6 {
        0 if n.is_multiple_of(4) => 20 + n,
        1 => 4 + n,
        _ => return None,
    };
    (size <= 65507).then_some((size, size.next_multiple_of(4)))
}

// UDP TURN clients resend requests during the TCP/TLS handshake. Forward
// each request once and replay a cached success if its local reply was lost.
// Indications and media frames are never deduplicated.
#[derive(Default)]
struct Transactions(VecDeque<(Vec<u8>, Option<Vec<u8>>)>);

enum Action {
    Forward,
    Suppress,
    Replay(Vec<u8>),
}

impl Transactions {
    fn request(&mut self, frame: &[u8]) -> Action {
        if let Some((_, response)) = self.0.iter().find(|(request, _)| request == frame) {
            return response.clone().map_or(Action::Suppress, Action::Replay);
        }
        if self.0.len() == 64 {
            self.0.pop_front();
        }
        self.0.push_back((frame.to_vec(), None));
        Action::Forward
    }
    fn remember(&mut self, response: &[u8]) {
        if let Some((_, value)) = self
            .0
            .iter_mut()
            .rev()
            .find(|(q, _)| q[4..20] == response[4..20])
        {
            *value = Some(response.to_vec());
        }
    }
}

async fn pump(socket: UdpSocket, stream: impl AsyncRead + AsyncWrite + Unpin) -> io::Result<()> {
    let (mut read, mut write) = tokio::io::split(stream);
    let cache = Mutex::new(Transactions::default());
    let outgoing = async {
        let mut frame = vec![0; 65536];
        loop {
            let n = socket.recv(&mut frame).await?;
            let Some((size, padded)) = lengths(&frame[..n]) else {
                continue;
            };
            if n < size || n > padded {
                continue;
            }
            // Only STUN requests (both class bits zero) can be retries.
            if frame[0] & 0xc1 == 0 && frame[1] & 0x10 == 0 {
                let action = cache.lock().unwrap().request(&frame[..size]);
                match action {
                    Action::Forward => (),
                    Action::Suppress => continue,
                    Action::Replay(reply) => {
                        socket.send(&reply).await?;
                        continue;
                    }
                }
            }
            frame[size..padded].fill(0);
            write.write_all(&frame[..padded]).await?;
            write.flush().await?;
        }
    };
    let incoming = async {
        let mut frame = vec![0; 65536];
        loop {
            read.read_exact(&mut frame[..4]).await?;
            let (size, padded) = lengths(&frame).ok_or(io::ErrorKind::InvalidData)?;
            read.read_exact(&mut frame[4..padded]).await?;
            if frame[0] & 0xc1 == 1 && frame[1] & 0x10 == 0 {
                cache.lock().unwrap().remember(&frame[..size]);
            }
            socket.send(&frame[..size]).await?;
        }
    };
    tokio::select! {
        result = incoming => result,
        result = outgoing => result,
    }
}

#[cfg(test)]
mod tests;
