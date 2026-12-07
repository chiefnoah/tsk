//! Save task edits and synchronize the source task's references with backlinks on its targets.

use super::{SaveTaskOutcome, Task, Workspace, dependencies};
use crate::errors::Result;
use crate::id::Id;
use crate::object::{StableId, Task as TaskObj};
use crate::{properties, references};
use git2::Repository;

impl Workspace {
    /// Return whether the edit added a commit to the source task's history.
    pub fn save_task(&self, task: &Task) -> Result<bool> {
        Ok(self.save_task_with_outcome(task)?.wrote)
    }

    pub fn save_task_with_outcome(&self, task: &Task) -> Result<SaveTaskOutcome> {
        let repo = self.repo()?;
        let mut task_obj = TaskObj {
            content: Self::task_content(&task.title, &task.body),
            properties: task.attributes.clone(),
        };
        let created_dependencies = dependencies::expand(self, &mut task_obj, task.id)?;
        let wrote = persist(
            &repo,
            &self.namespace()?,
            &task.stable,
            &mut task_obj,
            task.id,
            "edit",
        )?;
        Ok(SaveTaskOutcome {
            wrote,
            created_dependencies,
        })
    }
}

/// Update an existing task, including a new parent after dependency expansion.
pub(super) fn persist(
    repo: &Repository,
    namespace: &str,
    stable: &StableId,
    task: &mut TaskObj,
    id: Id,
    message: &str,
) -> Result<bool> {
    let refresh = references::refresh_task(repo, namespace, task, id, stable)?;
    let wrote = properties::update_task(repo, stable, task, message)?;
    // A no-op on the source can still repair a target left stale by a failed save.
    references::sync_referenced_by(
        repo,
        stable,
        &refresh.source_ref,
        &refresh.old_refs,
        &refresh.new_refs,
    )?;
    Ok(wrote)
}
