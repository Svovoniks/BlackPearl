//! Per-profile handoff from the file manager. Windows and Linux share the
//! lock and rename semantics here. A fresh inbox on each claim ensures a
//! crashed instance cannot leave a video to play on the next launch.
use std::{
    fs::{self, File, TryLockError},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tempfile::TempDir;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Request {
    Media(PathBuf),
    Downloads,
}

pub(crate) struct Handoff {
    root: PathBuf,
    inbox: Option<TempDir>,
    lock: File,
}

impl Handoff {
    /// An invocation with no file opens a new window. It takes over the
    /// inbox once the first window releases the profile lock.
    pub fn open(root: &Path, file: Option<&Path>, downloads: bool) -> io::Result<Option<Self>> {
        fs::create_dir_all(root)?;
        let root = std::path::absolute(root)?;
        let lock = File::options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(root.join("gpui-open.lock"))?;
        let mut handoff = Self {
            root,
            inbox: None,
            lock,
        };
        if handoff.claim()? {
            return Ok(Some(handoff));
        }
        let text = if downloads {
            String::from("downloads")
        } else {
            let Some(file) = file.filter(|f| f.is_file()) else {
                return Ok(Some(handoff));
            };
            let file = std::path::absolute(file)?;
            let Some(text) = file.to_str() else {
                return Ok(Some(handoff));
            };
            text.to_owned()
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut request: Option<PathBuf> = None;
        while Instant::now() < deadline {
            if let Some(ref path) = request
                && !path.try_exists()?
            {
                // A closing owner removes the entire inbox. Retry a
                // surviving window before falling back to this one.
                if path.parent().is_some_and(Path::is_dir) {
                    return Ok(None);
                }
                request = None;
            }
            if handoff.claim()? {
                break;
            }
            if request.is_none() {
                request = handoff.send(&text).ok();
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        if let Some(path) = request {
            // Withdraw before falling back to a new window. If the owner
            // consumed the request meanwhile, do not open it twice.
            if let Err(e) = fs::remove_file(&path)
                && e.kind() == io::ErrorKind::NotFound
                && path.parent().is_some_and(Path::is_dir)
            {
                return Ok(None);
            }
        }
        Ok(Some(handoff))
    }

    fn claim(&mut self) -> io::Result<bool> {
        if self.inbox.is_some() {
            return Ok(true);
        }
        match self.lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Error(e)) => return Err(e),
        }
        let inbox = tempfile::Builder::new()
            .prefix("gpui-inbox-")
            .tempdir_in(&self.root)?;
        let mut pointer = tempfile::NamedTempFile::new_in(&self.root)?;
        pointer.write_all(inbox.path().file_name().unwrap().as_encoded_bytes())?;
        pointer.persist(self.root.join("gpui-open.owner"))?;
        self.inbox = Some(inbox);
        Ok(true)
    }

    fn send(&self, path: &str) -> io::Result<PathBuf> {
        let name = fs::read_to_string(self.root.join("gpui-open.owner"))?;
        if !name.starts_with("gpui-inbox-")
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(io::Error::other("Invalid profile inbox"));
        }
        let dir = self.root.join(name);
        let mut message = tempfile::NamedTempFile::new_in(&dir)?;
        message.write_all(path.as_bytes())?;
        let file = dir.join(format!("{}.open", uuid::Uuid::new_v4()));
        message.persist_noclobber(&file)?;
        Ok(file)
    }

    pub fn receive(&mut self) -> io::Result<Option<Request>> {
        if !self.claim()? {
            return Ok(None);
        }
        let Some(inbox) = &self.inbox else {
            return Ok(None);
        };
        for entry in fs::read_dir(inbox.path())? {
            let entry = entry?;
            let file = entry.path();
            if file.extension().is_none_or(|e| e != "open") || !entry.file_type()?.is_file() {
                continue;
            }
            let media = fs::read_to_string(&file).ok().map(PathBuf::from);
            if fs::remove_file(&file).is_ok() {
                if media.as_deref() == Some(Path::new("downloads")) {
                    return Ok(Some(Request::Downloads));
                }
                if let Some(path) = media.filter(|p| p.is_absolute() && p.is_file()) {
                    return Ok(Some(Request::Media(path)));
                }
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reviews_go_to_the_existing_window_without_opening_a_media_path() {
        let root = tempfile::tempdir().unwrap();
        let mut existing = Handoff::open(root.path(), None, false).unwrap().unwrap();
        let dir = root.path().to_path_buf();
        let review = std::thread::spawn(move || Handoff::open(&dir, None, true).unwrap().is_none());
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(message) = existing.receive().unwrap() {
                assert_eq!(message, Request::Downloads);
                break;
            }
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(review.join().unwrap());
        assert_eq!(existing.receive().unwrap(), None);
    }
    #[test]
    fn opening_a_file_respects_the_profile_and_successor_window() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let clip = root.path().join("A film • Пример.mkv");
        fs::write(&clip, []).unwrap();
        let mut first = Handoff::open(root.path(), None, false).unwrap().unwrap();
        let mut second = Handoff::open(root.path(), None, false).unwrap().unwrap();
        let mut unrelated = Handoff::open(other.path(), Some(&clip), false)
            .unwrap()
            .unwrap();
        for window in [&mut first, &mut second] {
            // A new sender can itself become the owner if it runs before
            // the successor's first poll. Finish the takeover before testing
            // delivery to an existing window, including owner-file replacement.
            assert_eq!(window.receive().expect("claim the profile inbox"), None);
            assert!(window.inbox.is_some());
            let path = clip.clone();
            let dir = root.path().to_path_buf();
            let sender = std::thread::spawn(move || {
                Handoff::open(&dir, Some(&path), false).unwrap().is_none()
            });
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if let Some(file) = window.receive().unwrap() {
                    assert_eq!(file, Request::Media(clip.clone()));
                    break;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(sender.join().unwrap());
            assert!(window.receive().unwrap().is_none());
            assert!(unrelated.receive().unwrap().is_none());
            drop(window.inbox.take());
            window.lock.unlock().unwrap();
        }
    }
}
