//! Task birth, duplicate bindings, and admission to the active queue.

use super::{QueueEnd, STATUS_DONE, STATUS_OPEN, Task, TaskIdentifier, Workspace};
use crate::errors::{Error, Result};
use crate::hooks::{HookPhase, IndexContext, IndexOp};
use crate::id::Id;
use crate::object::{self, StableId, Task as TaskObj};
use crate::properties::{self, STATUS_KEY};
use crate::{namespace, queue, references};
use git2::Repository;

impl Workspace {
    /// Create a task from its birth content, or reuse an existing task with the same stable ID.
    /// Reuse a local binding even if the content later changed. Reopen done tasks and expand outstanding placeholders.
    /// Bind an unclaimed task locally. Refuse a task bound only in other namespaces.
    pub fn new_task(&self, title: String, body: String) -> Result<Task> {
        let repo = self.repo()?;
        let content = Self::task_content(&title, &body);
        // The birth blob fixes the stable ID before expansion can change the content.
        let content_oid = repo.blob(content.as_bytes())?;
        let stable = StableId(content_oid.to_string());
        let active_ns = self.namespace()?;

        if !object::exists(&repo, &stable) {
            return self.create_fresh(&repo, &active_ns, stable, content);
        }
        if let Some(human) = namespace::human_for(&repo, &active_ns, &stable)? {
            return self.reuse_bound(&repo, &active_ns, stable, human);
        }
        self.bind_unclaimed(&repo, &active_ns, stable)
    }

    fn create_fresh(
        &self,
        repo: &Repository,
        active_ns: &str,
        stable: StableId,
        content: String,
    ) -> Result<Task> {
        let mut obj = TaskObj::new(content);
        obj.properties
            .insert(STATUS_KEY.into(), vec![STATUS_OPEN.into()]);
        let human = namespace::assign_id(repo, active_ns, stable.clone(), "assign-id")?;
        let id = Id(human);
        let msg = format!("create {active_ns}-{human} {stable}");

        // Dependencies can refer back to the parent, so its birth must precede theirs.
        if Self::has_dependency_placeholder(&obj.content) {
            write_birth(repo, &obj, &stable, &msg)?;
            obj.content = self
                .expand_dependency_placeholders(&obj.content, &mut obj.properties, id)?
                .content;
            self.update_task_and_sync_refs(repo, &stable, &mut obj, id, "expand-dependencies")?;
        } else {
            let refresh = self.refresh_reference_properties(repo, &mut obj, id, &stable)?;
            write_birth(repo, &obj, &stable, &msg)?;
            properties::reindex_task(repo, &stable, &obj.properties)?;
            references::sync_referenced_by(
                repo,
                &stable,
                &refresh.source_ref,
                &refresh.old_refs,
                &refresh.new_refs,
            )?;
        }
        Ok(Self::make_task(id, stable, obj))
    }

    fn reuse_bound(
        &self,
        repo: &Repository,
        active_ns: &str,
        stable: StableId,
        human: u32,
    ) -> Result<Task> {
        let mut obj = Self::read_task_obj(repo, &stable)?;
        let is_done = obj
            .properties
            .get(STATUS_KEY)
            .is_some_and(|v| v.iter().any(|s| s == STATUS_DONE));
        if is_done {
            obj.properties
                .insert(STATUS_KEY.into(), vec![STATUS_OPEN.into()]);
        }
        let id = Id(human);
        let expanded = if Self::has_dependency_placeholder(&obj.content) {
            let expanded =
                self.expand_dependency_placeholders(&obj.content, &mut obj.properties, id)?;
            let changed = expanded.content != obj.content;
            obj.content = expanded.content;
            changed
        } else {
            false
        };
        if is_done || expanded {
            let msg = if is_done {
                format!("reopen {active_ns}-{human} {stable}")
            } else {
                "expand-dependencies".to_string()
            };
            self.update_task_and_sync_refs(repo, &stable, &mut obj, id, &msg)?;
        }
        Ok(Self::make_task(id, stable, obj))
    }

    fn bind_unclaimed(&self, repo: &Repository, active_ns: &str, stable: StableId) -> Result<Task> {
        // Preserve foreign bindings; report every conflict before allocating a local ID.
        let mut elsewhere = Vec::new();
        for ns_name in namespace::list_names(repo)? {
            if ns_name == active_ns {
                continue;
            }
            if let Some(h) = namespace::human_for(repo, &ns_name, &stable)? {
                elsewhere.push(format!("{ns_name}-{h}"));
            }
        }
        if !elsewhere.is_empty() {
            return Err(Error::Parse(format!(
                "task with this content is already bound at {} — use `tsk share {active_ns} -T <id>` or `tsk reopen -T <id>` to bind it into '{active_ns}'",
                elsewhere.join(", ")
            )));
        }
        let mut obj = Self::read_task_obj(repo, &stable)?;
        let human = namespace::assign_id(repo, active_ns, stable.clone(), "assign-id")?;
        if Self::has_dependency_placeholder(&obj.content) {
            obj.content = self
                .expand_dependency_placeholders(&obj.content, &mut obj.properties, Id(human))?
                .content;
            self.update_task_and_sync_refs(
                repo,
                &stable,
                &mut obj,
                Id(human),
                "expand-dependencies",
            )?;
        }
        Ok(Self::make_task(Id(human), stable, obj))
    }

    /// Create a new task and place it on the active queue. Runs `pre/index/<op>`
    /// before creating the task (rolling back `refs/tsk/*` on failure) and runs
    /// `post/index/<op>` after the task is committed and queued.
    pub fn create_and_queue(&self, title: String, body: String, end: QueueEnd) -> Result<Task> {
        let op = match end {
            QueueEnd::Top => IndexOp::Push,
            QueueEnd::Bottom => IndexOp::Append,
        };
        let content = Self::task_content(&title, &body);
        let repo = self.repo()?;
        let stable = StableId(repo.blob(content.as_bytes())?.to_string());
        let active_ns = self.namespace()?;
        let queue_name = self.queue()?;
        let existing_id =
            namespace::human_for(&repo, &active_ns, &stable)?.map(|h| Id(h).to_string());

        self.with_pre_rollback(|| {
            self.run_index_hook(IndexContext {
                phase: HookPhase::Pre,
                op,
                queue: queue_name.clone(),
                namespace: active_ns.clone(),
                task_id: existing_id.clone(),
                stable_id: Some(stable.clone()),
                title: Some(title.clone()),
                stdin: content.clone(),
            })
        })?;

        let task = self.new_task(title.clone(), body)?;
        let msg = self.queue_task_message(op.as_str(), task.id, &task.stable)?;
        match end {
            QueueEnd::Top => {
                queue::push_top(&self.repo()?, &queue_name, task.stable.clone(), &msg)?
            }
            QueueEnd::Bottom => {
                queue::push_bottom(&self.repo()?, &queue_name, task.stable.clone(), &msg)?
            }
        }

        self.run_index_hook(IndexContext {
            phase: HookPhase::Post,
            op,
            queue: queue_name,
            namespace: active_ns,
            task_id: Some(task.id.to_string()),
            stable_id: Some(task.stable.clone()),
            title: Some(title),
            stdin: content,
        })?;
        Ok(task)
    }

    pub fn push_task(&self, task: Task) -> Result<()> {
        let op = IndexOp::Push;
        let id = task.id;
        let stable = task.stable.clone();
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
                title: Some(task.title.clone()),
                stdin: task.to_string(),
            })
        })?;
        let msg = self.queue_task_message(op.as_str(), id, &stable)?;
        queue::push_top(&self.repo()?, &queue_name, stable.clone(), &msg)?;
        let reloaded = self.task(TaskIdentifier::Id(id))?;
        self.run_index_hook(IndexContext {
            phase: HookPhase::Post,
            op,
            queue: queue_name,
            namespace: active_ns,
            task_id: Some(id.to_string()),
            stable_id: Some(stable),
            title: Some(reloaded.title.clone()),
            stdin: reloaded.to_string(),
        })
    }
}

fn write_birth(repo: &Repository, obj: &TaskObj, expected: &StableId, message: &str) -> Result<()> {
    let created = object::create(repo, obj, message)?;
    if &created != expected {
        return Err(Error::Parse(format!(
            "stable id mismatch: expected {expected}, created {created}"
        )));
    }
    Ok(())
}
