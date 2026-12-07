# Nested properties during dependency expansion

**Adopted rule (`tsk-164`):** Reload the four managed relationship properties after the last child succeeds. If the parent ref is missing, honor the deletion and fail the parent write.
User properties retain their existing semantics.
Both prototypes start at `6d54de4`; neither includes the cycle guard.

## Finite ancestor edit

`unsaved_ancestor_revisit` edits `tsk-1` to request `tsk-2`. The stored child requests `tsk-1`, whose stored text is still plain.

| Observation | Baseline | Both prototypes |
|---|---|---|
| First edit, push hooks | ancestor pre/post, then child pre/post | Same |
| Identical retry, push hooks | child pre/post only | Same |
| Edit report each time | `Created blocking task [[tsk-2]]` followed by a tab and `child` | Same |
| Ancestor `blocks` and `referenced-by` after the edit | Both absent | Both `[[tsk-2]]`, also in their indices |
| Child `blocks` and `referenced-by` | Both `[[tsk-1]]` | Same |
| Each of two retries | Two commits on the ancestor and two on the `referenced-by` index; unchanged final trees | Zero `refs/tsk/*` tips changed |

Both tasks retained their reciprocal `depends-on` and `references` values. The queue remained `tsk-2`, `tsk-1`.
The bounded stored-plan rejection, retries, and recovery also matched the baseline, including hook order.

## Two publication rules

- **`experiment/nested-property-writes` (`ca3f38d`):** Read stored properties before and after child execution. Retain nested changes except where the outer proposal differs from the entry value.
  This preserved nested additions, replacements, and deletions. An explicit set to the *existing* value exposed the ambiguity: the post-hook announced `original` but read `nested` from the task and index.
- **`experiment/nested-incoming-links` (`1613e0c`):** Read the stored parent once after successful expansion. Copy `blocks` and `referenced-by`, including removals.
  Start `depends-on` from the stored set and add the completed children. Use stored `references` as the old target set before recalculating it from final content.
  Otherwise a transient nested edit can leave a backlink on a target the final parent no longer references. Outer content and user-property semantics stay as before.

The relationship-only prototype passed `nested_noop_set_intent`: the post-hook announcement, task value, and property index agreed.
It does not preserve arbitrary nested edits to user-defined properties. A general solution needs operation intent, not just two property maps.
All 39 earlier nested-hook comparisons also matched the baseline for the relationship-only prototype.

## Failure boundary

A post-push hook that wrote a parent property and then failed left that property and the queued child intact in all three builds.
With a successful hook that **deleted the parent ref**, behavior differed. The baseline recreated the parent in a new root commit.
Both prototypes returned `content missing` after the child push. The parent ref stayed absent, and the queue still contained its ID.
An unchanged retry failed again without moving any tips.

`recover_deleted_parent` checks the adopted rule. The hook commits a property change before it deletes the parent ref.
The edit reports `content missing` and leaves the hook's deletion and the completed child writes intact.
An unchanged retry runs no child hooks and moves no `refs/tsk/*` tips.

If the deletion was unintended and the last parent commit is available, restore its ref explicitly:

```sh
git update-ref "refs/tsk/tasks/$stable_id" "$saved_tip" ""
```

Use the parent task's stable ID for the ref name and its **last commit before deletion** for `saved_tip`.
The empty old value requires the ref to be absent. Retry the edit after restoration.
The test verifies that the retry reuses the child, retains the hook's property, and adds to the restored history.
This contract covers synchronous child writes, not concurrent deletion between the final read and write.
