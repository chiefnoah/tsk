//! Read host commit metadata and first-parent changes without exposing Git handles.

use super::Workspace;
use crate::errors::Result;
use git2::{Commit, Oid, Patch, Repository};

pub(crate) enum CommitLookup {
    Missing(String),
    Found(CommitDetail),
}

pub(crate) struct CommitDetail {
    pub oid: String,
    pub author: String,
    pub email: String,
    pub timestamp: i64,
    pub summary: String,
    pub message: String,
    pub parents: Vec<String>,
}

pub(crate) struct FileChange {
    pub path: String,
    pub patch: Option<TextPatch>,
}

pub(crate) struct TextPatch {
    pub additions: usize,
    pub deletions: usize,
    pub hunks: Vec<Hunk>,
}

pub(crate) struct Hunk {
    pub header: String,
    pub lines: Vec<ChangeLine>,
}

pub(crate) struct ChangeLine {
    pub kind: LineKind,
    pub old_number: Option<u32>,
    pub new_number: Option<u32>,
    pub content: String,
}

pub(crate) enum LineKind {
    Added,
    Deleted,
    Note,
    Context,
}

impl Workspace {
    /// Visit each file before reading the next. The caller need not buffer the whole diff.
    pub(crate) fn read_commit(
        &self,
        input: &str,
        visit: impl FnMut(FileChange),
    ) -> Result<CommitLookup> {
        let repo = self.repo()?;
        let Ok(oid) = Oid::from_str(input) else {
            return Ok(CommitLookup::Missing(input.to_owned()));
        };
        let Ok(commit) = repo.find_commit(oid) else {
            return Ok(CommitLookup::Missing(oid.to_string()));
        };
        let author = commit.author();
        let detail = CommitDetail {
            oid: oid.to_string(),
            author: author.name().unwrap_or("unknown").to_owned(),
            email: author.email().unwrap_or("").to_owned(),
            timestamp: commit.time().seconds(),
            summary: commit
                .summary()
                .ok()
                .flatten()
                .unwrap_or("<no summary>")
                .to_owned(),
            message: commit.message().unwrap_or("").to_owned(),
            parents: commit.parents().map(|p| p.id().to_string()).collect(),
        };
        visit_files(&repo, &commit, visit)?;
        Ok(CommitLookup::Found(detail))
    }
}

fn visit_files(
    repo: &Repository,
    commit: &Commit<'_>,
    mut visit: impl FnMut(FileChange),
) -> Result<()> {
    let tree = commit.tree()?;
    // A root has no base. A merge uses only its first parent.
    let base = commit.parent(0).ok().map(|p| p.tree()).transpose()?;
    let diff = repo.diff_tree_to_tree(base.as_ref(), Some(&tree), None)?;
    for (index, delta) in diff.deltas().enumerate() {
        let path = delta
            .new_file()
            .path()
            .or_else(|| delta.old_file().path())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "unknown".into());
        let patch = Patch::from_diff(&diff, index)?
            .as_ref()
            .map(read_patch)
            .transpose()?;
        visit(FileChange { path, patch });
    }
    Ok(())
}

fn read_patch(patch: &Patch<'_>) -> Result<TextPatch> {
    let (_, additions, deletions) = patch.line_stats()?;
    let mut hunks = Vec::with_capacity(patch.num_hunks());
    for index in 0..patch.num_hunks() {
        let (hunk, count) = patch.hunk(index)?;
        let header = String::from_utf8_lossy(hunk.header()).trim_end().to_owned();
        let mut lines = Vec::with_capacity(count);
        for n in 0..count {
            let line = patch.line_in_hunk(index, n)?;
            let kind = match line.origin() {
                '+' => LineKind::Added,
                '-' => LineKind::Deleted,
                '\\' => LineKind::Note,
                _ => LineKind::Context,
            };
            let text = String::from_utf8_lossy(line.content());
            let text = text.strip_suffix('\n').unwrap_or(&text);
            lines.push(ChangeLine {
                kind,
                old_number: line.old_lineno(),
                new_number: line.new_lineno(),
                content: text.strip_suffix('\r').unwrap_or(text).to_owned(),
            });
        }
        hunks.push(Hunk { header, lines });
    }
    Ok(TextPatch {
        additions,
        deletions,
        hunks,
    })
}
