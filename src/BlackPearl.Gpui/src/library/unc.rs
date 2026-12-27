//! Only ordinary Windows shares below a configured video folder are
//! candidates for background access. Path classification does no I/O.
use super::*;

fn normal(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with(['.', ' '])
        || name.contains([':', '?', '*', '<', '>', '|', '"'])
        || name.chars().any(char::is_control)
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

fn components(path: &str) -> Option<Vec<&str>> {
    let tail = path
        .strip_prefix(r"\\")
        .or_else(|| path.strip_prefix("//"))?;
    let parts = tail.split(['\\', '/']).collect::<Vec<_>>();
    (parts.len() >= 2 && parts.iter().all(|part| normal(part))).then_some(parts)
}

pub(crate) fn unc_candidate(path: &Path) -> bool {
    cfg!(windows)
        && path
            .to_str()
            .and_then(components)
            .is_some_and(|parts| parts.len() > 2)
}

pub(super) fn indexable(value: &str) -> bool {
    let path = Path::new(value);
    if value
        .as_bytes()
        .get(..2)
        .is_some_and(|prefix| prefix.iter().all(|byte| matches!(byte, b'/' | b'\\')))
    {
        return unc_candidate(path);
    }
    path.is_absolute()
        && !import::foreign(value)
        && !value.contains("://")
        && path.components().all(|part| match part {
            std::path::Component::ParentDir => false,
            std::path::Component::Normal(name) if cfg!(windows) => {
                name.to_str().is_some_and(normal)
            }
            _ => true,
        })
}

fn configured<'a>(path: &str, roots: &'a [LibraryFolder]) -> Option<&'a str> {
    let parts = components(path)?;
    roots.iter().filter(|r| r.kind != "Music").find_map(|root| {
        let name = root.path.trim_end_matches(['\\', '/']);
        let prefix = components(name)?;
        (prefix.len() < parts.len()
            && prefix
                .iter()
                .zip(&parts)
                .all(|(a, b)| a.eq_ignore_ascii_case(b)))
        .then_some(name)
    })
}

impl Library {
    pub(crate) fn allows_unc(&self, path: &Path) -> bool {
        unc_candidate(path)
            && self.folders().is_ok_and(|roots| {
                path.to_str()
                    .and_then(|name| configured(name, &roots))
                    .is_some()
            })
    }
}

#[derive(Default)]
pub(super) struct Shares {
    roots: Option<Vec<LibraryFolder>>,
    online: HashMap<String, bool>,
}

impl Shares {
    // A denied path is never probed. A disconnected root suppresses cached
    // languages for the pass without a network timeout on every episode.
    pub(super) fn online(&mut self, db: &Library, path: &str) -> Result<Option<bool>> {
        let roots = match &self.roots {
            Some(roots) => roots,
            None => self.roots.insert(db.folders()?),
        };
        let Some(root) = configured(path, roots) else {
            return Ok(None);
        };
        Ok(Some(
            *self
                .online
                .entry(root.to_owned())
                .or_insert_with(|| Path::new(root).is_dir()),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_regular_paths_below_configured_windows_shares_are_trusted() {
        let root = LibraryFolder {
            path: r"\\NAS\TV\Shows\".into(),
            kind: "Shows".into(),
        };
        let folders = [root];
        for path in [
            r"\\nas\tv\Shows\Episode.mkv",
            "//NAS/TV/shows/Séries/Subs/Episode.fr.srt",
        ] {
            assert!(configured(path, &folders).is_some(), "{path}");
            assert_eq!(unc_candidate(Path::new(path)), cfg!(windows));
        }
        for path in [
            r"\\nas\tv\Shows",
            r"\\nas\tv\Shows2\Episode.mkv",
            r"\\other\tv\Shows\Episode.mkv",
            r"\\?\UNC\nas\tv\Shows\Film.mkv",
            r"\\.\Device\disk\Film.mkv",
            r"\\nas\tv\Shows\..\Film.mkv",
            r"\\nas\tv\Shows\.. \Film.mkv",
            r"\\nas\tv\Shows\LPT1.mkv",
            r"\\nas\tv\Shows\NUL.txt",
            r"\\nas\tv\Shows\COM¹.sub",
            r"\\nas\tv\Shows\Film.mkv:stream",
            r"\\nas\tv\Shows\\Film.mkv",
            "file://nas/tv/Shows/Film.mkv",
            "smb://nas/tv/Shows/Film.mkv",
            "/mnt/tv/Shows/Film.mkv",
        ] {
            assert!(configured(path, &folders).is_none(), "{path}");
        }
    }

    #[test]
    fn worker_requires_a_configured_root_and_remembers_offline_shares() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let db = Library::open(profile.path())?;
        let root = r"\\nas\media";
        let file = r"\\nas\media\Films\Film.mkv";
        assert!(!db.allows_unc(Path::new(file)));
        assert_eq!(indexable(file), cfg!(windows));
        assert!(!indexable(r"\\?\C:\Film.mkv"));
        assert!(!indexable(r"\\.\pipe\film"));
        assert!(!indexable(r"\\nas\media\..\Film.mkv"));
        assert!(!indexable("https://example.invalid/Film.mkv"));
        db.set_folders(&[LibraryFolder {
            path: root.into(),
            kind: "Mixed".into(),
        }])?;
        assert_eq!(db.allows_unc(Path::new(file)), cfg!(windows));
        let mut shares = Shares::default();
        // Inject a disconnected root. Even a native Windows test does not
        // make any requests to a network server.
        shares.online.insert(root.into(), false);
        assert_eq!(shares.online(&db, file)?, Some(false));
        assert_eq!(shares.online(&db, r"\\nas\media\Other.mkv")?, Some(false));
        assert_eq!(shares.online(&db, r"\\nas\media2\Film.mkv")?, None);
        assert_eq!(shares.online(&db, r"\\unknown\media\Film.mkv")?, None);
        Ok(())
    }
}
