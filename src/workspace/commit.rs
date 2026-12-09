//! Read host commit metadata and first-parent changes without exposing Git handles.

use super::Workspace;
use crate::errors::Result;
use git2::{Commit, DiffLine, Oid, Patch, Repository};
use std::fmt::Display;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommitTimestamp(pub i64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LineCount(pub usize);

impl Display for LineCount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

pub(crate) enum CommitLookup {
    Missing(String),
    Found(CommitDetail),
}

pub(crate) struct CommitDetail {
    pub oid: String,
    pub author: String,
    pub email: String,
    pub timestamp: CommitTimestamp,
    pub summary: String,
    pub message: String,
    pub parents: Vec<String>,
}

pub(crate) struct FileChange {
    pub path: String,
    pub patch: Option<TextPatch>,
}

pub(crate) struct TextPatch {
    pub additions: LineCount,
    pub deletions: LineCount,
    pub hunks: Vec<Hunk>,
}

pub(crate) struct Hunk {
    pub header: String,
    pub lines: Vec<ChangeLine>,
}

pub(crate) struct ChangeLine {
    pub kind: LineKind,
    pub content: String,
}

impl ChangeLine {
    pub(crate) fn old_number(&self) -> Option<u32> {
        match self.kind {
            LineKind::Deleted(old) | LineKind::Context(old, _) => old,
            LineKind::Added(_) | LineKind::Note => None,
        }
    }

    pub(crate) fn new_number(&self) -> Option<u32> {
        match self.kind {
            LineKind::Added(new) | LineKind::Context(_, new) => new,
            LineKind::Deleted(_) | LineKind::Note => None,
        }
    }
}

pub(crate) enum LineKind {
    Added(Option<u32>),
    Deleted(Option<u32>),
    Note,
    Context(Option<u32>, Option<u32>),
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
            timestamp: CommitTimestamp(commit.time().seconds()),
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
    let hunks = (0..patch.num_hunks())
        .map(|index| read_hunk(patch, index))
        .collect::<Result<Vec<_>>>()?;
    Ok(TextPatch {
        additions: LineCount(additions),
        deletions: LineCount(deletions),
        hunks,
    })
}

fn read_hunk(patch: &Patch<'_>, index: usize) -> Result<Hunk> {
    let (hunk, count) = patch.hunk(index)?;
    let header = String::from_utf8_lossy(hunk.header()).trim_end().to_owned();
    let lines = (0..count)
        .map(|n| Ok(read_change_line(patch.line_in_hunk(index, n)?)))
        .collect::<Result<Vec<_>>>()?;
    Ok(Hunk { header, lines })
}

fn read_change_line(line: DiffLine<'_>) -> ChangeLine {
    let kind = match line.origin() {
        '+' => LineKind::Added(line.new_lineno()),
        '-' => LineKind::Deleted(line.old_lineno()),
        '\\' => LineKind::Note,
        _ => LineKind::Context(line.old_lineno(), line.new_lineno()),
    };
    let text = String::from_utf8_lossy(line.content());
    let text = text.strip_suffix('\n').unwrap_or(&text);
    ChangeLine {
        kind,
        content: text.strip_suffix('\r').unwrap_or(text).to_owned(),
    }
}
