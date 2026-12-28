//! Local protocol fixture. The test-only ICE configuration limits candidates
//! to loopback, and no STUN, relay or persistent application data is used.
use super::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_tungstenite::accept_async;
const CODE: &str = "123456789ABCDEF012345678";
const ALICE: &str = "00000000000000000000000000000001";
const BOB: &str = "00000000000000000000000000000002";

#[test]
fn sharing_is_for_one_chosen_connection_only() {
    use super::super::PendingShare;
    let choose = || PendingShare::Choosing("film".into());
    let mut cancelled = choose();
    cancelled.cancel();
    assert!(cancelled.begin_join().take_joined().is_none());
    let mut interrupted = choose().begin_join();
    interrupted.cancel();
    assert!(interrupted.take_joined().is_none());
    assert!(choose().begin_join().begin_join().take_joined().is_none());
    let mut joined = choose().begin_join();
    assert_eq!(joined.take_joined().as_deref(), Some("film"));
    assert!(joined.take_joined().is_none());
}
type ServerSocket = WebSocketStream<TcpStream>;

async fn write(socket: &mut ServerSocket, wire: Wire) {
    socket
        .send(Message::Text(wire.encode().unwrap().into()))
        .await
        .unwrap();
}
const KEY: &str = "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF";
async fn welcome(listener: &TcpListener, id: &str) -> ServerSocket {
    let (mut socket, request) = enter(listener).await;
    if id == ALICE {
        assert!(request["room"].is_null());
    } else {
        assert_eq!(request["room"], CODE);
    }
    write(
        &mut socket,
        Wire::new("welcome").with(
            &json!({"room":CODE,"peer":id,"host":id==ALICE,"owner":id==ALICE,
        "iceServers":[],"forceRelay":false,"hostKey":if id==ALICE{Some(KEY)}else{None},"guestKey":KEY}),
        ),
    )
    .await;
    socket
}
async fn enter(listener: &TcpListener) -> (ServerSocket, Value) {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut buf = [0; 8192];
    let len = stream.read(&mut buf).await.unwrap();
    assert!(buf[..len].starts_with(b"GET /health "));
    let health = r#"{"protocol":2}"#;
    stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{health}",health.len()).as_bytes()).await.unwrap();
    drop(stream);
    let mut socket = accept_async(listener.accept().await.unwrap().0)
        .await
        .unwrap();
    let wire: Wire =
        serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(wire.kind, "enter");
    let request: Value = wire.read().unwrap();
    assert_eq!(request["protocol"], 2);
    assert_eq!(request["temporary"], false);
    (socket, request)
}
fn people(host: &str, epoch: i64) -> Wire {
    Wire::new("snapshot").with(&json!({"people":[{"id":ALICE,"name":"Alice","isHost":host==ALICE,"approved":true,"guestId":"alice-id"},
        {"id":BOB,"name":"Bob","isHost":host==BOB,"approved":true,"guestId":"bob-id"}],
        "epoch":epoch,"name":"Test room","media":null,"playback":null,"queue":null,"admittedGuests":null,"voice":null}))
}
async fn service(listener: TcpListener) {
    let mut alice = welcome(&listener, ALICE).await;
    let mut bob = welcome(&listener, BOB).await;
    write(&mut alice, people(ALICE, 1)).await;
    write(&mut bob, people(ALICE, 1)).await;
    let mut epoch = 1;
    loop {
        let (sender, data) = tokio::select! {
            data=alice.next()=>(ALICE,data),
            data=bob.next()=>(BOB,data),
        };
        let Some(Ok(Message::Text(text))) = data else {
            return;
        };
        let mut wire: Wire = serde_json::from_str(&text).unwrap();
        match wire.kind.as_str() {
            "signal" => {
                let (target, to) = if sender == ALICE {
                    (BOB, &mut bob)
                } else {
                    (ALICE, &mut alice)
                };
                assert_eq!(wire.target.as_deref(), Some(target));
                assert!(wire.number > 0);
                let s: Value = wire.read().unwrap();
                if wire.text.as_deref() == Some("sdp") {
                    assert_eq!(s["type"], if sender == ALICE { 0 } else { 1 });
                } else {
                    assert!(s["content"].as_str().unwrap().starts_with("a=candidate:"));
                }
                wire.sender = Some(sender.into());
                write(to, wire).await;
            }
            "claim" => {
                epoch += 1;
                write(&mut alice, people(sender, epoch)).await;
                write(&mut bob, people(sender, epoch)).await;
            }
            "ping" => {}
            "reconnect" => {
                write(
                    if sender == ALICE {
                        &mut bob
                    } else {
                        &mut alice
                    },
                    Wire::new("connect").to(sender),
                )
                .await
            }
            other => panic!("Unexpected traffic on discovery: {other}"),
        }
    }
}
struct Client {
    request: mpsc::Sender<Command>,
    updates: async_channel::Receiver<Update>,
}
impl Client {
    async fn new(address: &str, host: bool) -> Self {
        let (tx, updates) = async_channel::bounded(128);
        let request = start(
            Entry {
                cache_dir: std::env::temp_dir(),
                address: address.into(),
                room: (!host).then(|| CODE.to_owned()),
                key: None,
                room_name: None,
                name: if host { "Alice" } else { "Bob" }.to_owned(),
                quality: "original",
                controls: true,
                last: None,
            },
            tx,
        );
        let client = Self { request, updates };
        assert!(matches!(client.next().await, Update::Joined(_)));
        client
    }
    async fn next(&self) -> Update {
        match timeout(Duration::from_secs(14), self.updates.recv())
            .await
            .expect("room update timed out")
            .unwrap()
        {
            Update::Ended(reason) => panic!("room closed: {reason}"),
            Update::Status(reason) => panic!("room error: {reason}"),
            update => update,
        }
    }
    async fn until(&self, f: impl Fn(&Snapshot) -> bool) -> Box<Snapshot> {
        loop {
            if let Update::State(_, state, _) = self.next().await
                && f(&state)
            {
                return state;
            }
        }
    }
    async fn opened(&self) -> String {
        loop {
            if let Update::Open { source, .. } = self.next().await {
                return source;
            }
        }
    }
    async fn send(&self, cmd: Command) {
        self.request.send(cmd).await.unwrap();
    }
}

#[cfg(feature = "desktop-interop")]
#[tokio::test]
#[ignore = "run scripts/check-gpui-interop.py with .NET 10"]
async fn desktop_interop_stream_and_switch_roles() {
    use crate::interop;
    timeout(Duration::from_secs(70), async {
        let scratch = tempfile::tempdir().unwrap();
        let address = interop::server();
        let (tx, updates) = async_channel::bounded(128);
        let request = start(
            Entry {
                cache_dir: scratch.path().to_owned(),
                address: address.clone(),
                room: None,
                key: None,
                room_name: Some("Interop".to_owned()),
                name: "Rust".to_owned(),
                quality: "original",
                controls: true,
                last: None,
            },
            tx,
        );
        let client = Client { request, updates };
        let Update::Joined(me) = client.next().await else {
            panic!("Missing welcome")
        };
        assert!(me.host && me.owner);
        client.until(|s| s.host() == Some(&me.peer)).await;
        let path = scratch.path().join("rust.mkv");
        std::fs::write(&path, interop::movie()).unwrap();
        client
            .send(Command::Start(
                path.to_string_lossy().into_owned(),
                "From Rust".into(),
                0,
            ))
            .await;
        assert_eq!(std::path::PathBuf::from(client.opened().await), path);
        client
            .send(Command::Share(Some(Offers::new(vec![
                crate::library::MediaItem {
                    id: "harbour".into(),
                    title: "Harbour".into(),
                    kind: "Movie".into(),
                    path: path.to_string_lossy().into_owned(),
                    available: true,
                    ..Default::default()
                },
            ]))))
            .await;
        let mut desktop = interop::Desktop::start("room", scratch.path(), &me.room);
        let room = client
            .until(|s| s.people.len() == 2 && s.media.is_some())
            .await;
        let subtitle = scratch.path().join("transcript.srt");
        std::fs::write(&subtitle, "1\n00:00:00,000 --> 00:00:01,000\nПорт\n").unwrap();
        client
            .send(Command::Subtitle(room.media.unwrap().id, subtitle))
            .await;
        client
            .send(Command::Send(Wire::new("queue").with(&["Harbour", "Tide"])))
            .await;
        let online = presence(vec![(address.clone(), me.room.clone())]).await;
        assert_eq!(online[&format!("{address}#{}", me.room)].people.len(), 2);
        client
            .until(|s| {
                s.playback
                    .as_ref()
                    .is_some_and(|p| p.position_ms == 4200 && !p.playing)
            })
            .await;
        let (source, media) = loop {
            if let Update::Open { source, media, .. } = client.next().await {
                break (source, media);
            }
        };
        assert_eq!(media.title, "From desktop");
        assert!(source.starts_with("http://127.0.0.1:"));
        let response = http()
            .unwrap()
            .get(source)
            .header("Range", "bytes=333-215555")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 206);
        let bytes = response.bytes().await.unwrap();
        let expected: Vec<_> = (333..=215555).map(|i| (i % 239) as u8).collect();
        assert_eq!(bytes.len(), expected.len());
        assert!(
            bytes.as_ref() == expected.as_slice(),
            "Rust received different media bytes"
        );
        client
            .send(Command::Send(Wire::new("playback").with(&Playback {
                media_id: media.id,
                position_ms: 5600,
                playing: false,
                seek: true,
                ..Default::default()
            })))
            .await;
        desktop.finish().await;
    })
    .await
    .expect("Desktop room test timed out");
}

#[tokio::test]
#[ignore = "requires libmpv and ffmpeg"]
async fn two_clients_listen_together_with_album_tags() {
    use super::super::takeover_warning;
    use crate::player::{TestOptions, TestSession};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let fixture = tokio::spawn(service(listener));
    let alice = Client::new(&address, true).await;
    let bob = Client::new(&address, false).await;
    let idle = bob.until(|s| s.host() == Some(ALICE)).await;
    assert!(takeover_warning(false, &Snapshot::default()));
    assert!(!takeover_warning(false, &idle));

    let dir = tempfile::tempdir().unwrap();
    for number in 1..=2 {
        let title = format!("Track {number}");
        let path = dir.path().join(format!("{number}.flac"));
        assert!(
            std::process::Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "anullsrc=cl=stereo:r=44100",
                    "-t",
                    "3",
                    "-metadata",
                    "artist=Test artist",
                    "-metadata",
                    "album=Test album",
                    "-metadata",
                    &format!("title={title}")
                ])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let path = path.to_str().unwrap().to_owned();
        let local = Local::open(path.clone(), title.clone()).unwrap();
        assert!(
            conversion::Selection::new(&local, "720p", None)
                .preparing()
                .is_none()
        );
        // The original guest takes over. Check the role available at Open,
        // before either client processes the subsequent State.
        bob.send(Command::Start(path.clone(), title.clone(), 0))
            .await;
        loop {
            if let Update::Open {
                source, streaming, ..
            } = bob.next().await
            {
                assert_eq!(source, path);
                assert!(
                    streaming,
                    "album controls must be enabled on the first track"
                );
                break;
            }
        }
        let source = loop {
            if let Update::Open {
                source, streaming, ..
            } = alice.next().await
            {
                assert!(!streaming, "the old host must follow the new streamer");
                break source;
            }
        };
        let state = alice
            .until(|s| s.media.as_ref().is_some_and(|m| m.title == title))
            .await;
        assert!(state.media.as_ref().unwrap().audio_only());
        assert!(state.stream.is_none());
        assert!(takeover_warning(false, &state));
        assert!(!takeover_warning(true, &state));
        let session = TestSession::start(TestOptions {
            paused: false,
            path: source.into(),
            start_ms: 0,
            volume: 0,
            muted: true,
            silent: true,
            width: 160,
            height: 90,
            audio_languages: String::new(),
            subtitle_languages: String::new(),
            subtitles: false,
        })
        .unwrap();
        timeout(Duration::from_secs(10), async {
            loop {
                let update = session.take();
                assert!(update.error.is_none(), "{:?}", update.error);
                if let Some(s) = update.state
                    && s.ready
                    && s.position > 0
                    && s.audio_only
                {
                    assert_eq!(s.artist, "Test artist");
                    assert_eq!(s.album, "Test album");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("guest did not decode the shared track");
    }
    fixture.abort();
}

#[tokio::test]
async fn camera_change_revokes_room_browsing_and_play_even_if_scan_is_cancelled() -> Result<()> {
    use super::super::catalog::{Browse, Offers, Page};
    use crate::library::{Library, LibraryFolder, ScanMode};

    async fn request(guest: &Client, message: Wire) -> Wire {
        guest.send(Command::Catalog(ALICE.into(), message)).await;
        loop {
            if let Update::Catalog(_, reply) = guest.next().await {
                return reply;
            }
        }
    }
    let data = tempfile::tempdir()?;
    let db = Library::open(data.path())?;
    let media = tempfile::tempdir()?;
    let movie = media.path().join("Movies");
    std::fs::create_dir(&movie)?;
    std::fs::write(media.path().join("Holiday.mp4"), [1; 8192])?;
    std::fs::write(movie.join("Feature.mp4"), [2; 8192])?;
    let mut folders = [
        LibraryFolder {
            path: media.path().to_str().unwrap().into(),
            kind: "Mixed".into(),
        },
        LibraryFolder {
            path: movie.to_str().unwrap().into(),
            kind: "Movie".into(),
        },
    ];
    db.set_folders(&folders)?;
    db.scan()?;
    let old = Offers::load(&db)?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = format!("http://{}", listener.local_addr()?);
    let fixture = tokio::spawn(service(listener));
    let alice = Client::new(&address, true).await;
    let bob = Client::new(&address, false).await;
    bob.until(|s| s.host() == Some(ALICE)).await;
    alice.send(Command::Share(Some(old.clone()))).await;
    bob.until(|s| s.library_browsing).await;
    let browse = |n| {
        Wire::new("catalog-browse")
            .number(n)
            .with(&Browse::default())
    };
    let initial: Page = request(&bob, browse(1)).await.read()?;
    assert_eq!(initial.total, 2);
    let clip = &initial
        .entries
        .iter()
        .find(|e| e.title == "Holiday")
        .unwrap()
        .id;
    let play = |n| Wire::new("catalog-watch").number(n).to(clip);
    folders[0].kind = "Camera".into();
    db.set_folders(&folders)?;
    assert!(
        db.scan_with_progress(ScanMode::Manual, |_, _| false)
            .is_err()
    );
    // The session can still have its old lease when the UI learns about the commit.
    assert_eq!(request(&bob, play(2)).await.kind, "catalog-error");
    assert_eq!(request(&bob, browse(3)).await.kind, "catalog-error");
    alice.send(Command::Share(None)).await;
    bob.until(|s| !s.library_browsing).await;
    alice.send(Command::Share(Some(Offers::load(&db)?))).await;
    bob.until(|s| s.library_browsing).await;
    // A snapshot built before the change can arrive after the replacement.
    alice.send(Command::Share(Some(old))).await;
    db.scan()?;
    let current: Page = request(&bob, browse(4)).await.read()?;
    assert_eq!(current.total, 1);
    assert_eq!(current.entries[0].title, "Feature");
    assert_eq!(request(&bob, play(5)).await.kind, "catalog-error");
    fixture.abort();
    Ok(())
}

#[tokio::test]
async fn two_clients_stream_seek_and_change_roles() {
    timeout(Duration::from_secs(35), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let fixture = tokio::spawn(service(listener));
        let alice = Client::new(&address, true).await;
        let bob = Client::new(&address, false).await;
        let state = bob.until(|s| s.host() == Some(ALICE)).await;
        assert!(state.people.iter().all(|p| p.guest_id.is_none()));
        alice
            .send(Command::Queues(queues::Request::Share(
                json!({"queues":[{"id":"q","name":"Films","mediaIds":["v"]}],"media":[]}),
            )))
            .await;
        loop {
            if let Update::Queues(q) = bob.next().await {
                assert_eq!(q["queues"][0]["name"], "Films");
                break;
            }
        }
        bob.send(Command::Queues(queues::Request::Edit(
            ALICE.into(),
            json!({"action":"add","queueId":"q","mediaIds":["v"]}),
        )))
        .await;
        loop {
            if let Update::QueueEdit(id, name, edit) = alice.next().await {
                assert_eq!(id, BOB);
                assert_eq!(name, "Bob");
                assert_eq!(edit["action"], "add");
                break;
            }
        }
        let reason = "The queue changed before your change arrived. Try again.";
        alice
            .send(Command::Queues(queues::Request::Reject(
                BOB.into(),
                reason.into(),
            )))
            .await;
        loop {
            match bob.next().await {
                Update::QueueRefused(s) => {
                    assert_eq!(s, reason);
                    break;
                }
                Update::Queues(_) => panic!("a refusal must precede the refreshed queues"),
                _ => {}
            }
        }
        loop {
            if let Update::Queues(q) = bob.next().await {
                assert_eq!(q["queues"][0]["mediaIds"], json!(["v"]));
                break;
            }
        }
        bob.send(Command::Queues(queues::Request::Edit(
            ALICE.into(),
            json!({"action":"delete","queueId":"q"}),
        )))
        .await;
        loop {
            if let Update::QueueRefused(s) = bob.next().await {
                assert!(s.contains("no longer valid"));
                break;
            }
        }
        let file = tempfile::NamedTempFile::with_suffix(".mkv").unwrap();
        let bytes: Vec<_> = (0..230_157).map(|i| (i % 251) as u8).collect();
        std::fs::write(file.path(), &bytes).unwrap();
        let path = file.path().to_string_lossy().into_owned();
        use super::super::catalog::{Browse, Offers, Page};
        let poster = tempfile::NamedTempFile::with_suffix(".png").unwrap();
        let pixels = image::RgbImage::from_fn(720, 240, |x, y| {
            image::Rgb([
                (x * y) as u8,
                (x * 137 + y * 47) as u8,
                (y * 17 + x * 29) as u8,
            ])
        });
        pixels.save(poster.path()).unwrap();
        let offered = Offers::new(vec![crate::library::MediaItem {
            path: path.clone(),
            poster: Some(poster.path().to_string_lossy().into_owned()),
            id: "video-id".into(),
            title: "Test video".into(),
            ..Default::default()
        }]);
        bob.send(Command::Catalog(
            ALICE.into(),
            Wire::new("catalog-browse")
                .number(1)
                .with(&Browse::default()),
        ))
        .await;
        loop {
            if let Update::Catalog(_, response) = bob.next().await {
                assert_eq!(response.kind, "catalog-error");
                break;
            }
        }
        alice.send(Command::Share(Some(offered))).await;
        loop {
            if let Update::Sharing(id, true) = bob.next().await {
                assert_eq!(id, ALICE);
                break;
            }
        }
        let shared = bob.until(|s| s.library_browsing).await;
        assert!(shared.guest_pointers && shared.library_activity.is_none());
        // A shared flag alone never grants access to playback or artwork.
        for command in [
            Wire::new("catalog-watch").to("video-id"),
            Wire::new("catalog-artwork").with(&json!({"id":"video-id","level":"movie"})),
        ] {
            bob.send(Command::Catalog(ALICE.into(), command.number(9)))
                .await;
            loop {
                if let Update::Catalog(_, response) = bob.next().await {
                    assert_eq!(response.kind, "catalog-error");
                    assert_eq!(response.number, 9);
                    break;
                }
            }
        }
        bob.send(Command::Catalog(
            ALICE.into(),
            Wire::new("catalog-browse")
                .number(2)
                .with(&Browse::default()),
        ))
        .await;
        let browsing = bob.until(|s| s.library_activity.is_some()).await;
        let activity = browsing.library_activity.unwrap();
        assert_eq!(activity.peer, BOB);
        assert!(activity.updated_at > 0);
        loop {
            if let Update::Catalog(_, response) = bob.next().await {
                assert_eq!(response.kind, "catalog-page");
                assert!(!response.data.as_ref().unwrap().contains(&path));
                let page: Page = response.read().unwrap();
                assert_eq!(page.total, 1);
                assert_eq!(page.entries[0].title, "Test video");
                assert_eq!(page.entries[0].id, "video-id");
                break;
            }
        }
        // A follow event describes only the owner's published IDs. Unknown
        // selections must not be echoed to other guests in the share state.
        bob.send(Command::Catalog(
            ALICE.into(),
            Wire::new("catalog-follow").number(10).with(&json!({
                "browse":Browse::default(), "loadedCount":1, "selectedId":"not-offered"
            })),
        ))
        .await;
        loop {
            if let Update::Catalog(_, response) = bob.next().await {
                assert_eq!(response.number, 10);
                assert_eq!(response.kind, "catalog-error");
                break;
            }
        }
        bob.send(Command::Catalog(
            ALICE.into(),
            Wire::new("catalog-follow").number(11).with(&json!({
                "browse":Browse::default(), "loadedCount":1, "scrollFraction":0.5,
                "selectedId":"video-id"
            })),
        ))
        .await;
        loop {
            if let Update::Browser(Some(visitor)) = alice.next().await
                && let Some(view) = &visitor.view
            {
                assert_eq!(visitor.name, "Bob");
                assert_eq!(view.selected_id.as_deref(), Some("video-id"));
                assert_eq!(view.scroll_fraction, 0.5);
                assert_eq!(
                    visitor.offers.mirror(view).unwrap().entries[0].id,
                    "video-id"
                );
                break;
            }
        }
        bob.send(Command::Catalog(
            ALICE.into(),
            Wire::new("catalog-pointer").with(&json!({
                "x":0.27,"y":0.5,"cardId":"video-id","cardX":0.75,"cardY":0.33
            })),
        ))
        .await;
        loop {
            if let Update::Pointer(peer, Some(pointer)) = alice.next().await {
                assert_eq!(peer, BOB);
                assert_eq!(pointer.card_id.as_deref(), Some("video-id"));
                assert_eq!(pointer.card_x, 0.75);
                break;
            }
        }

        bob.send(Command::Catalog(
            ALICE.into(),
            Wire::new("catalog-draw")
                .number(-20)
                .with(&json!({"kind":"Movie","seed": -17, "redraw":true})),
        ))
        .await;
        loop {
            if let Update::Catalog(_, response) = bob.next().await {
                assert_eq!(response.number, -20);
                assert_eq!(response.kind, "catalog-drawn");
                let draw: super::super::catalog::Draw = response.read().unwrap();
                assert_eq!(draw.matches, 1);
                assert_eq!(draw.entry.unwrap().id, "video-id");
                break;
            }
        }

        // The large image needs more than two chunks. Any missing ack
        // or command route stalls here, before the next media stream starts.
        bob.send(Command::Catalog(
            ALICE.into(),
            Wire::new("catalog-artwork")
                .number(-7)
                .with(&json!({"id":"video-id","level":"movie","fullHd":true})),
        ))
        .await;
        let mut data = String::new();
        let mut index = 0;
        loop {
            let Update::Catalog(_, response) = bob.next().await else {
                continue;
            };
            assert_eq!(response.kind, "catalog-artwork-chunk");
            assert_eq!(response.number, -7);
            let chunk: serde_json::Value = response.read().unwrap();
            assert_eq!(chunk["key"], "video-id:movie:");
            assert_eq!(chunk["index"], index);
            assert_eq!(chunk["paced"], true);
            let count = chunk["count"].as_i64().unwrap();
            assert!((3..=80).contains(&count));
            let part = chunk["data"].as_str().unwrap();
            assert!(part.len() <= 24000);
            data.push_str(part);
            bob.send(Command::Catalog(
                ALICE.into(),
                Wire::new("artwork-ack").number(-7),
            ))
            .await;
            index += 1;
            if index == count {
                break;
            }
        }
        use base64::Engine as _;
        let bytes_jpeg = base64::engine::general_purpose::STANDARD
            .decode(data)
            .unwrap();
        let received = image::load_from_memory(&bytes_jpeg).unwrap();
        assert_eq!((received.width(), received.height()), (720, 240));
        alice.send(Command::EndLibrarySession).await;
        loop {
            if let Update::CatalogEnded(id) = bob.next().await {
                assert_eq!(id, ALICE);
                break;
            }
        }
        bob.until(|s| s.library_browsing && s.library_activity.is_none())
            .await;
        bob.send(Command::Catalog(
            ALICE.into(),
            Wire::new("catalog-browse")
                .number(5)
                .with(&Browse::default()),
        ))
        .await;
        loop {
            if let Update::Catalog(_, response) = bob.next().await {
                assert_eq!(response.kind, "catalog-page");
                assert_eq!(response.number, 5);
                break;
            }
        }
        bob.send(Command::Catalog(
            ALICE.into(),
            Wire::new("catalog-watch").number(3).to("video-id"),
        ))
        .await;
        assert_eq!(alice.opened().await, path);
        let progress = loop {
            if let Update::Buffer(progress) = bob.next().await {
                break progress;
            }
        };
        let source = bob.opened().await;
        alice.send(Command::Share(None)).await;
        loop {
            if let Update::Sharing(id, false) = bob.next().await {
                assert_eq!(id, ALICE);
                break;
            }
        }
        bob.until(|s| !s.library_browsing && s.library_activity.is_none())
            .await;
        assert!(source.starts_with("http://127.0.0.1:"));
        let client = http().unwrap();
        let resp = client
            .get(&source)
            .header("Range", "bytes=333-215555")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 206);
        assert_eq!(&resp.bytes().await.unwrap()[..], &bytes[333..=215555]);
        // The first HTTP range ends before the final block. Only a ready
        // player triggers read-ahead, even if it is paused. Replace the
        // host's bytes to prove a later seek comes from the guest buffer.
        progress.set_player(true, 10_000);
        timeout(Duration::from_secs(5), async {
            while progress.until_ms(0, 10_000) != Some(10_000) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("file was not buffered to its end");
        std::fs::write(file.path(), vec![0; bytes.len()]).unwrap();
        let replay = client
            .get(&source)
            .header("Range", "bytes=32767-")
            .send()
            .await
            .unwrap();
        assert_eq!(replay.status(), 206);
        assert_eq!(&replay.bytes().await.unwrap()[..], &bytes[32767..]);
        std::fs::write(file.path(), &bytes).unwrap();
        let snapshot = bob.until(|s| s.media.is_some()).await;
        let playback = snapshot.playback.unwrap();
        assert!(!playback.playing && playback.wants_playback());
        alice
            .send(Command::Send(Wire::new("tracks").with(
                &json!({"mediaId":playback.media_id, "audio":{"index":2}}),
            )))
            .await;
        bob.until(|s| s.tracks.is_some()).await;
        bob.send(Command::Send(Wire::new("tracks").with(
            &json!({"mediaId":playback.media_id, "subtitles":{"index":-1}}),
        )))
        .await;
        let tracks = alice
            .until(|s| s.tracks.as_ref().is_some_and(|t| t.revision == 2))
            .await
            .tracks
            .unwrap();
        assert_eq!(tracks.audio.unwrap().index, 2);
        assert_eq!(tracks.subtitles.unwrap().index, -1);
        alice
            .send(Command::Send(Wire::new("queue").with(&["First", "Second"])))
            .await;
        assert_eq!(
            bob.until(|s| s.queue.as_ref().is_some_and(|q| q.len() == 2))
                .await
                .queue
                .unwrap(),
            ["First", "Second"]
        );
        let subtitle = tempfile::NamedTempFile::with_suffix(".srt").unwrap();
        let data = b"1\n00:00:00,000 --> 00:00:01,000\nA subtitle.\n";
        std::fs::write(subtitle.path(), data).unwrap();
        alice
            .send(Command::Subtitle(
                playback.media_id.clone(),
                subtitle.path().to_owned(),
            ))
            .await;
        let (url, asset_id) = loop {
            if let Update::Assets(assets) = bob.next().await
                && let Some((asset_id, _, url)) = assets.first()
            {
                break (url.clone(), asset_id.clone());
            }
        };
        assert!(url.starts_with("http://127.0.0.1:"));
        assert_eq!(
            &client.get(url).send().await.unwrap().bytes().await.unwrap()[..],
            data
        );
        assert_eq!(
            bob.until(|s| s.tracks.as_ref().is_some_and(|t| t.revision == 3))
                .await
                .tracks
                .unwrap()
                .subtitles
                .unwrap()
                .asset_id,
            Some(asset_id)
        );
        alice.send(Command::Send(playback.ready(true))).await;
        bob.send(Command::Send(playback.ready(true))).await;
        bob.until(|s| s.playback.as_ref().is_some_and(|p| p.playing))
            .await;
        bob.send(Command::Send(Wire::new("playback").with(&Playback {
            media_id: playback.media_id,
            position_ms: 3500,
            playing: false,
            seek: true,
            ..Default::default()
        })))
        .await;
        alice
            .until(|s| {
                s.playback
                    .as_ref()
                    .is_some_and(|p| !p.wants_playback() && p.position_ms == 3500 && p.seek)
            })
            .await;
        bob.send(Command::Start(path.clone(), "From Bob".into(), 0))
            .await;
        assert_eq!(bob.opened().await, path);
        let second = alice.opened().await;
        let response = client
            .get(&second)
            .header("Range", "bytes=-117")
            .send()
            .await
            .unwrap();
        assert_eq!(
            &response.bytes().await.unwrap()[..],
            &bytes[bytes.len() - 117..]
        );
        assert!(client.get(&source).send().await.is_err());
        fixture.abort();
        for client in [&alice, &bob] {
            loop {
                match client.updates.recv().await.unwrap() {
                    Update::Status(s) if s.starts_with("Room service is offline.") => break,
                    Update::Ended(reason) => {
                        panic!("Lost established peer after discovery stopped: {reason}")
                    }
                    _ => {}
                }
            }
        }
        let bytes_after = client
            .get(&second)
            .header("Range", "bytes=99-499")
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(&bytes_after[..], &bytes[99..=499]);
    })
    .await
    .expect("two-client test timed out");
}

#[tokio::test]
async fn reconnect_reuses_membership_and_paused_media_then_stops_on_rejection() {
    timeout(Duration::from_secs(14), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (client, mut old) = tokio::join!(Client::new(&address,true),welcome(&listener,ALICE));
        let roster = |id:&str| Wire::new("snapshot").with(&json!({"people":[{"id":id,"name":"Alice","isHost":true,"approved":true}],"epoch":1,"name":"Test room"}));
        write(&mut old,roster(ALICE)).await;
        let file = tempfile::NamedTempFile::with_suffix(".mkv").unwrap();
        std::fs::write(file.path(), b"offline").unwrap();
        let path = file.path().to_string_lossy().into_owned();
        client.send(Command::Start(path.clone(), "Offline".into(), 500)).await;
        assert_eq!(client.opened().await,path);
        let mut state = client.until(|s|s.media.is_some()).await.playback.unwrap();
        state.playing=false;
        state.position_ms=4700;
        client.send(Command::Send(Wire::new("playback").with(&state))).await;
        client.until(|s|s.playback.as_ref().is_some_and(|p| !p.wants_playback())).await;
        drop(old);
        let (mut new, request) = enter(&listener).await;
        assert_eq!(request["room"],CODE);
        assert_eq!(request["key"],KEY);
        assert_eq!(request["roomName"],"Test room");
        write(&mut new,Wire::new("welcome").with(&json!({"room":CODE,"peer":BOB,"host":true,"owner":true,"iceServers":[],"forceRelay":false,"hostKey":KEY}))).await;
        write(&mut new,roster(BOB)).await;
        loop {
            match client.updates.recv().await.unwrap() {
                Update::State(_,s,_) if s.host()==Some(BOB) => {
                    let p=s.playback.unwrap();
                    assert_eq!(p.media_id,state.media_id);
                    assert_eq!(p.position_ms,4700);
                    assert!(!p.playing && !p.wants_playback());
                    break;
                }
                Update::Ended(reason) =>panic!("{reason}"),
                Update::Stop|Update::Open{..}=>panic!("reopened the same video"),
                _=>{}
            }
        }
        drop(new);
        let (mut gone, _) = enter(&listener).await;
        write(&mut gone, Wire::new("closed").with_text("Room removed")).await;
        while let Ok(update)=client.updates.recv().await{
            if let Update::Ended(reason)=update {assert_eq!(reason,"Room removed"); return;}
        }
        panic!("no final refusal")
    }).await.expect("failed to rejoin");
}

#[tokio::test]
async fn slow_conversion_opens_the_original_after_one_startup_wait() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("slow.mkv");
    std::fs::write(&path, b"fixture video").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let fixture = tokio::spawn(service(listener));
    let alice = Client::new(&address, true).await;
    let bob = Client::new(&address, false).await;
    bob.until(|s| s.host() == Some(ALICE)).await;
    alice.send(Command::Quality("480p")).await;
    let start = Instant::now();
    alice
        .send(Command::Start(
            path.to_str().unwrap().into(),
            "Slow".into(),
            0,
        ))
        .await;
    let initial = bob.until(|s| s.media.is_some()).await;
    assert!(initial.stream.as_ref().is_some_and(|s| s.preparing));
    // Keep changing the selection within the encoder debounce. No external
    // tools or platform-specific slow files are needed for this case.
    let mut change = tokio::time::interval(Duration::from_millis(80));
    let mut quality = "720p";
    timeout(Duration::from_secs(9), async {
        loop {
            tokio::select! {
                _ = alice.next() => {}
                _ = change.tick() => {
                    alice.send(Command::Quality(quality)).await;
                    quality = if quality == "720p" { "480p" } else { "720p" };
                }
                update = bob.next() => match update {
                    Update::Open { converted, source, .. } => {
                        assert!(start.elapsed() >= Duration::from_secs(5));
                        assert!(!converted);
                        assert!(source.ends_with("video.mkv"));
                        break;
                    }
                    Update::Stop => panic!("stopped while waiting for conversion"),
                    _ => {}
                }
            }
        }
    })
    .await
    .expect("each change restarted the startup wait");
    fixture.abort();
}

#[tokio::test]
async fn converted_video_and_sidecar_over_loopback() {
    // Smaller FFmpeg distributions may lack libass or a software encoder.
    let Ok(tool) = conversion::ffmpeg() else {
        return;
    };
    for (flag, feature) in [("-filters", " subtitles "), ("-encoders", " libx264 ")] {
        let listing = std::process::Command::new(&tool)
            .args(["-hide_banner", flag])
            .output()
            .unwrap();
        if !String::from_utf8_lossy(&listing.stdout).contains(feature) {
            return;
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("A [sample], 映画.avi");
    let subtitle = video.with_extension("en.srt");
    let text = b"1\n00:00:04,000 --> 00:00:05,000\nTest subtitle\n";
    std::fs::write(&subtitle, text).unwrap();
    let status = std::process::Command::new(&tool)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=black:size=320x180:rate=24",
            "-t",
            "5.25",
            "-c:v",
            "rawvideo",
            "-threads",
            "1",
        ])
        .arg(&video)
        .status()
        .unwrap();
    assert!(status.success());
    timeout(Duration::from_secs(40), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let fixture = tokio::spawn(service(listener));
        let alice = Client::new(&address, true).await;
        let bob = Client::new(&address, false).await;
        bob.until(|s| s.host() == Some(ALICE)).await;
        alice
            .send(Command::Start(
                video.to_str().unwrap().into(),
                "Sample".into(),
                4250,
            ))
            .await;
        let assets = loop {
            if let Update::Assets(assets) = alice.next().await {
                break assets;
            }
        };
        assert_eq!(assets.len(), 1);
        assert_eq!(assets[0].2, subtitle.to_str().unwrap());
        let original_progress = loop {
            if let Update::Buffer(progress) = bob.next().await {
                break progress;
            }
        };
        let original = bob.opened().await;
        original_progress.set_player(true, 5250);
        let media = bob.until(|s| s.media.is_some()).await.media.unwrap();
        assert!(
            !serde_json::to_string(&media)
                .unwrap()
                .contains(dir.path().file_name().unwrap().to_str().unwrap())
        );
        alice.send(Command::Subtitle(media.id, subtitle)).await;
        let selected = bob.until(|s| s.tracks.is_some()).await;
        assert_eq!(selected.media.unwrap().subtitles.unwrap().len(), 1);
        assert_eq!(
            selected
                .tracks
                .unwrap()
                .subtitles
                .unwrap()
                .asset_id
                .as_deref(),
            Some(assets[0].0.as_str())
        );
        alice.send(Command::Quality("480p")).await;
        let progress = loop {
            match bob.next().await {
                // WPF closes the original and reports buffering on this notice.
                Update::State(_, state, _) => assert!(
                    !state.stream.is_some_and(|stream| stream.preparing),
                    "a quality change must not tell viewers to stop the original"
                ),
                Update::Buffer(progress) => break progress,
                _ => {}
            }
        };
        // The paused guest needs the probe piece and the exact pause
        // position before handing over. Neither should depend on an HTTP
        // request from its decoder to start the conversion.
        let playlist = loop {
            if let Update::Open {
                source,
                position_ms: start,
                playing,
                prepared,
                converted,
                ..
            } = bob.next().await
            {
                assert!(converted);
                assert!(prepared.is_some());
                assert_eq!((start, playing), (4250, false));
                break source;
            }
        };
        timeout(Duration::from_secs(1), async {
            while progress.until_ms(0, 5250) != Some(5250) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the switch did not prefetch the paused segment");
        assert!(
            playlist.ends_with("video.m3u8"),
            "conversion fell back to the original"
        );
        let client = http().unwrap();
        let list = client
            .get(&playlist)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            list.ends_with("#EXTINF:4.000,\n0.ts\n#EXTINF:1.250,\n1.ts\n#EXT-X-ENDLIST\n"),
            "{list}"
        );
        let base = playlist.strip_suffix("video.m3u8").unwrap();
        assert_eq!(
            client
                .get(format!("{base}2.ts"))
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
        let first = client
            .get(format!("{base}0.ts"))
            .header("Range", "bytes=0-187")
            .send()
            .await
            .unwrap();
        assert_eq!(first.bytes().await.unwrap().len(), 188);
        progress.set_player(true, 5250);
        timeout(Duration::from_secs(8), async {
            while progress.until_ms(0, 5250) != Some(5250) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("converted video was not buffered to its end");
        for n in [1, 0] {
            let url = format!("{base}{n}.ts");
            let bytes = client
                .get(&url)
                .send()
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap();
            assert!(!bytes.is_empty() && bytes.len().is_multiple_of(188));
            assert!(bytes.chunks(188).all(|p| p[0] == 0x47));
            // A black video has no bright pixels until the sidecar starts
            // at t=4. Decode each piece independently, in seek order.
            let piece = dir.path().join(format!("{n}.ts"));
            std::fs::write(&piece, &bytes).unwrap();
            let frame = std::process::Command::new(&tool)
                .args(["-nostdin", "-v", "error", "-i"])
                .arg(piece)
                .args([
                    "-frames:v",
                    "1",
                    "-pix_fmt",
                    "gray",
                    "-f",
                    "rawvideo",
                    "pipe:1",
                ])
                .output()
                .unwrap();
            assert!(frame.status.success());
            assert_eq!(frame.stdout.len(), 320 * 180);
            assert_eq!(frame.stdout.iter().any(|pixel| *pixel > 100), n == 1);
            let partial = client
                .get(&url)
                .header("Range", "bytes=180-198")
                .send()
                .await
                .unwrap();
            assert_eq!(partial.status(), 206);
            assert_eq!(&partial.bytes().await.unwrap()[..], &bytes[180..199]);
        }
        assert!(client.get(original).send().await.is_err());
        alice.send(Command::Quality("original")).await;
        let sidecars = loop {
            if let Update::Assets(assets) = bob.next().await {
                break assets;
            }
        };
        assert_eq!(
            &client
                .get(&sidecars[0].2)
                .send()
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap()[..],
            text
        );
        loop {
            if let Update::Open {
                source, converted, ..
            } = bob.next().await
            {
                assert!(!converted);
                assert!(source.ends_with("video.avi"));
                break;
            }
        }
        fixture.abort();
    })
    .await
    .expect("converted video timed out");
}
