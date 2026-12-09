//! A queue: an ordered list of tasks plus an inbox of pending assignments.
//!
//! Stored as a commit chain at `refs/tsk/queues/<name>`. Tree layout:
//!   index           → blob: ordered stable ids (one per line, top-of-stack first)
//!   can-pull        → blob: "true" or "false" (defaults: true for `tsk`, false otherwise)
//!   inbox-index     → blob: ordered inbox keys (one per line, top-of-inbox first)
//!   inbox/<src>-<n> → blob: stable id of a task assigned by queue <src>
//!
//! Queues are pushed/shared (refspec `refs/tsk/*`). The active queue per-user
//! is selected by `<git-dir>/tsk/queue`.

use crate::errors::Result;
use crate::object::StableId;
use crate::ref_store;
use git2::{Oid, Repository};
use std::collections::BTreeMap;

pub const QUEUE_REF_PREFIX: &str = "refs/tsk/queues/";
pub const DEFAULT_QUEUE: &str = "tsk";
const INDEX_FILE: &str = "index";
const CAN_PULL_FILE: &str = "can-pull";
const INBOX_INDEX_FILE: &str = "inbox-index";
const INBOX_DIR: &str = "inbox";

pub fn refname(name: &str) -> String {
    format!("{QUEUE_REF_PREFIX}{name}")
}

pub fn validate_name(name: &str) -> Result<()> {
    crate::name::validate("Queue", name)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Queue {
    /// top-of-stack first
    pub index: Vec<StableId>,
    pub can_pull: bool,
    /// top-of-inbox first
    pub inbox_order: Vec<String>,
    /// inbox key → stable id of the task being offered
    pub inbox: BTreeMap<String, StableId>,
}

impl Queue {
    pub(crate) fn ordered_inbox(&self) -> impl Iterator<Item = (&str, &StableId)> {
        self.inbox_order
            .iter()
            .filter_map(|key| self.inbox.get(key).map(|stable| (key.as_str(), stable)))
    }

    pub fn new(name: &str) -> Self {
        Self {
            index: Vec::new(),
            can_pull: name == DEFAULT_QUEUE,
            inbox_order: Vec::new(),
            inbox: BTreeMap::new(),
        }
    }
}

pub fn read(repo: &Repository, name: &str) -> Result<Queue> {
    let Some(target) = repo
        .find_reference(&refname(name))
        .ok()
        .and_then(|r| r.target())
    else {
        return Ok(Queue::new(name));
    };
    read_at_commit(repo, name, target)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InboxSeq(pub u32);

fn read_blob_text(repo: &Repository, tree: &git2::Tree<'_>, name: &str) -> Result<Option<String>> {
    let Some(entry) = tree.get_name(name) else {
        return Ok(None);
    };
    let blob = entry.to_object(repo)?.peel_to_blob()?;
    Ok(Some(String::from_utf8_lossy(blob.content()).into_owned()))
}

fn non_empty_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn read_inbox_entry(
    repo: &Repository,
    entry: &git2::TreeEntry<'_>,
) -> Result<Option<(String, StableId)>> {
    let Ok(key) = entry.name() else {
        return Ok(None);
    };
    let blob = entry.to_object(repo)?.peel_to_blob()?;
    let stable = String::from_utf8_lossy(blob.content()).trim().to_string();
    Ok((!stable.is_empty()).then_some((key.to_string(), StableId(stable))))
}

fn read_inbox(repo: &Repository, tree: &git2::Tree<'_>) -> Result<BTreeMap<String, StableId>> {
    let mut inbox = BTreeMap::new();
    let Some(entry) = tree.get_name(INBOX_DIR) else {
        return Ok(inbox);
    };
    let inbox_tree = entry.to_object(repo)?.peel_to_tree()?;
    for item in inbox_tree.iter() {
        if let Some((key, stable)) = read_inbox_entry(repo, &item)? {
            inbox.insert(key, stable);
        }
    }
    Ok(inbox)
}

/// Read a queue from the tree of a specific commit (used by the queue
/// merge driver to compare local and fetched-remote tips).
pub fn read_at_commit(repo: &Repository, name: &str, commit_oid: Oid) -> Result<Queue> {
    let tree = repo.find_commit(commit_oid)?.tree()?;
    let default_pull = name == DEFAULT_QUEUE;
    let index = read_blob_text(repo, &tree, INDEX_FILE)?
        .map(|t| non_empty_lines(&t).into_iter().map(StableId).collect())
        .unwrap_or_default();
    let can_pull = read_blob_text(repo, &tree, CAN_PULL_FILE)?
        .map(|t| t.trim() == "true")
        .unwrap_or(default_pull);
    let raw_order = read_blob_text(repo, &tree, INBOX_INDEX_FILE)?
        .map(|t| non_empty_lines(&t))
        .unwrap_or_default();
    let inbox = read_inbox(repo, &tree)?;
    let inbox_order = normalize_inbox_order(&raw_order, &inbox);
    Ok(Queue {
        index,
        can_pull,
        inbox_order,
        inbox,
    })
}

fn build_inbox_tree(repo: &Repository, inbox: &BTreeMap<String, StableId>) -> Result<Oid> {
    let mut ib = repo.treebuilder(None)?;
    for (k, v) in inbox {
        let oid = repo.blob(v.0.as_bytes())?;
        ib.insert(k.as_str(), oid, 0o100644)?;
    }
    Ok(ib.write()?)
}

fn insert_inbox_entries(
    repo: &Repository,
    tb: &mut git2::TreeBuilder<'_>,
    q: &Queue,
) -> Result<()> {
    if q.inbox.is_empty() {
        return Ok(());
    }
    let order_text: String = q.inbox_order.iter().map(|k| format!("{k}\n")).collect();
    let order_oid = repo.blob(order_text.as_bytes())?;
    tb.insert(INBOX_INDEX_FILE, order_oid, 0o100644)?;
    let ib_oid = build_inbox_tree(repo, &q.inbox)?;
    tb.insert(INBOX_DIR, ib_oid, 0o040000)?;
    Ok(())
}

pub fn build_tree(repo: &Repository, q: &Queue) -> Result<Oid> {
    let mut tb = repo.treebuilder(None)?;
    let index_text: String = q.index.iter().map(|s| format!("{}\n", s.0)).collect();
    tb.insert(INDEX_FILE, repo.blob(index_text.as_bytes())?, 0o100644)?;
    let cp = if q.can_pull { "true\n" } else { "false\n" };
    tb.insert(CAN_PULL_FILE, repo.blob(cp.as_bytes())?, 0o100644)?;
    insert_inbox_entries(repo, &mut tb, q)?;
    Ok(tb.write()?)
}

fn normalize_inbox_order(order: &[String], inbox: &BTreeMap<String, StableId>) -> Vec<String> {
    let mut out = Vec::new();
    for key in order
        .iter()
        .filter(|k| inbox.contains_key(*k))
        .chain(inbox.keys())
    {
        if !out.contains(key) {
            out.push(key.clone());
        }
    }
    out
}

pub fn write(repo: &Repository, name: &str, q: &Queue, message: &str) -> Result<()> {
    validate_name(name)?;
    let tree_oid = build_tree(repo, q)?;
    ref_store::commit_tree(repo, &refname(name), tree_oid, message)?;
    Ok(())
}

pub fn delete(repo: &Repository, name: &str) -> Result<bool> {
    validate_name(name)?;
    let refname = refname(name);
    let Ok(mut r) = repo.find_reference(&refname) else {
        return Ok(false);
    };
    r.delete()?;
    Ok(true)
}

pub fn list_names(repo: &Repository) -> Result<Vec<String>> {
    ref_store::list_names(repo, QUEUE_REF_PREFIX)
}

/// Push `stable` onto the top of `name`'s index. Idempotent: if already
/// present, moves it to the top.
pub fn push_top(repo: &Repository, name: &str, stable: StableId, message: &str) -> Result<()> {
    mutate_index(repo, name, message, |index| {
        index.retain(|s| s != &stable);
        index.insert(0, stable);
        ((), true)
    })
}

pub fn push_bottom(repo: &Repository, name: &str, stable: StableId, message: &str) -> Result<()> {
    mutate_index(repo, name, message, |index| {
        index.retain(|s| s != &stable);
        index.push(stable);
        ((), true)
    })
}

pub fn remove(repo: &Repository, name: &str, stable: &StableId, message: &str) -> Result<bool> {
    mutate_index(repo, name, message, |index| {
        let len = index.len();
        index.retain(|s| s != stable);
        let removed = index.len() != len;
        (removed, removed)
    })
}

fn mutate_index<T>(
    repo: &Repository,
    name: &str,
    message: &str,
    f: impl FnOnce(&mut Vec<StableId>) -> (T, bool),
) -> Result<T> {
    let mut q = read(repo, name)?;
    let (out, changed) = f(&mut q.index);
    if changed {
        write(repo, name, &q, message)?;
    }
    Ok(out)
}

/// Stable inbox key for a `(source-queue, sequence)` pair so re-assigns
/// overwrite the same slot rather than piling up. Sequence is the per-source
/// counter the caller maintains; we don't try to compute it here.
pub fn inbox_key(src_queue: &str, src_seq: InboxSeq) -> String {
    format!("{src_queue}-{}", src_seq.0)
}

/// Split at the last hyphen. Keep the stored suffix verbatim for return assignments.
pub(crate) fn split_inbox_key(key: &str) -> Option<(&str, &str)> {
    key.rsplit_once('-')
}

pub fn add_to_inbox(
    repo: &Repository,
    name: &str,
    key: String,
    stable: StableId,
    message: &str,
) -> Result<()> {
    let mut q = read(repo, name)?;
    q.inbox.insert(key.clone(), stable);
    q.inbox_order.retain(|existing| existing != &key);
    q.inbox_order.insert(0, key);
    write(repo, name, &q, message)
}

pub fn take_from_inbox(
    repo: &Repository,
    name: &str,
    key: &str,
    message: &str,
) -> Result<Option<StableId>> {
    let mut q = read(repo, name)?;
    let Some(stable) = q.inbox.remove(key) else {
        return Ok(None);
    };
    q.inbox_order.retain(|existing| existing != key);
    write(repo, name, &q, message)?;
    Ok(Some(stable))
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::object;

    fn init_repo(p: &std::path::Path) -> Repository {
        let r = Repository::init(p).unwrap();
        let mut cfg = r.config().unwrap();
        cfg.set_str("user.name", "T").unwrap();
        cfg.set_str("user.email", "t@e").unwrap();
        r
    }

    #[test]
    fn empty_default_queue_is_can_pull() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let q = read(&repo, "tsk").unwrap();
        assert!(q.can_pull);
        assert!(q.index.is_empty());
    }

    #[test]
    fn empty_named_queue_defaults_no_pull() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let q = read(&repo, "private").unwrap();
        assert!(!q.can_pull);
    }

    #[test]
    fn push_pop_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let s1 = object::create(&repo, &object::Task::new("a"), "c").unwrap();
        let s2 = object::create(&repo, &object::Task::new("b"), "c").unwrap();
        push_top(&repo, "tsk", s1.clone(), "push").unwrap();
        push_top(&repo, "tsk", s2.clone(), "push").unwrap();
        let q = read(&repo, "tsk").unwrap();
        assert_eq!(q.index, vec![s2.clone(), s1.clone()]);
        assert!(remove(&repo, "tsk", &s2, "drop").unwrap());
        let q = read(&repo, "tsk").unwrap();
        assert_eq!(q.index, vec![s1]);
    }

    #[test]
    fn push_top_dedupes_existing() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let s = object::create(&repo, &object::Task::new("a"), "c").unwrap();
        push_top(&repo, "tsk", s.clone(), "push").unwrap();
        push_bottom(&repo, "tsk", s.clone(), "push").unwrap(); // same id, moved to bottom
        let q = read(&repo, "tsk").unwrap();
        assert_eq!(q.index.len(), 1);
        assert_eq!(q.index[0], s);
    }

    #[test]
    fn inbox_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let s = object::create(&repo, &object::Task::new("a"), "c").unwrap();
        let key = inbox_key("alice", InboxSeq(5));
        add_to_inbox(&repo, "bob", key.clone(), s.clone(), "assign").unwrap();
        let q = read(&repo, "bob").unwrap();
        assert_eq!(q.inbox.get(&key), Some(&s));
        let taken = take_from_inbox(&repo, "bob", &key, "accept").unwrap();
        assert_eq!(taken, Some(s));
        let q = read(&repo, "bob").unwrap();
        assert!(q.inbox.is_empty());
    }

    #[test]
    fn delete_missing_queue_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());

        assert!(!delete(&repo, "missing").unwrap());
        assert!(!delete(&repo, "missing").unwrap());
        assert!(repo.find_reference(&refname("missing")).is_err());
    }

    #[test]
    fn delete_rejects_invalid_queue_name() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());

        let err = delete(&repo, "bad/name").expect_err("invalid queue name must fail");
        assert!(
            format!("{err}").contains("Queue 'bad/name'"),
            "unexpected error: {err}"
        );
    }
}
