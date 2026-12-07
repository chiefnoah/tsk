//! Coordinate snapshot rollback between cooperating tsk commands in the same Git repository.

use crate::errors::{Error, Result};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub(crate) const FAMILY_ENV: &str = "TSK_ROLLBACK_FAMILY";
const GATE: &str = "rollback-gate";
const ACTIVE: &str = "rollback-writers";

pub(crate) struct Writer {
    gate: PathBuf,
    family: Option<String>,
    _active: File,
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
    pub(crate) fn enter(dir: &Path) -> Result<Self> {
        Self::join(dir, std::env::var(FAMILY_ENV).ok().as_deref())
    }

    fn join(dir: &Path, inherited: Option<&str>) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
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

#[cfg(test)]
mod tests {
    use super::*;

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
