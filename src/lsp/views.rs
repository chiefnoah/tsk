//! File-based clients can open a definition without a custom URI handler.

use crate::errors::{Error, Result};
use crate::id::Id;
use lsp_types::Url;
use std::collections::{HashMap, hash_map::Entry};
use std::fs::File;
use std::io::Write;
#[cfg(windows)]
use std::path::Path;
use tempfile::TempPath;

#[derive(Default)]
pub(super) struct Views {
    files: HashMap<(Id, String), TempPath>,
}

fn lock_file(file: &File) -> Result<()> {
    let mut mode = file.metadata()?.permissions();
    mode.set_readonly(true);
    file.set_permissions(mode)?;
    Ok(())
}

fn write_snapshot(id: Id, text: &str) -> Result<TempPath> {
    let mut file = tempfile::Builder::new()
        .prefix(&format!("tsk-lsp-{id}-"))
        .suffix(".tsk-view")
        .tempfile()?;
    file.write_all(text.as_bytes())?;
    lock_file(file.as_file())?;
    Ok(file.into_temp_path())
}

impl Views {
    pub(super) fn snapshot(&mut self, id: Id, text: String) -> Result<Url> {
        // Reuse identical views. Keep earlier versions available for the editor's jump list.
        let path = match self.files.entry((id, text)) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let temp = write_snapshot(id, &entry.key().1)?;
                entry.insert(temp)
            }
        };
        Url::from_file_path(path).map_err(|_| Error::Parse("Invalid task view path".into()))
    }
}

#[cfg(windows)]
fn clear_readonly(path: &Path) {
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    let mut mode = metadata.permissions();
    mode.set_readonly(false);
    let _ = std::fs::set_permissions(path, mode);
}

// Windows cannot delete a read-only file. Restore the attribute before TempPath drops it.
#[cfg(windows)]
impl Drop for Views {
    fn drop(&mut self) {
        for path in self.files.values() {
            clear_readonly(path);
        }
    }
}
