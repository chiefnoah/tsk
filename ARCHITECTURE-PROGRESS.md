# Architecture progress

Start: `b8b10b1`. Branch: `refactor/architecture-audit`. The architecture map is in [ARCHITECTURE.md](ARCHITECTURE.md).

The optimization queue lives in Git refs. Run `tsk --queue claude list -a` to see all open tasks.
Each implementation commit names its task. The `closed-on` property identifies the verified commit.

| Batch | Result | Evidence |
| --- | --- | --- |
| tsk-107 | Removed four unused dependencies. Kept the versions and checksums of all remaining packages. | Lockfile: 191 → 178 packages. Default tests: 193 passed before and after. Without MCP: 188 passed after. |
| tsk-108 | Moved namespace IDs below workspace orchestration. Removed the reverse dependencies from task markup and references. | The compiler checks the parser without the workspace module. |
| tsk-109 | CLI and HTTP share history timestamps. The browser uses the namespace property query. | Tests cover missing indices, namespace isolation, and time boundaries. |
| tsk-110 | Create, edit, and queue hooks use the same task-content bytes. | Tests compare the stable ID and hook stdin for empty, whitespace-only, and dependency bodies. |
| tsk-111 | Property add, set, and unset use one hook sequence. | Tests cover pre-hook child edits, old and proposed values, no-ops, rollback, and post-hook failure. |
| tsk-112 | Five storage writers share the linear commit operation. | History tests check parents, no-op writes, reflog messages, and non-commit refs. |
| tsk-113 | Terminal and browser markup share bracket-target classification. | Tests distinguish namespaced and foreign links, malformed input, HTML escaping, and renderer-specific delimiters. |
| tsk-114 | Cleanup reads each queue once. It validates all queues before deleting empty refs. | Review caught an early deletion on corrupt input. The new failure-order test failed before the correction and passed afterward. |
| tsk-115 | Dispatch supplies invocation-local options. No queue or hook globals remain. | Same-process invocations select independent queues. A failed-input test caught premature bootstrap in both create commands. |
| tsk-116 | Removed unused private operations for append, export, pull, and hard deletion. Kept CLI append and batch export. | Caller audit and 193 passing tests. Cargo rejects new dead private code. |
| tsk-122 | Scoped transfers share property-ref discovery. The CLI deletes remote queues by name. | Tests check exact ref selection and errors for unreadable indices. |
| tsk-123 | The mbox importer no longer creates the obsolete title cache. | Import and export tests compare tree IDs and legacy blobs. Cross-version checks passed in both directions. |
| tsk-124 | The parser and ID guard compiles without a second test harness. Removed unreachable parser states and the production dead-code exemption. | A workspace import fails to compile in the guard. Parser tests run once. |
| tsk-125 | Hook tests execute real scripts through CLI subprocesses. In-process tests check invocation policy without executing scripts. | Before isolation: 7 failures in 24 parallel library runs. After: 0 in 24, then 48 mixed runs passed. |
| tsk-127 | `src/workspace/repair.rs` owns cleanup traversal. The workspace supplies the repository and active namespace once. | Independent tests cover partial writes, idempotence, and failure order. |
| tsk-128 | Lifecycle writes and user mutation guards share the same `status` and `closed-on` definitions. | Tests check literal CLI keys independently of the internal list. |
| tsk-129 | Storage writers share signatures, linear commits, and sorted ref enumeration in `src/ref_store.rs`. | Enumeration tests check prefix scope, order, invalid names, and Git read errors. |
| tsk-131 | The commit page reads metadata and first-parent changes through one workspace query. HTML rendering receives no Git objects. | All 34 GET and HEAD responses matched `a494503` byte for byte, including root, merge, binary, empty, host-only, and missing commits. |
| tsk-132 | Namespace pages use read-only workspace queries. All browser lists share page bounds. | All 94 GET and HEAD responses matched `193d30d` byte for byte. Cases include empty namespaces, missing tasks, page limits, and history. |
| tsk-133 | Queue pages read task previews, bindings, pull policy, and the ordered inbox through one workspace query. | All 134 GET and HEAD responses matched `76ea2a6` byte for byte, including empty queues, page limits, missing tasks, and ordered inboxes. |
| tsk-134 | Property details and key listings use one workspace traversal of bound task trees. Detail pages filter matches before pagination. | All 60 GET and HEAD responses matched `82b8e60` byte for byte, including missing tasks, duplicate bindings, stale indices, and corrupt off-page tasks. |
| tsk-135 / tsk-126 | Stable-task detail, history, and link resolution use a read-only workspace handle. No production browser renderer opens Git or reads refs. | All 210 GET and HEAD responses matched `f95b2b9` byte for byte, including missing, symbolic, and corrupt tasks and a 110-commit first-parent history. |
| tsk-136 | Stored references and terminal output use the same source scanner. Ordinary extraction does not build terminal text. | Against `fd0d8cd`, 27 inputs in each of two write color modes matched for CLI output, exit status, task property blobs, and backlinks. |
| tsk-138 | Namespace names, queue names, and link prefixes use one name predicate. Namespace and queue errors retain their original labels. | All 380 command comparisons matched `5df4ae6`. All 202 rejected commands preserved refs and selectors. |
| tsk-139 | The queue module owns inbox key parsing. Rejection reports the source to the CLI for its message and scoped push. | 48 listing and rejection cases matched `fde8bf4` for output, exit status, and stored trees. Five explicit-remote cases matched for ordered push refspecs. |
| tsk-140 | `workspace/inbox.rs` owns the inbox workflows and their ref selection behind the existing `Workspace` API. | All 21 sync cases matched `974ea2d` for Git arguments, exit status, stdout, and local ref trees. A locked queue preserved the new namespace binding in both versions. |
| tsk-141 | `workspace/sync.rs` owns remote selection, Git transport, and pull sequencing. | Against `6f86774`, 31 scoped cases and 10 full transport scenarios matched for Git arguments, failure behavior, and resulting refs. Cases included partial push, merge, rebase, and queue deletion. |
| tsk-142 | `workspace/lifecycle.rs` owns explicit drop and reopen. Both operations retain the existing `Workspace` API. | Against `4b3e437`, 35 CLI steps and 20 hook cases matched for task state and queue order. Two ref-lock failures also matched for partial writes. |
| tsk-143 | `workspace/queue_order.rs` owns the five reorder operations. Swap and both rotations share one hook sequence. | All 36 hook cases and 382 CLI cases (814 steps) matched `ae19743`. None of the 256 successful no-ops added a commit. |
| tsk-144 | `workspace/creation.rs` owns task birth, binding reuse, and queue admission. Creation and edits share dependency expansion. | Against `a0e6b1a`, 58 steps matched for stable IDs, output, task trees, and history. All 21 hook cases matched, including partial writes during dependency creation. |
| tsk-145 | `workspace/dependencies.rs` owns placeholder recognition, child creation, and dependency links for both creation and edits. | Against `e66d221`, 171 operations across 63 scenarios matched for IDs, links, queue order, output, and history. All 24 nested hook comparisons also matched. |
| tsk-146 | `workspace/property_mutation.rs` owns add, set, unset, and their shared hook sequence. Task saves still own persistence and indexing. | All 117 CLI cases and 48 hook cases matched `96d3c0e`. Locked-index failures and retries also matched for all three operations. |
| tsk-147 | `workspace/hook_admin.rs` owns hook administration. Create and edit share the script-write and local-approval sequence. | All 32 CLI cases matched `f952921` for output, history, scripts, and approval files. Two-clone transfers preserved blob-specific trust and execution behavior. |
| tsk-148 | `workspace/offline_transfer.rs` owns workspace mbox export and import. Recipient binding starts after all task histories import. | Against `18e368d`, 12 exports matched byte for byte and 48 cross-import paths matched for histories, bindings, and re-exports. All 52 partial-failure and selector cases matched. |
| tsk-149 | `workspace/task_queries.rs` owns stack, namespace, and open-task listings. | Against `8b92862`, 483 ordinary comparisons and 477 missing-data, corruption, and selector comparisons matched for output and exit status. No refs changed. |
| tsk-150 | `workspace/task_edit.rs` owns the save workflow. Creation uses the same write path for updates to existing task refs. | Against `c6be92b`, 267 checkpoints matched for task histories, property indices, and backlinks. Ten fault-and-retry cases matched for partial writes. |
| tsk-152 | Generated a graph of 44 source modules and 183 local edges. Corrected the CLI and page-query dependencies in the responsibility map. | CI checks graph drift and compiles seven storage modules without dispatch. In disposable copies, the library compiled with forbidden imports; the boundary check rejected them. |
| tsk-153 | The command handlers, MCP adapter, and dispatcher import one Clap schema. Interactive task selection belongs to the handlers. | Against `da7987f`, 1,192 help, completion, and parse comparisons matched. All 38 MCP tool definitions and 20 protocol responses matched. |
| tsk-155 | `properties` owns the stored status values. Repair no longer depends on the workspace module. | Against `4e04cc7`, 18 clean runs matched for output and repaired histories. Five injected failures and retries matched for output and exact ref IDs. |
| tsk-156 | `workspace` defines `InboxItem` directly. The inbox implementation no longer participates in the workspace import cycle. | Against `535b1e7`, 24 inbox CLI checks and 36 stored-order listing comparisons matched. The graph guard failed before the move and passed afterward. |
| tsk-157 | `workspace` defines `CreatedDependency` beside `SaveTaskOutcome`. The source import graph has 46 modules, 184 edges, and no cycles. | Against `dbf5ffa`, 40 dependency report operations and 24 nested-hook scenarios matched, including persisted state after 12 failures and retries. |
| tsk-158 | A child link write uses the prepared edit writer. It no longer calls the general save workflow. | A two-child push entered expansion once instead of three times. Against `ef7ddcb`, 40 report checks and 39 hook scenarios matched, including 24 failures and retries. |
| tsk-159 | `placeholders` parses the parent once. The executor consumes its plan after birth. | Two blank and two valid placeholders needed one scan and four pair visits, down from two scans and seven visits. Against `54e253a`, 40 report checks and 39 hook scenarios matched. |
| tsk-160 | Characterized active ancestor revisits without changing the executor. A stored plan can repeat; a pending edit can instead overwrite nested properties. | Both fixtures passed on `35e0939`. The bounded stored-plan replay matched for all ref names and trees at five checkpoints, including failure, retry, and recovery. |
| tsk-162 | Evaluated first-repeat rejection on branch `experiment/tsk-161-stored-plans` (`76df233`). Kept it out of the executor. | Both ancestor fixtures matched for ref trees and history growth. A finite hook-driven revisit succeeded on `e33c3b1` and failed on the prototype before its second hook. |
| tsk-163 | Evaluated [nested property writes](docs/nested-properties.md) separately from cycle detection. Prefer reloading managed relationships to merging all keys by value. | On the finite revisit, both prototypes preserved the two incoming links and hook order. Each retry moved zero tips instead of two. Only the relationship-only prototype respected an explicit same-value set. |
| tsk-164 | Adopted the four-key relationship reload. Honor a missing parent ref after child execution. | The recovery test failed on `fa9968b` (edit exited 0). After adoption the edit exited 2, an unchanged retry moved no tips, and explicit restoration preserved the hook's commit and child ID. |
| tsk-165 | Prototyped [backlink removal recovery](docs/backlink-retry.md) on `experiment/tsk-151-backlink-retry` (`4f08b2d`). | Against `6446702`, three write faults preserved first-failure state. After unlock, only the stale target and index, or the index alone, changed. Second retries moved no tips. |
| tsk-166 | Selected the [per-source pending record](docs/backlink-retry.md) (`4ae2baa`) over index discovery. | Three builds, 30 fault cases, 120 save attempts. Only the record repaired stale targets with missing index rows. Rejected pre-hooks restored the record together with task data. |
| tsk-167 | Prototype `4fddcd6` lets `clean` retire reconciled records for deleted targets and rebound source IDs. | The tests failed on `4ae2baa`. Four paired fault replays retained the record on error, matched all shared ref tips, and moved no tips on the second clean or subsequent save. |
| tsk-168 | `tsk lsp` highlights internal links and completes task IDs from namespace bindings. Task editor buffers use `.tsk`. | Stdio tests cover unsaved changes, UTF-16 ranges, and repository selection. Neovim opened the completion menu on `[[` and inserted `[[tsk-1]]` with Tab. |

## Scope of review

| Area | Existing contract or deviation | Disposition |
| --- | --- | --- |
| CLI, MCP, HTTP | MCP derives its schema from Clap. HTTP duplicates some reads and presentation rules. | Reuse matching queries and parsers. Keep terminal styling and HTML escaping separate. |
| Task identity and links | Exact birth bytes determine identity. Parsed links feed calculated references. | Keep byte-level and cross-renderer behavior tests. |
| Storage and cleanup | Task trees own properties. Index refs support searches. Queue membership repairs only legacy status. | Consolidate identical writes and scans. Preserve tree formats. |
| Configuration and hooks | The workspace owns invocation options. Hook scripts use the local trust file. | Preserve hook trust, error order, and rollback behavior. |
| Build and tests | The published crate supports two feature sets. | CI runs the locked test suite for both. |
| Errors and observability | Explicit sync reports errors. Automatic sync is best effort. CLI, HTTP, and MCP expose different error formats. | Preserve adapter contracts. Track the automatic sync decision in tsk-121. |
| Authorization | Git transport supplies remote access control. The HTTP browser has no authentication. | Track remote access scope in tsk-119. |
| Concurrent writes | One operation can update several refs. Hook children can update the same refs. | Track the required guarantees in tsk-118. |
| Sync | Inbox refresh can replace local queue edits. Full pull can replace locally refreshed property indices. | Investigate with two-clone fixtures in tsk-117 and tsk-120. |

## Decision records

**ADR 1: Keep one command implementation.** MCP runs the CLI rather than calling storage or duplicating command dispatch.
The subprocess preserves the CLI argument, output, exit, and editor contracts. Keep the read-only HTTP adapter separate.

**ADR 2: Preserve compatibility at the data boundary.** Read legacy property values, title caches, and inbox formats from existing repositories.
Write the current format. Keep the mbox reader and Git transport: they serve distinct transfer contracts.
Remove private wrappers and dependencies only after caller checks and tests.

**ADR 3: Preserve operation-specific failure semantics.** A failed pre-hook attempts rollback. A failed post-hook preserves the write.
Share sequencing only where operations have the same contract. Do not introduce a global transaction or retry policy without the tsk-118 decision.

**ADR 4: Share rules, not whole renderers.** Both adapters classify bracket contents and format elapsed time the same way.
They differ on nested delimiters, styling, and escaping. A shared renderer would erase those differences or push them into callers.

**ADR 5: Share linear commits, not all Git writes.** Ordinary edits skip unchanged trees and append to the previous commit.
Task birth starts a new history. Merge and import supply their own parents and authors. Keep those paths distinct.

**ADR 6: Keep Git diff policy in the read query.** `Workspace::read_commit` selects the base tree and emits typed file changes.
The renderer owns escaping, line markers, and HTML. The query visits files individually instead of retaining a second copy of the whole diff.

**ADR 7: Page namespace bindings before reading their tasks.** Missing tasks count toward the total. An unreadable task outside the requested page does not prevent a response.
The CLI's all-task query stays separate: it reads every binding in ascending order and uses different missing-title semantics.

**ADR 8: Page the queue index, not its inbox.** Keep unbound and missing tasks in the index. Read task data only for visible rows and the entire inbox.
Check all namespace trees even on an empty page, but retain only the bindings needed for display. The CLI and browser share the queue's inbox order.

**ADR 9: Filter property details before pagination.** Read every bound task in the active namespace. A missing task contributes no row. A corrupt task still returns an error.
Use key presence in the task tree. The global property index can be stale and cannot represent multiple namespace bindings for one task.

**ADR 10: Resolve browser links on demand.** One read-only task reader owns the repository handle for a request.
The renderer decides which text is a link. Only unqualified task links consult the active namespace selector.

**ADR 11: Separate recognized targets from input acceptance.** `markup` owns delimiter order and bracket recognition; the CLI supplies output bookmarks and formatting.
Stored references use source bookmarks. Only potentially render-dependent offsets trigger the legacy check. A failed check discards all references, as before.

**ADR 12: Persist the resolved child before its queue hooks.** Child creation must expand pending placeholders on reused tasks.
The subsequent `blocks` update changes a property, not text. Use the same edit writer without another expansion pass.

**ADR 13: Parse before child execution.** A plan borrows the literal parent text and holds one normalized title per placeholder.
Fresh creation uses the same plan to decide when to write the birth commit and which children to execute.

## Compatibility checks

At `a494503`, `cargo test --locked` passed 233 tests. Without default features, 227 passed.
Formatting, strict Clippy in both configurations, and the locked release build passed.
After tsk-131, 237 tests passed with default features and 231 without them. Both configurations passed strict Clippy.
After tsk-132, 239 tests passed with default features and 233 without them. Both configurations passed strict Clippy.
After tsk-133, 244 tests passed with default features and 238 without them. Both configurations passed strict Clippy.
After tsk-134, 248 tests passed with default features and 242 without them. Both configurations passed strict Clippy.
After tsk-135, 252 tests passed with default features and 246 without them. Both configurations passed strict Clippy.
After tsk-136, 258 tests passed with default features and 252 without them. Both configurations passed strict Clippy.
Across 80,000 generated comparisons, terminal output, link order, stored targets, and parse outcomes matched `fd0d8cd`.
After tsk-138, 259 tests passed with default features and 253 without them. Both configurations passed strict Clippy.
After tsk-139, 260 tests passed with default features and 254 without them. Both configurations passed strict Clippy.
After tsk-140, 261 tests passed with default features and 255 without them. Both configurations passed strict Clippy.
After tsk-141, 262 tests passed with default features and 256 without them. Both configurations passed strict Clippy.
After tsk-142, 263 tests passed with default features and 257 without them. Both configurations passed strict Clippy.
After tsk-143, 264 tests passed with default features and 258 without them. Both configurations passed strict Clippy.
After tsk-144, 265 tests passed with default features and 259 without them. Both configurations passed strict Clippy.
After tsk-145, 266 tests passed with default features and 260 without them. Both configurations passed strict Clippy.
After tsk-146, 267 tests passed with default features and 261 without them. Both configurations passed strict Clippy.
After tsk-147, 268 tests passed with default features and 262 without them. Both configurations passed strict Clippy.
After tsk-148, 269 tests passed with default features and 263 without them. Both configurations passed strict Clippy.
After tsk-149, 270 tests passed with default features and 264 without them. Both configurations passed strict Clippy.
After tsk-150, 271 tests passed with default features and 265 without them. Both configurations passed strict Clippy.
After tsk-152, 272 tests passed with default features and 266 without them. Both configurations passed strict Clippy and the storage boundary check.
After tsk-153, 273 tests passed with default features and 267 without them. Both configurations passed strict Clippy and the CLI import-direction test.
After tsk-155, 274 tests passed with default features and 268 without them. The graph guard failed before the move and passed afterward. Both release binaries were byte-identical.
After tsk-156, 275 tests passed with default features and 269 without them. Both configurations passed strict Clippy.
After tsk-157, 276 tests passed with default features and 270 without them. Both configurations passed strict Clippy. The cycle test failed before the move and passed afterward.
After tsk-158, 277 tests passed with default features and 271 without them. Both configurations passed strict Clippy. The import graph remains acyclic.
After tsk-159, 278 tests passed with default features and 272 without them. Both configurations passed strict Clippy. The old and new parsers agreed on 111,111 generated inputs.
After tsk-160, 280 tests passed with default features and 274 without them. Both configurations passed strict Clippy.
After tsk-162, 281 tests passed with default features and 275 without them. Both configurations passed strict Clippy. The release binary matched `e33c3b1` byte for byte.
After tsk-163, 282 tests passed with default features and 276 without them. Both configurations passed strict Clippy. The audit release binary matched `6d54de4` byte for byte.
After tsk-164, 284 tests passed with default features and 278 without them. Both configurations passed strict Clippy and the storage boundary check.
The tsk-165 prototype passed 286 tests with default features and 280 without them. Both configurations passed strict Clippy. The audit release binary matched `6446702` byte for byte.
The tsk-166 pending-record prototype passed 289 tests with default features and 283 without them. Both configurations passed strict Clippy.
The tsk-167 cleanup prototype passed 296 tests with default features and 290 without them. Both configurations passed strict Clippy.

Compared with binaries built from `b8b10b1`:

- All 73 CLI help pages matched byte for byte.
- All 38 MCP tool schemas matched. A successful `show` call and a missing-task error returned the same responses.
- Sixteen HTTP GET and HEAD responses matched in status, headers, redirects, and body bytes.
- Old and new binaries exchanged mbox histories with multiline properties. Stable IDs, visible task data, and canonical tree entries matched.
- The baseline importer adds a redundant `title` blob. The current importer omits it, as ordinary task creation does.
- On one 64-task fixture, nine warm debug runs per command took at most 8.8 ms for `list`, `open`, `show`, and `namespace props`. This is a local measurement.

## Pending contracts

- **tsk-117:** In a two-clone fixture, `inbox` replaced an unpushed queue entry. The task remained readable by ID. Decide whether refresh merges, rejects divergence, or displays a snapshot.
- **tsk-118 / tsk-121:** Define concurrent rollback and transfer guarantees separately from the exit status of best-effort sync. Automatic retries cannot safely replay an arbitrary hook.
  In a two-writer test, `4fddcd6` rewound six refs after the independent edit succeeded.
  Prototype `4fd3a6f` reported a rollback conflict (exit 2) and moved zero refs on rejection.
  Retry advanced only the source from the independent writer's exact tip and the `stage` index. Repeat moved zero refs.
  The same result held across linked worktrees. See `docs/hook-rollback-conflict.md` on `experiment/tsk-118-hook-conflict`.
  This policy covers independent participating CLI writers. It does not establish atomic saves, queue transfers, or protection against direct Git writes.
- **tsk-119:** Decide which host commits remote browser users can read. The workspace query boundary preserves the existing access rules.
- **tsk-120:** A two-clone pull lost a `prop find` result while the task retained its property. `clean` restored the result.
  Candidate `79bc38d` did not pass independent review. It kept empty index refs that ordinary writes delete. Decide how remote index deletion propagates before adopting a repair.
- **tsk-130:** A closed output pipe can produce a panic. Specify silent success or a pipe-related exit status before changing the CLI output path.
- **tsk-137:** For `before [[tsk-1]](https://example.org) after`, `fd0d8cd` stores no reference with color disabled and `[[tsk-1]]` with color forced. Choose one persistence rule before removing the compatibility check.
- **tsk-151:** The integration candidate combines pending removal recovery, cleanup, and writer coordination with the audit branch's editor support.
  `b33cb09` checks both ref tips in the existing repository before publishing a backlink and its index entry.
  Against `4fd3a6f`, a stale removal now conflicts instead of overwriting another source's addition.
  Rejection moved zero refs after the other save. Retry updated the target and index and retired the removal record. Repeat moved zero refs.
  **Accepted visibility contract:** keep separate task and index refs. Readers can see one update before the other during publication.
  If a removal stops between ref updates, its pending record must survive until retry repairs the pair. Tests covered either partial state.
  On `b33cb09`, `clean` overwrote a successful edit made after its task scan. `85a1852` excludes cooperating writers until pending retirement finishes.
  Both overlap orders now report a clean conflict before the refused command changes refs, including across linked worktrees.
  A failed retirement kept the record. Retry removed only that record; another clean moved zero refs.
  The combined build serves LSP hover under the maintenance lock and refuses a competing edit before it changes any refs.
  Namespace rebinding and concurrent edits to the same source outside `clean` remain open.
- **tsk-154:** Define typed inputs and results for MCP tools and a migration path for clients that pass CLI arguments.
- **tsk-161:** A repeated stored snapshot does not prove a loop. Decide whether a limit can reject finite hook-driven progress. `tsk-164` resolved nested relationship preservation independently.
