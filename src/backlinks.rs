//! Publish a target backlink and its reverse-index entry from the same observed values.
use crate::errors::{Error, Result};
use crate::object::StableId;
use crate::properties::{self, REFERENCED_BY_KEY};
use crate::ref_store::{EmptyTree, EntryEdit};
use git2::Repository;
use std::collections::BTreeSet;

pub(crate) enum Change {
    Add,
    Remove,
    ReplayRemoval,
}

const UPDATE: &str = "update-backlinks";

#[cfg(test)]
mod tests;

struct Plan {
    target: EntryEdit,
    index: EntryEdit,
    index_message: &'static str,
}

fn next_values(values: Vec<String>, source: &str, change: &Change) -> (Vec<String>, &'static str) {
    if matches!(change, Change::ReplayRemoval) {
        let kept = values.into_iter().filter(|v| v != source).collect();
        return (kept, "repair-backlink-index");
    }
    let mut set: BTreeSet<_> = values.into_iter().collect();
    if matches!(change, Change::Add) {
        set.insert(source.to_owned());
    } else {
        set.remove(source);
    }
    let updated: Vec<_> = set.into_iter().collect();
    let message = if updated.is_empty() {
        "reindex-remove"
    } else {
        "reindex"
    };
    (updated, message)
}

fn prepare_edit(
    mut edit: EntryEdit,
    repo: &Repository,
    key: &str,
    blob: Option<git2::Oid>,
    message: &str,
    empty: EmptyTree,
) -> Result<EntryEdit> {
    edit.prepare(repo, key, blob, message, empty)?;
    Ok(edit)
}

impl Plan {
    fn prepare(
        repo: &Repository,
        stable: &StableId,
        source: &str,
        change: &Change,
    ) -> Result<Option<Self>> {
        let target = EntryEdit::observe(repo, stable.refname())?;
        if target.tip().is_none() {
            if matches!(change, Change::Add) {
                return Ok(None);
            }
            return Err(Error::Parse(format!(
                "pending backlink target {stable} is missing"
            )));
        }
        let observed = properties::observed_values(repo, &target, REFERENCED_BY_KEY)?;
        let (values, message) = next_values(observed, source, change);
        let blob = properties::values_blob(repo, &values)?;
        let target = prepare_edit(
            target,
            repo,
            REFERENCED_BY_KEY,
            blob,
            UPDATE,
            EmptyTree::Keep,
        )?;
        let index = prepare_edit(
            EntryEdit::observe(repo, properties::refname(REFERENCED_BY_KEY))?,
            repo,
            &stable.0,
            blob,
            message,
            EmptyTree::DeleteRef,
        )?;
        Ok(Some(Self {
            target,
            index,
            index_message: message,
        }))
    }

    fn publish(&self, repo: &Repository) -> Result<()> {
        #[cfg(test)]
        tests::interleave();
        let mut tx = repo.transaction()?;
        // All writers of a backlink pair take the index lock first. Verify both before staging either.
        self.index.lock(repo, &mut tx)?;
        self.target.lock(repo, &mut tx)?;
        self.target.stage(&mut tx, UPDATE)?;
        self.index.stage(&mut tx, self.index_message)?;
        tx.commit()?;
        Ok(())
    }
}

pub(crate) fn apply(
    repo: &Repository,
    stable: &StableId,
    source: &str,
    change: Change,
) -> Result<()> {
    let Some(plan) = Plan::prepare(repo, stable, source, &change)? else {
        return Ok(());
    };
    plan.publish(repo)
}
