//! Coordinate snapshot rollback between cooperating tsk commands in the same Git repository.

use crate::errors::{Error, Result};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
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
    Ok(std::io::read_to_string(file)?)
}

fn start_cohort(admission: &mut File, active: &File) -> Result<Option<String>> {
    let id = Uuid::new_v4().to_string();
    admission.set_len(0)?;
    admission.write_all(id.as_bytes())?;
    active.unlock()?;
    Ok(Some(id))
}

fn join_or_revoke(admission: &mut File, inherited: Option<&str>) -> Result<Option<String>> {
    let id = owner(admission)?;
    if !id.is_empty() && inherited == Some(id.as_str()) {
        return Ok(Some(id));
    }
    // Revoke the entire cohort. B can finish before A's hook rejects.
    admission.set_len(0)?;
    Ok(None)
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
            Ok(()) => start_cohort(&mut admission, &active)?,
            Err(TryLockError::WouldBlock) => join_or_revoke(&mut admission, inherited)?,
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
