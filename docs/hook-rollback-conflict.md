# Concurrent pre-hook rollback (tsk-118 prototype)

**Decision for this case:** a rejected pre-hook must not rewind a successful independent `tsk` edit.
Report the hook failure and the rollback conflict, exit 2, and leave all current refs intact.
This includes successful hook-child writes: the independent edit can have one of those commits as its parent.

## Ref evidence

The fixture uses a temporary Git repository. A attempts `prop set stage ready` on a source with one link.
A's pre-hook sets `child=retained` on that source, then signals a barrier.
B uses another `tsk` process with `--no-hooks` and a different queue selector to replace the link.
B exits before A's hook rejects the operation with exit 7.

| Checkpoint | `4fddcd6` | Prototype |
|---|---|---|
| Hook child succeeds | Source and `child` index advance. | Same. |
| B succeeds | Source, both link targets, `references`, and `referenced-by` advance. | Same. |
| A fails | Rewinds three task refs and both relationship indices. Deletes the `child` index. | Moves zero refs. Reports rejection and conflict. |
| Retry A | Source and `stage` index advance from the reverted state. B's edit stays lost. | Only source and `stage` index advance. The new source commit has B's exact tip as its parent. |
| Repeat A | Moves zero refs. | Moves zero refs. |

Both binaries run `pre, child, rejected` on failure and `pre, post` on each retry.
The prototype retains B's body, `references` on the source, `referenced-by` on the new target, and the child's property.
The relationship index entries match their task property blobs. The old target has no backlink index entry.
The test compares every shared and private repair ref, including ref creation and deletion.

Run both layouts with the release binary:

```sh
python3 tools/check_hook_conflict.py ./target/release/tsk
python3 tools/check_hook_conflict.py ./target/release/tsk --linked
```

Each run prints exact ref tips as JSON. The second command runs B in a linked worktree of the synthetic repository.

## Scope

Writer commands hold a shared OS file lock in the common Git directory.
A separate admission lock protects the family identifier and spans the ownership check and snapshot restore.
Synchronous hook children inherit the identifier. One independent overlapping writer revokes rollback for both families until all writers exit.
In isolation, a rejected pre-hook still restores its snapshot. Read-only commands do not revoke rollback.

This policy detects overlapping **commands**, not writes to particular refs. Even a no-op writer can prevent rollback.
Successful concurrent saves are not atomic across refs. An external Git writer, an older binary, or a push into this repository can bypass admission.
Parallel or detached children of the same hook do not get independent ownership.
The guard does not undo filesystem side effects or make hook scripts idempotent.
These limits remain open for `tsk-118`; the experiment does not adopt `tsk-151`.
