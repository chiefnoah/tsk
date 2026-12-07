# Architecture

`tsk` stores task state in Git objects and `refs/tsk/*` inside an enclosing repository.
It does not store task files in the worktree.
Local selectors and hook approvals remain outside the shared refs.
The command reference lives in `src/cli.rs` and `tsk --help`.
`readme`, `AGENTS.md`, and `SKILL.md` serve users and agents.

## Public surfaces

| Surface | Contract and implementation |
| --- | --- |
| `tsk`, `git tsk` | Both binaries call `tsk_cli::run()`. `src/cli.rs` defines the Clap schema; `src/cli/dispatch.rs` dispatches the parsed command. |
| CLI operations | Tasks, lifecycle, queue order, namespaces, properties, assignments, inboxes, history, hooks, repair, Git sync, and offline transfer. `src/commands.rs` owns command behavior and output. |
| Invocation context | `-C` / `TSK_ROOT` selects a repository location. Global `-q` overrides the active queue. `--headers` adds table headers. |
| Generated guidance | `completion` uses the Clap command model. `skill` emits the compiled-in `SKILL.md`. |
| HTTP | `tsk serv` and `tsk-serv` use `src/serv.rs`. The default address is `127.0.0.1:7935`. |
| LSP | `tsk lsp` serves semantic tokens, completions, hover previews, and definitions over stdio. It checks open buffers for broken links through workspace queries and returns read-only snapshots for definitions. |
| MCP | Default Cargo feature `mcp` adds `tsk mcp`. `src/cli/mcp.rs` serves tools over stdio. |
| Rust library | `src/lib.rs` exports `run()`, `run_serv()`, and `errors`. Storage modules and `Workspace` are private modules, not an external domain API. |
| Deployment | `flake.nix` exports the package, development environment, and modules. `module.nix` configures `services.tsk-serv`. `nix/home-manager/tsk.nix` installs `programs.tsk` and optional agent guidance. |

HTTP accepts only GET and HEAD.
Routes expose queues, namespaces, properties, tasks by stable ID, their histories, and commit details.
The server uses a synchronous TCP loop, not a general HTTP framework.
It provides no authentication or TLS.
Its read-only contract concerns task operations.
`Workspace::from_path` can still create local selector files on first use.

MCP generates one tool per top-level CLI command, except `mcp`, `serv`, and `lsp`.
Each tool accepts `args: string[]` and optional `stdin: string`.
It runs the current executable as a subprocess with the selected repository and queue.
It returns captured stdout and stderr, with an error result for unsuccessful commands.
It disables editors and interactive selectors.
Its task-ID normalization can insert `-T` for a bare `tsk-N`.
MCP is a writable CLI adapter, not a separate storage API or security sandbox.
`--no-default-features` removes MCP and its optional dependencies.

LSP completion keeps text for the four most recent repository and namespace pairs in memory.
Each request checks the namespace ref for changed bindings and the bound task refs for changed text.
The cache reads each changed task at the observed commit. It writes nothing to the repository.

## Boundaries and responsibilities

The [source dependency graph](docs/imports.txt) lists local imports and explicit module paths across `src/`.
The map below also shows module ownership, runtime calls, and shared `Workspace` methods.
For example, `queue_page` calls `self.page_bindings()`, whose implementation lives in `namespace_page`.

Regenerate the graph with `cargo run --locked --quiet --example import_graph > docs/imports.txt`.
CI uses `-- --check` to detect a stale graph.
The generator follows module declarations from the library and binaries. It includes optional MCP and platform paths and skips test modules.
Each edge points to the module named in a `use`, reexport, or explicit code path.
It does not expand macros, trace aliases to their definitions, or infer method calls and subprocess invocations.

Dispatch, command handlers, and MCP import the schema directly. The schema has no import path back to those consumers.
The generated source import graph has no cycles. A test checks that no module has an import path back to itself.
`workspace` defines `CreatedDependency` beside `SaveTaskOutcome`. The dependency and inbox implementations import their result types from `workspace`.
The parent also reexports `CleanReport`, but `repair` has no import path back to `workspace`.

```text
tsk, git-tsk -> lib -> cli::dispatch -> cli (Clap schema), commands, hooks, workspace, serv, cli::mcp
tsk-serv     -> lib -> cli::dispatch -> serv
cli          -> hooks (help text), id, serv (ServeArgs)
cli::mcp     -> cli, child CLI
commands     -> cli, workspace, hooks, merge, fzf, presentation, task, id
serv         -> workspace, page, object (StableId), properties (CLOSED_ON_KEY), presentation, task_link, id
workspace    -> commit, creation, dependencies, hook_admin, inbox, lifecycle, namespace_page, offline_transfer, property_mutation, property_page, queue_order, queue_page, task_edit, task_page, task_queries, repair, sync, hooks, namespace, object, properties, queue, id
creation     -> placeholders, dependencies, hooks, id, namespace, object, properties, queue, references, task_write
dependencies -> placeholders, Workspace task creation and push; task_write, id, object, properties, references
hook_admin   -> hooks, Workspace ref history
offline_transfer -> namespace, patch, Workspace task resolution
inbox        -> namespace, object (StableId), properties, queue, id
lifecycle    -> hooks, properties, queue, id
queue_order  -> hooks, object (StableId), queue
sync         -> merge, queue, Git CLI
namespace_page -> page, namespace, references, object
property_page -> page, namespace, object, id
property_mutation -> hooks, properties, Workspace task load/save
queue_page   -> page, queue, namespace_page, object, id
task_page    -> namespace_page, namespace, object, id
task_queries -> namespace, object, properties (STATUS_KEY), queue, id
task_edit    -> dependencies, task_write
task_write   -> workspace result types, id, object, properties, references
repair       -> namespace, object, properties, queue, references
merge        -> namespace, object, properties, queue, references, ref_store
references   -> namespace, object, properties, markup, task_link, id, task (legacy input acceptance)
task         -> markup, task_link, id
markup       -> task_link
task_link    -> id, name
hooks, namespace, patch, queue -> object, ref_store
namespace, queue -> name
properties   -> object, propvalue, ref_store
object       -> propvalue, ref_store
```

- `src/workspace.rs` owns identifier resolution and shared hook execution.
- `src/workspace/task_edit.rs` expands dependencies for edits and returns the ordered child report.
- `src/workspace/task_write.rs` persists prepared content, updates property indices, and synchronizes backlinks. Its writer takes no `Workspace` handle.
- `src/workspace/hook_admin.rs` manages shared hook scripts and clone-local approvals. Create and edit approve the blob only after the Git write succeeds.
- `src/workspace/property_mutation.rs` owns add, set, and unset. It checks protected keys and applies the requested change again after the pre-hook.
- `src/workspace/creation.rs` owns task birth, duplicate binding decisions, and the hook sequence for push and append.
- `src/placeholders.rs` parses literal slices and normalized child titles in source order. It has no workspace or storage dependency.
- `src/workspace/dependencies.rs` executes the plan for creation and edits. It replaces parent text and updates `depends-on` only after every child succeeds.
- `src/workspace/lifecycle.rs` sequences the hooks, status changes, and queue writes for explicit drop and reopen operations.
- `src/workspace/queue_order.rs` owns swap, rotation, and priority changes. Swap and rotation pass ordered stable IDs to both hooks, even for short queues.
- `src/workspace/inbox.rs` owns assignment, listing, acceptance, rejection, and the Git refs each operation needs. The CLI requests transport separately.
- `src/workspace/sync.rs` selects remotes, runs Git, and coordinates reconciliation after a full fetch. `src/merge.rs` owns the reconciliation rules.
- `src/object.rs` owns task trees and task birth. `src/ref_store.rs` owns Git signatures, sorted ref names, and linear commits.
- `src/workspace/repair.rs` prunes orphan refs and repairs derived data. Interactive operations do not depend on its internals.
- `src/workspace/commit.rs` reads host commits for the browser. It lists all parents and compares the tree against the first parent.
- `src/workspace/namespace_page.rs` counts every binding, newest human ID first. It reads task objects only for the selected page and retains rows for missing tasks.
- `src/workspace/property_page.rs` reads property keys and matching tasks from namespace task trees. It skips missing tasks and paginates matching bindings in ascending human-ID order.
- `src/workspace/queue_page.rs` reads the selected queue rows, their bindings, and the full inbox in stored order. Missing tasks retain their positions and labels.
- `src/workspace/task_queries.rs` lists visible queue entries in stack order and namespace bindings in human-ID order. Both retain blank titles for missing task refs; the open-task query skips them.
- `src/workspace/task_page.rs` reads stable tasks and first-parent history. The reader resolves task and commit links on demand with the same repository handle.
- `src/page.rs` defines the page size and clamps page numbers for all browser lists.
- `src/namespace.rs` owns human-ID allocation and namespace trees.
- `src/name.rs` defines the nonempty name rule for namespaces, queues, and link prefixes: Unicode alphanumerics, `-`, or `_`. It does not trim or normalize input.
- `src/queue.rs` owns ordered worklists, inboxes, and pull policy.
  It splits stored inbox keys at the last hyphen. A return assignment preserves the suffix verbatim.
- `src/properties.rs` owns property indices, protected keys, and task-update/reindex coordination. It defines `open` and `done` beside the `status` key.
- `src/propvalue.rs` owns the shared property codec.
- `src/references.rs` owns link resolution, calculated references, backlinks, and binding selection.
- `src/merge.rs` owns data-aware reconciliation. `src/patch.rs` encodes mbox streams and rebuilds task histories.
- `src/workspace/offline_transfer.rs` resolves export identifiers and assigns recipient bindings after all task histories import successfully.
- `src/hooks.rs` owns hook trees, approvals, execution context, and ref snapshots.
- `src/markup.rs` recognizes task delimiters and emits source spans for stored references and terminal output.
- `src/task.rs` formats those spans, numbers links, and resolves external URL text for the CLI. `src/fzf.rs` wraps the external picker.
- `src/task_link.rs` classifies bracket targets. The terminal and browser retain different delimiter rules and output escaping.
- `src/presentation.rs` supplies relative timestamps to both adapters.
- `src/id.rs` owns the namespace-scoped `tsk-N` type. The domain boundary test compiles the text parser without workspace or storage.
- `src/serv.rs` owns HTML, Markdown, and routes. For commit pages it escapes metadata and renders one file change at a time.

The responsibility map omits shared `errors` imports and external Rust crates.
`commands` owns interactive task selection. MCP uses the Clap schema for tool descriptions and argument validation. Storage and domain code do not depend on dispatch.
Storage modules use `git2` directly.
Browser routes read repository data through workspace queries. The renderer uses stable IDs and property names but has no Git handle.
Workspace sync uses the external `git` executable for transport.
Command adapters also use external editors, `fzf`, and link openers.
New task mutations belong in workspace orchestration, not in HTTP or MCP.

### Storage boundary check

CI compiles `hooks`, `namespace`, `object`, `patch`, `properties`, `queue`, and `ref_store` with only their local support modules: `errors`, `name`, and `propvalue`.
The fixture in `tests/architecture/storage_boundary.rs` has no CLI schema, dispatch module, or workspace.
A storage reference to `crate::commands` or `crate::cli` fails name resolution.
The example target compiles production code with MCP on and off. It does not run the storage tests twice.

```sh
cargo check --locked --example storage_boundary
cargo check --locked --no-default-features --example storage_boundary
```

When adding a storage module, include its source file in the fixture.

## State ownership

All shared categories point to commits.
Their trees hold the following data:

| Ref | Tree contents | Owner |
| --- | --- | --- |
| `refs/tsk/tasks/<stable-id>` | `content` plus one blob per property | Canonical task content, lifecycle, and stored properties |
| `refs/tsk/namespaces/<name>` | `next`, `ids/<human-number>` → stable ID | Canonical human-ID bindings and allocation counter |
| `refs/tsk/queues/<name>` | `index`, `can-pull`, `inbox-index`, `inbox/<key>` | Canonical queue order, inbox order, assignments, and pull policy |
| `refs/tsk/properties/<key>` | `<stable-id>` → encoded values | Derived lookup index, not the owner of task properties |
| `refs/tsk/hooks` | `pre/index/<op>`, `post/index/<op>`, `pre/prop/<key>`, `post/prop/<key>` | Shared executable hook scripts |

`content` contains the full text.
Its first line owns the title.
The stable ID equals the Git blob OID of the initial normalized content.
It remains unchanged after edits.
Human IDs such as `tsk-5` identify bindings inside the active namespace.
The same task can have different human IDs in different namespaces.

Local files live under the repository path that `git2::Repository::discover` returns, followed by `tsk/`.
That path can be a linked-worktree Git directory, not a literal `.git` directory.

| Local state | Purpose |
| --- | --- |
| `namespace`, `queue` | Active selectors, both default to `tsk` |
| `remote` | Optional default remote name. Without this file, `origin` applies only if that remote exists. |
| `trusted-hooks` | Local approvals for exact hook identities and blob OIDs |
| Git configuration | Existing remotes, identities, and optional refspecs from `git-setup` |
| `refs/tsk-fetched/<remote>/*` | Local fetched snapshots for reconciliation and remote queue-deletion detection |

Neither selectors nor approvals travel with `refs/tsk/*`.
Each invocation passes its queue override and hook policy to its workspace.
One invocation cannot change the defaults for a later invocation in the same process.
An MCP child receives the server queue. Its own CLI arguments determine its hook policy.

## Lifecycle, links, and derived data

`status` owns lifecycle independently of queue membership.
Creation sets `open`.
`drop` removes the task from the active queue and sets `done`, but retains history and namespace bindings.
`drop -x` also records the enclosing repository HEAD in `closed-on`.
`abandon` removes only active-queue membership.
`reopen` sets `open` and normally queues the task.
`reopen --no-queue` changes only lifecycle.
`open` lists open tasks in the active namespace, including tasks without queue membership.

Drop writes the queue before the task. Reopen writes the task before the queue.
Both reload the task after the pre-hook. A post-hook error leaves the writes in place.

Duplicate birth content does not overwrite an existing task.
`Workspace::new_task` reuses an active-namespace binding and reopens a done task.
It binds a globally unbound task.
It rejects a task bound only in another namespace, with guidance to share or reopen it.

Task text owns the calculated `references` and `referenced-by` properties.
Ordinary reference extraction reads source targets without formatting terminal output.
Legacy Markdown reads rendered byte offsets. For overlapping markup or non-ASCII closing boundaries, reference extraction retains the old whole-input acceptance check (tsk-137).
Reference repair resolves links through namespace bindings.
Its canonical-binding selection prefers the active namespace, so repair context matters for ambiguous bindings.
`[>title<]` placeholders create queued dependency tasks and become task links.
That operation adds `depends-on` and reciprocal `blocks` values.
Those values record dependency relationships, not merely every link in the body.

User property commands reject `status`, `closed-on`, `references`, `referenced-by`, `depends-on`, and `blocks`.
Internal operations maintain these protected keys.

`tsk clean` is the repair entry point.
It prunes missing-task entries from queue indices, property indices, and namespace bindings.
It removes empty non-default queues.
It rebuilds references and backlinks from content, then updates task trees and property indices.
For legacy tasks without an open/done value, it infers status from membership in any queue.
It preserves an existing open/done value.
It does not reconstruct dependency intent from ordinary links or discard task histories.
See `Workspace::clean`, `src/workspace/repair.rs`, and `properties::update_task`.

An identical edit can miss an old backlink if the source commit succeeded before the target write failed.
The [retry comparison](docs/backlink-retry.md) selects a local, per-source pending record for `tsk-151`.
Prototype `4fddcd6` retires observed records after a successful backlink rebuild. The audit branch does not yet use pending records.

## Mutation and hook behavior

A normal push follows this sequence in `Workspace::create_and_queue` and `Workspace::new_task`:

```text
pre/index/push
  -> allocate namespace binding
  -> create task commit
  -> update property indices and backlinks
  -> update queue
  -> post/index/push
```

Dependency placeholders add further task and queue writes. The runtime path for a parent with placeholders is:

```text
fresh parent -> parse -> write birth -> execute the same plan
reuse/edit   -> parse current text   -> execute the plan

execute(nonempty plan)
  for each child title in source order:
    new_task(child)   # resolve pending grandchildren before return
    add blocks to child; write edit and sync backlinks
    push_task(child)  # pre-hook, queue write, reload, post-hook
  after all children succeed, reload parent relationships; fail if the ref is absent
  replace parent text and add the new depends-on links
caller persists parent
```

The child link write uses the content that `new_task` returned. It does not call `save_task` or start another expansion pass.
If a dependency's pre-push hook fails, its task and the unexpanded parent can already exist. A retry reuses their stable IDs.
These operations do not form one atomic multi-ref transaction.
Repair handles specific partial-write states, not every possible interruption.

**Ancestor revisits (`35e0939`).** A reused child resolves a placeholder by birth ID and reads the ancestor's **stored** text.
An active edit alone does not make its pending text visible to that lookup.

- **Plain stored ancestor:** The nested push finishes before the child's push. At `35e0939` the outer edit overwrote nested `blocks` and `referenced-by` changes.
  The current writer reloads them. The same finite edit can repeat its child hooks without moving a ref tip.
- **Pending stored ancestor:** The lookup starts the stored plan again. In `stored_ancestor_revisit`, its first sibling completed a push before the return edge.
  A fixture hook rejected that sibling's second pre-push. The sibling remained queued; both pending task tips stayed unchanged.
  An unchanged retry repeated the hooks without changing any `refs/tsk/*` tip. After removal of the child's return edge, the retry succeeded.

The fixture rejection is not a native cycle diagnostic. `tsk-161` tracks the policy for these two cases.

**Guard evaluation (`tsk-162`).** Prototype `76df233` compared namespace, stable ID, and exact stored text on the active call path.
It checked only nonempty stored plans, before their first child. It did not register unsaved edits or retain completed siblings.

| Revisit | Baseline `e33c3b1` | Prototype |
|---|---|---|
| Same stored plan; fixture rejects the second marker pre-push | The first marker push completes. The second pre-hook rejects. | The guard rejects before the second pre-hook. The first marker remains queued with `blocks=[[tsk-1]]`. |
| Plain stored ancestor under an unsaved edit | Ancestor hooks precede child hooks. The outer save drops nested `blocks` and `referenced-by`. | Same hooks, reports, and properties. Each retry adds two commits each to the ancestor and `referenced-by` index, without changing either final tree. |
| First marker hook changes the ancestor to a different nonempty plan | The changed plan runs and the operation succeeds. | Same hook order and result. |
| Second marker hook clears the child's return edge | The second visit runs the hook and the operation succeeds. | Exit 2 before the hook. Both stored plans remain pending. |

For the first two fixtures, all nine checkpoints matched for ref trees and history growth. The unchanged stored-plan retry moved no ref tip in either build.
Removing the child's return edge let both builds finish. The comparison used within-run tip changes, not commit timestamps across repositories.

**Decision:** Do not adopt first-repeat rejection under the requirement to preserve finite revisits.
The same stored text can lead to different hook effects on a later visit. `hook_finishes_stored_revisit` checks this case.
Any hard limit needs an explicit hook compatibility policy.

**Parent publication (`tsk-164`).** After successful child execution, reload `blocks`, `referenced-by`, `depends-on`, and `references` from the stored parent.
Use stored `references` to remove obsolete backlinks when final content changes. User properties remain under the outer operation's control.
If the parent ref is absent, fail the outer edit. Do not recreate the ref or roll back completed child writes.
See [nested properties and explicit recovery](docs/nested-properties.md) for the hook, retry, and history contracts.

Hooks cover the named index operations and explicit property mutations.
They are not universal callbacks for every internal write or imported change.
Hook context uses stdin and `TSK_*` environment variables.
`src/hooks.rs` defines the exact context and recursion limit.
Pre-hook failure aborts the operation and attempts to restore the snapshot of `refs/tsk/*`.
Post-hook failure reports an error after the mutation, without rollback.
Ref restoration does not reverse external script effects.
`--no-hooks` and its alias `--no-verify` bypass hook execution.

## Sync and offline transfer

`git-push` explicitly pushes `refs/tsk/*:refs/tsk/*`.
`git-pull` fetches into `refs/tsk-fetched/<remote>/*` with `--prune --refmap=`.
The empty refmap prevents configured fetch rules from overwriting local state before reconciliation.

| Ref class | Reconciliation in `src/merge.rs` |
| --- | --- |
| Tasks | Fast-forward where possible. Divergence uses a three-way tree merge by default. |
| Task content conflict | An editor receives conflict markers. A nonempty result creates a two-parent commit. Cancellation leaves the task ref unchanged. |
| Task property conflict | The newer tip timestamp wins. The remote wins ties. The merge message records the choice. |
| Tasks with `--rebase` | Replay local first-parent commits onto the remote tip and preserve authors. A conflict leaves the task ref unchanged. |
| Namespaces | Data-aware merge. Remote bindings win collisions, and local bindings receive fresh human IDs. |
| Queues | Three-way membership/map/policy reconciliation, with ordered index and inbox reconstruction. Previously fetched remote queue deletions also propagate. |
| Other refs | Fetched refs force-update local counterparts, including property indices and hooks. No three-way merge applies. |

The pull sequence reconciles tasks, namespaces, and queues before it copies other refs.
It does not run `clean` as a final consistency pass.
Fetched property indices can therefore replace locally refreshed indices.
An absent remote task does not itself delete a local task.

`git-setup` adds fetch and push refspecs to Git configuration.
Its push refspec changes plain `git push`: configured pushes carry task refs, not an implicit branch.
Branches require an explicit branch refspec.
Plain `git fetch` can force-overwrite task refs through the configured fetch rule.
Use `tsk git-pull` for reconciliation.

Assignment, acceptance, rejection, and inbox commands use scoped automatic sync in `src/commands.rs`.
They select relevant refs rather than always syncing the whole tracker.
`-R ""` disables these automatic paths.
Automatic pushes are best-effort, not proof of remote delivery.

`export` and `import` use the custom mbox format in `src/patch.rs`, not `git am`.
Headers include the stable ID, parent, and optional namespace binding.
The body contains length-prefixed tree files and mboxrd escaping.
Export follows first-parent history, not the full merge DAG.
Import validates birth content against the claimed stable ID.
`export --bind` includes the sender's namespace and human ID as a hint.
`import --bind` binds the task in the recipient's active namespace. It does not reserve the sender's number.

## Compatibility, history, and trust

Git history records the transition from filesystem tasks to ref-backed state.
`a90f08e` introduced per-task histories.
`804f08b` moved local selectors into the Git directory.
`b7f430f` removed the legacy `.tsk/` migration.
The current workspace opener requires an enclosing Git repository.

`febcda7` removed the redundant title cache.
Readers ignore old `title` blobs, and task writes omit them.
`6b89838` added length-prefixed property values.
`src/propvalue.rs` still reads legacy nonempty lines, but new writes use `size: N` blocks.
The API uses strings and lossy UTF-8 decoding, not arbitrary-byte preservation.
`5455356` folded the old `fix-up` repairs into `clean`.
`9804c16` made status authoritative instead of equating lifecycle with queue membership.
`b8b10b1` split hooks into pre and post phases.

Stable IDs identify birth content, not immutable current bodies or authenticated authors.
Git identities remain self-asserted.
The client does not sign or verify edits.
Offline birth validation does not authenticate later edits.

Remote data also includes executable hooks.
Local hook creation and edits approve the new blob automatically.
Pulled or changed hooks require local approval and fail closed without it.
Approval covers the script bytes, not a sandbox.
Approved scripts run with the process user's permissions.
Neither task text nor a trusted remote grants hook approval.

The HTTP browser has no access-control layer.
An external bind address exposes readable tracker data to reachable clients.
MCP access grants the CLI operations that its tools expose, including mutations and sync.

## Development verification

1. For a bug, add a regression test before the fix.
2. Observe the test failure.
3. After the fix, run the same test.
4. Run the CI checks from `.tangled/workflows/ci.yaml`:

   ```sh
   cargo check --locked
   cargo build --locked
   cargo test --locked
   cargo test --locked --no-default-features
   ```

5. Run `cargo fmt --check`.
6. Run `cargo clippy --all-targets --all-features`.
7. After a release rebuild, use `./target/release/tsk`, not an older installed binary.

Module-local tests cover codecs, storage, repair, parser behavior, merge conflicts, MCP, and HTML.
`tests/multi_user.rs` covers CLI behavior across repositories and worktrees, sync, and transfer.
`tests/hooks.rs` covers hook context, trust, rejection, rollback, and bypass behavior.
Both integration suites use temporary repositories and built binaries.
`tests/domain_boundary.rs` compiles the real domain modules without workspace or storage.
Its Cargo target uses `harness = false`, so it does not repeat module-local tests.
`flake.nix` also configures Clippy, rustfmt, and nixfmt pre-commit hooks.
Architecture changes require tests at the affected boundary, not only storage-unit tests.
