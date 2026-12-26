//! WPF stores the user's slider level in settings, including a deliberate zero.
//! Mute, phone output and voice ducking only affect the current playback session.
use crate::library::{Library, store};
use std::time::Duration;

pub(super) fn busy(error: &anyhow::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    matches!(
        error
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(DatabaseBusy | DatabaseLocked)
    )
}

pub(crate) fn saved_level(library: &Library, fallback: u8) -> u8 {
    library
        .setting("volume")
        .unwrap_or_else(|err| {
            eprintln!("Could not read the playback volume: {err}");
            None
        })
        .and_then(|value| value.trim().parse::<i32>().ok())
        .map_or(fallback, |n| n.clamp(0, 100) as u8)
}

pub(super) struct Volume {
    pub level: u8,
    pub muted: bool,
    saved: u8,
}

impl Volume {
    pub const DEFAULT: u8 = 80;

    pub fn new(level: u8) -> Self {
        Self {
            level,
            muted: false,
            saved: level,
        }
    }

    pub fn change(&mut self, level: u8) -> bool {
        let level = level.min(100);
        if self.level == level {
            return false;
        }
        self.level = level;
        if level > 0 {
            self.muted = false;
        }
        true
    }

    pub fn effective(&self, voice_duck: f32) -> u8 {
        (voice_duck * f32::from(self.level)).round() as u8
    }

    pub fn save(&mut self, library: &Library, closing: bool) -> anyhow::Result<()> {
        if self.level == self.saved {
            return Ok(());
        }
        let db = library.connect()?;
        if !closing {
            // The player retries transient contention on a timer, keeping the
            // UI responsive. Only shutdown waits for a concurrent writer.
            db.busy_timeout(Duration::ZERO)?;
        }
        store::put(&db, "volume", &self.level.to_string())?;
        self.saved = self.level;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_volume_obeys_desktop_limits_and_preserves_zero() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Library::open(dir.path())?;
        assert_eq!(saved_level(&db, Volume::DEFAULT), 80);
        for (raw, expected) in [
            ("0", 0),
            (" 25 ", 25),
            ("-20", 0),
            ("110", 100),
            ("invalid", 80),
        ] {
            db.set_setting("volume", raw)?;
            assert_eq!(saved_level(&db, Volume::DEFAULT), expected);
        }
        Ok(())
    }

    #[test]
    fn saved_level_ignores_temporary_mute_and_ducking() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Library::open(dir.path())?;
        let mut volume = Volume::new(80);
        assert!(volume.change(70));
        volume.muted = true;
        assert_eq!(volume.effective(0.5), 35);
        assert!(!volume.change(70));
        assert!(volume.muted);
        volume.save(&db, false)?;
        let reopened = Volume::new(saved_level(&db, Volume::DEFAULT));
        assert_eq!(reopened.level, 70);
        assert!(!reopened.muted);
        assert!(volume.change(0));
        assert!(volume.muted);
        volume.save(&db, true)?;
        assert_eq!(saved_level(&db, Volume::DEFAULT), 0);
        assert!(volume.change(5));
        assert!(!volume.muted);
        Ok(())
    }

    #[test]
    fn shutdown_retries_busy_volume_and_skips_unchanged_windows() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Library::open(dir.path())?;
        let mut volume = Volume::new(80);
        let mut idle = Volume::new(80);
        let mut writer = db.connect()?;
        let txn = writer.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        assert!(volume.change(75));
        assert!(busy(&volume.save(&db, false).unwrap_err()));
        assert!(!busy(&anyhow::anyhow!("unrelated error")));
        txn.commit()?;
        volume.save(&db, true)?;
        idle.save(&db, true)?;
        assert_eq!(saved_level(&db, Volume::DEFAULT), 75);
        Ok(())
    }
}
