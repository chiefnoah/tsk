//! Shared Git ref storage mechanics.

use crate::errors::Result;
use git2::{Oid, Repository, Signature};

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
