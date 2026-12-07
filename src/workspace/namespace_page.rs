//! Read namespace pages without changing the CLI's history or task-list contracts.

use super::{LogCommit, Workspace};
use crate::errors::Result;
use crate::namespace;
use crate::object::{self, StableId};
use crate::page::Page;

pub(crate) struct BindingRow {
    pub human: u32,
    pub stable: StableId,
    pub title: Option<String>,
    pub commit: Option<String>,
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
        let page = Page::new(bindings.len(), requested);
        let mut rows = Vec::with_capacity(page.range.len());
        // Count all bindings, but inspect task objects only on the requested page.
        for (human, stable) in bindings
            .into_iter()
            .rev()
            .skip(page.range.start)
            .take(page.range.len())
        {
            let title = object::read(&repo, &stable)?.map(|task| task.title().to_owned());
            let commit = object::commit_tip(&repo, &stable).map(|oid| oid.to_string());
            rows.push(BindingRow {
                human,
                stable,
                title,
                commit,
            });
        }
        Ok((page, rows))
    }

    /// Browser routes accept one namespace segment. CLI history also accepts nested ref names.
    pub(crate) fn namespace_page_log(&self, name: &str) -> Result<Vec<LogCommit>> {
        namespace::validate_name(name)?;
        self.log_namespace(name)
    }
}
