use super::*;
use tokio::net::TcpListener;
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer},
};
use webrtc::{
    turn::{
        self,
        auth::{AuthHandler, generate_auth_key},
        client::{Client, ClientConfig as TurnConfig},
        relay::relay_static::RelayAddressGeneratorStatic,
        server::{
            Server,
            config::{ConnConfig, ServerConfig as RelayConfig},
        },
    },
    util::{Conn, vnet::net::Net},
};

#[tokio::test]
async fn relay_preference_and_diagnostic_modes_match_desktop() {
    let urls = [
        "stun:stun.example.net:3478",
        "turn://a:b@turn.example.net:3478",
        "turn://c:d@turn.example.net:443?transport=tcp",
        "turns://e:f@turn.example.net:5349",
        "turn://g:h@turn.example.net:443?transport=udp",
        "turns:us%3Aer:p%40ss@turn.example.net:443?transport=tcp",
    ];
    let (servers, bridge) = route(urls.into_iter(), "", &TLS).await;
    assert!(bridge.is_some());
    assert_eq!(servers.len(), 3);
    assert_eq!(servers[0].urls, [urls[0]]);
    assert_eq!(servers[1].username, "g");
    assert_eq!(servers[2].username, "us:er");
    assert_eq!(servers[2].credential, "p@ss");
    assert!(servers[2].urls[0].starts_with("turn:127.0.0.1:"));
    let (only, _bridge) = route(urls.into_iter(), "only", &TLS).await;
    assert_eq!(only.len(), 2);
    assert_eq!(only[0].urls, [urls[0]]);
    assert_eq!(only[1].username, "us:er");
    let (off, bridge) = route(urls.into_iter(), "off", &TLS).await;
    assert!(bridge.is_none());
    assert_eq!(off.len(), urls.len());
    let (udp, bridge) = route(urls[..2].iter().copied(), "only", &TLS).await;
    assert!(bridge.is_none());
    assert_eq!(udp.len(), 2);
    assert_eq!(parse("turns:a:b@[::1]").unwrap().0.port, 5349);
    assert!(parse("turns:host:443?transport=tcp").is_none());
    assert!(parse("turn:us:pw@host:0").is_none());
}

#[test]
fn framing_and_retries_preserve_distinct_requests_with_the_same_id() {
    assert_eq!(lengths(&[0, 3, 0, 8]), Some((28, 28)));
    assert_eq!(lengths(&[0x40, 1, 0, 5]), Some((9, 12)));
    assert_eq!(lengths(&[0, 3, 0, 1]), None);
    assert_eq!(lengths(&[0x80, 0, 0, 0]), None);
    let mut cache = Transactions::default();
    let mut first = [0; 20];
    first[1] = 3;
    assert!(matches!(cache.request(&first), Action::Forward));
    assert!(matches!(cache.request(&first), Action::Suppress));
    let mut auth = [0; 24];
    auth[1] = 3;
    auth[3] = 4;
    assert!(matches!(cache.request(&auth), Action::Forward));
    let mut success = first;
    success[0] = 1;
    cache.remember(&success);
    assert!(matches!(cache.request(&first), Action::Suppress));
    assert!(matches!(cache.request(&auth), Action::Replay(reply) if reply == success));
}

struct Auth;

impl AuthHandler for Auth {
    fn auth_handle(
        &self,
        user: &str,
        realm: &str,
        _: std::net::SocketAddr,
    ) -> Result<Vec<u8>, turn::Error> {
        assert_eq!(user, "user");
        Ok(generate_auth_key(user, realm, "p@ss"))
    }
}

#[tokio::test]
async fn authenticated_tls_relay_exchanges_data_both_ways() -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(10), exchange()).await?
}

async fn exchange() -> anyhow::Result<()> {
    // Exercise the real TURN client and server. The private test CA is
    // trusted only by this connector, never the production relay.
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()])?;
    let key = PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der());
    let der = cert.cert.der().clone();
    let mut roots = RootCertStore::empty();
    roots.add(der.clone())?;
    let acceptor = TlsAcceptor::from(Arc::new(
        ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![der], key.into())?,
    ));
    let conn = Arc::new(UdpSocket::bind("127.0.0.1:0").await?);
    let backend = conn.local_addr()?;
    let server = Server::new(RelayConfig {
        conn_configs: vec![ConnConfig {
            conn,
            relay_addr_generator: Box::new(RelayAddressGeneratorStatic {
                relay_address: backend.ip(),
                address: "127.0.0.1".into(),
                net: Arc::new(Net::new(None)),
            }),
        }],
        realm: "fixture".into(),
        auth_handler: Arc::new(Auth),
        channel_bind_timeout: Duration::ZERO,
        alloc_close_notify: None,
    })
    .await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = format!("turns://user:p%40ss@{}", listener.local_addr()?);
    let endpoint = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await?;
        let stream = acceptor.accept(tcp).await?;
        let socket = UdpSocket::bind("127.0.0.1:0").await?;
        socket.connect(backend).await?;
        pump(socket, stream).await
    });
    let (mut routes, bridge) = route(std::iter::once(address.as_str()), "only", &tls(roots)).await;
    let route = routes.pop().unwrap();
    let local = Url::parse_url(&route.urls[0])?;
    let client = Client::new(TurnConfig {
        stun_serv_addr: String::new(),
        turn_serv_addr: format!("{}:{}", local.host, local.port),
        username: route.username,
        password: route.credential,
        realm: String::new(),
        software: String::new(),
        rto_in_ms: 0,
        conn: Arc::new(UdpSocket::bind("127.0.0.1:0").await?),
        vnet: None,
    })
    .await?;
    client.listen().await?;
    let relay = client.allocate().await?;
    let remote = UdpSocket::bind("127.0.0.1:0").await?;
    let mut buf = [0; 2048];
    for size in [5, 1200, 123, 7] {
        let payload = vec![size as u8; size];
        relay.send_to(&payload, remote.local_addr()?).await?;
        let (n, peer) = remote.recv_from(&mut buf).await?;
        assert_eq!(peer, relay.local_addr()?);
        assert_eq!(&buf[..n], payload);
        remote.send_to(b"reply", peer).await?;
        let (n, peer) = relay.recv_from(&mut buf).await?;
        assert_eq!(peer, remote.local_addr()?);
        assert_eq!(&buf[..n], b"reply");
    }
    relay.close().await?;
    client.close().await?;
    drop(bridge);
    let _ = endpoint.await?;
    server.close().await?;
    Ok(())
}
