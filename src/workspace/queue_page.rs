//! Read the visible queue index and the complete ordered inbox without changing either.

use super::{LogCommit, TaskPreview, Workspace};
use crate::errors::Result;
use crate::id::Id;
use crate::object::{self, StableId};
use crate::page::{EntryCount, Page, PageNumber};
use crate::queue;
use std::collections::BTreeSet;

pub(crate) struct QueuePage {
    pub window: Page,
    pub can_pull: bool,
    pub rows: Vec<QueueRow>,
    pub inbox: Vec<InboxRow>,
}

pub(crate) struct QueueRow {
    pub task: TaskPreview,
    pub bindings: Vec<(String, Id)>,
}

pub(crate) struct InboxRow {
    pub key: String,
    pub stable: StableId,
    pub title: Option<String>,
}

impl Workspace {
    pub(crate) fn queue_page(&self, name: &str, requested: usize) -> Result<QueuePage> {
        queue::validate_name(name)?;
        let repo = self.repo()?;
        let queue = queue::read(&repo, name)?;
        let window = Page::new(EntryCount(queue.index.len()), PageNumber(requested));
        let visible = &queue.index[window.range.clone()];
        let wanted: BTreeSet<_> = visible.iter().collect();
        let bindings = self.page_bindings(&repo, |stable| wanted.contains(stable))?;

        let rows = visible
            .iter()
            .map(|stable| {
                Ok(QueueRow {
                    task: TaskPreview::read(&repo, stable.clone())?,
                    bindings: bindings.get(stable).cloned().unwrap_or_default(),
                })
            })
            .collect::<Result<Vec<_>>>()?;

        let inbox = queue
            .ordered_inbox()
            .map(|(key, stable)| {
                Ok(InboxRow {
                    key: key.to_owned(),
                    stable: stable.clone(),
                    title: object::read_title(&repo, stable)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(QueuePage {
            window,
            can_pull: queue.can_pull,
            rows,
            inbox,
        })
    }

    /// Browser routes validate a single segment; CLI history accepts nested ref names.
    pub(crate) fn queue_page_log(&self, name: &str) -> Result<Vec<LogCommit>> {
        queue::validate_name(name)?;
        self.log_queue(name)
    }
}
