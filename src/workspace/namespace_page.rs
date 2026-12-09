//! Read namespace pages without changing the CLI's history or task-list contracts.

use super::{LogCommit, TaskPreview, Workspace};
use crate::errors::Result;
use crate::namespace;
use crate::object::StableId;
use crate::page::{EntryCount, Page, PageNumber};
use crate::references::{self, BindingMap};
use git2::Repository;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BindingNumber(pub(crate) u32);

pub(crate) struct BindingRow {
    pub human: BindingNumber,
    pub task: TaskPreview,
}

impl Workspace {
    pub(crate) fn namespace_page(
        &self,
        name: &str,
        requested: usize,
    ) -> Result<(Page, Vec<BindingRow>)> {
        namespace::validate_name(name)?;
        let repo = self.repo()?;
        let bindings = namespace::read(&repo, name)?.mapping;
        let page = Page::new(EntryCount(bindings.len()), PageNumber(requested));
        let mut rows = Vec::with_capacity(page.range.len());
        // Count all bindings, but inspect task objects only on the requested page.
        for (human, stable) in bindings
            .into_iter()
            .rev()
            .skip(page.range.start)
            .take(page.range.len())
        {
            rows.push(BindingRow {
                human: BindingNumber(human),
                task: TaskPreview::read(&repo, stable)?,
            });
        }
        Ok((page, rows))
    }

    // Visit every namespace, including the active selector, but keep only requested bindings.
    pub(super) fn page_bindings(
        &self,
        repo: &Repository,
        include: impl Fn(&StableId) -> bool,
    ) -> Result<BindingMap> {
        let mut names = namespace::list_names(repo)?;
        let active = self.namespace()?;
        if let Err(i) = names.binary_search(&active) {
            names.insert(i, active);
        }
        references::bindings_in(repo, names, include)
    }

    /// Browser routes accept one namespace segment. CLI history also accepts nested ref names.
    pub(crate) fn namespace_page_log(&self, name: &str) -> Result<Vec<LogCommit>> {
        namespace::validate_name(name)?;
        self.log_namespace(name)
    }
}
