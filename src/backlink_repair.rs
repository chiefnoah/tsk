//! Clone-local write-ahead records for backlink removals. Normal tsk sync excludes these refs.

use crate::errors::{Error, Result};
use crate::object::{self, StableId};
use crate::references::{self, Refresh};
use crate::{properties, ref_store};
use git2::{ErrorCode, Oid, Repository};
use std::collections::BTreeSet;
use std::fmt::Write as _;

const HEADER: &str = "backlink-removals-v1";
type Edges = BTreeSet<(StableId, String)>;

pub(crate) struct Pending {
    name: String,
    tip: Oid,
    previous: Edges,
}

impl Pending {
    pub(crate) fn prepare(
        repo: &Repository,
        source: &StableId,
        change: &Refresh,
    ) -> Result<Option<Self>> {
        let name = format!("{}{source}", ref_store::BACKLINK_REPAIR_PREFIX);
        let old_tip = tip(repo, &name)?;
        let mut removed = change.old_refs.difference(&change.new_refs).peekable();
        if old_tip.is_none() && removed.peek().is_none() {
            return Ok(None);
        }

        let previous = match old_tip {
            Some(oid) => decode(repo.find_blob(oid)?.content())?,
            None => Edges::new(),
        };
        let mut edges = previous.clone();
        for target in removed {
            if let Some(stable) = references::resolve_human_ref(repo, target)?
                && stable != *source
            {
                edges.insert((stable, change.source_ref.clone()));
            }
        }
        if edges.is_empty() {
            return Ok(None);
        }
        if let Some(tip) = old_tip
            && previous == edges
        {
            return Ok(Some(Self {
                name,
                tip,
                previous,
            }));
        }

        // Never forget older unfinished removals when the next save changes the source again.
        let mut data = format!("{HEADER}\n");
        for (stable, spelling) in edges {
            writeln!(data, "{stable}\t{spelling}").expect("write to String");
        }
        let oid = repo.blob(data.as_bytes())?;
        replace(repo, &name, old_tip, Some(oid))?;
        Ok(Some(Self {
            name,
            tip: oid,
            previous,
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
        if !self.previous.is_empty() {
            let mut live = BTreeSet::new();
            for name in &change.new_refs {
                if let Some(target) = references::resolve_human_ref(repo, name)? {
                    live.insert(target);
                }
            }
            for (target, spelling) in &self.previous {
                if target == source || live.contains(target) {
                    continue;
                }
                if references::resolve_human_ref(repo, spelling)?
                    .is_some_and(|owner| owner != *source)
                {
                    return Err(Error::Parse(format!(
                        "pending backlink source {spelling} changed binding"
                    )));
                }
                remove(repo, target, spelling)?;
            }
        }
        replace(repo, &self.name, Some(self.tip), None)
    }
}

fn remove(repo: &Repository, stable: &StableId, spelling: &str) -> Result<()> {
    let mut target = object::read(repo, stable)?
        .ok_or_else(|| Error::Parse(format!("pending backlink target {stable} is missing")))?;
    let key = properties::REFERENCED_BY_KEY;
    if let Some(values) = target.properties.get_mut(key) {
        let old_len = values.len();
        values.retain(|value| value != spelling);
        if values.len() != old_len {
            if values.is_empty() {
                target.properties.remove(key);
            }
            object::update(repo, stable, &target, "update-backlinks")?;
        }
    }
    // A failed index write can leave the task correct. Copy the task values, not the stale index.
    let values = target
        .properties
        .get(key)
        .map(Vec::as_slice)
        .unwrap_or_default();
    properties::set(repo, key, stable, values, "repair-backlink-index")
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
    if tip(repo, name)? != expected {
        return Err(Error::Parse(format!(
            "pending repairs changed for {name}; retry"
        )));
    }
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

fn decode(data: &[u8]) -> Result<Edges> {
    let invalid = || Error::Parse("invalid pending backlink record".into());
    let mut lines = std::str::from_utf8(data).map_err(|_| invalid())?.lines();
    if lines.next() != Some(HEADER) {
        return Err(invalid());
    }
    let mut edges = Edges::new();
    for line in lines {
        let (target, spelling) = line.split_once('\t').ok_or_else(invalid)?;
        let oid = Oid::from_str(target).map_err(|_| invalid())?;
        let (ns, id) = references::split_human_ref(spelling).ok_or_else(invalid)?;
        if oid.to_string() != target || references::human_ref(&ns, id) != spelling {
            return Err(invalid());
        }
        edges.insert((StableId(target.to_owned()), spelling.to_owned()));
    }
    if edges.is_empty() {
        return Err(invalid());
    }
    Ok(edges)
}
