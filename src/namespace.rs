//! A namespace: a tree mapping human-readable ids → task stable ids.
//!
//! Stored as a commit chain at `refs/tsk/namespaces/<name>`. Tree layout:
//!   next            → blob: next human id to allocate, e.g. "5\n"
//!   ids/<human-id>  → blob: 40-hex stable id
//!
//! The default namespace is `tsk`. Namespaces are self-contained (no
//! cross-namespace references at this layer).

use crate::errors::Result;
use crate::object::StableId;
use crate::ref_store;
use git2::{Oid, Repository};
use std::collections::BTreeMap;

pub const NS_REF_PREFIX: &str = "refs/tsk/namespaces/";
pub const DEFAULT_NS: &str = "tsk";
const NEXT_FILE: &str = "next";
const IDS_DIR: &str = "ids";

pub fn refname(name: &str) -> String {
    format!("{NS_REF_PREFIX}{name}")
}

pub fn validate_name(name: &str) -> Result<()> {
    crate::name::validate("Namespace", name)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct HumanId(pub u32);

impl std::fmt::Display for HumanId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Namespace {
    pub next: HumanId,
    /// human id → stable id
    pub mapping: BTreeMap<u32, StableId>,
}

pub fn read(repo: &Repository, name: &str) -> Result<Namespace> {
    let Some(target) = ref_store::direct_tip(repo, &refname(name)) else {
        return Ok(Namespace {
            next: HumanId(1),
            mapping: BTreeMap::new(),
        });
    };
    read_at_commit(repo, target)
}

fn read_next_id(repo: &Repository, tree: &git2::Tree<'_>) -> Result<HumanId> {
    let Some(entry) = tree.get_name(NEXT_FILE) else {
        return Ok(HumanId(1));
    };
    let blob = entry.to_object(repo)?.peel_to_blob()?;
    let next = String::from_utf8_lossy(blob.content())
        .trim()
        .parse()
        .unwrap_or(1);
    Ok(HumanId(next))
}

fn read_id_entry(
    repo: &Repository,
    entry: &git2::TreeEntry<'_>,
) -> Result<Option<(u32, StableId)>> {
    let Ok(name) = entry.name() else {
        return Ok(None);
    };
    let Ok(human) = name.parse::<u32>() else {
        return Ok(None);
    };
    let blob = entry.to_object(repo)?.peel_to_blob()?;
    let stable = String::from_utf8_lossy(blob.content()).trim().to_string();
    Ok((!stable.is_empty()).then_some((human, StableId(stable))))
}

fn read_id_mapping(repo: &Repository, tree: &git2::Tree<'_>) -> Result<BTreeMap<u32, StableId>> {
    let mut mapping = BTreeMap::new();
    let Some(ids_entry) = tree.get_name(IDS_DIR) else {
        return Ok(mapping);
    };
    let ids_tree = ids_entry.to_object(repo)?.peel_to_tree()?;
    for entry in ids_tree.iter() {
        if let Some((human, stable)) = read_id_entry(repo, &entry)? {
            mapping.insert(human, stable);
        }
    }
    Ok(mapping)
}

/// Read a namespace from the tree of a specific commit (rather than from
/// the active ref). Used by the namespace merge driver to compare local
/// and fetched-remote tips.
pub fn read_at_commit(repo: &Repository, commit_oid: Oid) -> Result<Namespace> {
    let tree = repo.find_commit(commit_oid)?.tree()?;
    Ok(Namespace {
        next: read_next_id(repo, &tree)?,
        mapping: read_id_mapping(repo, &tree)?,
    })
}

fn build_ids_tree(repo: &Repository, mapping: &BTreeMap<u32, StableId>) -> Result<Oid> {
    let mut ids_tb = repo.treebuilder(None)?;
    for (human, stable) in mapping {
        let oid = repo.blob(stable.0.as_bytes())?;
        ids_tb.insert(human.to_string().as_str(), oid, 0o100644)?;
    }
    Ok(ids_tb.write()?)
}

pub fn build_tree(repo: &Repository, ns: &Namespace) -> Result<Oid> {
    let ids_oid = build_ids_tree(repo, &ns.mapping)?;
    let next_oid = repo.blob(format!("{}\n", ns.next).as_bytes())?;
    let mut tb = repo.treebuilder(None)?;
    tb.insert(NEXT_FILE, next_oid, 0o100644)?;
    tb.insert(IDS_DIR, ids_oid, 0o040000)?;
    Ok(tb.write()?)
}

pub fn write(repo: &Repository, name: &str, ns: &Namespace, message: &str) -> Result<()> {
    validate_name(name)?;
    let tree_oid = build_tree(repo, ns)?;
    ref_store::commit_tree(repo, &refname(name), tree_oid, message)?;
    Ok(())
}

/// Allocate the next human id, insert the binding, and persist. Returns the
/// human id assigned.
pub fn assign_id(repo: &Repository, name: &str, stable: StableId, message: &str) -> Result<u32> {
    let mut ns = read(repo, name)?;
    let human = ns.next.0;
    ns.next = HumanId(human + 1);
    ns.mapping.insert(human, stable.clone());
    write(
        repo,
        name,
        &ns,
        &format!("{message} {name}-{human} {stable}"),
    )?;
    Ok(human)
}

#[cfg(test)]
pub fn unassign_id(repo: &Repository, name: &str, human: HumanId, message: &str) -> Result<()> {
    let mut ns = read(repo, name)?;
    if ns.mapping.remove(&human.0).is_some() {
        write(repo, name, &ns, &format!("{message} {name}-{human}"))?;
    }
    Ok(())
}

pub fn list_names(repo: &Repository) -> Result<Vec<String>> {
    ref_store::list_names(repo, NS_REF_PREFIX)
}

pub fn lookup(repo: &Repository, name: &str, human: HumanId) -> Result<Option<StableId>> {
    Ok(read(repo, name)?.mapping.get(&human.0).cloned())
}

/// Existing human id for `stable` in `name`, or a freshly-assigned one.
pub fn ensure_bound(repo: &Repository, name: &str, stable: StableId, message: &str) -> Result<u32> {
    match human_for(repo, name, &stable)? {
        Some(h) => Ok(h),
        None => assign_id(repo, name, stable, message),
    }
}

/// Reverse lookup: stable → human in the given namespace, if present.
pub fn human_for(repo: &Repository, name: &str, stable: &StableId) -> Result<Option<u32>> {
    Ok(read(repo, name)?
        .mapping
        .iter()
        .find(|(_, s)| *s == stable)
        .map(|(h, _)| *h))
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
    fn empty_namespace_reads_as_default() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let ns = read(&repo, "tsk").unwrap();
        assert_eq!(ns.next, HumanId(1));
        assert!(ns.mapping.is_empty());
    }

    #[test]
    fn assign_then_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let s1 = object::create(&repo, &object::Task::new("a"), "c").unwrap();
        let s2 = object::create(&repo, &object::Task::new("b"), "c").unwrap();
        let h1 = assign_id(&repo, "tsk", s1.clone(), "assign").unwrap();
        let h2 = assign_id(&repo, "tsk", s2.clone(), "assign").unwrap();
        assert_eq!(h1, 1);
        assert_eq!(h2, 2);
        let ns = read(&repo, "tsk").unwrap();
        assert_eq!(ns.next, HumanId(3));
        assert_eq!(ns.mapping.get(&1), Some(&s1));
        assert_eq!(ns.mapping.get(&2), Some(&s2));
        assert_eq!(human_for(&repo, "tsk", &s1).unwrap(), Some(1));
    }

    #[test]
    fn unassign_removes_only_mapping_keeps_next() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let s = object::create(&repo, &object::Task::new("a"), "c").unwrap();
        let _ = assign_id(&repo, "tsk", s, "assign").unwrap();
        unassign_id(&repo, "tsk", HumanId(1), "drop").unwrap();
        let ns = read(&repo, "tsk").unwrap();
        assert!(ns.mapping.is_empty());
        assert_eq!(ns.next, HumanId(2), "next must monotonically grow");
    }

    #[test]
    fn list_names_returns_known_namespaces() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let s = object::create(&repo, &object::Task::new("a"), "c").unwrap();
        let _ = assign_id(&repo, "tsk", s.clone(), "assign").unwrap();
        let _ = assign_id(&repo, "alpha", s, "assign").unwrap();
        let mut names = list_names(&repo).unwrap();
        names.sort();
        assert_eq!(names, vec!["alpha".to_string(), "tsk".to_string()]);
    }

    #[test]
    fn validate_name_rejects_bad_input() {
        assert!(validate_name("").is_err());
        assert!(validate_name("a/b").is_err());
        assert!(validate_name("ok-name_1").is_ok());
    }
}
