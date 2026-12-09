//! Explicit drop and reopen transitions for a task and its active queue.

use super::{TaskIdentifier, Workspace};
use crate::errors::Result;
use crate::hooks::{HookPhase, IndexOp, IndexTarget};
use crate::id::Id;
use crate::properties::{CLOSED_ON_KEY, STATUS_DONE, STATUS_KEY, STATUS_OPEN};
use crate::queue;

enum ReopenQueue {
    Keep,
    PushTop,
}

impl Workspace {
    /// Drop a task from the active queue and mark it `status=done`. The
    /// namespace binding is kept so the task remains addressable by its
    /// human id (and discoverable via `tsk prop find status done`); the
    /// task object's commit history is preserved either way.
    pub fn drop(&self, identifier: TaskIdentifier) -> Result<Option<Id>> {
        self.drop_with_closed_on(identifier, None)
    }

    /// Like [`Workspace::drop`], optionally recording the enclosing repo's
    /// `HEAD` commit in `closed-on`.
    pub fn drop_with_closed_on(
        &self,
        identifier: TaskIdentifier,
        closed_on: Option<String>,
    ) -> Result<Option<Id>> {
        let (id, stable) = self.resolve_active_queue_member(identifier)?;
        let initial = self.task(TaskIdentifier::Id(id))?;
        let queue_name = self.queue()?;
        let active_ns = self.namespace()?;
        self.run_task_index_hook(
            HookPhase::Pre,
            IndexOp::Drop,
            queue_name.clone(),
            active_ns.clone(),
            IndexTarget {
                task_id: Some(id.to_string()),
                stable_id: stable,
                title: initial.title,
            },
        )?;
        let target = self.finish_drop(id, &queue_name, closed_on)?;
        self.run_task_index_hook(
            HookPhase::Post,
            IndexOp::Drop,
            queue_name,
            active_ns,
            target,
        )?;
        Ok(Some(id))
    }

    fn finish_drop(
        &self,
        id: Id,
        queue_name: &str,
        closed_on: Option<String>,
    ) -> Result<IndexTarget> {
        // Reload so property edits made by pre/index/drop via child `tsk` calls persist.
        let mut task = self.task(TaskIdentifier::Id(id))?;
        let msg = self.queue_task_message("drop", id, &task.stable)?;
        queue::remove(&self.repo()?, queue_name, &task.stable, &msg)?;
        // Flip status=done in the task's tree + index.
        task.attributes
            .insert(STATUS_KEY.into(), vec![STATUS_DONE.into()]);
        if let Some(commit) = closed_on {
            task.attributes.insert(CLOSED_ON_KEY.into(), vec![commit]);
        }
        self.save_task(&task)?;
        Ok(IndexTarget {
            task_id: Some(id.to_string()),
            stable_id: task.stable,
            title: task.title,
        })
    }

    /// Flip a task back to `status=open`. By default this also pushes it to
    /// the top of the active queue; callers can opt out when they only want
    /// to update lifecycle state.
    pub fn reopen(&self, identifier: TaskIdentifier, queue_task: bool) -> Result<Id> {
        let initial = self.task(identifier)?;
        let id = initial.id;
        let queue_name = self.queue()?;
        let active_ns = self.namespace()?;
        self.run_task_index_hook(
            HookPhase::Pre,
            IndexOp::Reopen,
            queue_name.clone(),
            active_ns.clone(),
            IndexTarget {
                task_id: Some(id.to_string()),
                stable_id: initial.stable,
                title: initial.title,
            },
        )?;
        let placement = if queue_task {
            ReopenQueue::PushTop
        } else {
            ReopenQueue::Keep
        };
        let target = self.finish_reopen(id, &queue_name, placement)?;
        self.run_task_index_hook(
            HookPhase::Post,
            IndexOp::Reopen,
            queue_name,
            active_ns,
            target,
        )?;
        Ok(id)
    }

    fn finish_reopen(
        &self,
        id: Id,
        queue_name: &str,
        placement: ReopenQueue,
    ) -> Result<IndexTarget> {
        let mut task = self.task(TaskIdentifier::Id(id))?;
        task.attributes
            .insert(STATUS_KEY.into(), vec![STATUS_OPEN.into()]);
        self.save_task(&task)?;
        if let ReopenQueue::PushTop = placement {
            let msg = self.queue_task_message("reopen", id, &task.stable)?;
            queue::push_top(&self.repo()?, queue_name, task.stable.clone(), &msg)?;
        }
        Ok(IndexTarget {
            task_id: Some(id.to_string()),
            stable_id: task.stable,
            title: task.title,
        })
    }
}
