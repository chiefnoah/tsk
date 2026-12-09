//! Shared Git ref storage mechanics.

use crate::errors::{Error, Result};
use git2::{ErrorCode, Oid, Repository, Signature, Transaction};

pub(crate) const BACKLINK_REPAIR_PREFIX: &str = "refs/tsk-local/backlink-removals/";

enum Pending {
    Unchanged,
    Set(Oid),
    Delete,
}

/// Change one blob in the tree at an observed direct ref. Preserve all other entries.
pub(crate) struct EntryEdit {
    name: String,
    tip: Option<Oid>,
    pending: Pending,
}

pub(crate) enum EmptyTree {
    Keep,
    DeleteRef,
}

fn checked_tip(repo: &Repository, name: &str) -> Result<Option<Oid>> {
    match repo.find_reference(name) {
        Ok(r) => r
            .target()
            .map(Some)
            .ok_or_else(|| Error::Parse(format!("expected direct ref {name}"))),
        Err(e) if e.code() == ErrorCode::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn delete_if_present(tip: Option<Oid>) -> Pending {
    if tip.is_some() {
        Pending::Delete
    } else {
        Pending::Unchanged
    }
}

fn set_or_remove(builder: &mut git2::TreeBuilder<'_>, key: &str, blob: Option<Oid>) -> Result<()> {
    if let Some(oid) = blob {
        builder.insert(key, oid, 0o100644)?;
        return Ok(());
    }
    builder.remove(key)?;
    Ok(())
}

fn empty_result(
    builder: &git2::TreeBuilder<'_>,
    empty: EmptyTree,
    tip: Option<Oid>,
) -> Option<Pending> {
    if builder.is_empty() && matches!(empty, EmptyTree::DeleteRef) {
        Some(delete_if_present(tip))
    } else {
        None
    }
}

fn prepare_pending(
    repo: &Repository,
    tip: Option<Oid>,
    key: &str,
    blob: Option<Oid>,
    message: &str,
    empty: EmptyTree,
) -> Result<Pending> {
    let parent = tip.map(|oid| repo.find_commit(oid)).transpose()?;
    let tree = parent.as_ref().map(|p| p.tree()).transpose()?;
    let mut builder = repo.treebuilder(tree.as_ref())?;
    if builder.get(key)?.map(|entry| entry.id()) == blob {
        return Ok(empty_result(&builder, empty, tip).unwrap_or(Pending::Unchanged));
    }
    set_or_remove(&mut builder, key, blob)?;
    if let Some(pending) = empty_result(&builder, empty, tip) {
        return Ok(pending);
    }
    let tree_oid = builder.write()?;
    commit_pending(repo, parent.as_ref(), tree_oid, message)
}

fn commit_pending(
    repo: &Repository,
    parent: Option<&git2::Commit<'_>>,
    tree_oid: Oid,
    message: &str,
) -> Result<Pending> {
    let sig = signature(repo);
    let parents: Vec<_> = parent.into_iter().collect();
    let oid = repo.commit(
        None,
        &sig,
        &sig,
        message,
        &repo.find_tree(tree_oid)?,
        &parents,
    )?;
    Ok(Pending::Set(oid))
}

impl EntryEdit {
    pub(crate) fn observe(repo: &Repository, name: String) -> Result<Self> {
        let tip = checked_tip(repo, &name)?;
        Ok(Self {
            name,
            tip,
            pending: Pending::Unchanged,
        })
    }

    pub(crate) fn tip(&self) -> Option<Oid> {
        self.tip
    }

    pub(crate) fn entry(&self, repo: &Repository, key: &str) -> Result<Option<Oid>> {
        let Some(tip) = self.tip else {
            return Ok(None);
        };
        let tree = repo.find_commit(tip)?.tree()?;
        Ok(tree.get_name(key).map(|entry| entry.id()))
    }

    pub(crate) fn prepare(
        &mut self,
        repo: &Repository,
        key: &str,
        blob: Option<Oid>,
        message: &str,
        empty: EmptyTree,
    ) -> Result<()> {
        self.pending = prepare_pending(repo, self.tip, key, blob, message, empty)?;
        Ok(())
    }

    pub(crate) fn changed(&self) -> bool {
        !matches!(self.pending, Pending::Unchanged)
    }

    pub(crate) fn lock(&self, repo: &Repository, tx: &mut Transaction<'_>) -> Result<()> {
        tx.lock_ref(&self.name).map_err(|e| {
            if e.code() == ErrorCode::Locked {
                Error::Parse(format!(
                    "backlink conflict: {} locked; retry ({e})",
                    self.name
                ))
            } else {
                e.into()
            }
        })?;
        if checked_tip(repo, &self.name)? != self.tip {
            return Err(Error::Parse(format!(
                "backlink conflict: {} changed; retry",
                self.name
            )));
        }
        Ok(())
    }

    pub(crate) fn stage(&self, tx: &mut Transaction<'_>, message: &str) -> Result<()> {
        match self.pending {
            Pending::Unchanged => {}
            Pending::Set(oid) => tx.set_target(&self.name, oid, None, message)?,
            Pending::Delete => tx.remove(&self.name)?,
        }
        Ok(())
    }
}

/// Task and namespace readers treat missing or symbolic refs as absent.
pub(crate) fn direct_tip(repo: &Repository, name: &str) -> Option<Oid> {
    repo.find_reference(name).ok()?.target()
}

/// Use the local Git identity, or the existing `tsk@local` fallback.
pub(crate) fn signature(repo: &Repository) -> Signature<'static> {
    repo.signature()
        .map(|s| s.to_owned())
        .unwrap_or_else(|_| Signature::now("tsk", "tsk@local").unwrap())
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

/// Sort suffixes within one ref prefix. Propagate ref errors; skip non-UTF-8 names.
pub(crate) fn list_names(repo: &Repository, prefix: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for r in repo.references_glob(&format!("{prefix}*"))? {
        let r = r?;
        if let Ok(name) = r.name()
            && let Some(rest) = name.strip_prefix(prefix)
        {
            out.push(rest.to_string());
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use crate::{namespace, properties, queue};
    use git2::Repository;

    type ReadNames = fn(&Repository) -> crate::errors::Result<Vec<String>>;

    const READERS: &[(&str, ReadNames)] = &[
        (namespace::NS_REF_PREFIX, namespace::list_names),
        (queue::QUEUE_REF_PREFIX, queue::list_names),
        (properties::PROP_REF_PREFIX, properties::list_keys),
    ];

    #[test]
    fn names_are_sorted_and_scoped() {
        for &(prefix, read) in READERS {
            let dir = tempfile::tempdir().unwrap();
            let repo = Repository::init(dir.path()).unwrap();
            assert!(read(&repo).unwrap().is_empty());
            let blob = repo.blob(b"enumeration does not inspect targets").unwrap();
            for name in ["zeta", "nested/child", "alpha"] {
                repo.reference(&format!("{prefix}{name}"), blob, true, "seed")
                    .unwrap();
            }
            repo.reference("refs/other/ignored", blob, true, "seed")
                .unwrap();
            assert_eq!(read(&repo).unwrap(), ["alpha", "nested/child", "zeta"]);
        }
    }

    #[test]
    fn names_propagate_ref_errors() {
        for &(_, read) in READERS {
            let dir = tempfile::tempdir().unwrap();
            let repo = Repository::init(dir.path()).unwrap();
            // Corrupt shared ref storage to verify that reads do not hide errors.
            std::fs::write(repo.path().join("packed-refs"), b"invalid packed ref\n").unwrap();
            assert!(matches!(read(&repo), Err(crate::errors::Error::Git(_))));
        }
    }

    #[cfg(unix)]
    #[test]
    fn names_skip_non_utf8() {
        use std::os::unix::ffi::OsStringExt;

        for &(prefix, read) in READERS {
            let dir = tempfile::tempdir().unwrap();
            let repo = Repository::init(dir.path()).unwrap();
            let blob = repo.blob(b"target").unwrap();
            let refs = repo.path().join(prefix);
            std::fs::create_dir_all(&refs).unwrap();
            let name = std::ffi::OsString::from_vec(vec![b'n', 0xff]);
            std::fs::write(refs.join(name), format!("{blob}\n")).unwrap();
            repo.reference(&format!("{prefix}valid"), blob, true, "seed")
                .unwrap();
            assert_eq!(read(&repo).unwrap(), ["valid"]);
        }
    }
}
