//! Only an installed build can update itself. The stable Windows setup uses
//! the original BlackPearl AppId, including installations in a legacy folder.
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
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    installed_path().is_some_and(|path| {
        let Ok(expected) = path.canonicalize() else {
            return false;
        };
        exe.canonicalize().is_ok_and(|actual| actual == expected)
    })
}

#[cfg(windows)]
fn installed_path() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::{
        Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW},
        core::w,
    };
    let key = if cfg!(feature = "stable-desktop") {
        w!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{90B3BA58-BBC8-4993-A0EA-25C68D8B1DA6}_is1"
        )
    } else {
        w!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{7689C511-6EAB-413B-904D-BD88E8872C81}_is1"
        )
    };
    let mut buf = vec![0u16; 32768];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: the mutable UTF-16 buffer is valid for the supplied byte count.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            w!("InstallLocation"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
        .ok()
        .ok()?;
    }
    let end = buf.iter().position(|&c| c == 0)?;
    let dir = PathBuf::from(std::ffi::OsString::from_wide(&buf[..end]));
    dir.is_absolute().then(|| dir.join("BlackPearl.exe"))
}

#[cfg(not(windows))]
fn installed_path() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    // System-wide .deb installations are managed by APT.
    let dir = if cfg!(feature = "stable-desktop") {
        "BlackPearl"
    } else {
        "BlackPearl-GPUI"
    };
    Some(
        PathBuf::from(std::env::var_os("HOME")?)
            .join(".local/opt")
            .join(dir)
            .join("blackpearl"),
    )
}

// Exercise the packaged executable and the actual decoder ABI without opening a
// profile, registering tasks, contacting a provider or needing a graphics session.
pub(crate) fn check_install_requested() -> bool {
    std::env::args_os()
        .skip(1)
        .eq([std::ffi::OsStr::new("--check-install")])
}

pub(crate) fn check_install() -> Result<()> {
    ensure!(
        cfg!(feature = "stable-desktop") && !cfg!(debug_assertions),
        "This is a development build."
    );
    crate::player::check_player()?;
    for tool in ["ffmpeg", "ffprobe"] {
        ensure!(
            crate::media_tools::command(tool)
                .arg("-version")
                .output()?
                .status
                .success(),
            "{tool} failed to start."
        );
    }
    println!("BlackPearl {VERSION}");
    Ok(())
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
    let name = if cfg!(feature = "stable-desktop") {
        "BlackPearl"
    } else {
        "BlackPearl-GPUI"
    };
    format!("{name}-Setup-{version}-{target}")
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
        // No full installer for this platform and channel.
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
    #[cfg(feature = "stable-desktop")]
    fn stable_update_filenames_match_the_release() {
        let expected = if cfg!(windows) {
            "BlackPearl-Setup-0.10.0-win-x64.exe"
        } else {
            "BlackPearl-Setup-0.10.0-linux-x64.run"
        };
        assert_eq!(package("0.10.0"), expected);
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
        v.assets[0].name = if cfg!(feature = "stable-desktop") {
            package("0.10.0").replacen("BlackPearl-", "BlackPearl-GPUI-", 1)
        } else {
            package("0.10.0").replacen("BlackPearl-GPUI-", "BlackPearl-", 1)
        };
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
