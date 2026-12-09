//! Transfer task histories by mbox and optionally bind them in the recipient namespace.

use super::{ImportOutcome, ImportedCommits, TaskIdentifier, Workspace};
use crate::errors::Result;
use crate::{namespace, patch};

impl Workspace {
    /// Export the requested task histories in order, with optional sender binding hints.
    pub fn export_tasks(&self, identifiers: &[TaskIdentifier], bind: bool) -> Result<String> {
        let repo = self.repo()?;
        let mut out = String::new();
        for ident in identifiers {
            let (id, stable) = self.resolve(ident.clone())?;
            let opts = patch::ExportOpts {
                bind: if bind {
                    Some((self.namespace()?, id.0))
                } else {
                    None
                },
            };
            out.push_str(&patch::export_task(&repo, &stable, &opts)?);
        }
        Ok(out)
    }

    /// Import the histories before assigning any human IDs in the active namespace.
    pub fn import_task(&self, mbox: &str, bind: bool) -> Result<Vec<ImportOutcome>> {
        let repo = self.repo()?;
        let results = patch::import_mbox(&repo, mbox)?;
        let mut out = Vec::with_capacity(results.len());
        for res in results {
            let bound_human = if bind {
                Some(namespace::ensure_bound(
                    &repo,
                    &self.namespace()?,
                    res.stable.clone(),
                    "import-bind",
                )?)
            } else {
                None
            };
            out.push(ImportOutcome {
                stable: res.stable,
                commits_imported: ImportedCommits(res.commits_imported.0),
                bound_human,
            });
        }
        Ok(out)
    }
}
