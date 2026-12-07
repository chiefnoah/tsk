//! Inbox transfers and the refs each operation sends or receives.

use super::{TaskIdentifier, Workspace};
use crate::errors::{Error, Result};
use crate::id::Id;
use crate::object::StableId;
use crate::properties::{STATUS_KEY, STATUS_OPEN};
use crate::{namespace, properties, queue};
use git2::Repository;

/// One pending inbox item in the active queue.
pub struct InboxItem {
    pub key: String,
    pub source_queue: String,
    #[allow(dead_code)] // exposed for callers; constructed by workspace
    pub stable: StableId,
    pub title: String,
}

impl Workspace {
    /// Move a task from the active queue's index into `target_queue`'s inbox.
    pub fn assign_to_queue(
        &self,
        identifier: TaskIdentifier,
        target_queue: &str,
    ) -> Result<(String, StableId)> {
        let cur = self.queue()?;
        if target_queue == cur {
            return Err(Error::Parse(
                "Refusing to assign a task to its own queue".into(),
            ));
        }
        queue::validate_name(target_queue)?;
        let (id, stable) = self.resolve_active_queue_member(identifier)?;
        let repo = self.repo()?;
        let key = queue::inbox_key(&cur, id.0);
        let assign_msg = self.queue_task_message("assign", id, &stable)?;
        queue::add_to_inbox(
            &repo,
            target_queue,
            key.clone(),
            stable.clone(),
            &assign_msg,
        )?;
        let assigned_out_msg = self.queue_task_message("assigned-out", id, &stable)?;
        queue::remove(&repo, &cur, &stable, &assigned_out_msg)?;
        Ok((key, stable))
    }

    fn task_has_queue_membership(&self, stable: &StableId) -> Result<bool> {
        let repo = self.repo()?;
        for name in self.list_queues()? {
            let q = queue::read(&repo, &name)?;
            if q.index.iter().any(|s| s == stable) || q.inbox.values().any(|s| s == stable) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn list_inbox(&self) -> Result<Vec<InboxItem>> {
        let repo = self.repo()?;
        let mut out = Vec::new();
        let q = queue::read(&repo, &self.queue()?)?;
        for (key, stable) in q.ordered_inbox() {
            let source_queue = queue::split_inbox_key(key).map_or(key, |(source, _)| source);
            let title = Self::title_for(&repo, stable)?;
            out.push(InboxItem {
                key: key.to_owned(),
                source_queue: source_queue.to_owned(),
                stable: stable.clone(),
                title,
            });
        }
        Ok(out)
    }

    /// Accept an unqueued task into the active queue. This gives unassigned
    /// open tasks the same workflow shape as accepting work from an inbox.
    pub fn accept_unassigned(&self, identifier: TaskIdentifier) -> Result<(Id, StableId)> {
        let (id, stable) = self.resolve(identifier)?;
        if self.task_has_queue_membership(&stable)? {
            return Err(Error::Parse(format!(
                "Task {id} is already assigned to a queue or inbox"
            )));
        }

        let mut task = self.task(TaskIdentifier::Id(id))?;
        task.attributes
            .insert(STATUS_KEY.into(), vec![STATUS_OPEN.into()]);
        self.save_task(&task)?;

        let msg = self.queue_task_message("accept", id, &stable)?;
        queue::push_top(&self.repo()?, &self.queue()?, stable.clone(), &msg)?;
        Ok((id, stable))
    }

    /// Accept an inbox item: bind to a human id in the active namespace
    /// (if not already), and push onto the top of the active queue.
    pub fn accept_inbox(&self, key: &str) -> Result<Id> {
        let repo = self.repo()?;
        let active_queue = self.queue()?;
        let stable = queue::read(&repo, &active_queue)?
            .inbox
            .get(key)
            .cloned()
            .ok_or_else(|| Error::Parse(format!("Inbox item '{key}' not found")))?;
        let human =
            namespace::ensure_bound(&repo, &self.namespace()?, stable.clone(), "accept-bind")?;
        let accept_msg = self.queue_task_message("accept", Id(human), &stable)?;
        queue::take_from_inbox(&repo, &active_queue, key, &accept_msg)?;
        let push_msg = self.queue_task_message("accept-push", Id(human), &stable)?;
        queue::push_top(&repo, &active_queue, stable, &push_msg)?;
        Ok(Id(human))
    }

    /// Remove the item. If its key names another queue, send it back with the original suffix.
    /// Report the source from the key, even if it equals the active queue.
    pub fn reject_inbox<'a>(&self, key: &'a str) -> Result<Option<&'a str>> {
        let repo = self.repo()?;
        let active_queue = self.queue()?;
        let stable = queue::read(&repo, &active_queue)?
            .inbox
            .get(key)
            .cloned()
            .ok_or_else(|| Error::Parse(format!("Inbox item '{key}' not found")))?;
        let reject_msg = format!("reject {key} {stable}");
        let stable = queue::take_from_inbox(&repo, &active_queue, key, &reject_msg)?
            .ok_or_else(|| Error::Parse(format!("Inbox item '{key}' not found")))?;
        let Some((source, suffix)) = queue::split_inbox_key(key) else {
            return Ok(None);
        };
        if source != active_queue {
            let return_key = format!("{active_queue}-{suffix}");
            let return_msg = format!("reject-return {return_key} {stable}");
            queue::add_to_inbox(&repo, source, return_key, stable, &return_msg)?;
        }
        Ok(Some(source))
    }

    /// Refs to push after `assign_to_queue`: the target queue (gained an
    /// inbox entry), the task ref itself (so the receiver can read the
    /// body), and every property index that already references this task.
    pub fn refs_for_assign_out(
        &self,
        target_queue: &str,
        stable: &StableId,
    ) -> Result<Vec<String>> {
        let repo = self.repo()?;
        let mut refs = vec![queue::refname(target_queue), stable.refname()];
        refs.extend(Self::property_refs_for_task(&repo, stable)?);
        Ok(refs)
    }

    // Share index discovery without changing each transfer's leading refs.
    fn property_refs_for_task(repo: &Repository, stable: &StableId) -> Result<Vec<String>> {
        let mut refs = Vec::new();
        for key in properties::list_keys(repo)? {
            let entries = properties::read(repo, &key)?;
            if entries.contains_key(stable) {
                refs.push(properties::refname(&key));
            }
        }
        Ok(refs)
    }

    /// Refs to push after `accept_inbox`: the active queue (entry moved
    /// from inbox to index) and the active namespace (the receiver may have
    /// allocated a new human id binding the accepted task).
    pub fn refs_for_accept_inbox(&self) -> Result<Vec<String>> {
        Ok(vec![
            queue::refname(&self.queue()?),
            namespace::refname(&self.namespace()?),
        ])
    }

    /// Refs to push after accepting an unqueued task: the active queue,
    /// namespace binding, task object, and property indices containing it.
    pub fn refs_for_accept_unassigned(&self, stable: &StableId) -> Result<Vec<String>> {
        let repo = self.repo()?;
        let mut refs = vec![
            queue::refname(&self.queue()?),
            namespace::refname(&self.namespace()?),
            stable.refname(),
        ];
        refs.extend(Self::property_refs_for_task(&repo, stable)?);
        Ok(refs)
    }

    /// Refs to push after `reject_inbox`: the active queue (entry left the
    /// inbox) and the source queue (entry was bounced back into its inbox).
    pub fn refs_for_reject_inbox(&self, source_queue: &str) -> Result<Vec<String>> {
        Ok(vec![
            queue::refname(&self.queue()?),
            queue::refname(source_queue),
        ])
    }

    /// Refs to fetch before listing the inbox: just the active queue.
    pub fn refs_for_inbox_pull(&self) -> Result<Vec<String>> {
        Ok(vec![queue::refname(&self.queue()?)])
    }
}
