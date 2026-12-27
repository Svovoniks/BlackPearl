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
    let mut offer = Release::verify(&manifest, None, KEY, "private", "0.3.195").unwrap();
    assert_eq!(offer.version, "1.2.3");
    assert!(Release::verify(&manifest, None, KEY, "other", "0.3.195").is_err());
    assert!(Release::verify(&manifest, None, KEY, "private", "0.3.194").is_err());
    assert!(
        Release::verify(
            &signed(&format!("{PAYLOAD} ")),
            None,
            KEY,
            "private",
            "0.3.195"
        )
        .is_err()
    );
    let mut key = pem::parse(KEY).unwrap();
    let mut bytes = key.contents().to_owned();
    bytes[100] ^= 1;
    key = pem::Pem::new(key.tag(), bytes);
    assert!(Release::verify(&manifest, None, &pem::encode(&key), "private", "0.3.195").is_err());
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

#[test]
fn tv_enrollment_requires_explicit_unmixed_builtin_and_https() {
    let mut fields = json!({
        "Address":"192.168.4.2", "Feed":"https://example.org/release.json",
        "Channel":"private", "PublicKey":KEY, "Transport":"builtin",
        "FeedKey":STANDARD.encode([42;32]),
    });
    let parse = |fields: &Value| {
        let enrollment: Enrollment = serde_json::from_value(fields.clone()).unwrap();
        enrollment.transport(&feed_url(&enrollment.feed)?)
    };
    assert!(matches!(parse(&fields), Ok(Transport::Builtin(_))));
    let dir = tempfile::tempdir().unwrap();
    let local = Url::from_file_path(dir.path().join("manifest.json")).unwrap();
    for change in [
        json!({"Transport":null}),
        json!({"Transport":"auto"}),
        json!({"Tizen":""}),
        json!({"Sdb":"sdb"}),
        json!({"FeedKey":null}),
        json!({"FeedKey":"?"}),
        json!({"FeedKey":STANDARD.encode([0;31])}),
        json!({"FeedKey":STANDARD.encode([0;33])}),
        json!({"Feed":local.as_str()}),
    ] {
        let mut invalid = fields.clone();
        invalid
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        assert!(parse(&invalid).is_err());
    }
    fields["Transport"] = Value::Null;
    fields["Feed"] = json!(local.as_str());
    fields["Tizen"] = json!("tizen");
    fields["Sdb"] = json!("sdb");
    assert!(parse(&fields).is_err());
    fields["FeedKey"] = Value::Null;
    assert!(matches!(parse(&fields), Ok(Transport::Sdk { .. })));
    fields["Tizen"] = json!("");
    assert!(parse(&fields).is_err());
}

// A synthetic .NET TvRelease, signed by a discarded fixture key. The encrypted
// WGT uses System.Security.Cryptography.AesGcm and a test key of 32 x 0x2a.
#[test]
fn tv_builtin_opens_dotnet_widget_only_with_matching_format_key_tag_and_digest() {
    const FIXTURE_PEM: &str = "-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAv73UfZNBC4eMGrqk+ld6
MLI8vpC933U50GR6/O4iY+KTjiz35CDWq+x1Ex358bIlOx/n18A+c/yT1hJMeZ8Z
X6vgYnsvxkvZ3lggME4Gy7VCT3NPOhT8PbEYlsVayJgQhdc910GrfAwIcX1YgX8N
x6fN8fDNgK8S9sWhAt8VwtSyhjLeBzA1f/1WUeBxpA1PZ3CxAbUZYfr8w/sR1gBo
5lR6zabYii6r767Xi5iGBbzHrSrpKDYLvYfK/IO4WHfebrEhm86PHStHQbrOnCwM
kV2awDVa1ZX9P3STYT3IbdEN1NrP5ss0LD4p/HP+Px5NedZdVuDg5Zwb9QMfFogQ
SwIDAQAB
-----END PUBLIC KEY-----";
    let manifest = serde_json::to_vec(&json!({
        "payload":"eyJBcHBJZCI6IkJQZWFybFRWMDEuQmxhY2tQZWFybCIsIkNoYW5uZWwiOiJwcml2YXRlIiwiVmVyc2lvbiI6IjEuMi4zIiwiTWluSG9zdCI6IjAuMy4xOTYiLCJFeHBpcmVzIjoiMjEwMC0wMS0wMVQwMDowMDowMCswMDowMCIsIlBhY2thZ2UiOiJCbGFja1BlYXJsLTEuMi4zLndndC5lbmMiLCJTaGEyNTYiOiJCRDk1NDM5NkY3MDE2OEJGRjU4NkExNDU2NUY0RDVEMDJGOTc1MzlDMTJGN0ExQ0NBNDA0NTM1RTczRDMwRkRBIiwiRW5jcnlwdGVkIjp0cnVlfQ==",
        "signature":"F+0AAFrqtE+Pja2rTMzqymf6K6FJCYIuxHLxhRShhNmL+0Dzgo49caicEihMmCfZV6+1B/1i1i31jsScqDovxlepClOG5mUmK3Hl520o8DI4ZlXZvAGTEUZRglEpPIBeMxvEnb3jPyh7/d/Qp3qpDexNn8KH/EVdyTERn9O4eg/WgpWlSyKjbMz0kajKaWDOGQurdqdR9uG7ujP4VxZcpqp9o6wxMz1TDYcBRPH/qkt0sgQIEYS8TSKkwiZ3MzzkchBz94eIVvAxFTxJ1YoIvmXJdxY6dE3ZyLFlbLYDG5Be0jBumCTN1vg9NQwIDDuNuRPXdWfaKiqpzr3+vnN7rQ=="
    })).unwrap();
    let blob = STANDARD.decode("rWEFrkWkwpyZSknvPYpYrO655dGRjN75RvqCO1tS5ajJiKGMJ74SvQbz0WAUdwYugvcrC8Ta+BUY/OVIMmSL1YqqXqwNpmBX8A3bzfJas5NYnCfW5/TD6OUiqJgERieK7Q7uDuTiAFYNwvNYwRJ+a6c/UTAqn6WABdlLMGvmcxcNE0oWhocUWq89y1xKfuaesrnIHO7QyQLDseuq83v0PDyVO7AqVUg9gvTzRUtPACeg9MXqwemqPxE8zrPMWr5Tc1lL63KqB6WN35JmQB7JhxYwo7BLWfJdMy9/bJ0NlOdOEK1fH3Focfl4WZCiu6zgDWQEGc7IH2++iZyOLp1NaaHzy/XP0TrKZOfEqgSiwkS7t/jvuHCoJDbCy+7Qm9Hw4TtpXwWQaXgT88f71wpbAArLGOy/LWsyvrrIcPFFP3wrzWmQAeyGLlNGePDfCcWdXora++D3gNPdfxcP6WIPRJS0iOZJ1wLXl+EaueuGZxspziF8dnpW5Ltd8jq8fhr6CZcANIFYA8BPxn+fafBmsTkPCWFbtEJOL3nTQGISpVEk/Uakd+X1OH9+TR6/78Ahf19WNIJCZ3tYYar7B/W32hLZn/Dnt2moCkqGM2upYMkaMhXqC4abt0Aq2wJUMDv20h6SELwqZlCnQjL48PGAahSzUfuhkD501tdhGUIi91+YbMg=").unwrap();
    let mut offer = Release::verify(&manifest, None, FIXTURE_PEM, "private", "0.3.196").unwrap();
    let builtin = Transport::Builtin(Zeroizing::new([42; 32]));
    let sdk = Transport::Sdk {
        tizen: "tizen".into(),
        sdb: "sdb".into(),
    };
    assert_eq!(offer.download_limit(&builtin), Ok(WIDGET_LIMIT + HEADER));
    let plain = offer.open_package(blob.clone(), &builtin).unwrap();
    assert!(plain.starts_with(b"PK"));
    assert_eq!(plain.len() + HEADER, blob.len());
    assert!(offer.open_package(blob.clone(), &sdk).is_err());
    assert!(offer.open_package(plain.clone(), &builtin).is_err());
    assert!(
        offer
            .open_package(blob.clone(), &Transport::Builtin(Zeroizing::new([41; 32])))
            .is_err()
    );
    assert!(
        offer
            .open_package(blob[..HEADER].to_vec(), &builtin)
            .is_err()
    );
    for index in [0, 12, HEADER, blob.len() - 1] {
        let mut corrupt = blob.clone();
        corrupt[index] ^= 1;
        assert!(offer.open_package(corrupt, &builtin).is_err());
    }
    offer.package = "BlackPearl-1.2.3.wgt".into();
    assert!(offer.validate("private", "0.3.196").is_err());
    offer.encrypted = false;
    offer.validate("private", "0.3.196").unwrap();
    assert_eq!(offer.download_limit(&sdk), Ok(WIDGET_LIMIT));
    assert!(offer.open_package(plain.clone(), &builtin).is_err());
    assert_eq!(offer.open_package(plain.clone(), &sdk).unwrap(), plain);
    offer.encrypted = true;
    offer.sha256 = "0".repeat(64);
    assert!(offer.open_package(blob, &builtin).is_err());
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
    let feed = Feed::new(feed).unwrap();
    assert!(feed.read(feed.0.clone(), 3).await.is_err());
    assert_eq!(feed.read(feed.0.clone(), 4).await.unwrap().0, [0, 1, 2, 3]);
}

pub(super) fn target(folder: &Path) -> Result<Update> {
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
    assert!(status().contains("Choose Manage TV"));
    let config = dir.path().join(format!("{}.json", update.id));
    let feed = dir.path().join("feed.json");
    let mut enrollment = json!({"address":"192.168.4.3","feed":Url::from_file_path(&feed).unwrap().as_str(),
        "channel":"private","publicKey":KEY,"tizen":"tizen","sdb":"sdb"});
    fs::write(&config, enrollment.to_string()).await?;
    run().await.unwrap();
    assert!(status().contains("address changed"));
    enrollment["address"] = json!(update.address);
    fs::write(config, enrollment.to_string()).await?;
    let receipt = dir.path().join(format!("{}.installed", update.id));
    fs::write(&receipt, "1.2.4").await?;
    run().await.unwrap();
    assert!(status().contains("Installer reported 1.2.4"));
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

#[tokio::test]
async fn tv_builtin_stages_before_idle_and_only_authorizes_the_same_session() -> Result<()> {
    use tokio::io::{AsyncWriteExt, duplex, split};
    let dir = tempfile::tempdir()?;
    let update = target(dir.path())?;
    let widget = widget(CONFIG, "fixture");
    for disconnect in [false, true] {
        let mut rx = update.host.test_tv(&update.id, &update.session);
        let (host, mut helper) = duplex(64);
        let (output, input) = split(host);
        let staged = update.stage_builtin(input, output, "1.2.3", &widget);
        let remote = async {
            let len = helper.read_u32_le().await.unwrap() as usize;
            assert_eq!(len, widget.len());
            let mut bytes = vec![0; len];
            helper.read_exact(&mut bytes).await.unwrap();
            assert_eq!(bytes, widget);
            assert!(rx.try_recv().is_err());
            helper.write_all(b"STAGED").await.unwrap();
            let msg = rx.recv().await.unwrap();
            assert_eq!(msg["type"], "tv-prepare");
            if disconnect {
                update.host.tv.disconnect(&update.id, &update.session);
            }
            update.host.updates.on_ready(
                &update.id,
                &update.session,
                msg["nonce"].as_str().unwrap(),
            );
            let mut reply = Vec::new();
            helper.read_to_end(&mut reply).await.unwrap();
            reply
        };
        let (authorized, reply) = timeout(Duration::from_secs(2), async {
            tokio::join!(staged, remote)
        })
        .await?;
        assert_eq!(authorized, Ok(!disconnect));
        if disconnect {
            assert!(reply.is_empty());
        } else {
            assert_eq!(reply, b"INSTALL");
        }
    }
    let mut rx = update.host.test_tv(&update.id, &update.session);
    let mut bytes = Vec::new();
    assert_eq!(
        update
            .stage_builtin(&mut bytes, &b"FAILED"[..], "1.2.3", &widget)
            .await,
        Err(INSTALLER)
    );
    assert!(rx.try_recv().is_err());
    assert_eq!(bytes.len(), widget.len() + 4);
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
    assert!(sdk_result(true, "Not successfully installed", true).is_err());
}

#[test]
fn tv_github_feed_follows_only_the_pinned_release_path() {
    let manifest = signed(PAYLOAD);
    let verify = |tag| Release::verify(&manifest, Some(tag), KEY, "private", "0.3.197");
    let offer = verify("1.2.3").unwrap();
    assert!(verify("1.2.4").is_err());
    let tagged = format!("{TAGGED}1.2.3/manifest.json");
    let asset = format!("https://release-assets.githubusercontent.com{ASSETS}fixture?token=test");
    for url in [LATEST, PREVIOUS] {
        let feed = Feed::new(feed_url(url).unwrap()).unwrap();
        assert_eq!(feed.0.as_str(), LATEST);
        let (manifest, tag) = feed.redirect(&feed.0, &tagged).unwrap();
        assert_eq!(tag.as_deref(), Some(offer.version.as_str()));
        let (cdn, _) = feed.redirect(&manifest, &asset).unwrap();
        assert!(feed.redirect(&cdn, &asset).is_err());
        let widget = feed.package(&offer).unwrap();
        assert_eq!(widget.as_str(), format!("{TAGGED}1.2.3/{}", offer.package));
        assert_eq!(feed.redirect(&widget, &asset).unwrap().0, cdn);
        assert!(feed.redirect(&widget, &tagged).is_err());
        for bad in [
            tagged.replace("1.2.3", "1.2"),
            tagged.replace("manifest.json", "other.json"),
            tagged.replace("BlackPearlTizen", "Other"),
            asset.replace("1512847295", "123"),
            asset.replace(".com/", ".com.example.org/"),
            asset.replace(".com/", ".com:123/"),
            asset.replace("https:", "http:"),
            asset.replace("https://", "https://user@"),
            format!("{asset}#fragment"),
            "/elsewhere".to_owned(),
        ] {
            assert!(feed.redirect(&feed.0, &bad).is_err(), "{bad}");
        }
    }
    let custom = Feed::new(feed_url("https://example.org/private/manifest.json").unwrap()).unwrap();
    assert!(custom.redirect(&custom.0, &asset).is_err());
    assert_eq!(
        custom.package(&offer).unwrap().as_str(),
        format!("https://example.org/private/{}", offer.package)
    );
}
