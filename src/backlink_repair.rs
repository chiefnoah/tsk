//! Clone-local write-ahead records for backlink removals. Normal tsk sync excludes these refs.

use crate::backlinks::{self, Change};
use crate::errors::{Error, Result};
use crate::object::StableId;
use crate::ref_store;
use crate::references::{self, Refresh};
use git2::{ErrorCode, Oid, Repository, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

const HEADER: &str = "backlink-removals-v1";
const LOCK_PREFIX: &str = "refs/tsk-local/backlink-locks/";
type Edges = BTreeSet<(StableId, String)>;

#[cfg(test)]
mod tests;

/// Only these record tips can be retired by the rebuild that follows this snapshot.
pub(crate) struct CleanCheckpoint<'repo> {
    observed: BTreeMap<String, Oid>,
    _locks: Transaction<'repo>,
}

fn scan_observed(repo: &Repository) -> Result<BTreeMap<String, Oid>> {
    let prefix = ref_store::BACKLINK_REPAIR_PREFIX;
    let mut observed = BTreeMap::new();
    for entry in repo.references_glob(&format!("{prefix}*"))? {
        let (source, oid) = read_repair_entry(repo, prefix, entry?)?;
        observed.insert(source, oid);
    }
    Ok(observed)
}

fn read_repair_entry(
    repo: &Repository,
    prefix: &str,
    entry: git2::Reference<'_>,
) -> Result<(String, Oid)> {
    let name = entry.name()?;
    let source = name.strip_prefix(prefix).unwrap_or("");
    if !Oid::from_str(source).is_ok_and(|oid| oid.to_string() == source) {
        return Err(Error::Parse(format!("invalid pending repair ref {name}")));
    }
    let oid = entry
        .target()
        .ok_or_else(|| Error::Parse(format!("expected direct repair ref {name}")))?;
    // A rebuild only discharges work described by a format it understands.
    decode(repo.find_blob(oid)?.content())?;
    Ok((source.to_owned(), oid))
}

fn lock_observed<'repo>(
    repo: &'repo Repository,
    observed: &BTreeMap<String, Oid>,
) -> Result<Transaction<'repo>> {
    let prefix = ref_store::BACKLINK_REPAIR_PREFIX;
    // An in-flight save can reuse the identical blob OID. Protect the scan as well as retirement.
    let mut locks = repo.transaction()?;
    for (source, oid) in observed {
        lock_source(&mut locks, source)?;
        check_tip(repo, &format!("{prefix}{source}"), Some(*oid))?;
    }
    Ok(locks)
}

impl<'repo> CleanCheckpoint<'repo> {
    pub(crate) fn capture(repo: &'repo Repository) -> Result<Self> {
        let observed = scan_observed(repo)?;
        let locks = lock_observed(repo, &observed)?;
        Ok(Self {
            observed,
            _locks: locks,
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.observed.is_empty()
    }

    pub(crate) fn retire(self, repo: &Repository) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        let mut tx = repo.transaction()?;
        // Lock in name order and check every tip before scheduling any deletion.
        for (source, oid) in &self.observed {
            let name = format!("{}{source}", ref_store::BACKLINK_REPAIR_PREFIX);
            tx.lock_ref(&name)?;
            check_tip(repo, &name, Some(*oid))?;
        }
        for source in self.observed.keys() {
            tx.remove(&format!("{}{source}", ref_store::BACKLINK_REPAIR_PREFIX))?;
        }
        tx.commit()?;
        Ok(())
    }
}

pub(crate) struct Pending<'repo> {
    name: String,
    tip: Oid,
    previous: Edges,
    _lock: Transaction<'repo>,
}

// No lock ref is published. Dropping the transaction releases the lock on success or error.
fn lock_source(tx: &mut Transaction<'_>, source: &str) -> Result<()> {
    tx.lock_ref(&format!("{LOCK_PREFIX}{source}"))?;
    Ok(())
}

fn merge_removed_edges(
    repo: &Repository,
    source: &StableId,
    change: &Refresh,
    previous: &Edges,
) -> Result<Edges> {
    let mut edges = previous.clone();
    for target in change.old_refs.difference(&change.new_refs) {
        if let Some(stable) = references::resolve_human_ref(repo, target)?
            && stable != *source
        {
            edges.insert((stable, change.source_ref.clone()));
        }
    }
    Ok(edges)
}

fn encode_edges(edges: &Edges) -> String {
    let mut data = format!("{HEADER}\n");
    for (stable, spelling) in edges {
        writeln!(data, "{stable}\t{spelling}").expect("write to String");
    }
    data
}

fn resolve_live(repo: &Repository, refs: &BTreeSet<String>) -> Result<BTreeSet<StableId>> {
    let mut live = BTreeSet::new();
    for name in refs {
        if let Some(target) = references::resolve_human_ref(repo, name)? {
            live.insert(target);
        }
    }
    Ok(live)
}

fn replay_previous(
    repo: &Repository,
    source: &StableId,
    previous: &Edges,
    change: &Refresh,
) -> Result<()> {
    if previous.is_empty() {
        return Ok(());
    }
    let live = resolve_live(repo, &change.new_refs)?;
    for (target, spelling) in previous {
        if target == source || live.contains(target) {
            continue;
        }
        if references::resolve_human_ref(repo, spelling)?.is_some_and(|owner| owner != *source) {
            return Err(Error::Parse(format!(
                "pending backlink source {spelling} changed binding"
            )));
        }
        backlinks::apply(repo, target, spelling, Change::ReplayRemoval)?;
    }
    Ok(())
}

fn acquire_lock<'repo>(
    repo: &'repo Repository,
    source: &StableId,
    name: &str,
    old_tip: Option<Oid>,
) -> Result<Transaction<'repo>> {
    let mut lock = repo.transaction()?;
    lock_source(&mut lock, &source.0)?;
    check_tip(repo, name, old_tip)?;
    Ok(lock)
}

fn load_previous(repo: &Repository, old_tip: Option<Oid>) -> Result<Edges> {
    match old_tip {
        Some(oid) => decode(repo.find_blob(oid)?.content()),
        None => Ok(Edges::new()),
    }
}

fn store_edges(
    repo: &Repository,
    name: &str,
    old_tip: Option<Oid>,
    previous: &Edges,
    edges: &Edges,
) -> Result<Oid> {
    if let Some(tip) = old_tip
        && previous == edges
    {
        return Ok(tip);
    }
    // Never forget older unfinished removals when the next save changes the source again.
    let oid = repo.blob(encode_edges(edges).as_bytes())?;
    replace(repo, name, old_tip, Some(oid))?;
    Ok(oid)
}

impl<'repo> Pending<'repo> {
    pub(crate) fn prepare(
        repo: &'repo Repository,
        source: &StableId,
        change: &Refresh,
    ) -> Result<Option<Self>> {
        let name = format!("{}{source}", ref_store::BACKLINK_REPAIR_PREFIX);
        let old_tip = tip(repo, &name)?;
        let has_removed = change
            .old_refs
            .difference(&change.new_refs)
            .next()
            .is_some();
        if old_tip.is_none() && !has_removed {
            return Ok(None);
        }

        let lock = acquire_lock(repo, source, &name, old_tip)?;
        let previous = load_previous(repo, old_tip)?;
        let edges = merge_removed_edges(repo, source, change, &previous)?;
        if edges.is_empty() {
            return Ok(None);
        }
        let tip = store_edges(repo, &name, old_tip, &previous, &edges)?;
        Ok(Some(Self {
            name,
            tip,
            previous,
            _lock: lock,
        }))
    }

    pub(crate) fn finish(
        self,
        repo: &Repository,
        source: &StableId,
        change: &Refresh,
    ) -> Result<()> {
        // Normal synchronization already attempted this edit's removals. Replay earlier work
        // only after the current source and its indices have been published successfully.
        replay_previous(repo, source, &self.previous, change)?;
        replace(repo, &self.name, Some(self.tip), None)
    }
}

fn tip(repo: &Repository, name: &str) -> Result<Option<Oid>> {
    match repo.find_reference(name) {
        Ok(reference) => reference
            .target()
            .map(Some)
            .ok_or_else(|| Error::Parse(format!("expected direct repair ref {name}"))),
        Err(e) if e.code() == ErrorCode::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn replace(repo: &Repository, name: &str, expected: Option<Oid>, new: Option<Oid>) -> Result<()> {
    let mut tx = repo.transaction()?;
    tx.lock_ref(name)?;
    check_tip(repo, name, expected)?;
    match new {
        Some(oid) => tx.set_target(
            name,
            oid,
            Some(&ref_store::signature(repo)),
            "record backlink removals",
        )?,
        None => tx.remove(name)?,
    }
    tx.commit()?;
    Ok(())
}

fn check_tip(repo: &Repository, name: &str, expected: Option<Oid>) -> Result<()> {
    if tip(repo, name)? != expected {
        return Err(Error::Parse(format!(
            "pending repairs changed for {name}; retry"
        )));
    }
    Ok(())
}

fn decode_edge(line: &str) -> Result<(StableId, String)> {
    let invalid = || Error::Parse("invalid pending backlink record".into());
    let (target, spelling) = line.split_once('\t').ok_or_else(invalid)?;
    let oid = Oid::from_str(target).map_err(|_| invalid())?;
    let (ns, id) = references::split_human_ref(spelling).ok_or_else(invalid)?;
    if oid.to_string() != target || references::human_ref(&ns, id) != spelling {
        return Err(invalid());
    }
    Ok((StableId(target.to_owned()), spelling.to_owned()))
}

fn decode(data: &[u8]) -> Result<Edges> {
    let invalid = || Error::Parse("invalid pending backlink record".into());
    let text = std::str::from_utf8(data).map_err(|_| invalid())?;
    if text.lines().next() != Some(HEADER) {
        return Err(invalid());
    }
    let edges: Edges = text
        .lines()
        .skip(1)
        .map(decode_edge)
        .collect::<Result<_>>()?;
    if edges.is_empty() {
        return Err(invalid());
    }
    Ok(edges)
}
