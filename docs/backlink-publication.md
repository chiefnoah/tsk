# Concurrent backlink publication

Two distinct sources can add or remove links to the same target in one repository.
The target task owns its `referenced-by` values. The reverse index has one entry for that task.

The save observes both ref tips and prepares one tree-entry edit per ref.
It locks the reverse index first, then the target, and checks the observed tips under those locks.
On a lock conflict or changed tip, neither ref advances. The CLI exits with code 2.
The source and its forward index can already contain the new text and links.

A retry reads the current target and changes only the source's backlink.
It retains the pending removal record until all target updates and index updates succeed.
Ordinary reindexing of `references` and `referenced-by` also checks ref tips and uses values from the stored task.
A backlink update does not rewrite other properties or repair unrelated target indices. Use `clean` for a full rebuild.

## Comparison with `4fd3a6f`

In the shared-target test, A removes its link. A pauses after reading T, and B saves its own link to T.
On the baseline, A then advances the target and the reverse index from stale values and retires its pending record.
On the candidate, rejection moves **zero refs** after B commits. The original pending record survives.

A's retry moves exactly three refs: the target, the reverse index, and the pending record.
The target commit descends directly from B's target tip. The index and target both retain B's link.
Another retry moves zero refs. Separate tests change only the index, only the target, or both during pending replay.

Run `cargo test --locked --lib backlinks::tests` and `cargo test --locked --test multi_user retry_`.
The unit tests interleave independent workspace saves at the publication boundary. Production builds contain no test barrier.

## Limits

The Git transaction does not provide atomic visibility across refs. A reader can observe one update before the other.
Tests construct both partial states and verify that retry repairs only the missing side before retiring the record.
They do not simulate power loss. Concurrent namespace rebindings, `clean`, and arbitrary edits to the same source are separate contracts.
