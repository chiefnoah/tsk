//! Persist prepared task content and its links. No child creation or queue operations occur here.

use super::Task;
use crate::backlink_repair::Pending;
use crate::errors::Result;
use crate::id::Id;
use crate::object::{StableId, Task as TaskObj};
use crate::{properties, references};
use git2::Repository;

/// Keep the edit tied to the task whose IDs it must use for persistence.
pub(super) struct Edit<'a> {
    source: &'a Task,
    pub(super) object: TaskObj,
}

impl<'a> Edit<'a> {
    pub(super) fn new(source: &'a Task) -> Self {
        Self {
            source,
            object: TaskObj {
                content: Task::content(&source.title, &source.body),
                properties: source.attributes.clone(),
            },
        }
    }

    pub(super) fn write(mut self, repo: &Repository, namespace: &str) -> Result<bool> {
        persist(
            repo,
            namespace,
            &self.source.stable,
            &mut self.object,
            self.source.id,
            "edit",
        )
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
    let pending = Pending::prepare(repo, stable, &refresh)?;
    let wrote = properties::update_task(repo, stable, task, message)?;
    // A no-op on the source can still repair a target left stale by a failed save.
    references::sync_referenced_by(
        repo,
        stable,
        &refresh.source_ref,
        &refresh.old_refs,
        &refresh.new_refs,
    )?;
    if let Some(pending) = pending {
        pending.finish(repo, stable, &refresh)?;
    }
    Ok(wrote)
}
