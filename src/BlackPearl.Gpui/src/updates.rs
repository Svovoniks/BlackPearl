//! Only the user-installed GPUI build can install updates. The WPF setup
//! executable and its differential installers belong to a different product.
use anyhow::{Context, Result, ensure};
use reqwest::blocking::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const REPO: &str = "Svovoniks/BlackPearl";
const MAX_PACKAGE: u64 = 2 * 1024 * 1024 * 1024;
const VERSION: &str = crate::VERSION;

pub fn installed() -> bool {
    if cfg!(debug_assertions)
        || !cfg!(target_arch = "x86_64")
        || std::env::var_os("BLACKPEARL_DISABLE_UPDATES").as_deref() == Some("1".as_ref())
        || !crate::default_profile().is_some_and(|p| crate::background_profile(&p))
    {
        return false;
    }
    let path = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .map(|b| PathBuf::from(b).join("Programs/BlackPearl-GPUI/blackpearl.exe"))
    } else if cfg!(target_os = "linux") {
        std::env::var_os("HOME")
            .map(|b| PathBuf::from(b).join(".local/opt/BlackPearl-GPUI/blackpearl"))
    } else {
        None
    };
    let Some(path) = path else { return false };
    std::env::current_exe().is_ok_and(|exe| exe == path)
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}
#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
    state: String,
}
#[derive(Debug, Clone)]
pub struct Update {
    pub version: String,
    pub size: u64,
    name: String,
    url: String,
    digest: String,
}

fn parse_version(text: &str) -> Option<[u32; 3]> {
    let mut numbers = text.split('.');
    let mut result = [0; 3];
    for n in &mut result {
        let s = numbers.next()?;
        *n = s.parse().ok()?;
        if n.to_string() != s {
            return None;
        }
    }
    numbers.next().is_none().then_some(result)
}
fn package(version: &str) -> String {
    let target = if cfg!(windows) {
        "win-x64.exe"
    } else {
        "linux-x64.run"
    };
    format!("BlackPearl-GPUI-Setup-{version}-{target}")
}
fn offer(release: Release, installed: &str) -> Result<Option<Update>> {
    let tag = release.tag_name;
    let version = tag.strip_prefix('v').unwrap_or(&tag);
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let latest = parse_version(version).context("Unexpected release version.")?;
    if latest <= parse_version(installed).context("Unexpected installed version.")? {
        return Ok(None);
    }
    let name = package(version);
    let Some(asset) = release
        .assets
        .into_iter()
        .find(|a| a.name == name && a.state == "uploaded")
    else {
        // WPF-only releases are not applicable to this build.
        return Ok(None);
    };
    let url = format!("https://github.com/{REPO}/releases/download/{tag}/{name}");
    ensure!(
        asset.browser_download_url == url,
        "Unexpected installer location."
    );
    ensure!(
        (1..=MAX_PACKAGE).contains(&asset.size),
        "Invalid installer size."
    );
    let digest = asset
        .digest
        .as_deref()
        .and_then(|s| s.strip_prefix("sha256:"))
        .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .context("The release has no valid installer checksum.")?
        .to_ascii_lowercase();
    Ok(Some(Update {
        version: version.to_owned(),
        name,
        url,
        size: asset.size,
        digest,
    }))
}

fn client(timeout: Duration) -> Result<Client> {
    Ok(Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(15))
        .https_only(true)
        .user_agent(format!("BlackPearl/{VERSION}"))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let trusted = matches!(
                attempt.url().host_str(),
                Some(
                    "api.github.com"
                        | "github.com"
                        | "release-assets.githubusercontent.com"
                        | "objects.githubusercontent.com"
                )
            );
            if attempt.previous().len() < 5 && trusted && attempt.url().scheme() == "https" {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()?)
}
pub fn check() -> Result<Option<Update>> {
    let response = client(Duration::from_secs(30))?
        .get(format!(
            "https://api.github.com/repos/{REPO}/releases/latest"
        ))
        .header("Accept", "application/vnd.github+json")
        .send()?;
    if response.status().as_u16() == 404 {
        return Ok(None);
    }
    let release = serde_json::from_reader(response.error_for_status()?.take(4 * 1024 * 1024))?;
    offer(release, VERSION)
}

impl Update {
    pub fn download(&self, root: &Path, progress: impl FnMut(u8) -> bool) -> Result<Installer> {
        ensure!(installed(), "This copy runs outside the installed app.");
        let response = client(Duration::from_secs(1200))?
            .get(&self.url)
            .send()?
            .error_for_status()?;
        ensure!(
            response.status().as_u16() == 200,
            "Unexpected installer response."
        );
        self.stage(root, response, progress)
    }

    fn stage(
        &self,
        root: &Path,
        mut source: impl Read,
        mut progress: impl FnMut(u8) -> bool,
    ) -> Result<Installer> {
        let dir = root.join("updates");
        fs::create_dir_all(&dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
        let mut total = 0;
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 128 * 1024];
        let mut last = 0;
        loop {
            let count = source.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            total += count as u64;
            ensure!(total <= self.size, "The installer is larger than expected.");
            hash.update(&buffer[..count]);
            tmp.write_all(&buffer[..count])?;
            let percent = (total * 100 / self.size) as u8;
            if percent != last {
                ensure!(progress(percent), "Download interrupted.");
                last = percent;
            }
        }
        ensure!(total == self.size, "The installer download is incomplete.");
        ensure!(
            format!("{:x}", hash.finalize()) == self.digest,
            "Installer verification failed."
        );
        tmp.as_file().sync_all()?;
        let path = dir.join(&self.name);
        tmp.persist(&path)?;
        Ok(Installer {
            path,
            digest: self.digest.clone(),
        })
    }
}
pub struct Installer {
    path: PathBuf,
    digest: String,
}
impl Installer {
    pub fn start(self) -> Result<()> {
        ensure!(installed(), "This copy runs outside the installed app.");
        let mut hash = Sha256::new();
        std::io::copy(&mut File::open(&self.path)?, &mut hash)?;
        ensure!(
            format!("{:x}", hash.finalize()) == self.digest,
            "Installer changed after download."
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.path, fs::Permissions::from_mode(0o700))?;
        }
        let mut child = Command::new(&self.path);
        if cfg!(windows) {
            child.args([
                "/SILENT",
                "/SUPPRESSMSGBOXES",
                "/NORESTART",
                "/CLOSEAPPLICATIONS",
                "/BLACKPEARLUPDATE=1",
            ]);
        } else {
            child.arg("--update").arg(std::process::id().to_string());
        }
        child
            .spawn()
            .context("Could not start the verified update.")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn release() -> Release {
        let name = package("0.10.0");
        Release {
            tag_name: "v0.10.0".into(),
            draft: false,
            prerelease: false,
            assets: vec![Asset {
                browser_download_url: format!(
                    "https://github.com/{REPO}/releases/download/v0.10.0/{name}"
                ),
                name,
                size: 7,
                digest: Some(format!("sha256:{:x}", Sha256::digest(b"fixture"))),
                state: "uploaded".into(),
            }],
        }
    }
    #[test]
    fn rejects_other_products_and_unverifiable_installers() -> Result<()> {
        assert!(offer(release(), "0.9.9")?.is_some());
        for installed in ["0.10.0", "1.0.0"] {
            assert!(offer(release(), installed)?.is_none());
        }
        let mut v = release();
        v.prerelease = true;
        assert!(offer(v, "0.9.9")?.is_none());
        let mut v = release();
        v.assets[0].name = "BlackPearl-Setup-0.10.0-win-x64.exe".into();
        assert!(offer(v, "0.9.9")?.is_none());
        let mut v = release();
        v.assets[0].digest = None;
        assert!(offer(v, "0.9.9").is_err());
        let mut v = release();
        v.assets[0].browser_download_url.push_str(".wrong");
        assert!(offer(v, "0.9.9").is_err());
        for tag in ["v1.2.3/extra", "1.2.3-beta", "1.2", "1.0.+2"] {
            assert!(parse_version(tag).is_none());
        }
        Ok(())
    }
    #[test]
    fn only_verified_complete_bytes_replace_a_staged_update() -> Result<()> {
        let root = tempfile::tempdir()?;
        let update = offer(release(), "0.9.9")?.unwrap();
        let mut pct = 0;
        let valid = update.stage(root.path(), &b"fixture"[..], |n| {
            pct = n;
            true
        })?;
        assert_eq!(pct, 100);
        for bad in ["wrong!!", "fixture!", "fixtur"] {
            assert!(update.stage(root.path(), bad.as_bytes(), |_| true).is_err());
        }
        assert!(
            update
                .stage(root.path(), &b"fixture"[..], |_| false)
                .is_err()
        );
        assert_eq!(fs::read(&valid.path)?, b"fixture");
        assert!(!installed());
        assert!(valid.start().is_err());
        Ok(())
    }
}
