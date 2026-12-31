use super::*;

pub(super) fn target(folder: &Path) -> Result<Update> {
    let db = Library::open(folder)?;
    db.set_setting("phoneRemote", "on")?;
    let host = Arc::new(Host::load(db, folder.to_owned(), ui::sync_channel(4).0)?);
    Ok(Update {
        host,
        id: "a".repeat(32),
        session: "b".repeat(32),
        address: "192.168.4.2".parse()?,
        request: CheckRequest::default(),
    })
}

#[tokio::test]
async fn tv_update_ignores_old_settings_without_a_manage_tv_profile() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut check = target(dir.path())?;
    let id = &check.id;
    let old = dir.path().join(format!("{id}.json"));
    let contents = b"unreadable old setup";
    fs::write(&old, contents).await?;
    let updates = &check.host.updates;
    updates.report_version(id, "1.2.3");
    check.check_enrollment(dir.path(), "1.2.3").await.unwrap();
    assert!(updates.devices.lock().unwrap()[id].status.is_none());
    updates.request(id);
    check.request = updates
        .reserve(id, &json!({"manualUpdateReady":true}))
        .unwrap()
        .1;
    check.check_enrollment(dir.path(), "1.2.3").await.unwrap();
    let status = updates.devices.lock().unwrap()[id].status.clone().unwrap();
    assert!(status.contains("Manage TV"));
    assert_eq!(fs::read(old).await?, contents);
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
        assert_eq!(message["manual"], false);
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
fn tv_checks_serialize_and_throttle_until_requested() {
    let updates = Updates::default();
    let idle = json!({"idle":true});
    let permit = updates.reserve("tv", &idle).unwrap();
    assert!(updates.reserve("other", &idle).is_none());
    drop(permit);
    assert!(updates.reserve("tv", &idle).is_none());
    updates.request("tv");
    assert!(updates.reserve("tv", &idle).is_some());
}

#[test]
fn only_an_explicit_request_can_use_a_recently_active_tv_library() {
    let updates = Updates::default();
    let open = json!({"idle":false,"manualUpdateReady":true});
    let idle = json!({"idle":true});
    assert!(updates.reserve("tv", &open).is_none());
    updates.request("tv");
    for report in [
        json!({"idle":false}),
        json!({"idle":false,"manualUpdateReady":false}),
        json!({"manualUpdateReady":"true"}),
    ] {
        assert!(updates.reserve("tv", &report).is_none());
    }
    let busy = updates.reserve("other", &idle).unwrap();
    assert!(updates.reserve("tv", &open).is_none());
    drop(busy);
    let (slot, request) = updates.reserve("tv", &open).unwrap();
    assert!(request.manual);
    drop(slot);
    updates.devices.lock().unwrap().get_mut("tv").unwrap().next = None;
    assert!(updates.reserve("tv", &open).is_none());
    assert!(!updates.reserve("tv", &idle).unwrap().1.manual);
}
