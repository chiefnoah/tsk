//! Expand task placeholders in source order, using the normal child task and queue operations.

use super::task_write::Edit;
use super::{CreatedDependency, Workspace};
use crate::errors::Result;
use crate::id::Id;
use crate::object::Task;
use crate::{properties, references};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

const OPEN: &str = "[>";
const CLOSE: &str = "<]";

/// A fresh parent needs a birth commit before its first child can refer to it.
pub(super) fn has_placeholders(content: &str) -> bool {
    placeholders(content).next().is_some()
}

pub(super) fn expand(ws: &Workspace, task: &mut Task, id: Id) -> Result<Vec<CreatedDependency>> {
    let mut spans = placeholders(&task.content).peekable();
    if spans.peek().is_none() {
        return Ok(Vec::new());
    }
    let source_ref = references::human_ref(&ws.namespace()?, id);
    let mut content = String::with_capacity(task.content.len());
    let mut created = Vec::new();
    let mut cursor = 0;

    for (span, title) in spans {
        content.push_str(&task.content[cursor..span.start]);
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        let child = create_child(ws, title, &source_ref)?;
        content.push_str(&child.task_ref);
        created.push(child);
        cursor = span.end;
    }
    content.push_str(&task.content[cursor..]);

    // Publish parent changes only after every child succeeds. Edit reports retain duplicates.
    add_links(
        &mut task.properties,
        properties::DEPENDS_ON_KEY,
        created.iter().map(|child| child.task_ref.clone()),
    );
    task.content = content;
    Ok(created)
}

fn placeholders(content: &str) -> impl Iterator<Item = (Range<usize>, &str)> {
    let mut cursor = 0;
    std::iter::from_fn(move || {
        let start = cursor + content[cursor..].find(OPEN)?;
        let title_start = start + OPEN.len();
        let title_end = title_start + content[title_start..].find(CLOSE)?;
        cursor = title_end + CLOSE.len();
        Some((start..cursor, &content[title_start..title_end]))
    })
    .filter(|(_, title)| !title.trim().is_empty())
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
