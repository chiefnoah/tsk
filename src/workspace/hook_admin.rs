//! Manage shared hook scripts and their clone-local approvals.

use super::{LogCommit, Workspace};
use crate::errors::{Error, Result};
use crate::hooks::{self, HookEntry, HookId};
use git2::Repository;

impl Workspace {
    pub fn log_hooks(&self) -> Result<Vec<LogCommit>> {
        self.log_ref(hooks::HOOKS_REF)
    }

    pub fn list_hooks(&self) -> Result<Vec<HookEntry>> {
        hooks::list(&self.repo()?, &self.path)
    }

    pub fn read_hook(&self, id: &HookId) -> Result<Option<Vec<u8>>> {
        Ok(hooks::read(&self.repo()?, id)?.map(|(_, bytes)| bytes))
    }

    pub fn create_hook(&self, id: &HookId, script: &[u8]) -> Result<()> {
        let repo = self.repo()?;
        if hooks::read(&repo, id)?.is_some() {
            return Err(Error::Parse(format!(
                "Hook '{id}' already exists. Use `tsk hook edit {id}` to modify it."
            )));
        }
        self.write_and_trust(&repo, id, script, &format!("create hook {id}"))
    }

    pub fn edit_hook(&self, id: &HookId, script: &[u8]) -> Result<()> {
        let repo = self.repo()?;
        if hooks::read(&repo, id)?.is_none() {
            return Err(Error::Parse(format!(
                "Hook '{id}' does not exist. Use `tsk hook create {id}` first."
            )));
        }
        self.write_and_trust(&repo, id, script, &format!("edit hook {id}"))
    }

    fn write_and_trust(
        &self,
        repo: &Repository,
        id: &HookId,
        script: &[u8],
        message: &str,
    ) -> Result<()> {
        // Approve the exact blob written. A local approval error leaves the shared write intact.
        let oid = hooks::write(repo, id, script, message)?;
        hooks::trust_hook(&self.path, id, oid)
    }

    pub fn delete_hook(&self, id: &HookId) -> Result<bool> {
        let repo = self.repo()?;
        let msg = format!("delete hook {id}");
        let deleted = hooks::delete(&repo, id, &msg)?;
        hooks::untrust_hook(&self.path, id)?;
        Ok(deleted)
    }

    pub fn trust_hook(&self, id: &HookId) -> Result<()> {
        let repo = self.repo()?;
        let (oid, _) = hooks::read(&repo, id)?
            .ok_or_else(|| Error::Parse(format!("Hook '{id}' not found")))?;
        hooks::trust_hook(&self.path, id, oid)
    }

    pub fn untrust_hook(&self, id: &HookId) -> Result<bool> {
        hooks::untrust_hook(&self.path, id)
    }
}
