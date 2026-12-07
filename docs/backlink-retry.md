# Retry after a failed backlink removal

**Decision (`tsk-166`): use a per-source pending record for new save failures.** It identifies the old target without relying on the index that failed.
Baseline: `6446702`. Index prototype: `4f08b2d`. Pending-record prototype: `4ae2baa`. Neither prototype is on the audit branch.

An edit first commits the source task and reindexes its `references`. It then updates each target's `referenced-by` and reindexes the target.
If a target write fails, the source no longer names the removed target. Baseline can return success on retry without finishing the removal.

## Index prototype: fault replay

`tsk-3` removed its link to `tsk-1` and kept its link to `tsk-2`. Another source (`tsk-4`) still linked to both targets.
Each row lists **all ref tips that moved within that attempt**. Comparisons between builds used ref names and tree contents, not commit timestamps.

| Attempt | Baseline | Prototype |
|---|---|---|
| Target task ref locked | Exit 2. Source task and `references` index advance. Target and `referenced-by` index still contain `[[tsk-3]]`. | Same exit, diagnostic, trees, and tip changes. |
| Retry with lock still present | Exit 0, no tips move; backlink remains stale. | Exit 2, no tips move. |
| Unlock and retry | Exit 0, no tips move. | Exit 0. Only the target task and `referenced-by` index advance. Both retain `[[tsk-4]]` and drop `[[tsk-3]]`. |
| Repeat after repair | Exit 0, still stale. | Exit 0, no tips move. |

With the **index write** blocked instead, both builds committed the source and target and advanced the `references` index before failing.
Only the backlink index remained stale. After unlock, the prototype updated that index alone, or deleted its ref when the last entry disappeared.
Baseline left it stale. The source content, its commit tip, the retained target, and unrelated tasks did not change on either retry.

Run the checked-in regressions in the prototype worktree:

```sh
cargo test --locked --test multi_user retry_
```

## Index discovery and limits

On a save that writes no source commit, the prototype looks up the exact source reference in the `referenced-by` index.
It excludes the source and any current forward target by **stable ID**, so a different binding for a live target does not cause removal.
For each remaining candidate it reads the target tree. It removes only the obsolete backlink and uses the resulting values for the index.
If only the index is stale, no target commit is needed.

- The check has no journal and requires no format migration. It runs on ordinary no-op saves as well as retries.
- A missing index entry hides a stale backlink. A retry through a different source binding cannot discover the old spelling. `tsk clean` remains the full-rebuild path.
- Missing target refs are not recreated. This does not serialize concurrent task or index writes.
- Discovery reads the entire backlink index once per no-op save. Each repaired entry also needs an index update.
  In one synthetic index with 2,048 unrelated entries, median no-op CLI time was 101 ms on baseline and 105 ms on the prototype (20 warm runs per binary).

## Pending-record comparison

Branch `experiment/tsk-151-pending-repair` stores a versioned Git blob at `refs/tsk-local/backlink-removals/<source-stable-id>`.
Each row pairs a stable target ID with the original source spelling, such as `[[tsk-3]]`.
Before the source write, prepare all new removals and retain unfinished entries. After ordinary synchronization succeeds, replay earlier entries against current forward targets.
Clear the record only on success. A target already correct needs at most an index repair. A target that is live again must keep its backlink.

| Injected fault | Baseline | Index discovery | Pending record |
|---|---|---|---|
| Target task ref locked, index intact | Retry returns success while stale | Repairs target and index after unlock | Same shared ref changes; retires private record |
| Backlink index locked after target commit | Retry leaves stale index | Repairs index only | Repairs index only |
| Target locked, its index row missing before the edit or removed after failure | Retry leaves stale target | Retry leaves stale target | Still fails while locked; repairs target after unlock |
| Private record deliberately deleted, index row intact | No recovery | Repairs from the index | No recovery from the lost record |

Three builds ran ten cases each, with four save attempts per case. The harness checked source and target contents, indices, CLI results, and ref tips.
When another source's backlink survived, record replay rebuilt its missing index row. When no backlinks remained and the index was absent, only the target task tip moved.
The private record survived each injected lock and disappeared after repair. Second successful retries moved no shared or private refs.

The tests also cover a failed **source** write: if the next save retains the link, replay leaves the target and index unchanged.
Failed pre-hooks must roll back private repair refs along with `refs/tsk/*`. Otherwise a child retry can clear the record before rollback reinstates the stale task.
Pending removals accumulate across failed edits. Rebinding a target name does not redirect a recorded removal to a different task.

## Ordinary no-op saves

Median wall time in milliseconds, including process startup:

| Unrelated index rows | Identical body edit: baseline / index / pending | Same-value property set: baseline / index / pending |
|---:|---:|---:|
| 0 | 3.1 / 3.3 / 3.1 | 4.2 / 4.1 / 4.0 |
| 256 | 15.5 / 17.6 / 15.6 | 16.6 / 18.8 / 16.3 |
| 2,048 | 153.5 / 170.9 / 156.3 | 147.6 / 165.1 / 150.7 |

Each fixture used one real source, distinct synthetic index blobs, and no repair candidates. Hooks were disabled.
The driver randomized build order, discarded seven warmups, and measured 41 runs per cell. All Git ref names and tips matched before and after each run.
For body edits at 2,048 rows, p10–p90 was 150–160 ms on baseline, 168–176 ms on index, and 153–160 ms on pending.
This measures local no-op cost, not successful removal throughput or crash durability.

```sh
python3 tools/bench_backlink_retry.py /path/to/baseline/tsk /path/to/index/tsk /path/to/pending/tsk
```

## Operational limits

- This is lazy recovery in the same repository. The ordinary `refs/tsk/*` push and fetch refspecs exclude the private refs. They cannot repair a failure recorded only in another clone.
- The record covers removals observed by this save path. Losing it is **not** evidence of a clean repository. Use `tsk clean` to rebuild pre-existing or unrecorded drift.
- An absent pending target or a conflicting source binding blocks replay in `4ae2baa`. The cleanup prototype below handles both cases.
- Ref updates check the expected record tip under a Git ref lock. This is not a transaction across the source, target, and index, or a guarantee about concurrent task writers.
- Successful removals pay for preparing and clearing a private ref. Ordinary no-ops check one exact private ref instead of scanning the backlink index **again**. Existing reindexing costs still apply.

## Retire reconciled records on `clean`

`experiment/tsk-151-clean-retirement` (`4fddcd6`) extends `4ae2baa`. Ordinary replay still fails on a deleted target or a rebound source ID.
`clean` uses current task contents and namespace bindings to rebuild backlinks. It does not apply the old removal instruction to the new owner.

At entry, `clean` snapshots valid pending record names and blob IDs. It reserves each observed source against saves that need its repair record.
After garbage collection, task writes, and property reindexing succeed, it locks and checks every observed tip before scheduling removal.
New record names survive. A changed tip or a lock failure prevents batch retirement. An unreadable task or symbolic namespace cannot justify dropping a record.

Paired CLI tests injected two faults in each fixture. The table lists **all** ref movements on the unlocked retry in those fixtures.

| Fixture | Lock during first `clean` | Refs moved on successful retry |
|---|---|---|
| Recorded target was deleted | `referenced-by` index | Namespace, status index, backlink index, pending record. The first attempt had already pruned the queue. |
| Recorded source ID now belongs to another source that links to the target | `referenced-by` index | Related task, backlink index, pending record. The new owner's backlink survived. |
| Either fixture | Pending record ref | Only the pending record. The shared rebuild had already finished. |

The candidate returned exit 2 and kept the original record tip at each injected failure. All shared ref tips matched `4ae2baa` at each checkpoint.
After successful retirement, a second `clean` and an unchanged source edit each moved **zero refs**. On `4ae2baa`, that edit still exited 2.
Run `cargo test --locked --lib pending_clean` and `cargo test --locked --lib backlink_repair::tests` in the prototype worktree.

The source reservation matters because a save can reuse an identical record blob. Comparing blob IDs alone cannot detect that save.
The reservation covers participating saves for captured sources, not unrelated writers to the same target, namespace edits, or direct Git writes.
Shared writes can survive a failed `clean`. The tests cover lock and comparison failures, not process loss during a multi-ref commit.
