//! Coordinate snapshot rollback between cooperating tsk commands in the same Git repository.

use crate::errors::{Error, Result};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub(crate) const FAMILY_ENV: &str = "TSK_ROLLBACK_FAMILY";
const GATE: &str = "rollback-gate";
const ACTIVE: &str = "rollback-writers";
const CLEAN_LOCK: &str = "clean-writers";

enum LeaseMode {
    Shared,
    Exclusive,
}

/// Independent of rollback admission. A failed clean must not change rollback ownership.
pub(crate) struct CleanLease(File);

impl CleanLease {
    fn acquire(dir: &Path, mode: LeaseMode) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let file = open(&dir.join(CLEAN_LOCK))?;
        match mode {
            LeaseMode::Shared => file.try_lock_shared(),
            LeaseMode::Exclusive => file.try_lock(),
        }
        .map_err(busy)?;
        Ok(Self(file))
    }
}

impl Drop for CleanLease {
    fn drop(&mut self) {
        // Release now even if a concurrent fork still holds the descriptor before exec.
        let _ = self.0.unlock();
    }
}

pub(crate) struct Writer {
    gate: PathBuf,
    family: Option<String>,
    _active: File,
    _maintenance: CleanLease,
}

fn open(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?)
}

fn locked(path: &Path) -> Result<File> {
    let file = open(path)?;
    file.lock()?;
    Ok(file)
}

fn owner(file: &mut File) -> Result<String> {
    let mut value = String::new();
    file.read_to_string(&mut value)?;
    Ok(value)
}

impl Writer {
    pub(crate) fn reserve_clean(dir: &Path) -> Result<CleanLease> {
        CleanLease::acquire(dir, LeaseMode::Exclusive)
    }

    pub(crate) fn enter(dir: &Path) -> Result<Self> {
        Self::join(dir, std::env::var(FAMILY_ENV).ok().as_deref())
    }

    fn join(dir: &Path, inherited: Option<&str>) -> Result<Self> {
        let maintenance = CleanLease::acquire(dir, LeaseMode::Shared)?;
        let gate = dir.join(GATE);
        let mut admission = locked(&gate)?;
        let active = open(&dir.join(ACTIVE))?;
        let family = match active.try_lock() {
            Ok(()) => {
                let id = Uuid::new_v4().to_string();
                admission.set_len(0)?;
                admission.write_all(id.as_bytes())?;
                active.unlock()?;
                Some(id)
            }
            Err(TryLockError::WouldBlock) => {
                let id = owner(&mut admission)?;
                if !id.is_empty() && inherited == Some(id.as_str()) {
                    Some(id)
                } else {
                    // Revoke the entire cohort. B can finish before A's hook rejects.
                    admission.set_len(0)?;
                    None
                }
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        };
        active.lock_shared()?;
        Ok(Self {
            gate,
            family,
            _active: active,
            _maintenance: maintenance,
        })
    }

    pub(crate) fn family(&self) -> &str {
        self.family.as_deref().unwrap_or("")
    }

    pub(crate) fn rollback(&self, restore: impl FnOnce() -> Result<()>) -> Result<()> {
        // Hold admission through restore, not just through the ownership check.
        let mut admission = locked(&self.gate)?;
        if self.family.is_none() || owner(&mut admission)? != self.family() {
            return Err(Error::RollbackConflict);
        }
        restore()
    }
}

fn busy(e: TryLockError) -> Error {
    match e {
        TryLockError::WouldBlock => Error::CleanConflict,
        TryLockError::Error(e) => e.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_does_not_wait_on_rollback() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_owned();
        let w = Writer::join(&dir, None).unwrap();
        w.rollback(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(matches!(
                    Writer::reserve_clean(&dir),
                    Err(Error::CleanConflict)
                ));
            });
            assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(true));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn exclusion_lasts_until_all_writers_leave() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let first = Writer::join(dir, None).unwrap();
        let child = Writer::join(dir, Some(first.family())).unwrap();
        child.rollback(|| Ok(())).unwrap();

        let second = Writer::join(dir, None).unwrap();
        assert!(matches!(
            first.rollback(|| panic!("rewound B")),
            Err(Error::RollbackConflict)
        ));
        drop(first);
        assert!(matches!(
            second.rollback(|| panic!("rewound A")),
            Err(Error::RollbackConflict)
        ));
        drop(second);
        assert!(matches!(
            child.rollback(|| panic!("rewound B")),
            Err(Error::RollbackConflict)
        ));
        let stale = child.family().to_owned();
        drop(child);
        let next = Writer::join(dir, Some(&stale)).unwrap();
        assert_ne!(next.family(), stale);
        next.rollback(|| Ok(())).unwrap();
    }
}
