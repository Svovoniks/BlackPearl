use super::*;
use std::io::Write;

// Synthetic signed payload in the .NET serializer's format. The corresponding
// private key is discarded. These values never identify a real enrollment.
const KEY: &str = "-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA2QbBdHCukataFYHBHJt8
ZBvuG9IkpydiuJw4AcTnu4snv/dB97TNgCyShXn8i+RS3PKUExVGUyRfsAP4C3Ws
sl/fFYo592/mBQN8Z5vYkxghtdcPZVHx1cPBDw7jlvhQOa/UzzfmCWKt9dq2Ax+l
n26irBJmOcQPntZo85SyB9OZxcefWclm7P1VzYa4ACemsVwhMpLVgdszkAAzmf6T
zKAhEUABz6Lzt2UoaSQYZ4EN6w2tvYYuDY/fEe5wf8tLxeNTzwNT+Lc9QP4Z217O
ZSCV35Qo67jobO5F1/GVwdZVhouSl1/Ya9KxHvRsThrAVuCP7YszKjiq2SPgL2P9
0QIDAQAB
-----END PUBLIC KEY-----";
const PAYLOAD: &str = r#"{"AppId":"BPearlTV01.BlackPearl","Channel":"private","Version":"1.2.3","MinHost":"0.3.195","Expires":"2100-01-01T00:00:00+00:00","Package":"BlackPearl-1.2.3.wgt","Sha256":"0000000000000000000000000000000000000000000000000000000000000000"}"#;
const SIGNATURE: &str = "dBJQ98zZ1XFTUEPVUdXUh1klgEv0mm/KwK/RUE19hnLXVZRPBIoS7YdXdVjPW5ug/YbUIheJCHqBAv684NzXFUek0aPTwQYyARi7X4rZ8QSacRnK+uU2M/xTP1dp5ipSDYu8i2ced3yGpM1JTfsxSAlo8z/XFXxMwfdyhfC5UBvcggGSFAbEi3dyLYkmA8BN+OXkn51YcMVUBscwGGtOdwEm0NIS9x/Rje0gddeSsDK0jMf1vXjPAIduG+SyTDtaWP5AMQcjbneDKtQF/ficrvETUGjNBXr/G7QzHW2WfbOq2xcqPj8YBtKYDYwfcwpBIQscD3BonusWgqXluJFLcQ==";

fn signed(text: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"payload":STANDARD.encode(text), "signature":SIGNATURE})).unwrap()
}

#[test]
fn tv_release_verifies_the_signed_bytes_key_and_host() {
    let manifest = signed(PAYLOAD);
    let mut offer = Release::verify(&manifest, KEY, "private", "0.3.195").unwrap();
    assert_eq!(offer.version, "1.2.3");
    assert!(Release::verify(&manifest, KEY, "other", "0.3.195").is_err());
    assert!(Release::verify(&manifest, KEY, "private", "0.3.194").is_err());
    assert!(Release::verify(&signed(&format!("{PAYLOAD} ")), KEY, "private", "0.3.195").is_err());
    let mut key = pem::parse(KEY).unwrap();
    let mut bytes = key.contents().to_owned();
    bytes[100] ^= 1;
    key = pem::Pem::new(key.tag(), bytes);
    assert!(Release::verify(&manifest, &pem::encode(&key), "private", "0.3.195").is_err());
    offer.expires = Utc::now();
    assert!(offer.validate("private", "0.3.195").is_err());
    offer.expires = Utc::now() + chrono::Duration::days(1);
    offer.package = "../BlackPearl-1.2.3.wgt".to_owned();
    assert!(offer.validate("private", "0.3.195").is_err());
    for invalid in [
        "1.0",
        "1.2.3.4",
        "1.02.3",
        "+1.2.0",
        "0.1.2 ",
        "1.2.-1",
        "9999999999.0.1",
    ] {
        assert!(version(invalid).is_err());
    }
}

const CONFIG: &str = r#"<widget xmlns:tizen="http://tizen.org/ns/widgets" version="1.2.3"><tizen:application id="BPearlTV01.BlackPearl" package="BPearlTV01"/></widget>"#;

fn widget(config: &str, signature: &str) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, text) in [
        ("config.xml", config),
        ("author-signature.xml", "fixture"),
        ("signature1.xml", signature),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[test]
fn tv_widget_requires_exact_bytes_signatures_and_namespace() {
    let mut offer: Release = serde_json::from_str(PAYLOAD).unwrap();
    let package = widget(CONFIG, "fixture");
    offer.sha256 = format!("{:x}", Sha256::digest(&package));
    offer.validate_widget(&package).unwrap();
    assert!(
        offer
            .validate_widget(&package[..package.len() - 1])
            .is_err()
    );
    for bad in [
        widget(CONFIG, ""),
        widget(&CONFIG.replace("1.2.3", "1.2.2"), "fixture"),
        widget(&CONFIG.replace("BPearlTV01", "OtherApp"), "fixture"),
        widget(&CONFIG.replace("tizen.org", "example.org"), "fixture"),
        widget(&format!("<!DOCTYPE widget>{CONFIG}"), "fixture"),
        widget(
            &format!("{}{CONFIG}", " ".repeat(MANIFEST_LIMIT)),
            "fixture",
        ),
    ] {
        offer.sha256 = format!("{:X}", Sha256::digest(&bad));
        assert!(offer.validate_widget(&bad).is_err());
    }
}

#[tokio::test]
async fn tv_feed_requires_local_file_or_https_and_limits_bytes() {
    for invalid in [
        "http://example.org/feed",
        "https://test@example.org/feed",
        "https://example.org/feed#other",
        "file://example.org/path",
        "file:////example.org/path",
        "ftp://example.org/path",
    ] {
        assert!(feed_url(invalid).is_err(), "{invalid}");
    }
    assert!(feed_url("https://example.org/private/release.json").is_ok());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("feed");
    let feed = feed_url(Url::from_file_path(&path).unwrap().as_str()).unwrap();
    fs::write(path, [0, 1, 2, 3]).await.unwrap();
    assert!(read_feed(feed.clone(), 3).await.is_err());
    assert_eq!(read_feed(feed, 4).await.unwrap(), [0, 1, 2, 3]);
}

fn target(folder: &Path) -> Result<Update> {
    let db = Library::open(folder)?;
    db.set_setting("phoneRemote", "on")?;
    let host = Arc::new(Host::load(db, folder.to_owned(), ui::sync_channel(4).0)?);
    Ok(Update {
        host,
        id: "a".repeat(32),
        session: "b".repeat(32),
        address: "192.168.4.2".parse()?,
    })
}

#[tokio::test]
async fn tv_update_requires_local_enrollment_and_obeys_install_receipt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let update = target(dir.path())?;
    let status = || {
        update.host.updates.devices.lock().unwrap()[&update.id]
            .status
            .clone()
            .unwrap()
    };
    let run = || update.run(dir.path(), "1.2.3");
    update.host.updates.request(&update.id);
    run().await.unwrap();
    assert!(status().contains("Set up private updates"));
    let config = dir.path().join(format!("{}.json", update.id));
    let feed = dir.path().join("feed.json");
    let mut enrollment = json!({"address":"192.168.4.3","feed":Url::from_file_path(&feed).unwrap().as_str(),
        "channel":"private","publicKey":KEY,"tizen":"","sdb":""});
    fs::write(&config, enrollment.to_string()).await?;
    run().await.unwrap();
    assert!(status().contains("address changed"));
    enrollment["address"] = json!(update.address);
    fs::write(config, enrollment.to_string()).await?;
    let receipt = dir.path().join(format!("{}.installed", update.id));
    fs::write(&receipt, "1.2.4").await?;
    run().await.unwrap();
    assert!(status().contains("SDK reported 1.2.4"));
    fs::write(receipt, "1.2.3").await?;
    fs::write(feed, signed(PAYLOAD)).await?;
    run().await.unwrap();
    assert!(status().contains("Up to date"));
    Ok(())
}

#[tokio::test]
async fn tv_prepare_requires_same_session_and_fresh_nonce() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let update = target(dir.path())?;
    let mut rx = update.host.test_tv(&update.id, &update.session);
    let confirm = async {
        let message = rx.recv().await.unwrap();
        assert_eq!(message["type"], "tv-prepare");
        let nonce = message["nonce"].as_str().unwrap();
        let updates = &update.host.updates;
        updates.on_ready("other", &update.session, nonce);
        updates.on_ready(&update.id, "other", nonce);
        updates.on_ready(&update.id, &update.session, "other");
        assert!(updates.preparing.lock().unwrap().is_some());
        updates.on_ready(&update.id, &update.session, nonce);
    };
    let (ready, _) = tokio::join!(update.prepare(), confirm);
    assert!(ready);
    update.host.tv.disconnect(&update.id, &update.session);
    assert!(!update.prepare().await);
    Ok(())
}

#[test]
fn tv_checks_serialize_throttle_and_require_explicit_sdk_success() {
    let updates = Updates::default();
    let permit = updates.reserve("tv").unwrap();
    assert!(updates.reserve("other").is_none());
    drop(permit);
    assert!(updates.reserve("tv").is_none());
    updates.request("tv");
    assert!(updates.reserve("tv").is_some());
    assert!(sdk_result(true, "connected", false).is_ok());
    assert!(sdk_result(true, "connected", true).is_err());
    assert!(sdk_result(true, "Install completed", true).is_ok());
    assert!(sdk_result(true, "Successfully installed", true).is_ok());
    assert!(sdk_result(false, "Successfully installed", true).is_err());
    assert!(sdk_result(true, "Failed after connecting successfully", true).is_err());
    assert!(sdk_result(true, "Unsuccessfully installed", true).is_err());
}
