//! Queue reordering and its pre- and post-index hooks.

use super::{QueueEnd, TaskIdentifier, Workspace};
use crate::errors::Result;
use crate::hooks::{HookPhase, IndexContext, IndexOp};
use crate::object::StableId;
use crate::queue;
use git2::Repository;

// Both rotations use the same queue history message, but have distinct hook names.
const ROTATE_MESSAGE: &str = "rotate";

impl Workspace {
    pub fn swap_top(&self) -> Result<()> {
        self.reorder_top::<2>(IndexOp::Swap, "swap", |pair| pair.swap(0, 1))
    }

    pub fn rot(&self) -> Result<()> {
        self.reorder_top::<3>(IndexOp::Rot, ROTATE_MESSAGE, |top| top.rotate_right(1))
    }

    pub fn tor(&self) -> Result<()> {
        self.reorder_top::<3>(IndexOp::Tor, ROTATE_MESSAGE, |top| top.rotate_left(1))
    }

    fn reorder_top<const N: usize>(
        &self,
        op: IndexOp,
        message: &str,
        reorder: impl FnOnce(&mut [StableId; N]),
    ) -> Result<()> {
        let repo = self.repo()?;
        let queue_name = self.queue()?;
        let active_ns = self.namespace()?;
        let stdin = self.queue_index_stdin(&repo, &queue_name)?;
        self.with_pre_rollback(|| {
            self.run_index_hook(IndexContext {
                phase: HookPhase::Pre,
                op,
                queue: queue_name.clone(),
                namespace: active_ns.clone(),
                task_id: None,
                stable_id: None,
                title: None,
                stdin,
            })
        })?;
        // Hooks still run when the index is too short. A pre-hook can also change its length.
        self.mutate_index(
            |idx| {
                if let Some(top) = idx.first_chunk_mut::<N>() {
                    reorder(top);
                }
            },
            message,
        )?;
        let post_stdin = self.queue_index_stdin(&self.repo()?, &queue_name)?;
        self.run_index_hook(IndexContext {
            phase: HookPhase::Post,
            op,
            queue: queue_name,
            namespace: active_ns,
            task_id: None,
            stable_id: None,
            title: None,
            stdin: post_stdin,
        })
    }

    fn move_in_index(&self, identifier: TaskIdentifier, end: QueueEnd) -> Result<()> {
        let (id, stable) = self.resolve_active_queue_member(identifier)?;
        let op = match end {
            QueueEnd::Top => IndexOp::Prioritize,
            QueueEnd::Bottom => IndexOp::Deprioritize,
        };
        let initial = self.task(TaskIdentifier::Id(id))?;
        let queue_name = self.queue()?;
        let active_ns = self.namespace()?;
        self.with_pre_rollback(|| {
            self.run_index_hook(IndexContext {
                phase: HookPhase::Pre,
                op,
                queue: queue_name.clone(),
                namespace: active_ns.clone(),
                task_id: Some(id.to_string()),
                stable_id: Some(stable.clone()),
                title: Some(initial.title.clone()),
                stdin: String::new(),
            })
        })?;
        let msg = self.queue_task_message(op.as_str(), id, &stable)?;
        self.mutate_index(
            |idx| {
                idx.retain(|s| s != &stable);
                match end {
                    QueueEnd::Top => idx.insert(0, stable.clone()),
                    QueueEnd::Bottom => idx.push(stable.clone()),
                }
            },
            &msg,
        )?;
        let reloaded = self.task(TaskIdentifier::Id(id))?;
        self.run_index_hook(IndexContext {
            phase: HookPhase::Post,
            op,
            queue: queue_name,
            namespace: active_ns,
            task_id: Some(id.to_string()),
            stable_id: Some(stable),
            title: Some(reloaded.title),
            stdin: String::new(),
        })
    }

    pub fn prioritize(&self, identifier: TaskIdentifier) -> Result<()> {
        self.move_in_index(identifier, QueueEnd::Top)
    }

    pub fn deprioritize(&self, identifier: TaskIdentifier) -> Result<()> {
        self.move_in_index(identifier, QueueEnd::Bottom)
    }

    fn mutate_index<F: FnOnce(&mut Vec<StableId>)>(&self, f: F, msg: &str) -> Result<()> {
        let repo = self.repo()?;
        let active_queue = self.queue()?;
        let mut q = queue::read(&repo, &active_queue)?;
        f(&mut q.index);
        queue::write(&repo, &active_queue, &q, msg)
    }

    fn queue_index_stdin(&self, repo: &Repository, queue_name: &str) -> Result<String> {
        let q = queue::read(repo, queue_name)?;
        Ok(q.index.iter().map(|s| format!("{}\n", s.0)).collect())
    }
}
