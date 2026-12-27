//! Take over the installed WPF app's DesktopIcon on the default Windows profile.
use super::*;

const SETTING: &str = "follow-desktop";

#[derive(Deserialize)]
pub(super) struct State {
    token: String,
    path: PathBuf,
    episodes: Vec<Episode>,
}

#[derive(Deserialize)]
struct Episode {
    show: String,
    season: i32,
    episode: i32,
}

impl State {
    pub(super) fn read(lib: &Library) -> Result<Option<Self>> {
        Ok(lib
            .setting(SETTING)?
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .filter(|old| {
                !old.episodes.is_empty()
                    && old.token.len() == 32
                    && old
                        .token
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            }))
    }

    fn path(&self, desktop: &Path) -> PathBuf {
        desktop.join(shortcut_name(self.episodes.len(), "BlackPearl", "lnk"))
    }

    fn verified(
        &self,
        lib: &Library,
        list: &[Pending],
        desktop: &Path,
        exe: &Path,
        inspect: impl FnOnce(&Path, &Path, &str) -> Result<bool>,
    ) -> Result<Option<Shortcut>> {
        let path = self.path(desktop);
        if self.path != path || !path.try_exists()? {
            return Ok(None);
        }
        let file_hash = fingerprint(&path)?;
        let args = format!(
            r#"--data-dir "{}" blackpearl-downloads:desktop?token={}"#,
            lib.root.display(),
            self.token
        );
        if !inspect(&path, exe, &args)? || fingerprint(&path)? != file_hash {
            return Ok(None);
        }

        // WPF recorded only show/season/episode. Bind each listed episode
        // still pending to its own batch token before Engine::act rechecks it.
        let ids = list
            .iter()
            .filter(|p| {
                self.episodes
                    .iter()
                    .any(|e| p.id.coordinates() == (e.show.as_str(), e.season, e.episode))
            })
            .map(|p| p.id.clone())
            .collect();
        Ok(Some(Shortcut {
            token: self.token.clone(),
            file_hash,
            ids,
            exe: exe.to_owned(),
        }))
    }

    pub(super) fn migrate(
        self,
        lib: &Library,
        list: &[Pending],
        desktop: &Path,
        exe: &Path,
        inspect: impl FnOnce(&Path, &Path, &str) -> Result<bool>,
    ) -> Result<()> {
        let saved = shortcut(lib)?;
        // If migration stopped after saving GPUI's fingerprint, let the normal
        // sync check that fingerprint. Never adopt later edits as the original.
        if saved
            .as_ref()
            .is_none_or(|s| s.ids.len() != self.episodes.len())
            && let Some(old) = self.verified(lib, list, desktop, exe, inspect)?
        {
            if saved.is_none()
                && old.ids.len() == self.episodes.len()
                && old.ids.len() == list.len()
            {
                // Keep the existing link and token when the set is unchanged.
                lib.set_setting(SHORTCUT, &serde_json::to_string(&old)?)?;
            } else {
                fs::remove_file(self.path(desktop))?;
            }
        }
        lib.set_setting(SETTING, "")
    }
}

#[cfg(all(windows, feature = "stable-desktop"))]
pub(super) fn activation(lib: &Library, list: &[Pending], token: &str) -> Result<Option<Shortcut>> {
    let Some(old) = State::read(lib)?.filter(|old| old.token == token) else {
        return Ok(None);
    };
    old.verified(
        lib,
        list,
        &desktop()?,
        &env::current_exe()?,
        windows::wpf_link,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acquisition::background::tests::fixture;
    use serde_json::json;

    fn record(lib: &Library, path: &Path, token: &str) -> Result<()> {
        lib.set_setting(
            SETTING,
            &json!({
                "token":token, "path":path,
                "episodes":[
                    {"show":"test","season":2,"episode":4},
                    {"show":"test","season":2,"episode":3}
                ]
            })
            .to_string(),
        )
    }

    #[test]
    fn upgrade_keeps_the_token_and_binds_both_listed_batches() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let e = fixture(dir.path())?;
        let shortcut_token = uuid::Uuid::new_v4().simple().to_string();
        let exe = env::current_exe()?;
        let path = dir.path().join("2 new episodes - BlackPearl.lnk");
        fs::write(&path, "unchanged")?;
        record(&e.lib, &path, &shortcut_token)?;
        let list = pending(&e.lib)?;
        State::read(&e.lib)?.unwrap().migrate(
            &e.lib,
            &list,
            dir.path(),
            &exe,
            |file, target, args| {
                assert_eq!(file, path);
                assert_eq!(target, exe);
                assert_eq!(
                    args,
                    format!(
                        r#"--data-dir "{}" blackpearl-downloads:desktop?token={shortcut_token}"#,
                        e.lib.root.display()
                    )
                );
                Ok(true)
            },
        )?;
        let current = shortcut(&e.lib)?.unwrap();
        assert_eq!(current.token, shortcut_token);
        assert_eq!(current.file_hash, fingerprint(&path)?);
        assert_eq!(current.ids, vec![list[0].id.clone(), list[1].id.clone()]);
        assert!(State::read(&e.lib)?.is_none());
        e.activate(Invocation::Desktop(list[0].id.token.clone().unwrap()))?;
        assert_eq!(pending(&e.lib)?.len(), 2);
        e.activate(Invocation::Desktop(shortcut_token.clone()))?;
        // This fixture has no plugin. Both listed releases were claimed and
        // now report the unavailable plugin instead of remaining pending.
        assert!(pending(&e.lib)?.is_empty());
        assert!(
            follow::shows(&e.lib)?[0]
                .episodes
                .iter()
                .all(|ep| ep.status == "failed")
        );
        // Simulate an interrupted migration followed by an owner edit.
        record(&e.lib, &path, &shortcut_token)?;
        fs::write(&path, "edited")?;
        State::read(&e.lib)?
            .unwrap()
            .migrate(&e.lib, &[], dir.path(), &exe, |_, _, _| Ok(true))?;
        assert_eq!(fs::read_to_string(&path)?, "edited");
        Ok(())
    }

    #[test]
    fn click_before_sync_only_claims_listed_episodes_still_waiting() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let e = fixture(dir.path())?;
        let shortcut_token = uuid::Uuid::new_v4().simple().to_string();
        let exe = env::current_exe()?;
        let path = dir.path().join("2 new episodes - BlackPearl.lnk");
        fs::write(&path, "stale")?;
        record(&e.lib, &path, &shortcut_token)?;
        // A new episode replaces a skipped one, even sharing the other's
        // notification batch. The shortcut still lists S02E03 and S02E04.
        let token = pending(&e.lib)?[0].id.token.clone();
        e.lib.set_setting(
            "follow:test",
            &json!({
                "key":"test","title":"A & B","episodes":[
                    {"season":2,"episode":3,"status":"pending","token":token},
                    {"season":2,"episode":4,"status":"skipped"},
                    {"season":2,"episode":5,"status":"pending","token":token}
                ]
            })
            .to_string(),
        )?;
        let list = pending(&e.lib)?;
        let old = State::read(&e.lib)?.unwrap();
        let click = old
            .verified(&e.lib, &list, dir.path(), &exe, |_, _, _| Ok(true))?
            .unwrap();
        assert_eq!(click.ids, vec![list[0].id.clone()]);
        old.migrate(&e.lib, &list, dir.path(), &exe, |_, _, _| Ok(true))?;
        assert!(!path.exists());
        sync_shortcut(&e.lib, &list, dir.path(), &exe)?;
        assert_ne!(shortcut(&e.lib)?.unwrap().token, shortcut_token);
        Ok(())
    }

    #[test]
    fn cleanup_requires_a_matching_path_valid_token_and_unmodified_link() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let e = fixture(dir.path())?;
        let shortcut_token = uuid::Uuid::new_v4().simple().to_string();
        let exe = env::current_exe()?;
        let desktop = dir.path().join("Desktop");
        fs::create_dir(&desktop)?;
        let path = desktop.join("2 new episodes - BlackPearl.lnk");
        let other = dir.path().join(path.file_name().unwrap());
        fs::write(&path, "original")?;
        fs::write(&other, "unrelated")?;
        record(&e.lib, &path, "invalid")?;
        assert!(State::read(&e.lib)?.is_none());
        record(&e.lib, &other, &shortcut_token)?;
        State::read(&e.lib)?
            .unwrap()
            .migrate(&e.lib, &[], &desktop, &exe, |_, _, _| {
                panic!("must not inspect a path from the database")
            })?;
        assert_eq!(fs::read_to_string(&other)?, "unrelated");
        record(&e.lib, &path, &shortcut_token)?;
        State::read(&e.lib)?
            .unwrap()
            .migrate(&e.lib, &[], &desktop, &exe, |_, _, _| Ok(false))?;
        assert_eq!(fs::read_to_string(&path)?, "original");
        record(&e.lib, &path, &shortcut_token)?;
        State::read(&e.lib)?
            .unwrap()
            .migrate(&e.lib, &[], &desktop, &exe, |file, _, _| {
                fs::write(file, "edited")?;
                Ok(true)
            })?;
        assert_eq!(fs::read_to_string(&path)?, "edited");
        record(&e.lib, &path, &shortcut_token)?;
        State::read(&e.lib)?
            .unwrap()
            .migrate(&e.lib, &[], &desktop, &exe, |_, _, _| Ok(true))?;
        assert!(!path.exists());
        assert!(State::read(&e.lib)?.is_none());
        assert!(shortcut(&e.lib)?.is_none());
        Ok(())
    }
}
