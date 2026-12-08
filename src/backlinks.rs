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

impl Plan {
    fn prepare(
        repo: &Repository,
        stable: &StableId,
        source: &str,
        change: &Change,
    ) -> Result<Option<Self>> {
        let mut target = EntryEdit::observe(repo, stable.refname())?;
        if target.tip().is_none() {
            if matches!(change, Change::Add) {
                return Ok(None);
            }
            return Err(Error::Parse(format!(
                "pending backlink target {stable} is missing"
            )));
        }
        let mut index = EntryEdit::observe(repo, properties::refname(REFERENCED_BY_KEY))?;
        let mut values = properties::observed_values(repo, &target, REFERENCED_BY_KEY)?;
        let message = match change {
            Change::ReplayRemoval => {
                values.retain(|v| v != source);
                "repair-backlink-index"
            }
            Change::Add | Change::Remove => {
                let mut set: BTreeSet<_> = values.into_iter().collect();
                if matches!(change, Change::Add) {
                    set.insert(source.to_owned());
                } else {
                    set.remove(source);
                }
                values = set.into_iter().collect();
                if values.is_empty() {
                    "reindex-remove"
                } else {
                    "reindex"
                }
            }
        };
        let blob = properties::values_blob(repo, &values)?;
        target.prepare(repo, REFERENCED_BY_KEY, blob, UPDATE, EmptyTree::Keep)?;
        index.prepare(repo, &stable.0, blob, message, EmptyTree::DeleteRef)?;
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
