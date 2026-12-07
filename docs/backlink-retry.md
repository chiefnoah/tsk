# Retry after a failed backlink removal

Prototype: `experiment/tsk-151-backlink-retry` (`4f08b2d`). Baseline: `6446702`.
The prototype changes the retry, not the order of the original writes.

An edit first commits the source task and reindexes its `references`. It then updates each target's `referenced-by` and reindexes the target.
If a target write fails, the source no longer names the removed target. Baseline can return success on retry without finishing the removal.

## Fault replay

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

## Discovery and limits

On a save that writes no source commit, the prototype looks up the exact source reference in the `referenced-by` index.
It excludes the source and any current forward target by **stable ID**, so a different binding for a live target does not cause removal.
For each remaining candidate it reads the target tree. It removes only the obsolete backlink and uses the resulting values for the index.
If only the index is stale, no target commit is needed.

- The check has no journal and requires no format migration. It runs on ordinary no-op saves as well as retries.
- A missing index entry hides a stale backlink. A retry through a different source binding cannot discover the old spelling. `tsk clean` remains the full-rebuild path.
- Missing target refs are not recreated. This does not serialize concurrent task or index writes.
- Discovery reads the entire backlink index once per no-op save. Each repaired entry also needs an index update.
  In one synthetic index with 2,048 unrelated entries, median no-op CLI time was 101 ms on baseline and 105 ms on the prototype (20 warm runs per binary).

The prototype recovers the tested partial writes. Before adoption, decide whether index-bounded discovery is sufficient on every no-op save, or whether retries need a durable repair record.
