//! Reconcile divergent task histories on `tsk git-pull`.
//!
//! `git_pull` fetches the remote's `refs/tsk/*` into a non-clobbering shadow
//! namespace at `refs/tsk-fetched/<remote>/*` so both the local and remote
//! tip of every task ref are available in the same repo. We then walk every
//! task that exists in either, and for each:
//!
//! - one side missing → take the side that has it
//! - one side strictly ancestor of the other → fast-forward (or no-op)
//! - both diverged → reconcile per [`Strategy`]
//!
//! `Strategy::Merge` (default) creates a merge commit using `git2`'s
//! 3-way `merge_trees` against the common ancestor; clean merges land as a
//! single commit with two parents and the local user as both author and
//! committer. `Strategy::Rebase` replays each local-only commit on top of
//! the remote tip, preserving each commit's original author and updating
//! the committer to the local user — same shape as `git rebase`.
//!
//! True content conflicts (both sides edited the same blob in incompatible
//! ways) are committed with conflict markers in the task blob. That keeps the
//! two-parent merge history auditable while letting the user resolve with the
//! normal task/property editing commands.

use crate::errors::Result;
use crate::namespace::{self, NS_REF_PREFIX, Namespace};
use crate::object::{self, StableId, TASK_REF_PREFIX};
use crate::properties;
use crate::queue::{self, QUEUE_REF_PREFIX, Queue};
use crate::references;
use git2::{Commit, IndexEntry, Oid, Repository, Tree};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, ExitStatus};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Strategy {
    #[default]
    Merge,
    Rebase,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReconKind {
    /// No work needed (either side strict ancestor or refs identical).
    Unchanged,
    /// Local was strict ancestor of remote; ref now points at remote tip.
    FastForward,
    /// Remote ref existed without a local counterpart; copied verbatim.
    NewRemote,
    /// Wrote a merge commit with two parents.
    Merged,
    /// Replayed local-only commits onto the remote tip.
    Rebased,
    /// Wrote a merge commit containing conflict markers for overlapping edits.
    Conflict,
}

#[derive(Debug)]
pub struct Reconciliation {
    pub stable: StableId,
    pub kind: ReconKind,
}

#[derive(Debug)]
pub struct PullOutcome {
    pub tasks: Vec<Reconciliation>,
    pub namespaces: Vec<NamespaceReconciliation>,
    pub queues: Vec<QueueReconciliation>,
}

pub const FETCH_PREFIX: &str = "refs/tsk-fetched/";

pub fn fetched_prefix(remote: &str) -> String {
    format!("{FETCH_PREFIX}{remote}/")
}

/// Reconcile every `refs/tsk/tasks/*` against its fetched counterpart at
/// `refs/tsk-fetched/<remote>/tasks/*`. Returns one entry per task that
/// existed in either side.
#[cfg(test)]
fn reconcile_task_refs(
    repo: &Repository,
    remote: &str,
    strategy: Strategy,
) -> Result<Vec<Reconciliation>> {
    reconcile_task_refs_in_namespace(repo, remote, namespace::DEFAULT_NS, strategy)
}

fn insert_prefix_suffixes(
    repo: &Repository,
    prefix: &str,
    out: &mut BTreeSet<String>,
) -> Result<()> {
    for r in repo.references_glob(&format!("{prefix}*"))? {
        let r = r?;
        let Ok(name) = r.name() else { continue };
        if let Some(suffix) = name.strip_prefix(prefix) {
            out.insert(suffix.to_string());
        }
    }
    Ok(())
}

fn union_ref_names(repo: &Repository, first: &str, second: &str) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    insert_prefix_suffixes(repo, first, &mut names)?;
    insert_prefix_suffixes(repo, second, &mut names)?;
    Ok(names)
}

fn ref_target(repo: &Repository, name: &str) -> Option<Oid> {
    repo.find_reference(name).ok().and_then(|r| r.target())
}

enum RefSync {
    Unchanged,
    FastForward,
    NewRemote,
    Diverged { local: Oid, remote: Oid },
}

fn sync_ref_state(
    repo: &Repository,
    refname: &str,
    local: Option<Oid>,
    remote: Option<Oid>,
) -> Result<RefSync> {
    let Some(r) = remote else {
        return Ok(RefSync::Unchanged);
    };
    let Some(l) = local else {
        repo.reference(refname, r, true, "pull-import")?;
        return Ok(RefSync::NewRemote);
    };
    if l == r || repo.graph_descendant_of(l, r).unwrap_or(false) {
        return Ok(RefSync::Unchanged);
    }
    if repo.graph_descendant_of(r, l).unwrap_or(false) {
        repo.reference(refname, r, true, "fast-forward")?;
        return Ok(RefSync::FastForward);
    }
    Ok(RefSync::Diverged {
        local: l,
        remote: r,
    })
}

pub fn reconcile_task_refs_in_namespace(
    repo: &Repository,
    remote: &str,
    active_namespace: &str,
    strategy: Strategy,
) -> Result<Vec<Reconciliation>> {
    let fetched_tasks = format!("{}tasks/", fetched_prefix(remote));
    let stables = union_ref_names(repo, TASK_REF_PREFIX, &fetched_tasks)?;
    stables
        .into_iter()
        .map(|s| {
            let stable = StableId(s.clone());
            let local = ref_target(repo, &stable.refname());
            let remote_tip = ref_target(repo, &format!("{fetched_tasks}{s}"));
            let kind = reconcile_one(repo, &stable, local, remote_tip, active_namespace, strategy)?;
            Ok(Reconciliation { stable, kind })
        })
        .collect()
}

fn reconcile_one(
    repo: &Repository,
    stable: &StableId,
    local: Option<Oid>,
    remote: Option<Oid>,
    active_namespace: &str,
    strategy: Strategy,
) -> Result<ReconKind> {
    let (l, r) = match sync_ref_state(repo, &stable.refname(), local, remote)? {
        RefSync::Unchanged => return Ok(ReconKind::Unchanged),
        RefSync::FastForward => return Ok(ReconKind::FastForward),
        RefSync::NewRemote => return Ok(ReconKind::NewRemote),
        RefSync::Diverged { local, remote } => (local, remote),
    };
    match strategy {
        Strategy::Merge => merge_strategy(repo, stable, l, r, active_namespace),
        Strategy::Rebase => rebase_strategy(repo, stable, l, r),
    }
}

fn load_merge_trees<'r>(
    repo: &'r Repository,
    base_oid: Oid,
    local: &Commit<'r>,
    remote: &Commit<'r>,
) -> Result<(Tree<'r>, Tree<'r>, Tree<'r>)> {
    let base_tree = repo.find_commit(base_oid)?.tree()?;
    Ok((base_tree, local.tree()?, remote.tree()?))
}

fn write_task_merge_commit(
    repo: &Repository,
    stable: &StableId,
    commits: (&Commit<'_>, &Commit<'_>),
    tree_oid: Oid,
    message: &str,
    reflog: &str,
) -> Result<()> {
    let sig = crate::ref_store::signature(repo);
    let parents: Vec<&Commit> = vec![commits.0, commits.1];
    let merge_oid = repo.commit(
        None,
        &sig,
        &sig,
        message,
        &repo.find_tree(tree_oid)?,
        &parents,
    )?;
    repo.reference(&stable.refname(), merge_oid, true, reflog)?;
    Ok(())
}

fn format_conflict_message(short: &str, logs: &[String]) -> String {
    if logs.is_empty() {
        format!("merge-conflict tsk-{short}")
    } else {
        format!("merge-conflict tsk-{short}\n\n{}", logs.join("\n"))
    }
}

fn finish_conflict(
    repo: &Repository,
    stable: &StableId,
    trees: (&Tree<'_>, &Tree<'_>, &Tree<'_>),
    commits: (&Commit<'_>, &Commit<'_>),
    idx: &git2::Index,
    active_namespace: &str,
) -> Result<ReconKind> {
    let times = (commits.0.time().seconds(), commits.1.time().seconds());
    let resolution = resolve_conflict_tree(repo, trees, idx, times)?;
    let Some(tree_oid) = resolution.tree_oid else {
        return Ok(ReconKind::Conflict);
    };
    let message = format_conflict_message(stable.short(), &resolution.property_logs);
    write_task_merge_commit(repo, stable, commits, tree_oid, &message, "merge-conflict")?;
    refresh_merged_task_references(repo, stable, active_namespace)?;
    Ok(ReconKind::Conflict)
}

fn finish_clean_merge(
    repo: &Repository,
    stable: &StableId,
    commits: (&Commit<'_>, &Commit<'_>),
    idx: &mut git2::Index,
    active_namespace: &str,
) -> Result<ReconKind> {
    let tree_oid = idx.write_tree_to(repo)?;
    let message = format!("merge tsk-{}", stable.short());
    write_task_merge_commit(repo, stable, commits, tree_oid, &message, "merge")?;
    refresh_merged_task_references(repo, stable, active_namespace)?;
    Ok(ReconKind::Merged)
}

fn merge_strategy(
    repo: &Repository,
    stable: &StableId,
    local: Oid,
    remote: Oid,
    active_namespace: &str,
) -> Result<ReconKind> {
    let base_oid = repo.merge_base(local, remote)?;
    let local_commit = repo.find_commit(local)?;
    let remote_commit = repo.find_commit(remote)?;
    let (base_tree, our_tree, their_tree) =
        load_merge_trees(repo, base_oid, &local_commit, &remote_commit)?;
    let mut idx = repo.merge_trees(&base_tree, &our_tree, &their_tree, None)?;
    if idx.has_conflicts() {
        return finish_conflict(
            repo,
            stable,
            (&base_tree, &our_tree, &their_tree),
            (&local_commit, &remote_commit),
            &idx,
            active_namespace,
        );
    }
    finish_clean_merge(
        repo,
        stable,
        (&local_commit, &remote_commit),
        &mut idx,
        active_namespace,
    )
}

fn edit_conflict_content(initial: String) -> Result<Option<String>> {
    let editor = std::env::var_os("VISUAL")
        .or_else(|| std::env::var_os("EDITOR"))
        .ok_or_else(|| {
            crate::errors::Error::Parse(
                "task body conflict requires VISUAL or EDITOR to resolve".into(),
            )
        })?;
    let path = conflict_temp_path()?;
    std::fs::write(&path, initial)?;
    let status = run_editor_command(&editor, &path)?;
    if !status.success() {
        return Err(crate::errors::Error::Parse(
            "editor exited unsuccessfully while resolving task body conflict".into(),
        ));
    }
    let edited = std::fs::read_to_string(&path)?;
    let _ = std::fs::remove_file(&path);
    if edited.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(edited))
    }
}

fn run_editor_command(editor: &OsStr, path: &Path) -> Result<ExitStatus> {
    let command = editor.to_string_lossy();
    if command.trim().is_empty() {
        return Err(crate::errors::Error::Parse(
            "task body conflict requires VISUAL or EDITOR to resolve".into(),
        ));
    }

    #[cfg(windows)]
    {
        Ok(Command::new("cmd")
            .arg("/C")
            .arg(format!("{command} \"{}\"", path.display()))
            .status()?)
    }

    #[cfg(not(windows))]
    {
        Ok(Command::new("sh")
            .arg("-c")
            .arg(format!("{command} \"$1\""))
            .arg("tsk-editor")
            .arg(path)
            .status()?)
    }
}

fn conflict_temp_path() -> Result<std::path::PathBuf> {
    let mut path = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    path.push(format!("tsk-conflict-{}-{nanos}.tmp", std::process::id()));
    Ok(path)
}

fn refresh_merged_task_references(
    repo: &Repository,
    stable: &StableId,
    active_namespace: &str,
) -> Result<()> {
    let Some(mut task) = object::read(repo, stable)? else {
        return Ok(());
    };
    let bindings = references::binding_map(repo, |s| object::exists(repo, s))?;
    let Some((source_namespace, source_id)) =
        references::canonical_binding(&bindings, active_namespace, stable)
    else {
        properties::reindex_task(repo, stable, &task.properties)?;
        return Ok(());
    };
    let refresh = references::refresh_task(repo, &source_namespace, &mut task, source_id, stable)?;
    properties::update_task(repo, stable, &task, "refresh-references")?;
    references::sync_referenced_by(
        repo,
        stable,
        &refresh.source_ref,
        &refresh.old_refs,
        &refresh.new_refs,
    )?;
    Ok(())
}

struct ConflictResolution {
    tree_oid: Option<Oid>,
    property_logs: Vec<String>,
}

fn seed_merged_tree<'r>(repo: &'r Repository, idx: &git2::Index) -> Result<git2::TreeBuilder<'r>> {
    let mut tb = repo.treebuilder(None)?;
    for entry in idx.iter().filter(|entry| index_stage(entry) == 0) {
        tb.insert(
            path_str(&entry)?,
            entry.id,
            i32::try_from(entry.mode).unwrap_or(0o100644),
        )?;
    }
    Ok(tb)
}

fn resolve_content_conflict(
    repo: &Repository,
    base: Option<&[u8]>,
    ours: Option<&[u8]>,
    theirs: Option<&[u8]>,
) -> Result<Option<Oid>> {
    let ours = String::from_utf8_lossy(ours.unwrap_or_default());
    let base = String::from_utf8_lossy(base.unwrap_or_default());
    let theirs = String::from_utf8_lossy(theirs.unwrap_or_default());
    let initial = conflict_markers(&ours, Some(&base), &theirs);
    let Some(edited) = edit_conflict_content(initial)? else {
        return Ok(None);
    };
    if edited.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(repo.blob(edited.as_bytes())?))
}

fn resolve_property_conflict(
    repo: &Repository,
    path: &str,
    ours: Option<&[u8]>,
    theirs: Option<&[u8]>,
    (local_time, remote_time): (i64, i64),
) -> Result<(Option<Oid>, String)> {
    let (chosen, chosen_side) = if local_time > remote_time {
        (ours, "ours")
    } else {
        (theirs, "theirs")
    };
    let oid = chosen.map(|bytes| repo.blob(bytes)).transpose()?;
    let log = format!(
        "property conflict {path}: chose {chosen_side} by timestamp \
         (ours={local_time}, theirs={remote_time})"
    );
    Ok((oid, log))
}

fn conflict_path(conflict: &git2::IndexConflict) -> Result<String> {
    let entry = conflict
        .our
        .as_ref()
        .or(conflict.their.as_ref())
        .or(conflict.ancestor.as_ref())
        .ok_or_else(|| crate::errors::Error::Parse("empty merge conflict entry".into()))?;
    Ok(path_str(entry)?.to_string())
}

type ResolvedConflict = (String, Option<Oid>, Option<String>);

fn resolve_one_conflict(
    repo: &Repository,
    trees: (&Tree<'_>, &Tree<'_>, &Tree<'_>),
    conflict: &git2::IndexConflict,
    times: (i64, i64),
) -> Result<Option<ResolvedConflict>> {
    let (base_tree, our_tree, their_tree) = trees;
    let path = conflict_path(conflict)?;
    let ours = conflict_blob(repo, our_tree, conflict.our.as_ref(), &path)?;
    let base = conflict_blob(repo, base_tree, conflict.ancestor.as_ref(), &path)?;
    let theirs = conflict_blob(repo, their_tree, conflict.their.as_ref(), &path)?;
    if path == object::CONTENT_FILE {
        let Some(oid) =
            resolve_content_conflict(repo, base.as_deref(), ours.as_deref(), theirs.as_deref())?
        else {
            return Ok(None);
        };
        return Ok(Some((path, Some(oid), None)));
    }
    let (oid, log) =
        resolve_property_conflict(repo, &path, ours.as_deref(), theirs.as_deref(), times)?;
    Ok(Some((path, oid, Some(log))))
}

fn resolve_all_conflicts(
    repo: &Repository,
    trees: (&Tree<'_>, &Tree<'_>, &Tree<'_>),
    idx: &git2::Index,
    times: (i64, i64),
) -> Result<Option<Vec<ResolvedConflict>>> {
    let mut resolved = Vec::new();
    for conflict in idx.conflicts()? {
        let conflict = conflict?;
        let Some(item) = resolve_one_conflict(repo, trees, &conflict, times)? else {
            return Ok(None);
        };
        resolved.push(item);
    }
    Ok(Some(resolved))
}

fn write_resolved_tree(
    repo: &Repository,
    idx: &git2::Index,
    items: &[(String, Option<Oid>, Option<String>)],
) -> Result<Oid> {
    let mut tb = seed_merged_tree(repo, idx)?;
    for (path, oid, _) in items {
        if let Some(oid) = oid {
            tb.insert(path.as_str(), *oid, 0o100644)?;
        }
    }
    Ok(tb.write()?)
}

fn resolve_conflict_tree(
    repo: &Repository,
    trees: (&Tree<'_>, &Tree<'_>, &Tree<'_>),
    idx: &git2::Index,
    times: (i64, i64),
) -> Result<ConflictResolution> {
    let Some(items) = resolve_all_conflicts(repo, trees, idx, times)? else {
        return Ok(ConflictResolution {
            tree_oid: None,
            property_logs: Vec::new(),
        });
    };
    let tree_oid = write_resolved_tree(repo, idx, &items)?;
    let property_logs = items.into_iter().filter_map(|(_, _, log)| log).collect();
    Ok(ConflictResolution {
        tree_oid: Some(tree_oid),
        property_logs,
    })
}

fn path_str(entry: &IndexEntry) -> Result<&str> {
    std::str::from_utf8(&entry.path)
        .map_err(|err| crate::errors::Error::Parse(format!("invalid task tree path: {err}")))
}

fn index_stage(entry: &IndexEntry) -> u16 {
    (entry.flags >> 12) & 0x3
}

fn conflict_blob(
    repo: &Repository,
    tree: &Tree<'_>,
    entry: Option<&IndexEntry>,
    path: &str,
) -> Result<Option<Vec<u8>>> {
    if entry.is_none() {
        return Ok(None);
    }
    let Ok(entry) = tree.get_path(std::path::Path::new(path)) else {
        return Ok(None);
    };
    let blob = entry.to_object(repo)?.peel_to_blob()?;
    Ok(Some(blob.content().to_vec()))
}

fn conflict_markers(ours: &str, base: Option<&str>, theirs: &str) -> String {
    let mut out = String::new();
    out.push_str("<<<<<<< ours\n");
    out.push_str(ours);
    ensure_trailing_newline(&mut out);
    if let Some(base) = base {
        out.push_str("||||||| base\n");
        out.push_str(base);
        ensure_trailing_newline(&mut out);
    }
    out.push_str("=======\n");
    out.push_str(theirs);
    ensure_trailing_newline(&mut out);
    out.push_str(">>>>>>> theirs\n");
    out
}

fn ensure_trailing_newline(s: &mut String) {
    if !s.ends_with('\n') {
        s.push('\n');
    }
}

fn collect_rebase_commits(repo: &Repository, local: Oid, base_oid: Oid) -> Result<Vec<Oid>> {
    // Walk local from tip back to (but not including) base, then reverse so
    // we replay oldest-first.
    let start = repo.find_commit(local)?;
    let mut to_replay: Vec<Oid> = std::iter::successors(Some(start), |c| c.parent(0).ok())
        .take_while(|c| c.id() != base_oid)
        .map(|c| c.id())
        .collect();
    to_replay.reverse();
    Ok(to_replay)
}

fn merge_replay_tree(
    repo: &Repository,
    cur_commit: &Commit<'_>,
    c: &Commit<'_>,
) -> Result<Option<Oid>> {
    let parent_tree = c.parent(0)?.tree()?;
    let cur_tree = cur_commit.tree()?;
    let c_tree = c.tree()?;
    let mut idx = repo.merge_trees(&parent_tree, &cur_tree, &c_tree, None)?;
    if idx.has_conflicts() {
        return Ok(None);
    }
    Ok(Some(idx.write_tree_to(repo)?))
}

fn replay_commit(
    repo: &Repository,
    committer: &git2::Signature<'_>,
    current: Oid,
    c_oid: Oid,
) -> Result<Option<Oid>> {
    let c = repo.find_commit(c_oid)?;
    let cur_commit = repo.find_commit(current)?;
    let Some(tree_oid) = merge_replay_tree(repo, &cur_commit, &c)? else {
        return Ok(None);
    };
    let new_oid = repo.commit(
        None,
        &c.author(),
        committer,
        c.message().unwrap_or(""),
        &repo.find_tree(tree_oid)?,
        &[&cur_commit],
    )?;
    Ok(Some(new_oid))
}

fn rebase_strategy(
    repo: &Repository,
    stable: &StableId,
    local: Oid,
    remote: Oid,
) -> Result<ReconKind> {
    let base_oid = repo.merge_base(local, remote)?;
    let to_replay = collect_rebase_commits(repo, local, base_oid)?;
    let committer = crate::ref_store::signature(repo);
    let mut current = remote;
    for c_oid in to_replay {
        let Some(next) = replay_commit(repo, &committer, current, c_oid)? else {
            return Ok(ReconKind::Conflict);
        };
        current = next;
    }
    repo.reference(&stable.refname(), current, true, "rebase")?;
    Ok(ReconKind::Rebased)
}

/// One namespace's reconciliation outcome at pull time.
#[derive(Debug)]
pub struct NamespaceReconciliation {
    pub namespace: String,
    /// `(old_human_id, new_human_id)` per binding that had to be moved
    /// because the remote claimed the same id for a different stable.
    pub renumbers: Vec<(u32, u32)>,
}

/// Three-way merge each namespace ref against its fetched counterpart.
///
/// On conflict (same human id mapped to different stable ids on each
/// side), the **remote** binding keeps the id and the **local** binding
/// is renumbered to a fresh id past `max(local.next, remote.next)`.
/// Local-only bindings are preserved at their original id; remote-only
/// bindings are added verbatim. The merged tree is written as a commit
/// with two parents so future pulls can fast-forward.
pub fn reconcile_namespace_refs(
    repo: &Repository,
    remote: &str,
) -> Result<Vec<NamespaceReconciliation>> {
    let fetched_ns = format!("{}namespaces/", fetched_prefix(remote));
    let names = union_ref_names(repo, NS_REF_PREFIX, &fetched_ns)?;
    let mut out = Vec::new();
    for name in names {
        let local = ref_target(repo, &namespace::refname(&name));
        let remote_oid = ref_target(repo, &format!("{fetched_ns}{name}"));
        if let Some(rec) = reconcile_namespace_one(repo, &name, local, remote_oid)? {
            out.push(rec);
        }
    }
    Ok(out)
}

struct NsMergeAcc {
    ns: Namespace,
    renumbers: Vec<(u32, u32)>,
}

fn merge_ns_entry(acc: &mut NsMergeAcc, lh: u32, lstable: &StableId, remote_ns: &Namespace) {
    match remote_ns.mapping.get(&lh) {
        Some(rstable) if rstable == lstable => {}
        Some(_) => {
            // Conflict: same id, different stable. Renumber local.
            let new_h = acc.ns.next.0;
            acc.ns.next = namespace::HumanId(new_h + 1);
            acc.ns.mapping.insert(new_h, lstable.clone());
            acc.renumbers.push((lh, new_h));
        }
        None => {
            // Local-only binding; preserve at its current id.
            acc.ns.mapping.insert(lh, lstable.clone());
        }
    }
}

fn merge_namespace_maps(
    local_ns: &Namespace,
    remote_ns: &Namespace,
) -> (Namespace, Vec<(u32, u32)>) {
    let mut acc = NsMergeAcc {
        ns: Namespace {
            next: local_ns.next.max(remote_ns.next),
            mapping: remote_ns.mapping.clone(),
        },
        renumbers: Vec::new(),
    };
    for (&lh, lstable) in &local_ns.mapping {
        merge_ns_entry(&mut acc, lh, lstable, remote_ns);
    }
    // Bump next past any human id we just placed.
    if let Some(&max_h) = acc.ns.mapping.keys().max() {
        acc.ns.next = acc.ns.next.max(namespace::HumanId(max_h + 1));
    }
    (acc.ns, acc.renumbers)
}

fn commit_merged_namespace(
    repo: &Repository,
    name: &str,
    (l, r): (Oid, Oid),
    merged: &Namespace,
    renumbers: &[(u32, u32)],
) -> Result<()> {
    let tree_oid = namespace::build_tree(repo, merged)?;
    let local_commit = repo.find_commit(l)?;
    let remote_commit = repo.find_commit(r)?;
    let sig = crate::ref_store::signature(repo);
    let msg = if renumbers.is_empty() {
        format!("merge-namespace {name}")
    } else {
        format!("rebase-bind {name}")
    };
    let parents: Vec<&Commit> = vec![&local_commit, &remote_commit];
    let new_oid = repo.commit(None, &sig, &sig, &msg, &repo.find_tree(tree_oid)?, &parents)?;
    repo.reference(&namespace::refname(name), new_oid, true, &msg)?;
    Ok(())
}

fn reconcile_namespace_one(
    repo: &Repository,
    name: &str,
    local: Option<Oid>,
    remote: Option<Oid>,
) -> Result<Option<NamespaceReconciliation>> {
    let RefSync::Diverged {
        local: l,
        remote: r,
    } = sync_ref_state(repo, &namespace::refname(name), local, remote)?
    else {
        return Ok(None);
    };
    // Diverged: 3-way merge with remote-wins on conflicts.
    let local_ns = namespace::read_at_commit(repo, l)?;
    let remote_ns = namespace::read_at_commit(repo, r)?;
    let (merged, renumbers) = merge_namespace_maps(&local_ns, &remote_ns);
    commit_merged_namespace(repo, name, (l, r), &merged, &renumbers)?;
    if !renumbers.is_empty() {
        adjust_renumbered_internal_links(repo, &local_ns, &renumbers)?;
    }
    Ok(Some(NamespaceReconciliation {
        namespace: name.to_string(),
        renumbers,
    }))
}

fn rewrite_task_internal_links(
    repo: &Repository,
    stable: &StableId,
    renumbers: &[(u32, u32)],
) -> Result<()> {
    let Some(mut task) = object::read(repo, stable)? else {
        return Ok(());
    };
    let updated = renumbers
        .iter()
        .fold(task.content.clone(), |acc, (old, new)| {
            acc.replace(&format!("[[tsk-{old}]]"), &format!("[[tsk-{new}]]"))
        });
    if updated != task.content {
        task.content = updated;
        properties::update_task(repo, stable, &task, "rewrite-renumbered-links")?;
    }
    Ok(())
}

fn rewrite_all_ref_properties(repo: &Repository, renumbers: &[(u32, u32)]) -> Result<()> {
    for stable in object::list_all(repo)? {
        let Some(mut task) = object::read(repo, &stable)? else {
            continue;
        };
        if references::rewrite_renumbered_properties(&mut task.properties, renumbers) {
            properties::update_task(
                repo,
                &stable,
                &task,
                "rewrite-renumbered-reference-properties",
            )?;
        }
    }
    Ok(())
}

fn adjust_renumbered_internal_links(
    repo: &Repository,
    local_ns: &Namespace,
    renumbers: &[(u32, u32)],
) -> Result<()> {
    let unique: HashSet<&StableId> = local_ns.mapping.values().collect();
    for stable in unique {
        rewrite_task_internal_links(repo, stable, renumbers)?;
    }
    rewrite_all_ref_properties(repo, renumbers)
}

/// One queue's reconciliation outcome at pull time. Currently we only
/// surface that a non-trivial merge happened; counts/diffs could be
/// added later if useful.
#[derive(Debug)]
pub struct QueueReconciliation {
    pub name: String,
    pub kind: QueueReconKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueueReconKind {
    Merged,
    Deleted,
}

/// 3-way merge each queue ref against its fetched counterpart.
///
/// `index`: per-stable-id 3-way set merge — entries present in *base*
/// stay only if both sides keep them; entries added on either side are
/// included; entries removed on either side are dropped. Order is
/// remote-first, then local additions appended.
///
/// `inbox`: per-key 3-way map merge. Removals on either side win;
/// adds on either side are included; if both sides set the same new key
/// to different stables (shouldn't happen — keys carry a per-source
/// sequence), remote wins.
///
/// `can_pull`: 3-way bool. Local change wins if it differs from base;
/// otherwise take remote.
fn reconcile_or_delete_queue(
    repo: &Repository,
    name: &str,
    fetched: &str,
    remotely_deleted: &BTreeSet<String>,
) -> Result<Option<QueueReconciliation>> {
    let local = ref_target(repo, &queue::refname(name));
    let remote_oid = ref_target(repo, &format!("{fetched}{name}"));
    if remote_oid.is_none()
        && local.is_some()
        && remotely_deleted.contains(name)
        && queue::delete(repo, name)?
    {
        return Ok(Some(QueueReconciliation {
            name: name.to_string(),
            kind: QueueReconKind::Deleted,
        }));
    }
    reconcile_queue_one(repo, name, local, remote_oid)
}

pub fn reconcile_queue_refs_with_deletions(
    repo: &Repository,
    remote: &str,
    remotely_deleted: &BTreeSet<String>,
) -> Result<Vec<QueueReconciliation>> {
    let fetched = format!("{}queues/", fetched_prefix(remote));
    let names = union_ref_names(repo, QUEUE_REF_PREFIX, &fetched)?;
    let mut out = Vec::new();
    for name in names {
        if let Some(rec) = reconcile_or_delete_queue(repo, &name, &fetched, remotely_deleted)? {
            out.push(rec);
        }
    }
    Ok(out)
}

fn commit_merged_queue(
    repo: &Repository,
    name: &str,
    (l, r): (Oid, Oid),
    merged: &Queue,
) -> Result<()> {
    let tree_oid = queue::build_tree(repo, merged)?;
    let sig = crate::ref_store::signature(repo);
    let local_commit = repo.find_commit(l)?;
    let remote_commit = repo.find_commit(r)?;
    let parents: Vec<&Commit> = vec![&local_commit, &remote_commit];
    let new_oid = repo.commit(
        None,
        &sig,
        &sig,
        &format!("merge-queue {name}"),
        &repo.find_tree(tree_oid)?,
        &parents,
    )?;
    repo.reference(&queue::refname(name), new_oid, true, "merge")?;
    Ok(())
}

fn reconcile_queue_one(
    repo: &Repository,
    name: &str,
    local: Option<Oid>,
    remote: Option<Oid>,
) -> Result<Option<QueueReconciliation>> {
    let RefSync::Diverged {
        local: l,
        remote: r,
    } = sync_ref_state(repo, &queue::refname(name), local, remote)?
    else {
        return Ok(None);
    };
    // No common ancestor when each clone independently rooted
    // its queue ref; treat the base as empty in that case.
    let base_q = match repo.merge_base(l, r).ok() {
        Some(oid) => queue::read_at_commit(repo, name, oid)?,
        None => Queue::new(name),
    };
    let local_q = queue::read_at_commit(repo, name, l)?;
    let remote_q = queue::read_at_commit(repo, name, r)?;
    let merged = three_way_queue_merge(&base_q, &local_q, &remote_q);
    commit_merged_queue(repo, name, (l, r), &merged)?;
    Ok(Some(QueueReconciliation {
        name: name.to_string(),
        kind: QueueReconKind::Merged,
    }))
}

fn keep_queue_id(
    s: &StableId,
    base_set: &HashSet<&StableId>,
    local_set: &HashSet<&StableId>,
    remote_set: &HashSet<&StableId>,
) -> bool {
    if base_set.contains(s) {
        local_set.contains(s) && remote_set.contains(s)
    } else {
        local_set.contains(s) || remote_set.contains(s)
    }
}

fn merge_queue_index(base: &[StableId], local: &[StableId], remote: &[StableId]) -> Vec<StableId> {
    let base_set: HashSet<&StableId> = base.iter().collect();
    let local_set: HashSet<&StableId> = local.iter().collect();
    let remote_set: HashSet<&StableId> = remote.iter().collect();
    let mut seen: HashSet<StableId> = HashSet::new();
    remote
        .iter()
        .chain(local.iter())
        .filter(|s| {
            keep_queue_id(s, &base_set, &local_set, &remote_set) && seen.insert((*s).clone())
        })
        .cloned()
        .collect()
}

fn merge_inbox_entry(
    key: &str,
    base: &BTreeMap<String, StableId>,
    local: &BTreeMap<String, StableId>,
    remote: &BTreeMap<String, StableId>,
) -> Option<(String, StableId)> {
    let lv = local.get(key);
    let rv = remote.get(key);
    if !base.contains_key(key) {
        return rv.or(lv).map(|v| (key.to_string(), v.clone()));
    }
    let (Some(_), Some(rv)) = (lv, rv) else {
        return None;
    };
    Some((key.to_string(), rv.clone()))
}

fn merge_queue_inbox(
    base: &BTreeMap<String, StableId>,
    local: &BTreeMap<String, StableId>,
    remote: &BTreeMap<String, StableId>,
) -> BTreeMap<String, StableId> {
    base.keys()
        .chain(local.keys())
        .chain(remote.keys())
        .collect::<BTreeSet<&String>>()
        .into_iter()
        .filter_map(|k| merge_inbox_entry(k, base, local, remote))
        .collect()
}

fn merge_inbox_order(
    base: &[String],
    local: &[String],
    remote: &[String],
    inbox: &BTreeMap<String, StableId>,
) -> Vec<String> {
    let mut seen = HashSet::new();
    remote
        .iter()
        .chain(local.iter())
        .chain(base.iter())
        .chain(inbox.keys())
        .filter(|key| inbox.contains_key(*key) && seen.insert((*key).clone()))
        .cloned()
        .collect()
}

fn three_way_queue_merge(base: &Queue, local: &Queue, remote: &Queue) -> Queue {
    let index = merge_queue_index(&base.index, &local.index, &remote.index);
    let inbox = merge_queue_inbox(&base.inbox, &local.inbox, &remote.inbox);
    let inbox_order = merge_inbox_order(
        &base.inbox_order,
        &local.inbox_order,
        &remote.inbox_order,
        &inbox,
    );
    let can_pull = if local.can_pull == base.can_pull {
        remote.can_pull
    } else {
        local.can_pull
    };
    Queue {
        index,
        can_pull,
        inbox_order,
        inbox,
    }
}

/// After task refs are reconciled, copy every other fetched ref
/// (`refs/tsk-fetched/<remote>/{namespaces,queues,properties}/*`) onto its
/// `refs/tsk/*` counterpart with force-update. Better merging for these is
/// tracked separately (queue merge, namespace renumber, etc.).
pub fn fast_forward_non_task_refs(repo: &Repository, remote: &str) -> Result<()> {
    let prefix = fetched_prefix(remote);
    let names: Vec<String> = repo
        .references_glob(&format!("{prefix}*"))?
        .filter_map(|r| r.ok().and_then(|r| r.name().ok().map(String::from)))
        .collect();
    for name in names {
        let Some(rest) = name.strip_prefix(prefix.as_str()) else {
            continue;
        };
        if rest.starts_with("tasks/")
            || rest.starts_with("namespaces/")
            || rest.starts_with("queues/")
        {
            continue;
        }
        let Some(target) = repo.find_reference(&name).ok().and_then(|r| r.target()) else {
            continue;
        };
        let local_name = format!("refs/tsk/{rest}");
        repo.reference(&local_name, target, true, "pull")?;
    }
    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::object::{self, Task};
    use git2::{Signature, Time};
    use std::path::Path;

    fn init_repo(p: &Path) -> Repository {
        let r = Repository::init(p).unwrap();
        let mut cfg = r.config().unwrap();
        cfg.set_str("user.name", "Tester").unwrap();
        cfg.set_str("user.email", "t@e").unwrap();
        r
    }

    fn task_with_props(content: &str, props: &[(&str, &str)]) -> Task {
        let mut task = Task::new(content);
        for (k, v) in props {
            task.properties
                .insert((*k).to_string(), vec![(*v).to_string()]);
        }
        task
    }

    /// Set up a divergent pair of refs in one repo: local at refs/tsk/tasks/<s>
    /// and a "fetched-from-origin" tip at refs/tsk-fetched/origin/tasks/<s>.
    /// `local_props` and `remote_props` get applied to the same root content.
    fn make_diverged(
        repo: &Repository,
        content: &str,
        local_props: &[(&str, &str)],
        remote_props: &[(&str, &str)],
    ) -> StableId {
        let stable = object::create(repo, &Task::new(content), "create").unwrap();
        let root_oid = repo
            .find_reference(&stable.refname())
            .unwrap()
            .target()
            .unwrap();
        // Local edit.
        let t_local = task_with_props(content, local_props);
        object::update(repo, &stable, &t_local, "edit-local").unwrap();
        // Build remote commit branching off the root.
        let t_remote = task_with_props(content, remote_props);
        let content_oid = repo.blob(t_remote.content.as_bytes()).unwrap();
        let mut tb = repo.treebuilder(None).unwrap();
        tb.insert("content", content_oid, 0o100644).unwrap();
        let title_oid = repo.blob(t_remote.title().as_bytes()).unwrap();
        tb.insert("title", title_oid, 0o100644).unwrap();
        for (k, vs) in &t_remote.properties {
            let body: String = vs.iter().map(|v| format!("{v}\n")).collect();
            let oid = repo.blob(body.as_bytes()).unwrap();
            tb.insert(k.as_str(), oid, 0o100644).unwrap();
        }
        let tree_oid = tb.write().unwrap();
        let sig = Signature::now("Remote", "r@x").unwrap();
        let parent = repo.find_commit(root_oid).unwrap();
        let remote_oid = repo
            .commit(
                None,
                &sig,
                &sig,
                "edit-remote",
                &repo.find_tree(tree_oid).unwrap(),
                &[&parent],
            )
            .unwrap();
        repo.reference(
            &format!("refs/tsk-fetched/origin/tasks/{}", stable.0),
            remote_oid,
            true,
            "test-setup",
        )
        .unwrap();
        stable
    }

    fn commit_task_at(
        repo: &Repository,
        parent: Oid,
        task: &Task,
        message: &str,
        author: &str,
        seconds: i64,
    ) -> Oid {
        let content_oid = repo.blob(task.content.as_bytes()).unwrap();
        let mut tb = repo.treebuilder(None).unwrap();
        tb.insert("content", content_oid, 0o100644).unwrap();
        for (k, vs) in &task.properties {
            let body = crate::propvalue::encode(vs);
            let oid = repo.blob(&body).unwrap();
            tb.insert(k.as_str(), oid, 0o100644).unwrap();
        }
        let tree_oid = tb.write().unwrap();
        let sig = Signature::new(author, "test@example.com", &Time::new(seconds, 0)).unwrap();
        let parent = repo.find_commit(parent).unwrap();
        repo.commit(
            None,
            &sig,
            &sig,
            message,
            &repo.find_tree(tree_oid).unwrap(),
            &[&parent],
        )
        .unwrap()
    }

    #[test]
    fn merge_clean_when_edits_dont_overlap() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let stable = make_diverged(
            &repo,
            "shared",
            &[("priority", "high")],
            &[("status", "urgent")],
        );
        let recs = reconcile_task_refs(&repo, "origin", Strategy::Merge).unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].kind, ReconKind::Merged);
        // Merge commit has two parents.
        let head = repo
            .find_reference(&stable.refname())
            .unwrap()
            .target()
            .unwrap();
        let merge = repo.find_commit(head).unwrap();
        assert_eq!(merge.parent_count(), 2);
        // Both property changes survived.
        let task = object::read(&repo, &stable).unwrap().unwrap();
        assert_eq!(task.properties.get("priority").unwrap(), &vec!["high"]);
        assert_eq!(task.properties.get("status").unwrap(), &vec!["urgent"]);
    }

    #[test]
    fn rebase_replays_local_on_remote_preserving_authors() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let stable = make_diverged(
            &repo,
            "shared",
            &[("priority", "high")],
            &[("status", "urgent")],
        );
        let recs = reconcile_task_refs(&repo, "origin", Strategy::Rebase).unwrap();
        assert_eq!(recs[0].kind, ReconKind::Rebased);
        // Rebased tip should be a single-parent commit whose parent chain
        // traces back through the remote's edit.
        let head = repo
            .find_reference(&stable.refname())
            .unwrap()
            .target()
            .unwrap();
        let tip = repo.find_commit(head).unwrap();
        assert_eq!(tip.parent_count(), 1);
        // Author of the rebased tip preserved (Tester from the local edit).
        assert_eq!(tip.author().name().unwrap(), "Tester");
        // Parent is the remote commit, authored by "Remote".
        let parent = tip.parent(0).unwrap();
        assert_eq!(parent.author().name().unwrap(), "Remote");
        let task = object::read(&repo, &stable).unwrap().unwrap();
        assert_eq!(task.properties.get("priority").unwrap(), &vec!["high"]);
        assert_eq!(task.properties.get("status").unwrap(), &vec!["urgent"]);
    }

    #[test]
    fn property_conflict_chooses_newer_timestamp_and_reindexes() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let stable = object::create(&repo, &Task::new("shared"), "create").unwrap();
        let root_oid = repo
            .find_reference(&stable.refname())
            .unwrap()
            .target()
            .unwrap();

        let local_task = task_with_props("shared", &[("priority", "local")]);
        let local_oid = commit_task_at(&repo, root_oid, &local_task, "edit-local", "Local", 100);
        repo.reference(&stable.refname(), local_oid, true, "test-local")
            .unwrap();

        let remote_task = task_with_props("shared", &[("priority", "remote")]);
        let remote_oid =
            commit_task_at(&repo, root_oid, &remote_task, "edit-remote", "Remote", 200);
        repo.reference(
            &format!("refs/tsk-fetched/origin/tasks/{}", stable.0),
            remote_oid,
            true,
            "test-remote",
        )
        .unwrap();

        let recs = reconcile_task_refs(&repo, "origin", Strategy::Merge).unwrap();
        assert_eq!(recs[0].kind, ReconKind::Conflict);

        let task = object::read(&repo, &stable).unwrap().unwrap();
        let values = task.properties.get("priority").unwrap();
        assert_eq!(values, &vec!["remote"]);

        let indexed = properties::read(&repo, "priority").unwrap();
        assert_eq!(indexed.get(&stable), Some(values));

        let head = repo
            .find_reference(&stable.refname())
            .unwrap()
            .target()
            .unwrap();
        let merge = repo.find_commit(head).unwrap();
        let message = merge.message().unwrap();
        assert!(message.contains("property conflict priority: chose theirs by timestamp"));
        assert!(message.contains("ours=100, theirs=200"));
    }

    #[test]
    fn fast_forward_when_local_is_ancestor() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let stable = object::create(&repo, &Task::new("v0"), "create").unwrap();
        let root_oid = repo
            .find_reference(&stable.refname())
            .unwrap()
            .target()
            .unwrap();
        // Build a remote with one extra commit on top of the root.
        let content_oid = repo.blob(b"v0").unwrap();
        let mut tb = repo.treebuilder(None).unwrap();
        tb.insert("content", content_oid, 0o100644).unwrap();
        tb.insert("title", repo.blob(b"v0").unwrap(), 0o100644)
            .unwrap();
        tb.insert("status", repo.blob(b"open\n").unwrap(), 0o100644)
            .unwrap();
        let tree_oid = tb.write().unwrap();
        let sig = Signature::now("Remote", "r@x").unwrap();
        let parent = repo.find_commit(root_oid).unwrap();
        let remote_oid = repo
            .commit(
                None,
                &sig,
                &sig,
                "edit-remote",
                &repo.find_tree(tree_oid).unwrap(),
                &[&parent],
            )
            .unwrap();
        repo.reference(
            &format!("refs/tsk-fetched/origin/tasks/{}", stable.0),
            remote_oid,
            true,
            "test",
        )
        .unwrap();
        let recs = reconcile_task_refs(&repo, "origin", Strategy::Merge).unwrap();
        assert_eq!(recs[0].kind, ReconKind::FastForward);
        let head = repo
            .find_reference(&stable.refname())
            .unwrap()
            .target()
            .unwrap();
        assert_eq!(head, remote_oid);
    }

    #[test]
    fn new_remote_task_is_imported() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        // No local task; stash one only at the fetched ref.
        let stable = object::create(&repo, &Task::new("foreign"), "create").unwrap();
        let oid = repo
            .find_reference(&stable.refname())
            .unwrap()
            .target()
            .unwrap();
        // Move the local ref away so only fetched exists.
        repo.find_reference(&stable.refname())
            .unwrap()
            .delete()
            .unwrap();
        repo.reference(
            &format!("refs/tsk-fetched/origin/tasks/{}", stable.0),
            oid,
            true,
            "test",
        )
        .unwrap();
        let recs = reconcile_task_refs(&repo, "origin", Strategy::Merge).unwrap();
        assert_eq!(recs[0].kind, ReconKind::NewRemote);
        assert!(repo.find_reference(&stable.refname()).is_ok());
    }
}
