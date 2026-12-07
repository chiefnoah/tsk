//! A task: a tree of `{content, <prop>...}` blobs with its own commit history.
//!
//! Stable id = SHA-1 hex of the initial `content` blob. Refs:
//! `refs/tsk/tasks/<stable-id>` → latest commit on that task.
//!
//! Tree layout for a task at any commit:
//!   content     → blob: full task body, first line is the title
//!   <prop-key>  → blob: property value (one file per property)
//!
//! Older trees may also contain a `title` blob (a cache of content's first
//! line). It's ignored on read and silently dropped on the next write.

use crate::errors::Result;
use crate::propvalue;
use git2::{Oid, Repository, Signature};
use std::collections::BTreeMap;
use std::fmt::Display;

pub const TASK_REF_PREFIX: &str = "refs/tsk/tasks/";
pub const CONTENT_FILE: &str = "content";
pub const TITLE_FILE: &str = "title";

/// Stable identifier for a task: hex SHA-1 of its initial content blob.
#[derive(Clone, Eq, PartialEq, Hash, Debug, Ord, PartialOrd)]
pub struct StableId(pub String);

impl StableId {
    pub fn refname(&self) -> String {
        format!("{TASK_REF_PREFIX}{}", self.0)
    }
    pub fn short(&self) -> &str {
        &self.0[..12.min(self.0.len())]
    }
}

impl Display for StableId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub fn exists(repo: &Repository, id: &StableId) -> bool {
    repo.find_reference(&id.refname()).is_ok()
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Task {
    pub content: String,
    /// Each property is zero or more text values (one per line in storage).
    pub properties: BTreeMap<String, Vec<String>>,
}

impl Task {
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            properties: BTreeMap::new(),
        }
    }

    pub fn title(&self) -> &str {
        self.content.lines().next().unwrap_or("")
    }

    pub fn body(&self) -> &str {
        match self.content.split_once('\n') {
            Some((_, rest)) => rest.trim_start_matches('\n'),
            None => "",
        }
    }
}

/// Local user's git signature, with a `tsk@local` fallback. Shared by
/// every writer so commits all carry the same author/committer.
pub(crate) fn signature(repo: &Repository) -> Signature<'static> {
    repo.signature()
        .map(|s| s.to_owned())
        .unwrap_or_else(|_| Signature::now("tsk", "tsk@local").unwrap())
}

fn build_tree(
    repo: &Repository,
    content_oid: Oid,
    properties: &BTreeMap<String, Vec<String>>,
) -> Result<Oid> {
    let mut tb = repo.treebuilder(None)?;
    tb.insert(CONTENT_FILE, content_oid, 0o100644)?;
    for (k, values) in properties {
        if k == CONTENT_FILE || k == TITLE_FILE {
            continue;
        }
        let body = propvalue::encode(values);
        let oid = repo.blob(&body)?;
        tb.insert(k.as_str(), oid, 0o100644)?;
    }
    Ok(tb.write()?)
}

/// Create a brand-new task. Returns its freshly-minted stable id.
pub fn create(repo: &Repository, task: &Task, message: &str) -> Result<StableId> {
    let content_oid = repo.blob(task.content.as_bytes())?;
    let stable = StableId(content_oid.to_string());
    let tree_oid = build_tree(repo, content_oid, &task.properties)?;
    let sig = signature(repo);
    let commit = repo.commit(None, &sig, &sig, message, &repo.find_tree(tree_oid)?, &[])?;
    repo.reference(&stable.refname(), commit, true, message)?;
    Ok(stable)
}

/// Append a new commit to a task's history. Returns `true` if a commit
/// was actually written; `false` when the resulting tree matches the
/// parent's (idempotent no-op).
pub fn update(repo: &Repository, id: &StableId, task: &Task, message: &str) -> Result<bool> {
    let content_oid = repo.blob(task.content.as_bytes())?;
    let tree_oid = build_tree(repo, content_oid, &task.properties)?;
    commit_tree(repo, &id.refname(), tree_oid, message)
}

/// Append only changed trees. Preserve the parent fallback and unconditional ref update.
pub(crate) fn commit_tree(
    repo: &Repository,
    refname: &str,
    tree_oid: Oid,
    message: &str,
) -> Result<bool> {
    let parent = repo
        .find_reference(refname)
        .ok()
        .and_then(|r| r.target())
        .and_then(|o| repo.find_commit(o).ok());
    if let Some(p) = &parent
        && p.tree_id() == tree_oid
    {
        return Ok(false);
    }
    let sig = signature(repo);
    let parents: Vec<&git2::Commit> = parent.iter().collect();
    let commit = repo.commit(
        None,
        &sig,
        &sig,
        message,
        &repo.find_tree(tree_oid)?,
        &parents,
    )?;
    repo.reference(refname, commit, true, message)?;
    Ok(true)
}

pub fn read(repo: &Repository, id: &StableId) -> Result<Option<Task>> {
    let Ok(r) = repo.find_reference(&id.refname()) else {
        return Ok(None);
    };
    let Some(target) = r.target() else {
        return Ok(None);
    };
    let commit = repo.find_commit(target)?;
    let tree = commit.tree()?;
    let mut task = Task::default();
    for entry in tree.iter() {
        let name = entry.name().unwrap_or("").to_string();
        let blob = entry.to_object(repo)?.peel_to_blob()?;
        let val = String::from_utf8_lossy(blob.content()).into_owned();
        match name.as_str() {
            CONTENT_FILE => task.content = val,
            TITLE_FILE => {} // cache only; canonical title is content's first line
            _ => {
                let values = propvalue::decode(blob.content());
                task.properties.insert(name, values);
            }
        }
    }
    Ok(Some(task))
}

pub fn list_all(repo: &Repository) -> Result<Vec<StableId>> {
    let mut out = Vec::new();
    for r in repo.references_glob(&format!("{TASK_REF_PREFIX}*"))? {
        let r = r?;
        if let Ok(name) = r.name()
            && let Some(rest) = name.strip_prefix(TASK_REF_PREFIX)
        {
            out.push(StableId(rest.to_string()));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::{hooks, namespace, properties, queue};
    use std::path::Path;

    fn write_history(repo: &Repository, kind: &str, value: &str, message: &str) {
        let stable = StableId("task".into());
        match kind {
            "tasks" => {
                update(repo, &stable, &Task::new(value), message).unwrap();
            }
            "namespaces" => {
                let ns = namespace::Namespace {
                    next: 1,
                    mapping: BTreeMap::from([(1, StableId(value.into()))]),
                };
                namespace::write(repo, "history", &ns, message).unwrap();
            }
            "queues" => {
                let mut q = queue::Queue::new("history");
                q.index.push(StableId(value.into()));
                queue::write(repo, "history", &q, message).unwrap();
            }
            "properties" => {
                properties::set(repo, "history", &stable, &[value.into()], message).unwrap();
            }
            "hooks" => {
                let id = hooks::HookId::index(hooks::HookPhase::Pre, hooks::IndexOp::Push);
                hooks::write(repo, &id, value.as_bytes(), message).unwrap();
            }
            _ => unreachable!(),
        }
    }

    const HISTORY_REFS: &[(&str, &str)] = &[
        ("tasks", "refs/tsk/tasks/task"),
        ("namespaces", "refs/tsk/namespaces/history"),
        ("queues", "refs/tsk/queues/history"),
        ("properties", "refs/tsk/properties/history"),
        ("hooks", hooks::HOOKS_REF),
    ];

    #[test]
    fn linear_writer_history() {
        for &(kind, refname) in HISTORY_REFS {
            let dir = tempfile::tempdir().unwrap();
            let repo = init_repo(dir.path());
            repo.reference_ensure_log(refname).unwrap();

            // Every writer starts a root, skips identical trees, then appends.
            write_history(&repo, kind, "first", "birth");
            let birth = repo.refname_to_id(refname).unwrap();
            let root = repo.find_commit(birth).unwrap();
            assert_eq!(root.parent_count(), 0, "{kind}");
            assert_eq!(root.message().unwrap(), "birth");
            assert_eq!(root.author().name().unwrap(), "Test");
            assert_eq!(root.committer().email().unwrap(), "t@e");
            let log_len = repo.reflog(refname).unwrap().len();

            write_history(&repo, kind, "first", "noop");
            assert_eq!(repo.refname_to_id(refname).unwrap(), birth, "{kind}");
            assert_eq!(repo.reflog(refname).unwrap().len(), log_len, "{kind}");

            write_history(&repo, kind, "second", "edit");
            let tip = repo.refname_to_id(refname).unwrap();
            let commit = repo.find_commit(tip).unwrap();
            assert_eq!(commit.parent_count(), 1, "{kind}");
            assert_eq!(commit.parent_id(0).unwrap(), birth, "{kind}");
            assert_ne!(commit.tree_id(), root.tree_id(), "{kind}");
            assert_eq!(commit.message().unwrap(), "edit");
            let log = repo.reflog(refname).unwrap();
            let entry = log.get(0).unwrap();
            assert_eq!(entry.id_old(), birth);
            assert_eq!(entry.id_new(), tip);
            assert_eq!(entry.message().unwrap(), Some("edit"));
        }
    }

    #[test]
    fn non_commit_parent_starts_root() {
        for &(kind, refname) in HISTORY_REFS {
            let dir = tempfile::tempdir().unwrap();
            let repo = init_repo(dir.path());
            let blob = repo.blob(b"not a commit").unwrap();
            repo.reference(refname, blob, true, "seed").unwrap();

            // These entry points read the old tree before the writer's fallback.
            if kind == "properties" {
                assert!(
                    properties::set(
                        &repo,
                        "history",
                        &StableId("task".into()),
                        &["first".into()],
                        "birth"
                    )
                    .is_err()
                );
                assert_eq!(repo.refname_to_id(refname).unwrap(), blob);
                continue;
            }
            if kind == "hooks" {
                let id = hooks::HookId::index(hooks::HookPhase::Pre, hooks::IndexOp::Push);
                assert!(hooks::write(&repo, &id, b"first", "birth").is_err());
                assert_eq!(repo.refname_to_id(refname).unwrap(), blob);
                continue;
            }

            // Preserve the existing fallback when the ref does not name a commit.
            write_history(&repo, kind, "first", "birth");
            let tip = repo.refname_to_id(refname).unwrap();
            assert_eq!(repo.find_commit(tip).unwrap().parent_count(), 0, "{kind}");
        }
    }

    #[test]
    fn create_preserves_birth_policy() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let task = Task::new("birth");
        let stable = create(&repo, &task, "birth").unwrap();
        assert_eq!(
            stable.0,
            repo.blob(task.content.as_bytes()).unwrap().to_string()
        );
        update(&repo, &stable, &Task::new("edited"), "edit").unwrap();

        // Birth remains parentless even when the stable ref already exists.
        assert_eq!(create(&repo, &task, "birth again").unwrap(), stable);
        let tip = repo.refname_to_id(&stable.refname()).unwrap();
        let commit = repo.find_commit(tip).unwrap();
        assert_eq!(commit.parent_count(), 0);
        assert_eq!(commit.message().unwrap(), "birth again");
        assert_eq!(read(&repo, &stable).unwrap().unwrap(), task);
    }

    fn init_repo(p: &Path) -> Repository {
        let r = Repository::init(p).unwrap();
        let mut cfg = r.config().unwrap();
        cfg.set_str("user.name", "Test").unwrap();
        cfg.set_str("user.email", "t@e").unwrap();
        r
    }

    #[test]
    fn create_read_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let mut t = Task::new("Hello\n\nbody text");
        t.properties.insert("priority".into(), vec!["high".into()]);
        t.properties
            .insert("tag".into(), vec!["alpha".into(), "beta".into()]);
        let id = create(&repo, &t, "create").unwrap();
        let read_back = read(&repo, &id).unwrap().unwrap();
        assert_eq!(read_back.content, t.content);
        assert_eq!(read_back.properties, t.properties);
        assert_eq!(read_back.title(), "Hello");
        assert_eq!(read_back.body(), "body text");
    }

    #[test]
    fn update_appends_commit() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let t = Task::new("v1");
        let id = create(&repo, &t, "create").unwrap();
        let mut t2 = t.clone();
        t2.content = "v2".into();
        assert!(update(&repo, &id, &t2, "edit").unwrap());
        // Two commits in the chain.
        let head = repo
            .find_reference(&id.refname())
            .unwrap()
            .target()
            .unwrap();
        let head_commit = repo.find_commit(head).unwrap();
        assert_eq!(head_commit.parent_count(), 1);
        let read_back = read(&repo, &id).unwrap().unwrap();
        assert_eq!(read_back.content, "v2");
    }

    #[test]
    fn update_idempotent_when_tree_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let t = Task::new("same");
        let id = create(&repo, &t, "create").unwrap();
        let head1 = repo
            .find_reference(&id.refname())
            .unwrap()
            .target()
            .unwrap();
        assert!(!update(&repo, &id, &t, "noop").unwrap());
        let head2 = repo
            .find_reference(&id.refname())
            .unwrap()
            .target()
            .unwrap();
        assert_eq!(head1, head2);
    }

    #[test]
    fn exists_reports_task_ref_presence() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let id = StableId("missing".into());
        assert!(!exists(&repo, &id));
        let id = create(&repo, &Task::new("present"), "create").unwrap();
        assert!(exists(&repo, &id));
    }

    #[test]
    fn list_all_sees_every_task() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let a = create(&repo, &Task::new("a"), "c").unwrap();
        let b = create(&repo, &Task::new("b"), "c").unwrap();
        let mut got = list_all(&repo).unwrap();
        got.sort();
        let mut want = vec![a, b];
        want.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn stable_id_equals_blob_oid() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let id = create(&repo, &Task::new("xyz"), "c").unwrap();
        let direct = repo.blob(b"xyz").unwrap();
        assert_eq!(id.0, direct.to_string());
    }
}
