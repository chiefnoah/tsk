//! Execute dependency plans in source order, using the normal child task and queue operations.

use super::task_write::Edit;
use super::{CreatedDependency, Workspace};
use crate::errors::Result;
use crate::id::Id;
use crate::object::{StableId, Task};
use crate::placeholders::Plan;
use crate::{properties, references};
use git2::Repository;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn expand(
    ws: &Workspace,
    repo: &Repository,
    stable: &StableId,
    task: &mut Task,
    id: Id,
) -> Result<Vec<CreatedDependency>> {
    let Some(plan) = Plan::parse(&task.content) else {
        return Ok(Vec::new());
    };
    execute(ws, id, plan)?.apply(repo, stable, task)
}

pub(super) fn execute(ws: &Workspace, id: Id, plan: Plan<'_>) -> Result<Expansion> {
    let source_ref = references::human_ref(&ws.namespace()?, id);
    let mut content = String::new();
    let mut created = Vec::with_capacity(plan.children.len());
    for (literal, title) in plan.children {
        content.push_str(literal);
        let child = create_child(ws, title, &source_ref)?;
        content.push_str(&child.task_ref);
        created.push(child);
    }
    content.push_str(plan.tail);
    Ok(Expansion { content, created })
}

pub(super) struct Expansion {
    content: String,
    created: Vec<CreatedDependency>,
}

impl Expansion {
    /// Publish the parent changes after every child succeeds. Reports retain duplicates.
    pub(super) fn apply(
        self,
        repo: &Repository,
        stable: &StableId,
        task: &mut Task,
    ) -> Result<Vec<CreatedDependency>> {
        // Children can change incoming links and dependencies. The persisted references also
        // identify targets whose backlinks the final parent write must remove.
        let mut latest = Workspace::read_task_obj(repo, stable)?.properties;
        for key in [
            properties::BLOCKS_KEY,
            properties::REFERENCED_BY_KEY,
            properties::DEPENDS_ON_KEY,
            properties::REFERENCES_KEY,
        ] {
            if let Some(values) = latest.remove(key) {
                task.properties.insert(key.to_owned(), values);
            } else {
                task.properties.remove(key);
            }
        }
        add_links(
            &mut task.properties,
            properties::DEPENDS_ON_KEY,
            self.created.iter().map(|child| child.task_ref.clone()),
        );
        task.content = self.content;
        Ok(self.created)
    }
}

fn create_child(ws: &Workspace, title: String, source_ref: &str) -> Result<CreatedDependency> {
    let mut task = ws.new_task(title, String::new())?;
    add_links(
        &mut task.attributes,
        properties::BLOCKS_KEY,
        [source_ref.to_owned()],
    );
    // new_task resolved the child's placeholders. Only its blocks property changed.
    Edit::new(&task).write(&ws.repo()?, &ws.namespace()?)?;
    let task_ref = references::human_ref(&ws.namespace()?, task.id);
    let title = task.title.clone();
    ws.push_task(task)?;
    Ok(CreatedDependency { task_ref, title })
}

fn add_links(
    properties: &mut BTreeMap<String, Vec<String>>,
    key: &str,
    links: impl IntoIterator<Item = String>,
) {
    let mut values: BTreeSet<_> = properties
        .remove(key)
        .unwrap_or_default()
        .into_iter()
        .collect();
    values.extend(links);
    properties.insert(key.to_owned(), values.into_iter().collect());
}
