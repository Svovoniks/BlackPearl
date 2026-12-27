use super::*;

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;

fn fixture() -> Result<(tempfile::TempDir, Arc<Host>, ui::Receiver<PhoneEvent>)> {
    let dir = tempfile::tempdir()?;
    let db = Library::open(dir.path())?;
    db.set_setting("phoneRemote", "on")?;
    db.set_setting("server", "http://127.0.0.1:0")?;
    let (tx, rx) = ui::sync_channel(32);
    let host = Host::load(db, dir.path().to_owned(), tx)?;
    Ok((dir, Arc::new(host), rx))
}

#[test]
fn binding_modes_keep_the_development_default_local() {
    assert_eq!(mode_address("oFF ", false), None);
    assert_eq!(mode_address(" Loopback ", false), Some(LOCAL));
    assert_eq!(mode_address("", true), Some(LOCAL));
    assert_eq!(mode_address("on", true), Some(Ipv4Addr::UNSPECIFIED));
    assert_eq!(mode_address("", false), Some(Ipv4Addr::UNSPECIFIED));
}

#[tokio::test]
async fn legacy_off_disables_lan_without_stopping_room_access() -> Result<()> {
    // Set overrides only on a child to leave concurrent tests alone.
    const CHILD: &str = "BLACKPEARL_TEST_PHONE_LAN";
    let Ok(mode) = std::env::var(CHILD) else {
        for (current, expected) in [("", "off"), ("loopback", "local")] {
            let child = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "phone::transport::tests::legacy_off_disables_lan_without_stopping_room_access",
                ])
                .env(CHILD, expected)
                .env("BLACKPEARL_PHONE_LAN", current)
                .env("WATCHROOM_PHONE_LAN", "off")
                .output()?;
            let output = String::from_utf8_lossy(&child.stdout);
            assert!(
                child.status.success() && output.contains("1 passed"),
                "{output}"
            );
        }
        return Ok(());
    };
    assert_eq!(bind_address(), (mode == "local").then_some(LOCAL));
    let server = TcpListener::bind((LOCAL, 0)).await?;
    let dir = tempfile::tempdir()?;
    let db = Library::open(dir.path())?;
    db.set_setting("phoneRemote", "on")?;
    db.set_setting("server", &format!("http://{}", server.local_addr()?))?;
    let (tx, _events) = ui::sync_channel(32);
    let host = Arc::new(Host::load(db, dir.path().to_owned(), tx)?);
    let sibling = File::create(dir.path().join("phone-remote.lock"))?;
    sibling.lock()?;
    let mut running = Box::pin(host.clone().run());
    assert!(futures_util::poll!(&mut running).is_pending());
    if mode == "local" {
        assert_eq!(*host.lan.lock().unwrap(), LanState::Waiting);
        assert_eq!(host.tv.advertised(), None);
        return Ok(());
    }
    drop(sibling);
    assert_eq!(*host.lan.lock().unwrap(), LanState::Off);
    tokio::select! {
        _ = running => panic!("Room server link stopped"),
        accepted = timeout(Duration::from_secs(3), server.accept()) => { accepted??; }
    }
    assert_eq!(*host.lan.lock().unwrap(), LanState::Off);
    assert_eq!(host.tv.advertised(), None);
    Ok(())
}

#[tokio::test]
async fn busy_listener_recovers_and_hands_the_remembered_port_to_its_successor() -> Result<()> {
    let (_root, host, events) = fixture()?;
    let preferred = TcpListener::bind((LOCAL, 0)).await?;
    let alternate = TcpListener::bind((LOCAL, 0)).await?;
    let first = preferred.local_addr()?.port();
    let second = alternate.local_addr()?.port();
    host.db
        .set_setting("phoneRemoteLanPort", &first.to_string())?;
    let bind = || {
        listen(
            &host,
            LOCAL,
            [first, second].into_iter(),
            Duration::from_millis(10),
        )
    };
    let mut pending = Box::pin(bind());
    assert!(futures_util::poll!(&mut pending).is_pending());
    assert_eq!(*host.lan.lock().unwrap(), LanState::Busy);
    assert!(matches!(events.try_recv(), Ok(PhoneEvent::Changed)));
    assert_eq!(host.tv.advertised(), None);

    drop(alternate);
    let (listener, port) = timeout(Duration::from_secs(3), pending).await?;
    assert_eq!(port, second);
    assert_eq!(listener.local_addr()?.ip(), LOCAL);
    assert_eq!(
        host.db.setting("phoneRemoteLanPort")?,
        Some(second.to_string())
    );
    assert_eq!(
        host.tv.advertised(),
        Some(json!({"port":second, "addresses":["127.0.0.1"]}))
    );
    assert!(matches!(events.try_recv(), Ok(PhoneEvent::Changed)));

    // The listener's owning future must close the port synchronously on
    // cancellation. Both are free, so only a remembered preference wins.
    let mut serving = Box::pin(home(host.clone(), Routes::default(), listener));
    assert!(futures_util::poll!(&mut serving).is_pending());
    drop(serving);
    drop(preferred);
    let (_listener, port) = timeout(Duration::from_secs(3), bind()).await?;
    assert_eq!(port, second);
    Ok(())
}

#[tokio::test]
async fn an_accept_error_retries_and_serves_the_next_client() -> Result<()> {
    let listener = TcpListener::bind((LOCAL, 0)).await?;
    let client = TcpStream::connect(listener.local_addr()?).await?;
    let attempts = std::cell::Cell::new(0);
    let next = || async {
        attempts.set(attempts.get() + 1);
        if attempts.get() == 1 {
            return Err(std::io::ErrorKind::ConnectionAborted.into());
        }
        listener.accept().await
    };
    let (_, peer) = timeout(Duration::from_secs(3), accept(next)).await?;
    assert_eq!(attempts.get(), 2);
    assert_eq!(peer, client.local_addr()?);
    Ok(())
}

#[test]
fn addresses_refresh_after_network_loss_without_empty_welcome_entries() -> Result<()> {
    let (_root, host, events) = fixture()?;
    let listening = |addresses| LanState::Listening {
        port: 47830,
        loopback: false,
        addresses,
    };
    for address in ["192.0.2.1", "192.0.2.2"] {
        host.set_lan(listening(vec![address.to_owned()]));
        assert_eq!(
            host.tv.advertised(),
            Some(json!({"port":47830, "addresses":[address]}))
        );
        assert!(matches!(events.try_recv(), Ok(PhoneEvent::Changed)));
        host.set_lan(listening(vec![address.to_owned()]));
        assert!(events.try_recv().is_err());
        host.set_lan(listening(vec![]));
        assert_eq!(host.tv.advertised(), None);
        assert_eq!(*host.lan.lock().unwrap(), listening(vec![]));
        assert!(matches!(events.try_recv(), Ok(PhoneEvent::Changed)));
    }
    Ok(())
}
