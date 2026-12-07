//! Explicit drop and reopen transitions for a task and its active queue.

use super::{TaskIdentifier, Workspace};
use crate::errors::Result;
use crate::hooks::{HookPhase, IndexContext, IndexOp};
use crate::id::Id;
use crate::properties::{CLOSED_ON_KEY, STATUS_DONE, STATUS_KEY, STATUS_OPEN};
use crate::queue;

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
        self.with_pre_rollback(|| {
            self.run_index_hook(IndexContext {
                phase: HookPhase::Pre,
                op: IndexOp::Drop,
                queue: queue_name.clone(),
                namespace: active_ns.clone(),
                task_id: Some(id.to_string()),
                stable_id: Some(stable.clone()),
                title: Some(initial.title.clone()),
                stdin: String::new(),
            })
        })?;
        // Reload so property edits made by pre/index/drop via child `tsk` calls persist.
        let mut task = self.task(TaskIdentifier::Id(id))?;
        let repo = self.repo()?;
        let msg = self.queue_task_message("drop", id, &stable)?;
        queue::remove(&repo, &queue_name, &stable, &msg)?;
        // Flip status=done in the task's tree + index.
        task.attributes
            .insert(STATUS_KEY.into(), vec![STATUS_DONE.into()]);
        if let Some(commit) = closed_on {
            task.attributes.insert(CLOSED_ON_KEY.into(), vec![commit]);
        }
        self.save_task(&task)?;
        self.run_index_hook(IndexContext {
            phase: HookPhase::Post,
            op: IndexOp::Drop,
            queue: queue_name,
            namespace: active_ns,
            task_id: Some(id.to_string()),
            stable_id: Some(stable),
            title: Some(task.title),
            stdin: String::new(),
        })?;
        Ok(Some(id))
    }

    /// Flip a task back to `status=open`. By default this also pushes it to
    /// the top of the active queue; callers can opt out when they only want
    /// to update lifecycle state.
    pub fn reopen(&self, identifier: TaskIdentifier, queue_task: bool) -> Result<Id> {
        let initial = self.task(identifier)?;
        let id = initial.id;
        let stable = initial.stable.clone();
        let queue_name = self.queue()?;
        let active_ns = self.namespace()?;
        self.with_pre_rollback(|| {
            self.run_index_hook(IndexContext {
                phase: HookPhase::Pre,
                op: IndexOp::Reopen,
                queue: queue_name.clone(),
                namespace: active_ns.clone(),
                task_id: Some(id.to_string()),
                stable_id: Some(stable.clone()),
                title: Some(initial.title.clone()),
                stdin: String::new(),
            })
        })?;
        let mut task = self.task(TaskIdentifier::Id(id))?;
        task.attributes
            .insert(STATUS_KEY.into(), vec![STATUS_OPEN.into()]);
        self.save_task(&task)?;
        if queue_task {
            let msg = self.queue_task_message("reopen", id, &stable)?;
            queue::push_top(&self.repo()?, &queue_name, stable.clone(), &msg)?;
        }
        self.run_index_hook(IndexContext {
            phase: HookPhase::Post,
            op: IndexOp::Reopen,
            queue: queue_name,
            namespace: active_ns,
            task_id: Some(id.to_string()),
            stable_id: Some(stable),
            title: Some(task.title),
            stdin: String::new(),
        })?;
        Ok(id)
    }
}
