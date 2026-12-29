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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installation {
    Direct,
    Debian,
}

pub fn installation() -> Option<Installation> {
    if cfg!(debug_assertions)
        || !cfg!(target_arch = "x86_64")
        || crate::profile::setting("DISABLE_UPDATES").as_deref() == Some("1".as_ref())
        || !crate::default_profile().is_some_and(|p| crate::background_profile(&p))
    {
        return None;
    }
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    installation_at(&exe, installed_path().as_deref())
}

fn installation_at(exe: &Path, direct: Option<&Path>) -> Option<Installation> {
    // The .deb and .run ship the same binary. Check the system path first,
    // even when the per-user launcher is a symlink to /usr/bin/blackpearl.
    if cfg!(all(target_os = "linux", feature = "stable-desktop"))
        && exe == Path::new("/usr/lib/blackpearl/blackpearl")
    {
        return Some(Installation::Debian);
    }
    (direct?.canonicalize().ok()? == exe).then_some(Installation::Direct)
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
    pub installation: Installation,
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

fn package_parts(installation: Installation) -> (&'static str, &'static str) {
    if installation == Installation::Debian {
        return ("blackpearl_", "_amd64.deb");
    }
    let suffix = if cfg!(windows) {
        "-win-x64.exe"
    } else {
        "-linux-x64.run"
    };
    let prefix = if cfg!(feature = "stable-desktop") {
        "BlackPearl-Setup-"
    } else {
        "BlackPearl-GPUI-Setup-"
    };
    (prefix, suffix)
}

fn package(version: &str, installation: Installation) -> String {
    let (prefix, suffix) = package_parts(installation);
    format!("{prefix}{version}{suffix}")
}

// Opening the system installer doesn't confirm installation. Keep any download
// newer than the running app, including one the user still needs to install.
pub(crate) fn cleanup_installers(root: &Path, installation: Installation, installed: &str) {
    let Some(installed) = parse_version(installed) else {
        return;
    };
    let dir = root.join("updates");
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let (prefix, suffix) = package_parts(installation);
    for entry in entries.flatten() {
        let name = entry.file_name();
        if let Some(version) = name
            .to_str()
            .and_then(|name| name.strip_prefix(prefix)?.strip_suffix(suffix))
            .and_then(parse_version)
            && version <= installed
            && entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            // A locked installer can be retried next time the app starts.
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn offer(release: Release, installed: &str, installation: Installation) -> Result<Option<Update>> {
    let tag = release.tag_name;
    let version = tag.strip_prefix('v').unwrap_or(&tag);
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let latest = parse_version(version).context("Unexpected release version.")?;
    if latest <= parse_version(installed).context("Unexpected installed version.")? {
        return Ok(None);
    }
    let name = package(version, installation);
    let Some(asset) = release
        .assets
        .into_iter()
        .find(|a| a.name == name && a.state == "uploaded")
    else {
        // The release can be visible before all of its assets are ready.
        ensure!(
            installation != Installation::Debian,
            "The Debian package for version {version} is not available yet."
        );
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
        installation,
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
pub fn check(installation: Installation) -> Result<Option<Update>> {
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
    offer(release, VERSION, installation)
}

impl Update {
    pub fn download(&self, root: &Path, progress: impl FnMut(u8) -> bool) -> Result<Installer> {
        ensure!(
            installation() == Some(self.installation),
            "The installation changed. Restart BlackPearl and check again."
        );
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
            installation: self.installation,
            path,
            digest: self.digest.clone(),
        })
    }
}
pub enum InstallerAction {
    CloseForUpdate,
    OpenDeb(PathBuf),
}

pub struct Installer {
    installation: Installation,
    path: PathBuf,
    digest: String,
}
impl Installer {
    pub fn start(self) -> Result<InstallerAction> {
        self.start_for(installation())
    }

    fn start_for(self, current: Option<Installation>) -> Result<InstallerAction> {
        ensure!(
            current == Some(self.installation),
            "The installation changed. Restart BlackPearl and check again."
        );
        let mut hash = Sha256::new();
        std::io::copy(&mut File::open(&self.path)?, &mut hash)?;
        ensure!(
            format!("{:x}", hash.finalize()) == self.digest,
            "Installer changed after download."
        );
        // A .deb is data for the desktop package manager. Never chmod,
        // execute or elevate it, and don't assume the user approves the install.
        if self.installation == Installation::Debian {
            return Ok(InstallerAction::OpenDeb(self.path));
        }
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
        Ok(InstallerAction::CloseForUpdate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Installation::{Debian, Direct};

    fn release() -> Release {
        release_for(Direct)
    }

    fn release_for(installation: Installation) -> Release {
        let name = package("0.10.0", installation);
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
        assert_eq!(package("0.10.0", Direct), expected);
    }
    #[test]
    fn only_the_stable_linux_system_path_uses_debian_updates() -> Result<()> {
        let root = tempfile::tempdir()?;
        let user = root.path().join("blackpearl");
        fs::write(&user, b"test")?;
        let exe = user.canonicalize()?;
        assert_eq!(installation_at(&exe, Some(&user)), Some(Direct));
        assert_eq!(installation_at(&exe, None), None);
        assert_eq!(
            installation_at(Path::new("/usr/lib/blackpearl/blackpearl"), Some(&user)),
            cfg!(all(target_os = "linux", feature = "stable-desktop")).then_some(Debian)
        );
        for path in [
            "/tmp/usr/lib/blackpearl/blackpearl",
            "/usr/lib/blackpearl-gpui/blackpearl",
        ] {
            assert_eq!(installation_at(Path::new(path), Some(&user)), None);
        }
        Ok(())
    }

    #[test]
    fn debian_updates_require_the_matching_published_package() -> Result<()> {
        let mut both = release();
        both.assets.extend(release_for(Debian).assets);
        let update = offer(both, "0.9.9", Debian)?.unwrap();
        assert_eq!(update.name, "blackpearl_0.10.0_amd64.deb");
        assert_eq!(update.installation, Debian);
        assert!(offer(release_for(Debian), "0.9.9", Direct)?.is_none());
        assert!(offer(release(), "0.9.9", Debian).is_err());
        assert!(offer(release_for(Debian), "0.10.0", Debian)?.is_none());
        let mut wrong = release_for(Debian);
        wrong.assets[0].name = "blackpearl_0.10.0_arm64.deb".into();
        assert!(offer(wrong, "0.9.9", Debian).is_err());
        let mut missing = release_for(Debian);
        missing.assets[0].state = "starter".into();
        assert!(offer(missing, "0.9.9", Debian).is_err());
        let mut unverifiable = release_for(Debian);
        unverifiable.assets[0].digest = None;
        assert!(offer(unverifiable, "0.9.9", Debian).is_err());
        Ok(())
    }

    #[test]
    fn verified_deb_goes_to_the_desktop_without_executing_it() -> Result<()> {
        let root = tempfile::tempdir()?;
        let update = offer(release_for(Debian), "0.9.9", Debian)?.unwrap();
        let stage = || update.stage(root.path(), &b"fixture"[..], |_| true);
        assert!(
            update
                .stage(root.path(), &b"changed"[..], |_| true)
                .is_err()
        );
        assert!(stage()?.start_for(Some(Direct)).is_err());
        assert!(stage()?.start_for(None).is_err());
        let installer = stage()?;
        fs::write(&installer.path, b"changed")?;
        assert!(installer.start_for(Some(Debian)).is_err());
        let InstallerAction::OpenDeb(path) = stage()?.start_for(Some(Debian))? else {
            panic!("Debian upgrades must not close the app");
        };
        assert_eq!(
            path,
            root.path().join("updates/blackpearl_0.10.0_amd64.deb")
        );
        assert_eq!(fs::read(&path)?, b"fixture");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(path)?.permissions().mode() & 0o111, 0);
        }
        Ok(())
    }

    #[test]
    fn startup_removes_only_completed_updates_for_this_installation() -> Result<()> {
        for (installation, other) in [(Debian, Direct), (Direct, Debian)] {
            let root = tempfile::tempdir()?;
            let update = offer(release_for(installation), "0.9.9", installation)?.unwrap();
            let staged = update.stage(root.path(), &b"fixture"[..], |_| true)?;
            let dir = root.path().join("updates");
            let old = dir.join(package("0.9.8", installation));
            fs::write(&old, b"old")?;
            let keep = [
                package("0.10.1", installation),
                package("0.9.8", other),
                package("0.09.8", installation),
                package("0.9.8-beta", installation),
                format!("{}.part", update.name),
                "ready".into(),
                "install.log".into(),
            ];
            for name in &keep {
                fs::write(dir.join(name), b"keep")?;
            }

            cleanup_installers(root.path(), installation, "0.9.9");
            assert!(!old.try_exists()?);
            assert_eq!(fs::read(&staged.path)?, b"fixture");
            cleanup_installers(root.path(), installation, "0.10.0");
            assert!(!staged.path.try_exists()?);
            for name in keep {
                assert_eq!(fs::read(dir.join(&name))?, b"keep", "{name}");
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_skips_linked_directories_and_packages() -> Result<()> {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let dir = root.path().join("updates");
        let name = package("0.10.0", Debian);
        let file = outside.path().join(&name);
        fs::write(&file, b"keep")?;
        symlink(outside.path(), &dir)?;
        cleanup_installers(root.path(), Debian, "0.10.0");
        assert!(file.is_file());

        fs::remove_file(&dir)?;
        fs::create_dir(&dir)?;
        symlink(&file, dir.join(&name))?;
        cleanup_installers(root.path(), Debian, "0.10.0");
        assert!(dir.join(name).is_symlink());
        assert_eq!(fs::read(file)?, b"keep");
        Ok(())
    }

    #[test]
    fn rejects_other_products_and_unverifiable_installers() -> Result<()> {
        assert!(offer(release(), "0.9.9", Direct)?.is_some());
        for installed in ["0.10.0", "1.0.0"] {
            assert!(offer(release(), installed, Direct)?.is_none());
        }
        let mut v = release();
        v.prerelease = true;
        assert!(offer(v, "0.9.9", Direct)?.is_none());
        let mut v = release();
        v.assets[0].name = if cfg!(feature = "stable-desktop") {
            package("0.10.0", Direct).replacen("BlackPearl-", "BlackPearl-GPUI-", 1)
        } else {
            package("0.10.0", Direct).replacen("BlackPearl-GPUI-", "BlackPearl-", 1)
        };
        assert!(offer(v, "0.9.9", Direct)?.is_none());
        let mut v = release();
        v.assets[0].digest = None;
        assert!(offer(v, "0.9.9", Direct).is_err());
        let mut v = release();
        v.assets[0].browser_download_url.push_str(".wrong");
        assert!(offer(v, "0.9.9", Direct).is_err());
        for tag in ["v1.2.3/extra", "1.2.3-beta", "1.2", "1.0.+2"] {
            assert!(parse_version(tag).is_none());
        }
        Ok(())
    }
    #[test]
    fn only_verified_complete_bytes_replace_a_staged_update() -> Result<()> {
        let root = tempfile::tempdir()?;
        let update = offer(release(), "0.9.9", Direct)?.unwrap();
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
        assert!(installation().is_none());
        assert!(valid.start().is_err());
        Ok(())
    }
}
