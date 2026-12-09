//! Read a stable task and resolve only the links the browser displays.

use super::{LogCommit, Workspace};
use crate::errors::Result;
use crate::id::Id;
use crate::namespace;
use crate::object::{self, StableId};
use git2::{Oid, Repository};
use std::collections::BTreeMap;

pub(crate) struct TaskReader<'a> {
    ws: &'a Workspace,
    repo: Repository,
}

pub(crate) struct TaskDetail {
    pub title: String,
    pub content: String,
    pub properties: BTreeMap<String, Vec<String>>,
    pub bindings: Vec<(String, Id)>,
}

impl Workspace {
    /// Reuse one repository handle for the page and its link lookups.
    pub(crate) fn task_reader(&self) -> Result<TaskReader<'_>> {
        Ok(TaskReader {
            ws: self,
            repo: self.repo()?,
        })
    }
}

impl TaskReader<'_> {
    pub(crate) fn detail(&self, stable: &StableId) -> Result<Option<TaskDetail>> {
        let Some(task) = object::read(&self.repo, stable)? else {
            return Ok(None);
        };
        let bindings = self
            .ws
            .page_bindings(&self.repo, |id| id == stable)?
            .remove(stable)
            .unwrap_or_default();
        Ok(Some(TaskDetail {
            title: task.title().to_owned(),
            content: task.content,
            properties: task.properties,
            bindings,
        }))
    }

    pub(crate) fn history(&self, stable: &StableId) -> Result<(Option<String>, Vec<LogCommit>)> {
        // A missing title is valid for a symbolic ref; a missing history ref is an error.
        let title = object::read_title(&self.repo, stable)?;
        let commits = Workspace::read_log(&self.repo, &stable.refname())?;
        Ok((title, commits))
    }

    pub(crate) fn resolve_task(&self, namespace: Option<&str>, id: Id) -> Result<Option<StableId>> {
        let active;
        let name = match namespace {
            Some(name) => name,
            None => {
                active = self.ws.namespace()?;
                &active
            }
        };
        namespace::lookup(&self.repo, name, namespace::HumanId(id.0))
    }

    pub(crate) fn resolve_commit(&self, value: &str) -> Option<String> {
        let oid = Oid::from_str(value).ok()?;
        self.repo.find_commit(oid).ok()?;
        Some(oid.to_string())
    }

    pub(crate) fn task_tip(&self, stable: &StableId) -> Option<String> {
        object::commit_tip(&self.repo, stable).map(|oid| oid.to_string())
    }
}
