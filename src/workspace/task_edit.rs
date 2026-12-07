//! Save task edits and synchronize the source task's references with backlinks on its targets.

use super::task_write::Edit;
use super::{SaveTaskOutcome, Task, Workspace, dependencies};
use crate::errors::Result;

impl Workspace {
    /// Return whether the edit added a commit to the source task's history.
    pub fn save_task(&self, task: &Task) -> Result<bool> {
        Ok(self.save_task_with_outcome(task)?.wrote)
    }

    pub fn save_task_with_outcome(&self, task: &Task) -> Result<SaveTaskOutcome> {
        let repo = self.repo()?;
        let mut edit = Edit::new(task);
        let created_dependencies =
            dependencies::expand(self, &repo, &task.stable, &mut edit.object, task.id)?;
        let wrote = edit.write(&repo, &self.namespace()?)?;
        Ok(SaveTaskOutcome {
            wrote,
            created_dependencies,
        })
    }
}
