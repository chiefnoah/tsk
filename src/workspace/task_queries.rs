//! Read queue, namespace, and open-task listings for Workspace callers.

use super::{OpenTaskEntry, TaskRow, TextCache, Workspace, ns_reverse};
use crate::errors::Result;
use crate::id::Id;
use crate::object::{self, StableId};
use crate::properties::{STATUS_KEY, STATUS_OPEN};
use crate::{namespace, queue};
use git2::Repository;
use std::collections::{BTreeMap, BTreeSet};

impl TaskRow {
    // A missing task still has a visible binding. Its display title is empty.
    fn from_binding(repo: &Repository, human: u32, stable: StableId) -> Result<Self> {
        let title = Workspace::title_for(repo, &stable)?;
        Ok(Self {
            id: Id(human),
            stable,
            title,
        })
    }
}

impl Workspace {
    /// Check only the requested IDs against one copy of the namespace bindings.
    pub(crate) fn missing_task_ids(
        &self,
        name: &str,
        mut ids: BTreeSet<Id>,
    ) -> Result<BTreeSet<Id>> {
        let repo = self.repo()?;
        let bindings = namespace::read(&repo, name)?.mapping;
        ids.retain(|id| {
            bindings
                .get(&id.0)
                .and_then(|stable| object::commit_tip(&repo, stable))
                .is_none()
        });
        Ok(ids)
    }

    fn linked_task(&self, name: &str, id: Id) -> Result<Option<object::Task>> {
        let repo = self.repo()?;
        let Some(stable) = namespace::lookup(&repo, name, namespace::HumanId(id.0))? else {
            return Ok(None);
        };
        object::read(&repo, &stable)
    }

    /// Offer other namespaces only if the original target is still missing.
    pub(crate) fn link_candidates(&self, name: &str, id: Id) -> Result<Vec<(String, String)>> {
        let repo = self.repo()?;
        if live_task(&repo, name, id)?.is_some() {
            return Ok(Vec::new());
        }
        namespace::list_names(&repo)?
            .into_iter()
            .filter_map(|ns| candidate_entry(&repo, ns, name, id).transpose())
            .collect()
    }

    pub(crate) fn task_text(&self, name: &str, id: Id) -> Result<Option<String>> {
        Ok(self.linked_task(name, id)?.map(|task| task.content))
    }

    pub(crate) fn task_preview(&self, name: &str, id: Id) -> Result<Option<(String, Vec<String>)>> {
        Ok(self.linked_task(name, id)?.map(|mut task| {
            (
                task.title().to_owned(),
                task.properties.remove(STATUS_KEY).unwrap_or_default(),
            )
        }))
    }

    pub fn read_stack(&self) -> Result<Vec<TaskRow>> {
        self.read_queue_stack(&self.queue()?)
    }

    pub fn read_queue_stack(&self, queue_name: &str) -> Result<Vec<TaskRow>> {
        let repo = self.repo()?;
        let by_stable = ns_reverse(&namespace::read(&repo, &self.namespace()?)?);
        let mut out = Vec::new();
        for stable in queue::read(&repo, queue_name)?.index {
            // Skip tasks not visible in the active namespace (different ns owns them).
            let Some(&human) = by_stable.get(&stable) else {
                continue;
            };
            out.push(TaskRow::from_binding(&repo, human, stable)?);
        }
        Ok(out)
    }

    /// Every (human id, stable id, title) bound in the given namespace,
    /// sorted by human id ascending. Independent of any queue.
    pub fn list_namespace_tasks(&self, name: &str) -> Result<Vec<TaskRow>> {
        let repo = self.repo()?;
        namespace::read(&repo, name)?
            .mapping
            .into_iter()
            .map(|(human, stable)| TaskRow::from_binding(&repo, human, stable))
            .collect()
    }

    pub(crate) fn visit_namespace_text(
        &self,
        name: &str,
        cache: &mut TextCache,
        visit: impl FnMut(Id, &str, &str),
    ) -> Result<()> {
        cache.visit(&self.repo()?, name, visit)
    }

    /// Every open task bound in the active namespace, annotated with queue
    /// index membership. Queue membership is informational here; lifecycle
    /// comes from the task's `status` property.
    pub fn open_tasks(&self) -> Result<Vec<OpenTaskEntry>> {
        let repo = self.repo()?;
        let mut queues_by_stable = queues_by_task(&repo)?;
        namespace::read(&repo, &self.namespace()?)?
            .mapping
            .into_iter()
            .filter_map(|(human, stable)| {
                let queues = queues_by_stable.remove(&stable).unwrap_or_default();
                open_task_entry(&repo, human, &stable, queues).transpose()
            })
            .collect()
    }
}

fn live_task(repo: &Repository, ns: &str, id: Id) -> Result<Option<StableId>> {
    Ok(namespace::lookup(repo, ns, namespace::HumanId(id.0))?
        .filter(|stable| object::commit_tip(repo, stable).is_some()))
}

fn candidate_entry(
    repo: &Repository,
    ns: String,
    exclude: &str,
    id: Id,
) -> Result<Option<(String, String)>> {
    if ns == exclude || namespace::validate_name(&ns).is_err() {
        return Ok(None);
    }
    let Some(stable) = live_task(repo, &ns, id)? else {
        return Ok(None);
    };
    Ok(object::read_title(repo, &stable)?.map(|title| (ns, title)))
}

fn queues_by_task(repo: &Repository) -> Result<BTreeMap<StableId, Vec<String>>> {
    let mut map: BTreeMap<StableId, Vec<String>> = BTreeMap::new();
    for queue_name in queue::list_names(repo)? {
        for stable in queue::read(repo, &queue_name)?.index {
            map.entry(stable).or_default().push(queue_name.clone());
        }
    }
    Ok(map)
}

fn open_task_entry(
    repo: &Repository,
    human: u32,
    stable: &StableId,
    queues: Vec<String>,
) -> Result<Option<OpenTaskEntry>> {
    let Some(task) = object::read(repo, stable)? else {
        return Ok(None);
    };
    let is_open = task
        .properties
        .get(STATUS_KEY)
        .is_some_and(|values| values.iter().any(|value| value == STATUS_OPEN));
    if !is_open {
        return Ok(None);
    }
    Ok(Some(OpenTaskEntry {
        id: Id(human),
        title: task.title().to_string(),
        queues,
    }))
}
