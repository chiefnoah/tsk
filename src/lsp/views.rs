//! File-based clients can open a definition without a custom URI handler.

use crate::errors::{Error, Result};
use crate::id::Id;
use lsp_types::Url;
use std::collections::{HashMap, hash_map::Entry};
use std::io::Write;
use tempfile::TempPath;

#[derive(Default)]
pub(super) struct Views {
    files: HashMap<(Id, String), TempPath>,
}

impl Views {
    pub(super) fn snapshot(&mut self, id: Id, text: String) -> Result<Url> {
        // Reuse identical views. Keep earlier versions available for the editor's jump list.
        let path = match self.files.entry((id, text)) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let mut file = tempfile::Builder::new()
                    .prefix(&format!("tsk-lsp-{id}-"))
                    .suffix(".tsk-view")
                    .tempfile()?;
                file.write_all(entry.key().1.as_bytes())?;
                let mut mode = file.as_file().metadata()?.permissions();
                mode.set_readonly(true);
                file.as_file().set_permissions(mode)?;
                entry.insert(file.into_temp_path())
            }
        };
        Url::from_file_path(path).map_err(|_| Error::Parse("Invalid task view path".into()))
    }
}

// Windows cannot delete a read-only file. Restore the attribute before TempPath drops it.
#[cfg(windows)]
impl Drop for Views {
    fn drop(&mut self) {
        for path in self.files.values() {
            if let Ok(metadata) = std::fs::metadata(path) {
                let mut mode = metadata.permissions();
                mode.set_readonly(false);
                let _ = std::fs::set_permissions(path, mode);
            }
        }
    }
}
