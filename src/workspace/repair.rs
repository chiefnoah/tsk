//! Repair workspace state from canonical task data without interactive commands.

use crate::backlink_repair::CleanCheckpoint;
use crate::errors::{Error, Result};
use crate::object::{self, StableId};
use crate::properties::{STATUS_DONE, STATUS_KEY, STATUS_OPEN};
use crate::{namespace, properties, queue, references};
use git2::Repository;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;

#[cfg(test)]
mod overlap;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RepairCount(pub usize);

impl Display for RepairCount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct CleanReport {
    pub queue_entries_pruned: RepairCount,
    pub tasks_repaired: RepairCount,
    pub queues_pruned: RepairCount,
    pub property_orphans_pruned: RepairCount,
    pub ghost_bindings_pruned: RepairCount,
}

#[derive(Default)]
struct QueuePruneReport {
    queue_entries_pruned: usize,
    queues_pruned: usize,
    queued: BTreeSet<StableId>,
}

struct QueueOutcome {
    entries_pruned: usize,
    queued: Vec<StableId>,
    empty_name: Option<String>,
}

#[derive(Clone, Copy)]
enum UnreadableTaskPolicy {
    Skip,
    Fail,
}

enum FallbackStatus {
    Open,
    Done,
}

struct PreparedTask {
    stable: StableId,
    task: object::Task,
    outbound: Vec<(StableId, String)>,
}

fn prune_one_queue(repo: &Repository, queue_name: &str) -> Result<QueueOutcome> {
    let mut q = queue::read(repo, queue_name)?;
    let before = q.index.len();
    q.index.retain(|stable| object::exists(repo, stable));
    let entries_pruned = before - q.index.len();
    if entries_pruned > 0 {
        queue::write(repo, queue_name, &q, "gc-orphan-queue")?;
    }
    let is_empty = queue_name != queue::DEFAULT_QUEUE && q.index.is_empty() && q.inbox.is_empty();
    Ok(QueueOutcome {
        entries_pruned,
        queued: q.index,
        empty_name: is_empty.then(|| queue_name.to_owned()),
    })
}

fn delete_queue_ref(repo: &Repository, name: &str) -> Result<usize> {
    let Ok(mut r) = repo.find_reference(&queue::refname(name)) else {
        return Ok(0);
    };
    r.delete()?;
    Ok(1)
}

fn prune_queues(repo: &Repository) -> Result<QueuePruneReport> {
    let outcomes = queue::list_names(repo)?
        .into_iter()
        .map(|name| prune_one_queue(repo, &name))
        .collect::<Result<Vec<_>>>()?;

    // Preserve the failure boundary: read every queue before deleting any ref.
    let deleted = outcomes
        .iter()
        .filter_map(|o| o.empty_name.as_deref())
        .map(|name| delete_queue_ref(repo, name))
        .collect::<Result<Vec<_>>>()?;

    let queue_entries_pruned = outcomes.iter().map(|o| o.entries_pruned).sum();
    let queued = outcomes.into_iter().flat_map(|o| o.queued).collect();
    Ok(QueuePruneReport {
        queue_entries_pruned,
        queues_pruned: deleted.into_iter().sum(),
        queued,
    })
}

fn prune_orphans_for_key(repo: &Repository, key: &str) -> Result<usize> {
    let orphans: Vec<_> = properties::read(repo, key)?
        .into_keys()
        .filter(|stable| !object::exists(repo, stable))
        .collect();
    let count = orphans.len();
    for stable in orphans {
        properties::set(repo, key, &stable, &[], "gc-orphan")?;
    }
    Ok(count)
}

fn prune_property_orphans(repo: &Repository) -> Result<usize> {
    let mut pruned = 0;
    for key in properties::list_keys(repo)? {
        pruned += prune_orphans_for_key(repo, &key)?;
    }
    Ok(pruned)
}

fn prune_ghosts_in_ns(repo: &Repository, ns_name: &str) -> Result<usize> {
    let mut ns = namespace::read(repo, ns_name)?;
    let before = ns.mapping.len();
    ns.mapping.retain(|_, s| object::exists(repo, s));
    let pruned = before - ns.mapping.len();
    if pruned > 0 {
        namespace::write(repo, ns_name, &ns, "gc-ghost-bindings")?;
    }
    Ok(pruned)
}

fn prune_ghost_bindings(repo: &Repository) -> Result<usize> {
    let mut pruned = 0;
    for ns_name in namespace::list_names(repo)? {
        pruned += prune_ghosts_in_ns(repo, &ns_name)?;
    }
    Ok(pruned)
}

/// Prune empty and orphan refs. Return live queue membership for legacy status repair.
///
/// Recovers:
/// - empty queues (no index, no inbox) other than the default `tsk`
///   queue, which always exists by convention;
/// - property index entries pointing at task refs that no longer
///   resolve (the index ref itself is auto-deleted by `properties::set`
///   when its last entry goes);
/// - ghost namespace bindings (`human → stable` where stable's task
///   ref doesn't resolve) — left behind if a crash hit between
///   `object::create` and `namespace::assign_id` and the task object
///   was later GC'd, or if a remote namespace ref was force-pushed
///   ahead of its task refs;
/// - queue index entries pointing at missing task refs (same root
///   cause); also covered by `tsk clean` for the active queue.
///
/// Task object refs are left alone — task history is preserved
/// intentionally — and namespace `next` counters are valid even when
/// no live binding uses the latest id.
fn gc_refs(repo: &Repository) -> Result<(CleanReport, BTreeSet<StableId>)> {
    let queue_prune = prune_queues(repo)?;
    let prop_orphans = prune_property_orphans(repo)?;
    let ghost_bindings = prune_ghost_bindings(repo)?;
    Ok((
        CleanReport {
            queues_pruned: RepairCount(queue_prune.queues_pruned),
            property_orphans_pruned: RepairCount(prop_orphans),
            ghost_bindings_pruned: RepairCount(ghost_bindings),
            queue_entries_pruned: RepairCount(queue_prune.queue_entries_pruned),
            ..CleanReport::default()
        },
        queue_prune.queued,
    ))
}

fn verify_readable_namespaces(repo: &Repository) -> Result<()> {
    // A symbolic namespace looks empty to the ordinary reader. Do not prove a removal with it.
    for entry in repo.references_glob(&format!("{}*", namespace::NS_REF_PREFIX))? {
        let entry = entry?;
        if entry.target().is_none() {
            return Err(Error::Parse(format!(
                "cannot reconcile backlinks: unreadable namespace {}",
                entry.name()?
            )));
        }
    }
    Ok(())
}

fn ensure_task_status(task: &mut object::Task, fallback: FallbackStatus) {
    let has_status = task.properties.get(STATUS_KEY).is_some_and(|values| {
        values
            .iter()
            .any(|value| value == STATUS_OPEN || value == STATUS_DONE)
    });
    if has_status {
        return;
    }
    let status = match fallback {
        FallbackStatus::Open => STATUS_OPEN,
        FallbackStatus::Done => STATUS_DONE,
    };
    task.properties
        .insert(STATUS_KEY.into(), vec![status.to_string()]);
}

fn resolve_outbound_edges(
    repo: &Repository,
    source_ref: &str,
    forward_refs: &BTreeSet<String>,
) -> Result<Vec<(StableId, String)>> {
    let mut edges = Vec::new();
    for target_ref in forward_refs {
        if let Some(target_stable) = references::resolve_human_ref(repo, target_ref)? {
            edges.push((target_stable, source_ref.to_owned()));
        }
    }
    Ok(edges)
}

fn prepare_task_scan(
    repo: &Repository,
    bindings: &references::BindingMap,
    active_namespace: &str,
    queued: &BTreeSet<StableId>,
    unreadable: UnreadableTaskPolicy,
    stable: StableId,
) -> Result<Option<PreparedTask>> {
    let Some(mut task) = object::read(repo, &stable)? else {
        if let UnreadableTaskPolicy::Fail = unreadable {
            return Err(Error::Parse(format!(
                "cannot reconcile backlinks: unreadable task {stable}"
            )));
        }
        return Ok(None);
    };
    let binding = references::canonical_binding(bindings, active_namespace, &stable);
    let source_namespace = binding
        .as_ref()
        .map(|(namespace, _)| namespace.as_str())
        .unwrap_or(active_namespace);
    let forward_refs = references::linked_refs(source_namespace, &task.content);
    references::set_calculated_property(
        &mut task.properties,
        properties::REFERENCES_KEY,
        forward_refs.clone(),
    );
    let fallback = if queued.contains(&stable) {
        FallbackStatus::Open
    } else {
        FallbackStatus::Done
    };
    ensure_task_status(&mut task, fallback);
    let outbound = binding
        .map(|(ns, id)| {
            resolve_outbound_edges(repo, &references::human_ref(&ns, id), &forward_refs)
        })
        .transpose()?
        .unwrap_or_default();
    Ok(Some(PreparedTask {
        stable,
        task,
        outbound,
    }))
}

fn scan_tasks(
    repo: &Repository,
    active_namespace: &str,
    queued: &BTreeSet<StableId>,
    unreadable: UnreadableTaskPolicy,
) -> Result<Vec<PreparedTask>> {
    let bindings = references::binding_map(repo, |s| object::exists(repo, s))?;
    object::list_all(repo)?
        .into_iter()
        .filter_map(|stable| {
            prepare_task_scan(
                repo,
                &bindings,
                active_namespace,
                queued,
                unreadable,
                stable,
            )
            .transpose()
        })
        .collect()
}

fn collect_inbound(prepared: &[PreparedTask]) -> BTreeMap<StableId, BTreeSet<String>> {
    let mut inbound: BTreeMap<StableId, BTreeSet<String>> = BTreeMap::new();
    for item in prepared {
        for (target_stable, source_ref) in &item.outbound {
            inbound
                .entry(target_stable.clone())
                .or_default()
                .insert(source_ref.clone());
        }
    }
    inbound
}

fn write_repaired_task(
    repo: &Repository,
    stable: &StableId,
    mut task: object::Task,
    backlinks: BTreeSet<String>,
) -> Result<usize> {
    references::set_calculated_property(
        &mut task.properties,
        properties::REFERENCED_BY_KEY,
        backlinks,
    );
    let changed = properties::update_task(repo, stable, &task, "clean-calculated-properties")?;
    Ok(usize::from(changed))
}

fn write_repaired_tasks(
    repo: &Repository,
    prepared: Vec<PreparedTask>,
    inbound: &BTreeMap<StableId, BTreeSet<String>>,
) -> Result<usize> {
    let counts = prepared
        .into_iter()
        .map(|item| {
            let backlinks = inbound.get(&item.stable).cloned().unwrap_or_default();
            write_repaired_task(repo, &item.stable, item.task, backlinks)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(counts.into_iter().sum())
}

// Complete GC before reference repair; retain the existing partial-write boundaries.
pub(super) fn clean(repo: &Repository, active_namespace: &str) -> Result<CleanReport> {
    let pending = CleanCheckpoint::capture(repo)?;
    let unreadable = if pending.is_empty() {
        UnreadableTaskPolicy::Skip
    } else {
        verify_readable_namespaces(repo)?;
        UnreadableTaskPolicy::Fail
    };
    let (report, queued) = gc_refs(repo)?;
    let prepared = scan_tasks(repo, active_namespace, &queued, unreadable)?;
    let inbound = collect_inbound(&prepared);

    #[cfg(test)]
    overlap::after_scan();
    let tasks_repaired = write_repaired_tasks(repo, prepared, &inbound)?;
    // Rebuild from today's bindings; replaying old removals could unlink a new owner.
    pending.retire(repo)?;
    Ok(CleanReport {
        tasks_repaired: RepairCount(tasks_repaired),
        ..report
    })
}
