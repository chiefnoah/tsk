//! Repair workspace state from canonical task data without interactive commands.

use crate::backlink_repair::CleanCheckpoint;
use crate::errors::{Error, Result};
use crate::object::{self, StableId};
use crate::properties::{STATUS_DONE, STATUS_KEY, STATUS_OPEN};
use crate::{namespace, properties, queue, references};
use git2::Repository;
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
mod overlap;

#[derive(Debug, Default, Eq, PartialEq)]
pub struct CleanReport {
    pub queue_entries_pruned: usize,
    pub tasks_repaired: usize,
    pub queues_pruned: usize,
    pub property_orphans_pruned: usize,
    pub ghost_bindings_pruned: usize,
}

#[derive(Default)]
struct QueuePruneReport {
    queue_entries_pruned: usize,
    queues_pruned: usize,
    queued: BTreeSet<StableId>,
}

fn prune_queues(repo: &Repository) -> Result<QueuePruneReport> {
    let mut report = QueuePruneReport::default();
    let mut empty = Vec::new();
    for queue_name in queue::list_names(repo)? {
        let mut q = queue::read(repo, &queue_name)?;
        let before = q.index.len();
        q.index.retain(|stable| object::exists(repo, stable));
        report.queue_entries_pruned += before - q.index.len();
        report.queued.extend(q.index.iter().cloned());
        if q.index.len() != before {
            queue::write(repo, &queue_name, &q, "gc-orphan-queue")?;
        }
        if queue_name != queue::DEFAULT_QUEUE && q.index.is_empty() && q.inbox.is_empty() {
            empty.push(queue_name);
        }
    }

    // Preserve the failure boundary: read every queue before deleting any ref.
    for name in empty {
        if let Ok(mut r) = repo.find_reference(&queue::refname(&name)) {
            r.delete()?;
            report.queues_pruned += 1;
        }
    }
    Ok(report)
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
    let task_exists = |s: &StableId| object::exists(repo, s);
    let mut prop_orphans = 0;
    let mut ghost_bindings = 0;

    // Empty queues + orphan queue index entries.
    let queue_prune = prune_queues(repo)?;

    // Orphan property index entries.
    for key in properties::list_keys(repo)? {
        for (stable, _vals) in properties::read(repo, &key)? {
            if !task_exists(&stable) {
                properties::set(repo, &key, &stable, &[], "gc-orphan")?;
                prop_orphans += 1;
            }
        }
    }

    // Ghost namespace bindings (human → stable with no task ref).
    for ns_name in namespace::list_names(repo)? {
        let mut ns = namespace::read(repo, &ns_name)?;
        let before = ns.mapping.len();
        ns.mapping.retain(|_, s| task_exists(s));
        if ns.mapping.len() != before {
            ghost_bindings += before - ns.mapping.len();
            namespace::write(repo, &ns_name, &ns, "gc-ghost-bindings")?;
        }
    }

    Ok((
        CleanReport {
            queues_pruned: queue_prune.queues_pruned,
            property_orphans_pruned: prop_orphans,
            ghost_bindings_pruned: ghost_bindings,
            queue_entries_pruned: queue_prune.queue_entries_pruned,
            ..CleanReport::default()
        },
        queue_prune.queued,
    ))
}

// Complete GC before reference repair; retain the existing partial-write boundaries.
pub(super) fn clean(repo: &Repository, active_namespace: &str) -> Result<CleanReport> {
    let pending = CleanCheckpoint::capture(repo)?;
    if !pending.is_empty() {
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
    }
    let task_exists = |s: &StableId| object::exists(repo, s);
    let (mut report, queued) = gc_refs(repo)?;

    let bindings = references::binding_map(repo, task_exists)?;

    let mut tasks = BTreeMap::new();
    let mut inbound: BTreeMap<StableId, BTreeSet<String>> = BTreeMap::new();
    for stable in object::list_all(repo)? {
        let Some(mut task) = object::read(repo, &stable)? else {
            if !pending.is_empty() {
                return Err(Error::Parse(format!(
                    "cannot reconcile backlinks: unreadable task {stable}"
                )));
            }
            continue;
        };
        let source_namespace = references::canonical_binding(&bindings, active_namespace, &stable)
            .map(|(namespace, _)| namespace)
            .unwrap_or_else(|| active_namespace.to_owned());
        let forward_refs = references::linked_refs(&source_namespace, &task.content);
        references::set_calculated_property(
            &mut task.properties,
            properties::REFERENCES_KEY,
            forward_refs.clone(),
        );

        if let Some((source_namespace, source_id)) =
            references::canonical_binding(&bindings, active_namespace, &stable)
        {
            let source_ref = references::human_ref(&source_namespace, source_id);
            for target_ref in forward_refs {
                if let Some(target_stable) = references::resolve_human_ref(repo, &target_ref)? {
                    inbound
                        .entry(target_stable)
                        .or_default()
                        .insert(source_ref.clone());
                }
            }
        }

        let has_status = task.properties.get(STATUS_KEY).is_some_and(|values| {
            values
                .iter()
                .any(|value| value == STATUS_OPEN || value == STATUS_DONE)
        });
        if !has_status {
            let status = if queued.contains(&stable) {
                STATUS_OPEN
            } else {
                STATUS_DONE
            };
            task.properties
                .insert(STATUS_KEY.into(), vec![status.to_string()]);
        }
        tasks.insert(stable, task);
    }

    #[cfg(test)]
    overlap::after_scan();
    for (stable, mut task) in tasks {
        references::set_calculated_property(
            &mut task.properties,
            properties::REFERENCED_BY_KEY,
            inbound.remove(&stable).unwrap_or_default(),
        );
        if properties::update_task(repo, &stable, &task, "clean-calculated-properties")? {
            report.tasks_repaired += 1;
        }
    }
    // Rebuild from today's bindings; replaying old removals could unlink a new owner.
    pending.retire(repo)?;
    Ok(report)
}

#[cfg(test)]
mod test {
    use super::{CleanReport, gc_refs};
    use crate::object::StableId;
    use crate::{namespace, properties, queue};
    use git2::Repository;

    #[test]
    fn gc_prunes_all_drift_classes() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();

        // Exercise GC without task repair or workspace selectors.
        queue::write(&repo, "empty", &queue::Queue::new("empty"), "create").unwrap();
        let orphan = StableId("0".repeat(40));
        properties::set(&repo, "ghost", &orphan, &["x".into()], "test").unwrap();
        namespace::assign_id(&repo, "tsk", orphan.clone(), "ghost-bind").unwrap();
        queue::push_top(&repo, "tsk", orphan.clone(), "orphan-push").unwrap();

        let (report, queued) = gc_refs(&repo).unwrap();
        assert_eq!(report.queues_pruned, 1, "empty queue pruned");
        assert_eq!(
            report.property_orphans_pruned, 1,
            "orphan property entry pruned"
        );
        assert_eq!(
            report.ghost_bindings_pruned, 1,
            "ghost namespace binding dropped"
        );
        assert_eq!(
            report.queue_entries_pruned, 1,
            "orphan queue index entry dropped"
        );
        assert!(queued.is_empty());
        assert!(repo.find_reference(&queue::refname("empty")).is_err());
        assert!(repo.find_reference(&properties::refname("ghost")).is_err());
        assert!(
            namespace::human_for(&repo, "tsk", &orphan)
                .unwrap()
                .is_none()
        );

        assert_eq!(gc_refs(&repo).unwrap().0, CleanReport::default());
    }
}
