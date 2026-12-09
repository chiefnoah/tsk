//! Namespace property queries read the task trees, even if the search index is stale.

use super::{TaskRow, Workspace};
use crate::errors::Result;
use crate::id::Id;
use crate::namespace;
use crate::object::{self, StableId, Task};
use crate::page::{EntryCount, Page, PageNumber};
use git2::Repository;
use std::collections::BTreeSet;

pub(crate) struct PropertyPage {
    pub namespace: String,
    pub window: Page,
    pub rows: Vec<TaskRow>,
}

impl Workspace {
    /// Unique property keys on tasks bound in `name`, sorted alphabetically.
    pub fn namespace_property_keys(&self, name: &str) -> Result<Vec<String>> {
        let mut keys = BTreeSet::new();
        visit_bound_tasks(&self.repo()?, name, |_, _, task| {
            keys.extend(task.properties.into_keys());
        })?;
        Ok(keys.into_iter().collect())
    }

    pub(crate) fn property_page(&self, key: &str, requested: usize) -> Result<PropertyPage> {
        let repo = self.repo()?;
        let namespace = self.namespace()?;
        let mut matches = Vec::new();
        visit_bound_tasks(&repo, &namespace, |id, stable, task| {
            if task.properties.contains_key(key) {
                matches.push(TaskRow {
                    id,
                    stable,
                    title: task.title().to_owned(),
                });
            }
        })?;

        // Missing tasks and nonmatches do not count toward the page bounds.
        let window = Page::new(EntryCount(matches.len()), PageNumber(requested));
        let rows = matches
            .into_iter()
            .skip(window.range.start)
            .take(window.range.len())
            .collect();
        Ok(PropertyPage {
            namespace,
            window,
            rows,
        })
    }
}

fn visit_bound_tasks(
    repo: &Repository,
    name: &str,
    mut visit: impl FnMut(Id, StableId, Task),
) -> Result<()> {
    // The binding map visits human IDs in numeric order, including aliases for the same task.
    for (human, stable) in namespace::read(repo, name)?.mapping {
        if let Some(task) = object::read(repo, &stable)? {
            visit(Id(human), stable, task);
        }
    }
    Ok(())
}
