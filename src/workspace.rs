//! High-level workspace API. Orchestrates [`object`], [`namespace`], and
//! [`queue`] to back the CLI commands.
//!
//! Per-clone state lives under `<git-dir>/tsk/` (not tracked, not pushed).
//! Two files select the active namespace and queue (defaults: `tsk` / `tsk`):
//! `<git-dir>/tsk/namespace` and `<git-dir>/tsk/queue`.

use crate::errors::{Error, Result};
use crate::hooks::{
    self, HookEntry, HookId, HookPhase, HookPolicy, IndexContext, IndexOp, PropContext, PropOp,
    RefSnapshot,
};
use crate::id::Id;
use crate::object::{self, StableId, Task as TaskObj};
use crate::patch;
use crate::{merge, namespace, properties, queue, references};
use git2::{Remote, Repository};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// Process-wide override for the active queue, set once by the CLI's
/// `-q/--queue` flag. When `Some`, `Workspace::queue()` returns this
/// value instead of reading `<git-dir>/tsk/queue`.
static QUEUE_OVERRIDE: OnceLock<Option<String>> = OnceLock::new();

/// Process-wide hook bypass flag set by the CLI's `--no-hooks` flag.
static HOOKS_BYPASS: AtomicBool = AtomicBool::new(false);

pub fn set_queue_override(q: Option<String>) {
    let _ = QUEUE_OVERRIDE.set(q);
}

pub fn set_hook_policy(policy: HookPolicy) {
    HOOKS_BYPASS.store(policy == HookPolicy::Skip, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueueEnd {
    Top,
    Bottom,
}

#[derive(Debug)]
pub struct ImportOutcome {
    pub stable: StableId,
    pub commits_imported: usize,
    pub bound_human: Option<u32>,
}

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

const NAMESPACE_FILE: &str = "namespace";
const QUEUE_FILE: &str = "queue";
const REMOTE_FILE: &str = "remote";
pub const DEFAULT_REMOTE: &str = "origin";
/// Auto-managed property holding the task's lifecycle state. Set to
/// `STATUS_OPEN` on creation and flipped to `STATUS_DONE` by [`Workspace::drop`].
/// Queue membership is independent worklist placement, not lifecycle state.
pub const STATUS_KEY: &str = "status";
pub const STATUS_OPEN: &str = "open";
pub const STATUS_DONE: &str = "done";
pub const CLOSED_ON_KEY: &str = "closed-on";
/// User-local state lives under `<git-dir>/<STATE_DIR>/` so it isn't tracked
/// by the enclosing repo (the `.git/` directory is by definition not in the
/// working tree). Each clone gets its own active namespace + queue.
const STATE_DIR: &str = "tsk";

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

#[derive(Clone)]
pub enum TaskIdentifier {
    Id(Id),
    /// Index into the active queue's stack (0 = top).
    Relative(u32),
}

impl From<Id> for TaskIdentifier {
    fn from(v: Id) -> Self {
        TaskIdentifier::Id(v)
    }
}

/// One row of a queue listing.
pub struct StackEntry {
    pub id: Id,
    pub stable: StableId,
    pub title: String,
}

/// One row of the open-task listing.
pub struct OpenTaskEntry {
    pub id: Id,
    pub title: String,
    pub queues: Vec<String>,
}

/// User-facing task: human id (in active namespace) + content + properties.
/// Each property holds zero or more text values.
#[derive(Debug)]
pub struct Task {
    pub id: Id,
    pub stable: StableId,
    pub title: String,
    pub body: String,
    pub attributes: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct SaveTaskOutcome {
    pub wrote: bool,
    pub created_dependencies: Vec<CreatedDependency>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct CreatedDependency {
    pub task_ref: String,
    pub title: String,
}

#[derive(Default)]
struct DependencyExpansion {
    content: String,
    created: Vec<CreatedDependency>,
}

impl Display for Task {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}\n\n{}", self.title, self.body)
    }
}

/// One commit on a tsk ref's history.
pub struct LogCommit {
    pub oid: String,
    pub timestamp: i64,
    pub author: String,
    pub summary: String,
}

/// One pending inbox item in the active queue.
pub struct InboxItem {
    pub key: String,
    pub source_queue: String,
    #[allow(dead_code)] // exposed for callers; constructed by workspace
    pub stable: StableId,
    pub title: String,
}

pub struct Workspace {
    /// The user-local state directory: `<git-dir>/tsk/`. Holds the
    /// `namespace` and `queue` selectors — both per-clone, not pushed.
    pub path: PathBuf,
    /// The enclosing git repo's `.git` directory.
    pub git_dir: PathBuf,
    hook_policy: HookPolicy,
}

impl Workspace {
    /// Bootstrap user-local state in `<git-dir>/tsk/`. Idempotent: existing
    /// state files are left alone so re-init doesn't reset the active
    /// namespace/queue. Errors if `path` isn't inside a git repository.
    pub fn init(path: PathBuf) -> Result<()> {
        let git_dir = find_git_dir(&path)
            .ok_or_else(|| Error::Parse("tsk requires an enclosing git repository".into()))?;
        let state_dir = git_dir.join(STATE_DIR);
        std::fs::create_dir_all(&state_dir)?;
        let ns = state_dir.join(NAMESPACE_FILE);
        if !ns.exists() {
            std::fs::write(&ns, namespace::DEFAULT_NS.as_bytes())?;
        }
        let q = state_dir.join(QUEUE_FILE);
        if !q.exists() {
            std::fs::write(&q, queue::DEFAULT_QUEUE.as_bytes())?;
        }
        Ok(())
    }

    pub fn from_path(path: PathBuf) -> Result<Self> {
        let git_dir = find_git_dir(&path).ok_or(Error::Uninitialized)?;
        let state_dir = git_dir.join(STATE_DIR);
        if !state_dir.exists() {
            // Auto-bootstrap so `git tsk <anything>` works without an
            // explicit init step.
            Self::init(path)?;
        }
        let hook_policy = if HOOKS_BYPASS.load(Ordering::Relaxed) {
            HookPolicy::Skip
        } else {
            HookPolicy::Run
        };
        Ok(Self {
            path: state_dir,
            git_dir,
            hook_policy,
        })
    }

    fn repo(&self) -> Result<Repository> {
        Ok(Repository::open(&self.git_dir)?)
    }

    fn read_selector(&self, file: &str, default: &str) -> String {
        std::fs::read_to_string(self.path.join(file))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| default.to_string())
    }

    pub fn namespace(&self) -> Result<String> {
        let name = self.read_selector(NAMESPACE_FILE, namespace::DEFAULT_NS);
        namespace::validate_name(&name)?;
        Ok(name)
    }

    pub fn queue(&self) -> Result<String> {
        if let Some(Some(q)) = QUEUE_OVERRIDE.get() {
            queue::validate_name(q)?;
            return Ok(q.clone());
        }
        let name = self.read_selector(QUEUE_FILE, queue::DEFAULT_QUEUE);
        queue::validate_name(&name)?;
        Ok(name)
    }

    pub fn switch_namespace(&self, name: &str) -> Result<()> {
        namespace::validate_name(name)?;
        std::fs::write(self.path.join(NAMESPACE_FILE), name.as_bytes())?;
        Ok(())
    }

    pub fn switch_queue(&self, name: &str) -> Result<()> {
        queue::validate_name(name)?;
        std::fs::write(self.path.join(QUEUE_FILE), name.as_bytes())?;
        Ok(())
    }

    /// Persist a clone-local default remote so `tsk git-push` /
    /// `tsk git-pull` (and the auto-push paths) target it without an
    /// explicit `<remote>` arg.
    pub fn default_remote(&self) -> Result<String> {
        self.default_remote_optional()?.ok_or_else(|| {
            Error::Parse(
                "no git remote configured; add one with `git remote add`, run \
                 `tsk remote set-default <name>`, or pass `-R \"\"` to skip auto-sync"
                    .into(),
            )
        })
    }

    /// Best-effort default remote for automatic sync paths. Returns `None`
    /// when the repo has no usable default instead of forcing the historical
    /// `origin` fallback and letting git print a low-level fatal error.
    pub fn default_remote_optional(&self) -> Result<Option<String>> {
        let configured = std::fs::read_to_string(self.path.join(REMOTE_FILE))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Some(name) = configured {
            validate_remote_name(&name)?;
            return Ok(self
                .git_remotes()?
                .into_iter()
                .any(|r| r == name)
                .then_some(name));
        }

        let remotes = self.git_remotes()?;
        if remotes.iter().any(|r| r == DEFAULT_REMOTE) {
            Ok(Some(DEFAULT_REMOTE.to_string()))
        } else {
            Ok(None)
        }
    }

    /// Persist `name` as the default remote. Errors if `name` isn't a
    /// configured git remote — tsk only ever uses remotes the host repo
    /// already knows about.
    pub fn set_default_remote(&self, name: &str) -> Result<()> {
        let known = self.git_remotes()?;
        if !known.iter().any(|r| r == name) {
            return Err(Error::Parse(format!(
                "no such git remote '{name}'; configured: {}",
                if known.is_empty() {
                    "<none>".into()
                } else {
                    known.join(", ")
                }
            )));
        }
        validate_remote_name(name)?;
        std::fs::write(self.path.join(REMOTE_FILE), name.as_bytes())?;
        Ok(())
    }

    pub fn git_remotes(&self) -> Result<Vec<String>> {
        let out = self.git().arg("remote").output()?;
        if !out.status.success() {
            return Err(Error::Parse("git remote failed".into()));
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect())
    }

    pub fn list_namespaces(&self) -> Result<Vec<String>> {
        namespace::list_names(&self.repo()?)
    }

    pub fn list_queues(&self) -> Result<Vec<String>> {
        queue::list_names(&self.repo()?)
    }

    pub fn create_queue(&self, name: &str, can_pull: Option<bool>) -> Result<()> {
        queue::validate_name(name)?;
        let repo = self.repo()?;
        let mut q = queue::read(&repo, name)?;
        if let Some(cp) = can_pull {
            q.can_pull = cp;
        }
        queue::write(&repo, name, &q, "create queue")
    }

    pub fn set_queue_can_pull(&self, name: &str, can_pull: bool) -> Result<()> {
        queue::validate_name(name)?;
        let repo = self.repo()?;
        let mut q = queue::read(&repo, name)?;
        q.can_pull = can_pull;
        queue::write(&repo, name, &q, "set queue can-pull")
    }

    pub fn delete_queue(&self, name: &str) -> Result<bool> {
        queue::validate_name(name)?;
        if name == queue::DEFAULT_QUEUE {
            return Err(Error::Parse(format!(
                "Refusing to delete default queue '{}'",
                queue::DEFAULT_QUEUE
            )));
        }
        let deleted = queue::delete(&self.repo()?, name)?;
        if deleted && self.queue()? == name {
            self.switch_queue(queue::DEFAULT_QUEUE)?;
        }
        Ok(deleted)
    }

    fn resolve(&self, identifier: TaskIdentifier) -> Result<(Id, StableId)> {
        match identifier {
            TaskIdentifier::Id(id) => {
                let stable = namespace::lookup(&self.repo()?, &self.namespace()?, id.0)?
                    .ok_or_else(|| Error::Parse(format!("Task {id} not found in namespace")))?;
                Ok((id, stable))
            }
            TaskIdentifier::Relative(r) => {
                let stack = self.read_stack()?;
                let entry = stack.into_iter().nth(r as usize).ok_or(Error::NoTasks)?;
                Ok((entry.id, entry.stable))
            }
        }
    }

    fn make_task(id: Id, stable: StableId, obj: TaskObj) -> Task {
        Task {
            title: obj.title().to_string(),
            body: obj.body().to_string(),
            attributes: obj.properties,
            id,
            stable,
        }
    }

    fn read_task_obj(repo: &Repository, stable: &StableId) -> Result<TaskObj> {
        object::read(repo, stable)?
            .ok_or_else(|| Error::Parse(format!("task {stable} content missing")))
    }

    fn title_for(repo: &Repository, stable: &StableId) -> Result<String> {
        Ok(object::read(repo, stable)?
            .map(|t| t.title().to_string())
            .unwrap_or_default())
    }

    fn add_link_property(properties: &mut BTreeMap<String, Vec<String>>, key: &str, value: String) {
        let mut values: BTreeSet<String> = properties
            .get(key)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect();
        values.insert(value);
        properties.insert(key.to_string(), values.into_iter().collect());
    }

    fn dependency_title(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn has_dependency_placeholder(content: &str) -> bool {
        let mut cursor = 0;
        while let Some(start_rel) = content[cursor..].find("[>") {
            let title_start = cursor + start_rel + 2;
            let Some(end_rel) = content[title_start..].find("<]") else {
                return false;
            };
            let title_end = title_start + end_rel;
            if !Self::dependency_title(&content[title_start..title_end]).is_empty() {
                return true;
            }
            cursor = title_end + 2;
        }
        false
    }

    fn create_dependency_task(&self, title: String, source_ref: &str) -> Result<CreatedDependency> {
        let mut task = self.new_task(title, String::new())?;
        Self::add_link_property(
            &mut task.attributes,
            properties::BLOCKS_KEY,
            source_ref.to_string(),
        );
        self.save_task(&task)?;
        let dependency_ref = references::human_ref(&self.namespace()?, task.id);
        let title = task.title.clone();
        self.push_task(task)?;
        Ok(CreatedDependency {
            task_ref: dependency_ref,
            title,
        })
    }

    fn expand_dependency_placeholders(
        &self,
        content: &str,
        properties: &mut BTreeMap<String, Vec<String>>,
        source_id: Id,
    ) -> Result<DependencyExpansion> {
        let active_ns = self.namespace()?;
        let source_ref = references::human_ref(&active_ns, source_id);
        let mut out = String::with_capacity(content.len());
        let mut dependency_refs = BTreeSet::new();
        let mut created = Vec::new();
        let mut cursor = 0;

        while let Some(start_rel) = content[cursor..].find("[>") {
            let start = cursor + start_rel;
            let title_start = start + 2;
            let Some(end_rel) = content[title_start..].find("<]") else {
                break;
            };
            let title_end = title_start + end_rel;
            let end = title_end + 2;
            let title = Self::dependency_title(&content[title_start..title_end]);

            out.push_str(&content[cursor..start]);
            if title.is_empty() {
                out.push_str(&content[start..end]);
            } else {
                let dependency = self.create_dependency_task(title, &source_ref)?;
                out.push_str(&dependency.task_ref);
                dependency_refs.insert(dependency.task_ref.clone());
                created.push(dependency);
            }
            cursor = end;
        }
        out.push_str(&content[cursor..]);

        for dependency_ref in dependency_refs {
            Self::add_link_property(properties, properties::DEPENDS_ON_KEY, dependency_ref);
        }

        Ok(DependencyExpansion {
            content: out,
            created,
        })
    }

    fn task_content(title: &str, body: &str) -> String {
        // Preserve the separator for nonempty whitespace bodies: it affects birth identity.
        if body.is_empty() {
            return title.trim().to_string();
        }

        format!("{}\n\n{}", title.trim(), body.trim())
    }

    /// Create a task — or, when the content matches an existing task,
    /// reopen / re-bind it instead of clobbering.
    ///
    /// Stable id is content-addressed (SHA-1 of the content blob), so two
    /// `new_task` calls with the same body produce the same stable id and
    /// would collide on the task ref. Branches:
    ///
    /// - ref doesn't exist → fresh create.
    /// - ref exists, bound in active namespace, status=done → reopen
    ///   (flip status back to `open`, return the existing human id).
    /// - ref exists, bound in active namespace, status=open → idempotent;
    ///   return the existing human id without touching the task tree.
    /// - ref exists, bound in another namespace but not the active one →
    ///   error with a hint to use `tsk share` or `tsk reopen -T`.
    /// - ref exists, unbound everywhere → bind it in the active namespace.
    pub fn new_task(&self, title: String, body: String) -> Result<Task> {
        let repo = self.repo()?;
        let content = Self::task_content(&title, &body);
        // Compute the stable id without writing anything.
        let content_oid = repo.blob(content.as_bytes())?;
        let stable = StableId(content_oid.to_string());
        let active_ns = self.namespace()?;

        if !object::exists(&repo, &stable) {
            let mut obj = TaskObj::new(content);
            obj.properties
                .insert(STATUS_KEY.into(), vec![STATUS_OPEN.into()]);
            let human = namespace::assign_id(&repo, &active_ns, stable.clone(), "assign-id")?;
            if Self::has_dependency_placeholder(&obj.content) {
                let msg = format!("create {active_ns}-{human} {stable}");
                let created = object::create(&repo, &obj, &msg)?;
                if created != stable {
                    return Err(Error::Parse(format!(
                        "stable id mismatch: expected {stable}, created {created}"
                    )));
                }
                obj.content = self
                    .expand_dependency_placeholders(&obj.content, &mut obj.properties, Id(human))?
                    .content;
                self.update_task_and_sync_refs(
                    &repo,
                    &stable,
                    &mut obj,
                    Id(human),
                    "expand-dependencies",
                )?;
                return Ok(Self::make_task(Id(human), stable, obj));
            }
            let refresh = self.refresh_reference_properties(&repo, &mut obj, Id(human), &stable)?;
            let msg = format!("create {active_ns}-{human} {stable}");
            let created = object::create(&repo, &obj, &msg)?;
            if created != stable {
                return Err(Error::Parse(format!(
                    "stable id mismatch: expected {stable}, created {created}"
                )));
            }
            properties::reindex_task(&repo, &stable, &obj.properties)?;
            references::sync_referenced_by(
                &repo,
                &stable,
                &refresh.source_ref,
                &refresh.old_refs,
                &refresh.new_refs,
            )?;
            return Ok(Self::make_task(Id(human), stable, obj));
        }

        // Ref already exists. Decide between reopen / idempotent / bind / error.
        if let Some(human) = namespace::human_for(&repo, &active_ns, &stable)? {
            let mut obj = Self::read_task_obj(&repo, &stable)?;
            let is_done = obj
                .properties
                .get(STATUS_KEY)
                .is_some_and(|v| v.iter().any(|s| s == STATUS_DONE));
            if is_done {
                obj.properties
                    .insert(STATUS_KEY.into(), vec![STATUS_OPEN.into()]);
            }
            let expanded = if Self::has_dependency_placeholder(&obj.content) {
                let expanded = self.expand_dependency_placeholders(
                    &obj.content,
                    &mut obj.properties,
                    Id(human),
                )?;
                let changed = expanded.content != obj.content;
                obj.content = expanded.content;
                changed
            } else {
                false
            };
            if is_done || expanded {
                let msg = if is_done {
                    format!("reopen {active_ns}-{human} {stable}")
                } else {
                    "expand-dependencies".to_string()
                };
                self.update_task_and_sync_refs(&repo, &stable, &mut obj, Id(human), &msg)?;
            }
            return Ok(Self::make_task(Id(human), stable, obj));
        }

        // Not bound here. Refuse if it lives in another namespace; otherwise bind.
        let mut elsewhere = Vec::new();
        for ns_name in namespace::list_names(&repo)? {
            if ns_name == active_ns {
                continue;
            }
            if let Some(h) = namespace::human_for(&repo, &ns_name, &stable)? {
                elsewhere.push(format!("{ns_name}-{h}"));
            }
        }
        if !elsewhere.is_empty() {
            return Err(Error::Parse(format!(
                "task with this content is already bound at {} — use `tsk share {active_ns} -T <id>` or `tsk reopen -T <id>` to bind it into '{active_ns}'",
                elsewhere.join(", ")
            )));
        }
        let mut obj = Self::read_task_obj(&repo, &stable)?;
        let human = namespace::assign_id(&repo, &active_ns, stable.clone(), "assign-id")?;
        if Self::has_dependency_placeholder(&obj.content) {
            obj.content = self
                .expand_dependency_placeholders(&obj.content, &mut obj.properties, Id(human))?
                .content;
            self.update_task_and_sync_refs(
                &repo,
                &stable,
                &mut obj,
                Id(human),
                "expand-dependencies",
            )?;
        }
        Ok(Self::make_task(Id(human), stable, obj))
    }

    pub fn task(&self, identifier: TaskIdentifier) -> Result<Task> {
        let (id, stable) = self.resolve(identifier)?;
        let obj = Self::read_task_obj(&self.repo()?, &stable)?;
        Ok(Self::make_task(id, stable, obj))
    }

    pub fn task_in_namespace(&self, name: &str, id: Id) -> Result<Task> {
        namespace::validate_name(name)?;
        let repo = self.repo()?;
        let stable = namespace::lookup(&repo, name, id.0)?
            .ok_or_else(|| Error::Parse(format!("Task {name}/{id} not found in namespace")))?;
        let obj = Self::read_task_obj(&repo, &stable)?;
        Ok(Self::make_task(id, stable, obj))
    }

    fn refresh_reference_properties(
        &self,
        repo: &Repository,
        task: &mut TaskObj,
        source_id: Id,
        source_stable: &StableId,
    ) -> Result<references::Refresh> {
        let active_namespace = self.namespace()?;
        references::refresh_task(repo, &active_namespace, task, source_id, source_stable)
    }

    fn update_task_and_sync_refs(
        &self,
        repo: &Repository,
        stable: &StableId,
        task: &mut TaskObj,
        source_id: Id,
        message: &str,
    ) -> Result<bool> {
        let refresh = self.refresh_reference_properties(repo, task, source_id, stable)?;
        let wrote = properties::update_task(repo, stable, task, message)?;
        references::sync_referenced_by(
            repo,
            stable,
            &refresh.source_ref,
            &refresh.old_refs,
            &refresh.new_refs,
        )?;
        Ok(wrote)
    }

    /// Persist any in-memory edits to a task. Returns `true` when the
    /// underlying `object::update` actually wrote a new commit (i.e. the
    /// resulting tree differs from the current tip); `false` on a no-op.
    pub fn save_task(&self, task: &Task) -> Result<bool> {
        Ok(self.save_task_with_outcome(task)?.wrote)
    }

    pub fn save_task_with_outcome(&self, task: &Task) -> Result<SaveTaskOutcome> {
        let repo = self.repo()?;
        let content = Self::task_content(&task.title, &task.body);
        let mut task_obj = TaskObj {
            content,
            properties: task.attributes.clone(),
        };
        let mut created_dependencies = Vec::new();
        if Self::has_dependency_placeholder(&task_obj.content) {
            let expansion = self.expand_dependency_placeholders(
                &task_obj.content,
                &mut task_obj.properties,
                task.id,
            )?;
            task_obj.content = expansion.content;
            created_dependencies = expansion.created;
        }
        let wrote =
            self.update_task_and_sync_refs(&repo, &task.stable, &mut task_obj, task.id, "edit")?;
        Ok(SaveTaskOutcome {
            wrote,
            created_dependencies,
        })
    }

    fn ensure_user_property_mutable(key: &str) -> Result<()> {
        if properties::is_protected(key) {
            return Err(Error::Parse(format!(
                "Property '{key}' is managed by tsk and cannot be edited with `tsk prop`"
            )));
        }
        Ok(())
    }

    fn with_pre_rollback<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let repo = self.repo()?;
        let snapshot = RefSnapshot::capture(&repo)?;
        match f() {
            Ok(val) => Ok(val),
            Err(err) => {
                let _ = snapshot.restore(&repo);
                Err(err)
            }
        }
    }

    fn run_index_hook(&self, ctx: IndexContext) -> Result<()> {
        let repo = self.repo()?;
        let spec = hooks::build_index_spec(&self.git_dir, &ctx);
        hooks::run(&repo, &self.path, self.hook_policy, &spec)
    }

    fn run_prop_hook(&self, ctx: PropContext) -> Result<()> {
        let repo = self.repo()?;
        let spec = hooks::build_prop_spec(&self.git_dir, &ctx);
        hooks::run(&repo, &self.path, self.hook_policy, &spec)
    }

    fn queue_index_stdin(&self, repo: &Repository, queue_name: &str) -> Result<String> {
        let q = queue::read(repo, queue_name)?;
        Ok(q.index.iter().map(|s| format!("{}\n", s.0)).collect())
    }

    // Apply the same mutation to the proposal and the task after pre-hook edits.
    fn mutate_property(
        &self,
        identifier: TaskIdentifier,
        key: &str,
        op: PropOp,
        apply: impl Fn(&mut BTreeMap<String, Vec<String>>),
    ) -> Result<()> {
        Self::ensure_user_property_mutable(key)?;
        let mut initial = self.task(identifier)?;
        let id = initial.id;
        let stable = initial.stable.clone();
        let old_values = initial.attributes.get(key).cloned().unwrap_or_default();
        apply(&mut initial.attributes);
        let new_values = initial.attributes.get(key).cloned().unwrap_or_default();
        let context = |phase, new_values| -> Result<PropContext> {
            Ok(PropContext {
                phase,
                op,
                key: key.to_string(),
                queue: self.queue()?,
                namespace: self.namespace()?,
                task_id: id.to_string(),
                stable_id: stable.clone(),
                old_values: old_values.clone(),
                new_values,
            })
        };
        self.with_pre_rollback(|| self.run_prop_hook(context(HookPhase::Pre, new_values)?))?;

        // Reload so child `tsk` edits persist, even when the mutation is a no-op.
        let mut task = self.task(TaskIdentifier::Id(id))?;
        apply(&mut task.attributes);
        let final_values = task.attributes.get(key).cloned().unwrap_or_default();
        self.save_task(&task)?;
        self.run_prop_hook(context(HookPhase::Post, final_values)?)
    }

    /// Append a value to a property on a task. If the value is already
    /// present, this is a no-op. Persists both the task tree and the index.
    pub fn add_property_value(
        &self,
        identifier: TaskIdentifier,
        key: &str,
        value: &str,
    ) -> Result<()> {
        self.mutate_property(identifier, key, PropOp::Add, |attributes| {
            let entry = attributes.entry(key.to_string()).or_default();
            if !entry.iter().any(|v| v == value) {
                entry.push(value.to_string());
            }
        })
    }

    /// Replace the entire value list for a property.
    pub fn set_property(
        &self,
        identifier: TaskIdentifier,
        key: &str,
        values: Vec<String>,
    ) -> Result<()> {
        self.mutate_property(identifier, key, PropOp::Set, |attributes| {
            if values.is_empty() {
                attributes.remove(key);
                return;
            }
            attributes.insert(key.to_string(), values.clone());
        })
    }

    /// Remove a single value from a property, or the whole property if
    /// `value` is None.
    pub fn unset_property(
        &self,
        identifier: TaskIdentifier,
        key: &str,
        value: Option<&str>,
    ) -> Result<()> {
        self.mutate_property(identifier, key, PropOp::Unset, |attributes| {
            let Some(value) = value else {
                attributes.remove(key);
                return;
            };
            let Some(values) = attributes.get_mut(key) else {
                return;
            };
            values.retain(|v| v != value);
            if values.is_empty() {
                attributes.remove(key);
            }
        })
    }

    pub fn property_keys(&self) -> Result<Vec<String>> {
        properties::list_keys(&self.repo()?)
    }

    pub fn property_values(&self, key: &str) -> Result<Vec<String>> {
        properties::values_for(&self.repo()?, key)
    }

    /// Find tasks (by human id, scoped to active namespace) that have
    /// `key` set; if `value` is supplied, restricts to entries containing
    /// that value.
    pub fn find_by_property(
        &self,
        key: &str,
        value: Option<&str>,
    ) -> Result<Vec<(Id, StableId, String)>> {
        let repo = self.repo()?;
        let by_stable = ns_reverse(&namespace::read(&repo, &self.namespace()?)?);
        let mut out = Vec::new();
        for stable in properties::find(&repo, key, value)? {
            let Some(&human) = by_stable.get(&stable) else {
                continue;
            };
            out.push((Id(human), stable.clone(), Self::title_for(&repo, &stable)?));
        }
        Ok(out)
    }

    /// Create a new task and place it on the active queue. Runs `pre/index/<op>`
    /// before creating the task (rolling back `refs/tsk/*` on failure) and runs
    /// `post/index/<op>` after the task is committed and queued.
    pub fn create_and_queue(&self, title: String, body: String, end: QueueEnd) -> Result<Task> {
        let op = match end {
            QueueEnd::Top => IndexOp::Push,
            QueueEnd::Bottom => IndexOp::Append,
        };
        let content = Self::task_content(&title, &body);
        let repo = self.repo()?;
        let stable = StableId(repo.blob(content.as_bytes())?.to_string());
        let active_ns = self.namespace()?;
        let queue_name = self.queue()?;
        let existing_id =
            namespace::human_for(&repo, &active_ns, &stable)?.map(|h| Id(h).to_string());

        self.with_pre_rollback(|| {
            self.run_index_hook(IndexContext {
                phase: HookPhase::Pre,
                op,
                queue: queue_name.clone(),
                namespace: active_ns.clone(),
                task_id: existing_id.clone(),
                stable_id: Some(stable.clone()),
                title: Some(title.clone()),
                stdin: content.clone(),
            })
        })?;

        let task = self.new_task(title.clone(), body)?;
        let msg = self.queue_task_message(op.as_str(), task.id, &task.stable)?;
        match end {
            QueueEnd::Top => {
                queue::push_top(&self.repo()?, &queue_name, task.stable.clone(), &msg)?
            }
            QueueEnd::Bottom => {
                queue::push_bottom(&self.repo()?, &queue_name, task.stable.clone(), &msg)?
            }
        }

        self.run_index_hook(IndexContext {
            phase: HookPhase::Post,
            op,
            queue: queue_name,
            namespace: active_ns,
            task_id: Some(task.id.to_string()),
            stable_id: Some(task.stable.clone()),
            title: Some(title),
            stdin: content,
        })?;
        Ok(task)
    }

    pub fn push_task(&self, task: Task) -> Result<()> {
        let op = IndexOp::Push;
        let id = task.id;
        let stable = task.stable.clone();
        let queue_name = self.queue()?;
        let active_ns = self.namespace()?;
        self.with_pre_rollback(|| {
            self.run_index_hook(IndexContext {
                phase: HookPhase::Pre,
                op,
                queue: queue_name.clone(),
                namespace: active_ns.clone(),
                task_id: Some(id.to_string()),
                stable_id: Some(stable.clone()),
                title: Some(task.title.clone()),
                stdin: task.to_string(),
            })
        })?;
        let msg = self.queue_task_message(op.as_str(), id, &stable)?;
        queue::push_top(&self.repo()?, &queue_name, stable.clone(), &msg)?;
        let reloaded = self.task(TaskIdentifier::Id(id))?;
        self.run_index_hook(IndexContext {
            phase: HookPhase::Post,
            op,
            queue: queue_name,
            namespace: active_ns,
            task_id: Some(id.to_string()),
            stable_id: Some(stable),
            title: Some(reloaded.title.clone()),
            stdin: reloaded.to_string(),
        })
    }

    pub fn read_stack(&self) -> Result<Vec<StackEntry>> {
        self.read_queue_stack(&self.queue()?)
    }

    pub fn read_queue_stack(&self, queue_name: &str) -> Result<Vec<StackEntry>> {
        let repo = self.repo()?;
        let by_stable = ns_reverse(&namespace::read(&repo, &self.namespace()?)?);
        let mut out = Vec::new();
        for stable in queue::read(&repo, queue_name)?.index {
            // Skip tasks not visible in the active namespace (different ns owns them).
            let Some(&human) = by_stable.get(&stable) else {
                continue;
            };
            let title = Self::title_for(&repo, &stable)?;
            out.push(StackEntry {
                id: Id(human),
                stable,
                title,
            });
        }
        Ok(out)
    }

    /// Every (human id, stable id, title) bound in the given namespace,
    /// sorted by human id ascending. Independent of any queue.
    pub fn list_namespace_tasks(&self, name: &str) -> Result<Vec<StackEntry>> {
        let repo = self.repo()?;
        let mut out = Vec::new();
        for (human, stable) in namespace::read(&repo, name)?.mapping {
            let title = Self::title_for(&repo, &stable)?;
            out.push(StackEntry {
                id: Id(human),
                stable,
                title,
            });
        }
        Ok(out)
    }

    /// Every open task bound in the active namespace, annotated with queue
    /// index membership. Queue membership is informational here; lifecycle
    /// comes from the task's `status` property.
    pub fn open_tasks(&self) -> Result<Vec<OpenTaskEntry>> {
        let repo = self.repo()?;
        let mut queues_by_stable: BTreeMap<StableId, Vec<String>> = BTreeMap::new();
        for queue_name in queue::list_names(&repo)? {
            for stable in queue::read(&repo, &queue_name)?.index {
                queues_by_stable
                    .entry(stable)
                    .or_default()
                    .push(queue_name.clone());
            }
        }

        let mut out = Vec::new();
        for (human, stable) in namespace::read(&repo, &self.namespace()?)?.mapping {
            let Some(task) = object::read(&repo, &stable)? else {
                continue;
            };
            let is_open = task
                .properties
                .get(STATUS_KEY)
                .is_some_and(|values| values.iter().any(|value| value == STATUS_OPEN));
            if !is_open {
                continue;
            }
            out.push(OpenTaskEntry {
                id: Id(human),
                title: task.title().to_string(),
                queues: queues_by_stable.remove(&stable).unwrap_or_default(),
            });
        }
        Ok(out)
    }

    /// Unique property keys on tasks bound in `name`, sorted alphabetically.
    pub fn namespace_property_keys(&self, name: &str) -> Result<Vec<String>> {
        let repo = self.repo()?;
        let mut keys = BTreeSet::new();
        for (_human, stable) in namespace::read(&repo, name)?.mapping {
            let Some(task) = object::read(&repo, &stable)? else {
                continue;
            };
            keys.extend(task.properties.into_keys());
        }
        Ok(keys.into_iter().collect())
    }

    /// One commit on a tsk ref (task / namespace / queue).
    pub fn log_ref(&self, refname: &str) -> Result<Vec<LogCommit>> {
        let repo = self.repo()?;
        let Ok(r) = repo.find_reference(refname) else {
            return Err(Error::Parse(format!("ref {refname} not found")));
        };
        let Some(target) = r.target() else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let mut current = repo.find_commit(target).ok();
        while let Some(c) = current {
            out.push(LogCommit {
                oid: c.id().to_string(),
                timestamp: c.time().seconds(),
                author: format!(
                    "{} <{}>",
                    c.author().name().unwrap_or(""),
                    c.author().email().unwrap_or("")
                ),
                summary: c.summary().ok().flatten().unwrap_or("").to_string(),
            });
            current = c.parent(0).ok();
        }
        Ok(out)
    }

    pub fn log_hooks(&self) -> Result<Vec<LogCommit>> {
        self.log_ref(hooks::HOOKS_REF)
    }

    pub fn list_hooks(&self) -> Result<Vec<HookEntry>> {
        hooks::list(&self.repo()?, &self.path)
    }

    pub fn read_hook(&self, id: &HookId) -> Result<Option<Vec<u8>>> {
        Ok(hooks::read(&self.repo()?, id)?.map(|(_, bytes)| bytes))
    }

    pub fn create_hook(&self, id: &HookId, script: &[u8]) -> Result<()> {
        let repo = self.repo()?;
        if hooks::read(&repo, id)?.is_some() {
            return Err(Error::Parse(format!(
                "Hook '{id}' already exists. Use `tsk hook edit {id}` to modify it."
            )));
        }
        let msg = format!("create hook {id}");
        let oid = hooks::write(&repo, id, script, &msg)?;
        hooks::trust_hook(&self.path, id, oid)
    }

    pub fn edit_hook(&self, id: &HookId, script: &[u8]) -> Result<()> {
        let repo = self.repo()?;
        if hooks::read(&repo, id)?.is_none() {
            return Err(Error::Parse(format!(
                "Hook '{id}' does not exist. Use `tsk hook create {id}` first."
            )));
        }
        let msg = format!("edit hook {id}");
        let oid = hooks::write(&repo, id, script, &msg)?;
        hooks::trust_hook(&self.path, id, oid)
    }

    pub fn delete_hook(&self, id: &HookId) -> Result<bool> {
        let repo = self.repo()?;
        let msg = format!("delete hook {id}");
        let deleted = hooks::delete(&repo, id, &msg)?;
        let _ = hooks::untrust_hook(&self.path, id)?;
        Ok(deleted)
    }

    pub fn trust_hook(&self, id: &HookId) -> Result<()> {
        let repo = self.repo()?;
        let (oid, _) = hooks::read(&repo, id)?
            .ok_or_else(|| Error::Parse(format!("Hook '{id}' not found")))?;
        hooks::trust_hook(&self.path, id, oid)
    }

    pub fn untrust_hook(&self, id: &HookId) -> Result<bool> {
        hooks::untrust_hook(&self.path, id)
    }

    /// Export multiple tasks as a single concatenated mbox stream.
    /// Each task's full commit chain is emitted in order; the importer
    /// groups them back by stable id.
    pub fn export_tasks(&self, identifiers: &[TaskIdentifier], bind: bool) -> Result<String> {
        let repo = self.repo()?;
        let mut out = String::new();
        for ident in identifiers {
            let (id, stable) = self.resolve(ident.clone())?;
            let opts = patch::ExportOpts {
                bind: if bind {
                    Some((self.namespace()?, id.0))
                } else {
                    None
                },
            };
            out.push_str(&patch::export_task(&repo, &stable, &opts)?);
        }
        Ok(out)
    }

    /// Import tasks from an mbox patch series produced by `export_tasks`.
    /// On `bind=true`, also bind the imported stable id into the active
    /// namespace (reusing the existing human id if already bound).
    pub fn import_task(&self, mbox: &str, bind: bool) -> Result<Vec<ImportOutcome>> {
        let repo = self.repo()?;
        let results = patch::import_mbox(&repo, mbox)?;
        let mut out = Vec::with_capacity(results.len());
        for res in results {
            let bound_human = if bind {
                Some(namespace::ensure_bound(
                    &repo,
                    &self.namespace()?,
                    res.stable.clone(),
                    "import-bind",
                )?)
            } else {
                None
            };
            out.push(ImportOutcome {
                stable: res.stable,
                commits_imported: res.commits_imported,
                bound_human,
            });
        }
        Ok(out)
    }

    /// History of edits to a single task.
    pub fn log_task(&self, identifier: TaskIdentifier) -> Result<Vec<LogCommit>> {
        let (_, stable) = self.resolve(identifier)?;
        self.log_ref(&stable.refname())
    }

    /// Current commit of the enclosing git repo's `HEAD`.
    pub fn head_commit(&self) -> Result<String> {
        Ok(self.repo()?.head()?.peel_to_commit()?.id().to_string())
    }

    /// Current commit of a namespace ref.
    pub fn namespace_head_commit(&self, name: &str) -> Result<String> {
        namespace::validate_name(name)?;
        let repo = self.repo()?;
        let reference = repo
            .find_reference(&namespace::refname(name))
            .map_err(|_| Error::Parse(format!("namespace '{name}' has no ref")))?;
        let target = reference
            .target()
            .ok_or_else(|| Error::Parse(format!("namespace '{name}' has no HEAD")))?;
        Ok(target.to_string())
    }

    /// History of edits to a namespace's tree (id assignments, drops, shares).
    pub fn log_namespace(&self, name: &str) -> Result<Vec<LogCommit>> {
        self.log_ref(&namespace::refname(name))
    }

    /// History of edits to a queue's tree (pushes, drops, inbox moves).
    pub fn log_queue(&self, name: &str) -> Result<Vec<LogCommit>> {
        self.log_ref(&queue::refname(name))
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
    fn gc_refs(&self) -> Result<(CleanReport, BTreeSet<StableId>)> {
        let repo = self.repo()?;
        let task_exists = |s: &StableId| object::exists(&repo, s);
        let mut prop_orphans = 0;
        let mut ghost_bindings = 0;

        // Empty queues + orphan queue index entries.
        let queue_prune = prune_queues(&repo)?;

        // Orphan property index entries.
        for key in properties::list_keys(&repo)? {
            for (stable, _vals) in properties::read(&repo, &key)? {
                if !task_exists(&stable) {
                    properties::set(&repo, &key, &stable, &[], "gc-orphan")?;
                    prop_orphans += 1;
                }
            }
        }

        // Ghost namespace bindings (human → stable with no task ref).
        for ns_name in namespace::list_names(&repo)? {
            let mut ns = namespace::read(&repo, &ns_name)?;
            let before = ns.mapping.len();
            ns.mapping.retain(|_, s| task_exists(s));
            if ns.mapping.len() != before {
                ghost_bindings += before - ns.mapping.len();
                namespace::write(&repo, &ns_name, &ns, "gc-ghost-bindings")?;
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

    /// Flip a task back to `status=open`. By default this also pushes it to
    /// the top of the active queue; callers can opt out when they only want
    /// to update lifecycle state.
    pub fn reopen(&self, identifier: TaskIdentifier, queue_task: bool) -> Result<Id> {
        let initial = self.task(identifier)?;
        let id = initial.id;
        let stable = initial.stable.clone();
        let queue_name = self.queue()?;
        let active_ns = self.namespace()?;
        self.with_pre_rollback(|| {
            self.run_index_hook(IndexContext {
                phase: HookPhase::Pre,
                op: IndexOp::Reopen,
                queue: queue_name.clone(),
                namespace: active_ns.clone(),
                task_id: Some(id.to_string()),
                stable_id: Some(stable.clone()),
                title: Some(initial.title.clone()),
                stdin: String::new(),
            })
        })?;
        let mut task = self.task(TaskIdentifier::Id(id))?;
        task.attributes
            .insert(STATUS_KEY.into(), vec![STATUS_OPEN.into()]);
        self.save_task(&task)?;
        if queue_task {
            let msg = self.queue_task_message("reopen", id, &stable)?;
            queue::push_top(&self.repo()?, &queue_name, stable.clone(), &msg)?;
        }
        self.run_index_hook(IndexContext {
            phase: HookPhase::Post,
            op: IndexOp::Reopen,
            queue: queue_name,
            namespace: active_ns,
            task_id: Some(id.to_string()),
            stable_id: Some(stable),
            title: Some(task.title),
            stdin: String::new(),
        })?;
        Ok(id)
    }

    fn resolve_active_queue_member(&self, identifier: TaskIdentifier) -> Result<(Id, StableId)> {
        let (id, stable) = self.resolve(identifier)?;
        let queue_name = self.queue()?;
        let q = queue::read(&self.repo()?, &queue_name)?;
        if q.index.iter().any(|s| s == &stable) {
            return Ok((id, stable));
        }
        Err(Error::Parse(format!(
            "Task {id} is not on active queue '{queue_name}'"
        )))
    }

    /// Drop a task from the active queue and mark it `status=done`. The
    /// namespace binding is kept so the task remains addressable by its
    /// human id (and discoverable via `tsk prop find status done`); the
    /// task object's commit history is preserved either way.
    pub fn drop(&self, identifier: TaskIdentifier) -> Result<Option<Id>> {
        self.drop_with_closed_on(identifier, None)
    }

    /// Like [`Workspace::drop`], optionally recording the enclosing repo's
    /// `HEAD` commit in `closed-on`.
    pub fn drop_with_closed_on(
        &self,
        identifier: TaskIdentifier,
        closed_on: Option<String>,
    ) -> Result<Option<Id>> {
        let (id, stable) = self.resolve_active_queue_member(identifier)?;
        let initial = self.task(TaskIdentifier::Id(id))?;
        let queue_name = self.queue()?;
        let active_ns = self.namespace()?;
        self.with_pre_rollback(|| {
            self.run_index_hook(IndexContext {
                phase: HookPhase::Pre,
                op: IndexOp::Drop,
                queue: queue_name.clone(),
                namespace: active_ns.clone(),
                task_id: Some(id.to_string()),
                stable_id: Some(stable.clone()),
                title: Some(initial.title.clone()),
                stdin: String::new(),
            })
        })?;
        // Reload so property edits made by pre/index/drop via child `tsk` calls persist.
        let mut task = self.task(TaskIdentifier::Id(id))?;
        let repo = self.repo()?;
        let msg = self.queue_task_message("drop", id, &stable)?;
        queue::remove(&repo, &queue_name, &stable, &msg)?;
        // Flip status=done in the task's tree + index.
        task.attributes
            .insert(STATUS_KEY.into(), vec![STATUS_DONE.into()]);
        if let Some(commit) = closed_on {
            task.attributes.insert(CLOSED_ON_KEY.into(), vec![commit]);
        }
        self.save_task(&task)?;
        self.run_index_hook(IndexContext {
            phase: HookPhase::Post,
            op: IndexOp::Drop,
            queue: queue_name,
            namespace: active_ns,
            task_id: Some(id.to_string()),
            stable_id: Some(stable),
            title: Some(task.title),
            stdin: String::new(),
        })?;
        Ok(Some(id))
    }

    /// Remove a task from the active queue without changing its lifecycle
    /// status or task properties.
    pub fn abandon(&self, identifier: TaskIdentifier) -> Result<Id> {
        let (id, stable) = self.resolve_active_queue_member(identifier)?;
        let initial = self.task(TaskIdentifier::Id(id))?;
        let queue_name = self.queue()?;
        let active_ns = self.namespace()?;
        self.with_pre_rollback(|| {
            self.run_index_hook(IndexContext {
                phase: HookPhase::Pre,
                op: IndexOp::Abandon,
                queue: queue_name.clone(),
                namespace: active_ns.clone(),
                task_id: Some(id.to_string()),
                stable_id: Some(stable.clone()),
                title: Some(initial.title.clone()),
                stdin: String::new(),
            })
        })?;
        let msg = self.queue_task_message("abandon", id, &stable)?;
        queue::remove(&self.repo()?, &queue_name, &stable, &msg)?;
        let reloaded = self.task(TaskIdentifier::Id(id))?;
        self.run_index_hook(IndexContext {
            phase: HookPhase::Post,
            op: IndexOp::Abandon,
            queue: queue_name,
            namespace: active_ns,
            task_id: Some(id.to_string()),
            stable_id: Some(stable),
            title: Some(reloaded.title),
            stdin: String::new(),
        })?;
        Ok(id)
    }

    fn mutate_index<F: FnOnce(&mut Vec<StableId>)>(&self, f: F, msg: &str) -> Result<()> {
        let repo = self.repo()?;
        let active_queue = self.queue()?;
        let mut q = queue::read(&repo, &active_queue)?;
        f(&mut q.index);
        queue::write(&repo, &active_queue, &q, msg)
    }

    fn queue_task_message(&self, action: &str, id: Id, stable: &StableId) -> Result<String> {
        Ok(format!(
            "{} {}-{} {}",
            action,
            self.namespace()?,
            id.0,
            stable
        ))
    }

    pub fn swap_top(&self) -> Result<()> {
        let repo = self.repo()?;
        let queue_name = self.queue()?;
        let active_ns = self.namespace()?;
        let stdin = self.queue_index_stdin(&repo, &queue_name)?;
        self.with_pre_rollback(|| {
            self.run_index_hook(IndexContext {
                phase: HookPhase::Pre,
                op: IndexOp::Swap,
                queue: queue_name.clone(),
                namespace: active_ns.clone(),
                task_id: None,
                stable_id: None,
                title: None,
                stdin,
            })
        })?;
        self.mutate_index(
            |idx| {
                if idx.len() >= 2 {
                    idx.swap(0, 1);
                }
            },
            "swap",
        )?;
        let post_stdin = self.queue_index_stdin(&self.repo()?, &queue_name)?;
        self.run_index_hook(IndexContext {
            phase: HookPhase::Post,
            op: IndexOp::Swap,
            queue: queue_name,
            namespace: active_ns,
            task_id: None,
            stable_id: None,
            title: None,
            stdin: post_stdin,
        })
    }

    fn rotate_top3(&self, third_to_top: bool) -> Result<()> {
        let repo = self.repo()?;
        let queue_name = self.queue()?;
        let active_ns = self.namespace()?;
        let stdin = self.queue_index_stdin(&repo, &queue_name)?;
        let op = if third_to_top {
            IndexOp::Rot
        } else {
            IndexOp::Tor
        };
        self.with_pre_rollback(|| {
            self.run_index_hook(IndexContext {
                phase: HookPhase::Pre,
                op,
                queue: queue_name.clone(),
                namespace: active_ns.clone(),
                task_id: None,
                stable_id: None,
                title: None,
                stdin,
            })
        })?;
        self.mutate_index(
            |idx| {
                if idx.len() >= 3 {
                    if third_to_top {
                        let c = idx.remove(2);
                        idx.insert(0, c);
                    } else {
                        let a = idx.remove(0);
                        idx.insert(2, a);
                    }
                }
            },
            "rotate",
        )?;
        let post_stdin = self.queue_index_stdin(&self.repo()?, &queue_name)?;
        self.run_index_hook(IndexContext {
            phase: HookPhase::Post,
            op,
            queue: queue_name,
            namespace: active_ns,
            task_id: None,
            stable_id: None,
            title: None,
            stdin: post_stdin,
        })
    }

    pub fn rot(&self) -> Result<()> {
        self.rotate_top3(true)
    }

    pub fn tor(&self) -> Result<()> {
        self.rotate_top3(false)
    }

    fn move_in_index(&self, identifier: TaskIdentifier, to_front: bool) -> Result<()> {
        let (id, stable) = self.resolve_active_queue_member(identifier)?;
        let op = if to_front {
            IndexOp::Prioritize
        } else {
            IndexOp::Deprioritize
        };
        let initial = self.task(TaskIdentifier::Id(id))?;
        let queue_name = self.queue()?;
        let active_ns = self.namespace()?;
        self.with_pre_rollback(|| {
            self.run_index_hook(IndexContext {
                phase: HookPhase::Pre,
                op,
                queue: queue_name.clone(),
                namespace: active_ns.clone(),
                task_id: Some(id.to_string()),
                stable_id: Some(stable.clone()),
                title: Some(initial.title.clone()),
                stdin: String::new(),
            })
        })?;
        let msg = self.queue_task_message(op.as_str(), id, &stable)?;
        self.mutate_index(
            |idx| {
                idx.retain(|s| s != &stable);
                if to_front {
                    idx.insert(0, stable.clone());
                } else {
                    idx.push(stable.clone());
                }
            },
            &msg,
        )?;
        let reloaded = self.task(TaskIdentifier::Id(id))?;
        self.run_index_hook(IndexContext {
            phase: HookPhase::Post,
            op,
            queue: queue_name,
            namespace: active_ns,
            task_id: Some(id.to_string()),
            stable_id: Some(stable),
            title: Some(reloaded.title),
            stdin: String::new(),
        })
    }

    pub fn prioritize(&self, identifier: TaskIdentifier) -> Result<()> {
        self.move_in_index(identifier, true)
    }

    pub fn deprioritize(&self, identifier: TaskIdentifier) -> Result<()> {
        self.move_in_index(identifier, false)
    }

    /// Repair calculated state from canonical task data.
    ///
    /// Task bodies own `references` / `referenced-by`; the protected `status`
    /// property owns lifecycle state. Existing calculated properties are
    /// overwritten when they disagree, because they are informational caches.
    /// Status is only inferred from queue membership for legacy tasks that do
    /// not yet have an open/done status value.
    pub fn clean(&self) -> Result<CleanReport> {
        let repo = self.repo()?;
        let active_namespace = self.namespace()?;
        let task_exists = |s: &StableId| object::exists(&repo, s);
        let (mut report, queued) = self.gc_refs()?;

        let bindings = references::binding_map(&repo, task_exists)?;

        let mut tasks = BTreeMap::new();
        let mut inbound: BTreeMap<StableId, BTreeSet<String>> = BTreeMap::new();
        for stable in object::list_all(&repo)? {
            let Some(mut task) = object::read(&repo, &stable)? else {
                continue;
            };
            let source_namespace =
                references::canonical_binding(&bindings, &active_namespace, &stable)
                    .map(|(namespace, _)| namespace)
                    .unwrap_or_else(|| active_namespace.clone());
            let forward_refs = references::linked_refs(&source_namespace, &task.content);
            references::set_calculated_property(
                &mut task.properties,
                properties::REFERENCES_KEY,
                forward_refs.clone(),
            );

            if let Some((source_namespace, source_id)) =
                references::canonical_binding(&bindings, &active_namespace, &stable)
            {
                let source_ref = references::human_ref(&source_namespace, source_id);
                for target_ref in forward_refs {
                    if let Some(target_stable) = references::resolve_human_ref(&repo, &target_ref)?
                    {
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

        for (stable, mut task) in tasks {
            references::set_calculated_property(
                &mut task.properties,
                properties::REFERENCED_BY_KEY,
                inbound.remove(&stable).unwrap_or_default(),
            );
            if properties::update_task(&repo, &stable, &task, "clean-calculated-properties")? {
                report.tasks_repaired += 1;
            }
        }
        Ok(report)
    }

    /// Share a task into another namespace by binding the same stable id to
    /// the next human id in `target_ns`.
    pub fn share(&self, identifier: TaskIdentifier, target_ns: &str) -> Result<u32> {
        let cur = self.namespace()?;
        if target_ns == cur {
            return Err(Error::Parse(
                "Refusing to share a task into its own namespace".into(),
            ));
        }
        namespace::validate_name(target_ns)?;
        let (_, stable) = self.resolve(identifier)?;
        let repo = self.repo()?;
        namespace::assign_id(&repo, target_ns, stable, "share")
    }

    /// Move a task from the active queue's index into `target_queue`'s inbox.
    pub fn assign_to_queue(
        &self,
        identifier: TaskIdentifier,
        target_queue: &str,
    ) -> Result<(String, StableId)> {
        let cur = self.queue()?;
        if target_queue == cur {
            return Err(Error::Parse(
                "Refusing to assign a task to its own queue".into(),
            ));
        }
        queue::validate_name(target_queue)?;
        let (id, stable) = self.resolve_active_queue_member(identifier)?;
        let repo = self.repo()?;
        let key = queue::inbox_key(&cur, id.0);
        let assign_msg = self.queue_task_message("assign", id, &stable)?;
        queue::add_to_inbox(
            &repo,
            target_queue,
            key.clone(),
            stable.clone(),
            &assign_msg,
        )?;
        let assigned_out_msg = self.queue_task_message("assigned-out", id, &stable)?;
        queue::remove(&repo, &cur, &stable, &assigned_out_msg)?;
        Ok((key, stable))
    }

    fn task_has_queue_membership(&self, stable: &StableId) -> Result<bool> {
        let repo = self.repo()?;
        for name in self.list_queues()? {
            let q = queue::read(&repo, &name)?;
            if q.index.iter().any(|s| s == stable) || q.inbox.values().any(|s| s == stable) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn list_inbox(&self) -> Result<Vec<InboxItem>> {
        let repo = self.repo()?;
        let mut out = Vec::new();
        let q = queue::read(&repo, &self.queue()?)?;
        for key in q.inbox_order {
            let Some(stable) = q.inbox.get(&key).cloned() else {
                continue;
            };
            let source_queue = key
                .rsplit_once('-')
                .map(|(s, _)| s.to_string())
                .unwrap_or_else(|| key.clone());
            let title = Self::title_for(&repo, &stable)?;
            out.push(InboxItem {
                key,
                source_queue,
                stable,
                title,
            });
        }
        Ok(out)
    }

    /// Accept an unqueued task into the active queue. This gives unassigned
    /// open tasks the same workflow shape as accepting work from an inbox.
    pub fn accept_unassigned(&self, identifier: TaskIdentifier) -> Result<(Id, StableId)> {
        let (id, stable) = self.resolve(identifier)?;
        if self.task_has_queue_membership(&stable)? {
            return Err(Error::Parse(format!(
                "Task {id} is already assigned to a queue or inbox"
            )));
        }

        let mut task = self.task(TaskIdentifier::Id(id))?;
        task.attributes
            .insert(STATUS_KEY.into(), vec![STATUS_OPEN.into()]);
        self.save_task(&task)?;

        let msg = self.queue_task_message("accept", id, &stable)?;
        queue::push_top(&self.repo()?, &self.queue()?, stable.clone(), &msg)?;
        Ok((id, stable))
    }

    /// Accept an inbox item: bind to a human id in the active namespace
    /// (if not already), and push onto the top of the active queue.
    pub fn accept_inbox(&self, key: &str) -> Result<Id> {
        let repo = self.repo()?;
        let active_queue = self.queue()?;
        let stable = queue::read(&repo, &active_queue)?
            .inbox
            .get(key)
            .cloned()
            .ok_or_else(|| Error::Parse(format!("Inbox item '{key}' not found")))?;
        let human =
            namespace::ensure_bound(&repo, &self.namespace()?, stable.clone(), "accept-bind")?;
        let accept_msg = self.queue_task_message("accept", Id(human), &stable)?;
        queue::take_from_inbox(&repo, &active_queue, key, &accept_msg)?;
        let push_msg = self.queue_task_message("accept-push", Id(human), &stable)?;
        queue::push_top(&repo, &active_queue, stable, &push_msg)?;
        Ok(Id(human))
    }

    /// Reject an inbox item: remove it from the active queue's inbox and
    /// bounce it back to the sender's inbox so they see the return. The
    /// source queue is recovered from the key (`<src>-<seq>`); the return
    /// key is `<active>-<seq>` so each round-trip is uniquely identified.
    pub fn reject_inbox(&self, key: &str) -> Result<()> {
        let repo = self.repo()?;
        let active_queue = self.queue()?;
        let stable = queue::read(&repo, &active_queue)?
            .inbox
            .get(key)
            .cloned()
            .ok_or_else(|| Error::Parse(format!("Inbox item '{key}' not found")))?;
        let reject_msg = format!("reject {key} {stable}");
        let stable = queue::take_from_inbox(&repo, &active_queue, key, &reject_msg)?
            .ok_or_else(|| Error::Parse(format!("Inbox item '{key}' not found")))?;
        if let Some((src, seq)) = key.rsplit_once('-') {
            let cur = active_queue;
            if src != cur {
                let return_key = format!("{cur}-{seq}");
                let return_msg = format!("reject-return {return_key} {stable}");
                queue::add_to_inbox(&repo, src, return_key, stable, &return_msg)?;
            }
        }
        Ok(())
    }

    /// Pull a task from a foreign queue's index into the active queue's
    /// index. Only allowed if the source queue's `can_pull` is true.
    pub fn pull_from_queue(&self, source_queue: &str, identifier: TaskIdentifier) -> Result<Id> {
        let cur = self.queue()?;
        if source_queue == cur {
            return Err(Error::Parse("Source queue equals active queue".into()));
        }
        let repo = self.repo()?;
        let src = queue::read(&repo, source_queue)?;
        if !src.can_pull {
            return Err(Error::Parse(format!(
                "Queue '{source_queue}' has can-pull=false; refusing"
            )));
        }
        let (id, stable) = self.resolve(identifier)?;
        if !src.index.iter().any(|s| s == &stable) {
            return Err(Error::Parse(format!(
                "Task not present in queue '{source_queue}'"
            )));
        }
        let pulled_out_msg = self.queue_task_message("pulled-out", id, &stable)?;
        queue::remove(&repo, source_queue, &stable, &pulled_out_msg)?;
        let pull_msg = self.queue_task_message("pull", id, &stable)?;
        queue::push_top(&repo, &cur, stable.clone(), &pull_msg)?;
        let human = namespace::ensure_bound(&repo, &self.namespace()?, stable, "pull-bind")?;
        Ok(Id(human))
    }

    fn git(&self) -> std::process::Command {
        let mut c = std::process::Command::new("git");
        c.arg("--git-dir").arg(&self.git_dir);
        c
    }

    pub fn configure_git_remote_refspecs(&self, remote: &str) -> Result<()> {
        for (key, value) in [
            (format!("remote.{remote}.push"), "refs/tsk/*:refs/tsk/*"),
            (format!("remote.{remote}.fetch"), "+refs/tsk/*:refs/tsk/*"),
        ] {
            let existing = self.git().args(["config", "--get-all", &key]).output()?;
            if String::from_utf8_lossy(&existing.stdout)
                .lines()
                .any(|l| l.trim() == value)
            {
                continue;
            }
            if !self
                .git()
                .args(["config", "--add", &key, value])
                .status()?
                .success()
            {
                return Err(Error::Parse("git config failed".into()));
            }
        }
        Ok(())
    }

    pub fn git_push(&self, remote: &str) -> Result<()> {
        if !self
            .git()
            .args(["push", remote, "refs/tsk/*:refs/tsk/*"])
            .status()?
            .success()
        {
            return Err(Error::Parse("git push failed".into()));
        }
        Ok(())
    }

    /// Push only the named refs to `remote`. Each ref is sent as its own
    /// `<ref>:<ref>` refspec (no force) so the operation refuses
    /// non-fast-forward updates the same way `git_push` does.
    pub fn git_push_refs(&self, remote: &str, refs: &[String]) -> Result<()> {
        if refs.is_empty() {
            return Ok(());
        }
        let mut cmd = self.git();
        cmd.args(["push", remote]);
        for r in refs {
            cmd.arg(format!("{r}:{r}"));
        }
        if !cmd.status()?.success() {
            return Err(Error::Parse("git push failed".into()));
        }
        Ok(())
    }

    pub fn git_delete_queue(&self, remote: &str, name: &str) -> Result<()> {
        let refname = queue::refname(name);
        if !self
            .git()
            .args(["push", remote, &format!(":{refname}")])
            .status()?
            .success()
        {
            return Err(Error::Parse("git push failed".into()));
        }
        Ok(())
    }

    /// Fetch only the named refs from `remote`, force-updating each. Used
    /// by paths (e.g. `tsk inbox`) that need a single ref refreshed without
    /// the wire cost of a full `git_pull`.
    pub fn git_fetch_refs(&self, remote: &str, refs: &[String]) -> Result<()> {
        if refs.is_empty() {
            return Ok(());
        }
        let mut cmd = self.git();
        cmd.args(["fetch", "--refmap=", remote]);
        for r in refs {
            cmd.arg(format!("+{r}:{r}"));
        }
        if !cmd.status()?.success() {
            return Err(Error::Parse("git fetch failed".into()));
        }
        Ok(())
    }

    /// Refs to push after `assign_to_queue`: the target queue (gained an
    /// inbox entry), the task ref itself (so the receiver can read the
    /// body), and every property index that already references this task.
    pub fn refs_for_assign_out(
        &self,
        target_queue: &str,
        stable: &StableId,
    ) -> Result<Vec<String>> {
        let repo = self.repo()?;
        let mut refs = vec![queue::refname(target_queue), stable.refname()];
        refs.extend(Self::property_refs_for_task(&repo, stable)?);
        Ok(refs)
    }

    // Share index discovery without changing each transfer's leading refs.
    fn property_refs_for_task(repo: &Repository, stable: &StableId) -> Result<Vec<String>> {
        let mut refs = Vec::new();
        for key in properties::list_keys(repo)? {
            let entries = properties::read(repo, &key)?;
            if entries.contains_key(stable) {
                refs.push(properties::refname(&key));
            }
        }
        Ok(refs)
    }

    /// Refs to push after `accept_inbox`: the active queue (entry moved
    /// from inbox to index) and the active namespace (the receiver may have
    /// allocated a new human id binding the accepted task).
    pub fn refs_for_accept_inbox(&self) -> Result<Vec<String>> {
        Ok(vec![
            queue::refname(&self.queue()?),
            namespace::refname(&self.namespace()?),
        ])
    }

    /// Refs to push after accepting an unqueued task: the active queue,
    /// namespace binding, task object, and property indices containing it.
    pub fn refs_for_accept_unassigned(&self, stable: &StableId) -> Result<Vec<String>> {
        let repo = self.repo()?;
        let mut refs = vec![
            queue::refname(&self.queue()?),
            namespace::refname(&self.namespace()?),
            stable.refname(),
        ];
        refs.extend(Self::property_refs_for_task(&repo, stable)?);
        Ok(refs)
    }

    /// Refs to push after `reject_inbox`: the active queue (entry left the
    /// inbox) and the source queue (entry was bounced back into its inbox).
    pub fn refs_for_reject_inbox(&self, source_queue: &str) -> Result<Vec<String>> {
        Ok(vec![
            queue::refname(&self.queue()?),
            queue::refname(source_queue),
        ])
    }

    /// Refs to fetch before listing the inbox: just the active queue.
    pub fn refs_for_inbox_pull(&self) -> Result<Vec<String>> {
        Ok(vec![queue::refname(&self.queue()?)])
    }

    /// Fetch into a non-clobbering shadow namespace, then reconcile each
    /// task ref under the chosen strategy (default `merge`). Non-task refs
    /// (namespaces/queues/property indices) still force-update from the
    /// remote — better merging for those is tracked separately.
    pub fn git_pull_with_strategy(
        &self,
        remote: &str,
        strategy: merge::Strategy,
    ) -> Result<merge::PullOutcome> {
        let repo = self.repo()?;
        let old_shadow_queues = queue_shadow_names(&repo, remote)?;
        // `--refmap=` disables the remote's configured fetch refspec so our
        // explicit refspec is the *only* one applied; otherwise git also
        // performs the configured `+refs/tsk/*:refs/tsk/*` mapping and
        // clobbers local task refs before we get a chance to reconcile.
        let refspec = format!("+refs/tsk/*:{}{remote}/*", merge::FETCH_PREFIX);
        if !self
            .git()
            .args(["fetch", "--prune", "--refmap=", remote])
            .arg(&refspec)
            .status()?
            .success()
        {
            return Err(Error::Parse("git fetch failed".into()));
        }
        let new_shadow_queues = queue_shadow_names(&repo, remote)?;
        let deleted_queues = old_shadow_queues
            .difference(&new_shadow_queues)
            .cloned()
            .collect::<BTreeSet<_>>();
        let tasks =
            merge::reconcile_task_refs_in_namespace(&repo, remote, &self.namespace()?, strategy)?;
        let namespaces = merge::reconcile_namespace_refs(&repo, remote)?;
        let queues = merge::reconcile_queue_refs_with_deletions(&repo, remote, &deleted_queues)?;
        merge::fast_forward_non_task_refs(&repo, remote)?;
        let active = self.queue()?;
        if active != queue::DEFAULT_QUEUE && repo.find_reference(&queue::refname(&active)).is_err()
        {
            self.switch_queue(queue::DEFAULT_QUEUE)?;
        }
        Ok(merge::PullOutcome {
            tasks,
            namespaces,
            queues,
        })
    }
}

fn queue_shadow_names(repo: &Repository, remote: &str) -> Result<BTreeSet<String>> {
    let prefix = format!("{}queues/", merge::fetched_prefix(remote));
    let mut names = BTreeSet::new();
    for r in repo.references_glob(&format!("{prefix}*"))? {
        let r = r?;
        if let Ok(name) = r.name()
            && let Some(rest) = name.strip_prefix(prefix.as_str())
        {
            names.insert(rest.to_string());
        }
    }
    Ok(names)
}

/// `stable → human` reverse of a namespace mapping for O(log n) visibility checks.
fn ns_reverse(ns: &namespace::Namespace) -> BTreeMap<StableId, u32> {
    ns.mapping.iter().map(|(h, s)| (s.clone(), *h)).collect()
}

pub fn find_git_dir(start: &std::path::Path) -> Option<PathBuf> {
    let repo = Repository::discover(start).ok()?;
    let git_dir = repo.path();
    Some(
        git_dir
            .canonicalize()
            .unwrap_or_else(|_| git_dir.to_path_buf()),
    )
}

fn validate_remote_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::Parse("Remote name cannot be empty".into()));
    }
    if !Remote::is_valid_name(name) {
        return Err(Error::Parse(format!(
            "Remote '{name}' is not a valid git remote name"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;

    fn run_git_init(p: &std::path::Path) {
        let s = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main", "--object-format=sha1"])
            .current_dir(p)
            .status()
            .unwrap();
        assert!(s.success());
        let _ = std::process::Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(p)
            .status();
        let _ = std::process::Command::new("git")
            .args(["config", "user.email", "t@e"])
            .current_dir(p)
            .status();
    }

    fn fresh_workspace() -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        run_git_init(dir.path());
        Workspace::init(dir.path().to_path_buf()).unwrap();
        let ws = Workspace::from_path(dir.path().to_path_buf()).unwrap();
        (dir, ws)
    }

    fn corrupt_task_properties(
        ws: &Workspace,
        stable: &StableId,
        message: &str,
        mutate: impl FnOnce(&mut BTreeMap<String, Vec<String>>),
    ) {
        let repo = ws.repo().unwrap();
        let mut obj = object::read(&repo, stable).unwrap().unwrap();
        mutate(&mut obj.properties);
        properties::update_task(&repo, stable, &obj, message).unwrap();
    }

    fn remove_task_property(ws: &Workspace, stable: &StableId, key: &str) {
        corrupt_task_properties(ws, stable, &format!("corrupt-remove-{key}"), |properties| {
            properties.remove(key);
        });
    }

    fn set_task_property(ws: &Workspace, stable: &StableId, key: &str, values: Vec<String>) {
        corrupt_task_properties(ws, stable, &format!("corrupt-set-{key}"), |properties| {
            properties.insert(key.into(), values);
        });
    }

    #[test]
    fn scoped_transfer_refs() {
        let (_dir, ws) = fresh_workspace();
        ws.switch_namespace("reviewer").unwrap();
        ws.switch_queue("source").unwrap();
        let task = ws.new_task("transfer task".into(), "".into()).unwrap();
        let other = ws.new_task("unrelated task".into(), "".into()).unwrap();
        let repo = ws.repo().unwrap();

        // Ref scope follows index membership, even when task properties differ.
        for key in ["zeta", "alpha"] {
            properties::set(&repo, key, &task.stable, &["value".into()], "test").unwrap();
        }
        properties::set(&repo, "unrelated", &other.stable, &["value".into()], "test").unwrap();
        let property_refs = [
            "refs/tsk/properties/alpha".to_string(),
            "refs/tsk/properties/status".to_string(),
            "refs/tsk/properties/zeta".to_string(),
        ];
        let mut assigned = vec!["refs/tsk/queues/target".to_string(), task.stable.refname()];
        assigned.extend(property_refs.clone());
        assert_eq!(
            ws.refs_for_assign_out("target", &task.stable).unwrap(),
            assigned
        );

        let mut accepted = vec![
            "refs/tsk/queues/source".to_string(),
            "refs/tsk/namespaces/reviewer".to_string(),
            task.stable.refname(),
        ];
        accepted.extend(property_refs);
        assert_eq!(
            ws.refs_for_accept_unassigned(&task.stable).unwrap(),
            accepted
        );

        // Both callers propagate unreadable indices rather than send partial scope.
        repo.reference(
            "refs/tsk/properties/broken",
            repo.blob(b"not a commit").unwrap(),
            true,
            "test",
        )
        .unwrap();
        assert!(ws.refs_for_assign_out("target", &task.stable).is_err());
        assert!(ws.refs_for_accept_unassigned(&task.stable).is_err());
    }

    #[test]
    fn content_normalization_at_birth() {
        for (body, expected) in [
            ("", "title"),
            (" \t\n", "title\n\n"),
            (" \n body text \t\n", "title\n\nbody text"),
            (" \n needs [> child <] \t\n", "title\n\nneeds [> child <]"),
        ] {
            let (_d, ws) = fresh_workspace();
            let task = ws.new_task(" \t title \n".into(), body.into()).unwrap();
            let repo = ws.repo().unwrap();
            let obj = object::read(&repo, &task.stable).unwrap().unwrap();

            assert_eq!(obj.content, expected.replace("[> child <]", "[[tsk-2]]"));
            assert_eq!(
                task.stable.0,
                repo.blob(expected.as_bytes()).unwrap().to_string()
            );
            let duplicate = ws.new_task("title".into(), body.into()).unwrap();
            assert_eq!(duplicate.id, task.id);
            assert_eq!(duplicate.stable, task.stable);
        }
    }

    #[test]
    fn content_normalization_on_save() {
        for (body, expected) in [
            ("", "edited"),
            (" \t\n", "edited\n\n"),
            (" \n body text \t\n", "edited\n\nbody text"),
        ] {
            let (_d, ws) = fresh_workspace();
            let mut task = ws.new_task("birth".into(), "".into()).unwrap();
            let stable = task.stable.clone();
            task.title = " \t edited \n".into();
            task.body = body.into();

            let outcome = ws.save_task_with_outcome(&task).unwrap();
            assert!(outcome.wrote);
            assert!(outcome.created_dependencies.is_empty());
            let repo = ws.repo().unwrap();
            let obj = object::read(&repo, &stable).unwrap().unwrap();
            assert_eq!(obj.content, expected);
            assert_eq!(ws.task(TaskIdentifier::Id(task.id)).unwrap().stable, stable);
            assert!(!ws.save_task_with_outcome(&task).unwrap().wrote);
        }
    }

    #[test]
    fn queued_content_and_pre_hook() {
        for (end, op) in [(QueueEnd::Top, "push"), (QueueEnd::Bottom, "append")] {
            for (body, expected) in [
                ("", "title"),
                (" \t\n", "title\n\n"),
                (" \n body text \t\n", "title\n\nbody text"),
                (" \n needs [> child <] \t\n", "title\n\nneeds [> child <]"),
            ] {
                let (_dir, ws) = fresh_workspace();
                let hook = HookId::parse(&format!("pre/index/{op}")).unwrap();
                ws.create_hook(
                    &hook,
                    b"#!/bin/sh\n[ -e \"$TSK_ROOT/pre-content\" ] && exit 0\ncat > \"$TSK_ROOT/pre-content\"\nprintf '%s' \"$TSK_STABLE_ID\" > \"$TSK_ROOT/pre-stable\"\n",
                )
                .unwrap();

                let task = ws
                    .create_and_queue(" \t title \n".into(), body.into(), end)
                    .unwrap();
                assert_eq!(
                    std::fs::read_to_string(ws.git_dir.join("pre-content")).unwrap(),
                    expected
                );
                assert_eq!(
                    std::fs::read_to_string(ws.git_dir.join("pre-stable")).unwrap(),
                    task.stable.0
                );
                let repo = ws.repo().unwrap();
                assert_eq!(
                    task.stable.0,
                    repo.blob(expected.as_bytes()).unwrap().to_string()
                );
                let obj = object::read(&repo, &task.stable).unwrap().unwrap();
                assert_eq!(obj.content, expected.replace("[> child <]", "[[tsk-2]]"));
                assert!(ws.read_stack().unwrap().iter().any(|e| e.id == task.id));
            }
        }
    }

    #[test]
    fn push_list_drop_round_trip() {
        let (_d, ws) = fresh_workspace();
        let t1 = ws.new_task("first".into(), "body 1".into()).unwrap();
        let id1 = t1.id;
        ws.push_task(t1).unwrap();
        let t2 = ws.new_task("second".into(), "".into()).unwrap();
        let id2 = t2.id;
        ws.push_task(t2).unwrap();
        let stack = ws.read_stack().unwrap();
        assert_eq!(
            stack.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![id2, id1]
        );
        let read = ws.task(TaskIdentifier::Id(id1)).unwrap();
        assert_eq!(read.title, "first");
        assert_eq!(read.body, "body 1");
        let dropped = ws.drop(TaskIdentifier::Id(id1)).unwrap();
        assert_eq!(dropped, Some(id1));
        let stack = ws.read_stack().unwrap();
        assert_eq!(stack.iter().map(|e| e.id).collect::<Vec<_>>(), vec![id2]);
    }

    #[test]
    fn id_allocation_monotonic_across_drops() {
        let (_d, ws) = fresh_workspace();
        let t1 = ws.new_task("a".into(), "".into()).unwrap();
        let id1 = t1.id;
        ws.push_task(t1).unwrap();
        ws.drop(TaskIdentifier::Id(id1)).unwrap();
        let t2 = ws.new_task("b".into(), "".into()).unwrap();
        assert_eq!(t2.id.0, id1.0 + 1, "ids must not be reused after drop");
    }

    #[test]
    fn edit_appends_history() {
        let (_d, ws) = fresh_workspace();
        let t = ws.new_task("v1".into(), "body".into()).unwrap();
        let id = t.id;
        let stable = t.stable.clone();
        ws.push_task(t).unwrap();
        let mut t = ws.task(TaskIdentifier::Id(id)).unwrap();
        t.title = "v2".into();
        ws.save_task(&t).unwrap();
        let read = ws.task(TaskIdentifier::Id(id)).unwrap();
        assert_eq!(read.title, "v2");
        assert_eq!(read.stable, stable, "stable id must not change on edit");
        let repo = ws.repo().unwrap();
        let head = repo
            .find_reference(&stable.refname())
            .unwrap()
            .target()
            .unwrap();
        let commit = repo.find_commit(head).unwrap();
        assert_eq!(commit.parent_count(), 1);
    }

    #[test]
    fn save_task_calculates_forward_and_backward_references() {
        let (_d, ws) = fresh_workspace();
        let target = ws.new_task("target".into(), "".into()).unwrap();
        let target_id = target.id;
        ws.push_task(target).unwrap();
        let source = ws
            .new_task("source".into(), "depends on [[tsk-1]]".into())
            .unwrap();
        let source_id = source.id;
        ws.push_task(source).unwrap();

        let source = ws.task(TaskIdentifier::Id(source_id)).unwrap();
        assert_eq!(
            source.attributes.get(properties::REFERENCES_KEY),
            Some(&vec!["[[tsk-1]]".to_string()])
        );
        let target = ws.task(TaskIdentifier::Id(target_id)).unwrap();
        assert_eq!(
            target.attributes.get(properties::REFERENCED_BY_KEY),
            Some(&vec!["[[tsk-2]]".to_string()])
        );
        assert_eq!(
            ws.find_by_property(properties::REFERENCES_KEY, Some("[[tsk-1]]"))
                .unwrap()
                .into_iter()
                .map(|(id, _, _)| id)
                .collect::<Vec<_>>(),
            vec![source_id]
        );

        let mut source = ws.task(TaskIdentifier::Id(source_id)).unwrap();
        source.body = "no links now".into();
        ws.save_task(&source).unwrap();
        let source = ws.task(TaskIdentifier::Id(source_id)).unwrap();
        assert!(!source.attributes.contains_key(properties::REFERENCES_KEY));
        let target = ws.task(TaskIdentifier::Id(target_id)).unwrap();
        assert!(
            !target
                .attributes
                .contains_key(properties::REFERENCED_BY_KEY)
        );
    }

    #[test]
    fn prop_commands_cannot_mutate_protected_properties() {
        let (_d, ws) = fresh_workspace();
        let task = ws.new_task("task".into(), "".into()).unwrap();
        let id = task.id;

        for key in properties::PROTECTED_KEYS {
            let err = ws
                .set_property(TaskIdentifier::Id(id), key, vec!["x".into()])
                .expect_err("protected property should reject user mutation");
            assert!(
                format!("{err}").contains("managed by tsk"),
                "unexpected error for {key}: {err}"
            );
        }
        assert!(
            ws.add_property_value(TaskIdentifier::Id(id), properties::REFERENCES_KEY, "tsk-99")
                .is_err()
        );
        assert!(
            ws.unset_property(TaskIdentifier::Id(id), properties::REFERENCED_BY_KEY, None)
                .is_err()
        );
    }

    #[test]
    fn new_task_expands_dependency_placeholders() {
        let (_d, ws) = fresh_workspace();
        let parent = ws
            .new_task("parent".into(), "blocked by [> child task <]".into())
            .unwrap();
        assert_eq!(parent.id, Id(1));
        assert_eq!(parent.body, "blocked by [[tsk-2]]");
        assert_eq!(
            parent.attributes.get(properties::DEPENDS_ON_KEY),
            Some(&vec!["[[tsk-2]]".to_string()])
        );
        assert_eq!(
            parent.attributes.get(properties::REFERENCES_KEY),
            Some(&vec!["[[tsk-2]]".to_string()])
        );

        let child = ws.task(TaskIdentifier::Id(Id(2))).unwrap();
        assert_eq!(child.title, "child task");
        assert_eq!(
            child.attributes.get(properties::BLOCKS_KEY),
            Some(&vec!["[[tsk-1]]".to_string()])
        );
        assert_eq!(
            child.attributes.get(properties::REFERENCED_BY_KEY),
            Some(&vec!["[[tsk-1]]".to_string()])
        );
    }

    #[test]
    fn save_task_expands_dependency_placeholders() {
        let (_d, ws) = fresh_workspace();
        let parent = ws.new_task("parent".into(), "".into()).unwrap();
        let parent_id = parent.id;
        ws.push_task(parent).unwrap();

        let mut parent = ws.task(TaskIdentifier::Id(parent_id)).unwrap();
        parent.body = "needs [> prerequisite <] first".into();
        ws.save_task(&parent).unwrap();

        let parent = ws.task(TaskIdentifier::Id(parent_id)).unwrap();
        assert_eq!(parent.body, "needs [[tsk-2]] first");
        assert_eq!(
            parent.attributes.get(properties::DEPENDS_ON_KEY),
            Some(&vec!["[[tsk-2]]".to_string()])
        );
        let child = ws.task(TaskIdentifier::Id(Id(2))).unwrap();
        assert_eq!(child.title, "prerequisite");
        assert_eq!(
            child.attributes.get(properties::BLOCKS_KEY),
            Some(&vec!["[[tsk-1]]".to_string()])
        );
    }

    #[test]
    fn save_task_outcome_reports_created_dependencies() {
        let (_d, ws) = fresh_workspace();
        let parent = ws.new_task("parent".into(), "".into()).unwrap();
        let parent_id = parent.id;
        ws.push_task(parent).unwrap();

        let mut parent = ws.task(TaskIdentifier::Id(parent_id)).unwrap();
        parent.body = "needs [> prerequisite <] first".into();
        let outcome = ws.save_task_with_outcome(&parent).unwrap();

        assert!(outcome.wrote);
        assert_eq!(
            outcome.created_dependencies,
            vec![CreatedDependency {
                task_ref: "[[tsk-2]]".to_string(),
                title: "prerequisite".to_string(),
            }]
        );

        let parent = ws.task(TaskIdentifier::Id(parent_id)).unwrap();
        let outcome = ws.save_task_with_outcome(&parent).unwrap();
        assert!(!outcome.wrote);
        assert!(outcome.created_dependencies.is_empty());
    }

    #[test]
    fn clean_repairs_calculated_reference_properties() {
        let (_d, ws) = fresh_workspace();
        let target = ws.new_task("target".into(), "".into()).unwrap();
        let target_id = target.id;
        let target_stable = target.stable.clone();
        ws.push_task(target).unwrap();
        let source = ws
            .new_task("source".into(), "depends on [[tsk-1]]".into())
            .unwrap();
        let source_id = source.id;
        let source_stable = source.stable.clone();
        ws.push_task(source).unwrap();
        let stale = ws.new_task("stale".into(), "".into()).unwrap();
        let stale_id = stale.id;
        let stale_stable = stale.stable.clone();
        ws.push_task(stale).unwrap();

        remove_task_property(&ws, &source_stable, properties::REFERENCES_KEY);
        remove_task_property(&ws, &target_stable, properties::REFERENCED_BY_KEY);
        set_task_property(
            &ws,
            &stale_stable,
            properties::REFERENCED_BY_KEY,
            vec!["[[tsk-2]]".into()],
        );

        let report = ws.clean().unwrap();
        assert_eq!(report.queue_entries_pruned, 0);
        assert_eq!(report.tasks_repaired, 3);

        let source = ws.task(TaskIdentifier::Id(source_id)).unwrap();
        assert_eq!(
            source.attributes.get(properties::REFERENCES_KEY),
            Some(&vec!["[[tsk-1]]".to_string()])
        );
        let target = ws.task(TaskIdentifier::Id(target_id)).unwrap();
        assert_eq!(
            target.attributes.get(properties::REFERENCED_BY_KEY),
            Some(&vec!["[[tsk-2]]".to_string()])
        );
        let stale = ws.task(TaskIdentifier::Id(stale_id)).unwrap();
        assert!(!stale.attributes.contains_key(properties::REFERENCED_BY_KEY));
        assert_eq!(ws.clean().unwrap(), CleanReport::default());
    }

    #[test]
    fn clean_preserves_status_as_lifecycle_authority() {
        let (_d, ws) = fresh_workspace();
        let open_unqueued = ws.new_task("open unqueued".into(), "".into()).unwrap();
        let open_unqueued_id = open_unqueued.id;
        ws.push_task(open_unqueued).unwrap();
        ws.abandon(TaskIdentifier::Id(open_unqueued_id)).unwrap();
        let done_queued = ws.new_task("done queued".into(), "".into()).unwrap();
        let done_queued_id = done_queued.id;
        let done_queued_stable = done_queued.stable.clone();
        ws.push_task(done_queued).unwrap();
        set_task_property(
            &ws,
            &done_queued_stable,
            STATUS_KEY,
            vec![STATUS_DONE.into()],
        );

        let report = ws.clean().unwrap();
        assert_eq!(report.queue_entries_pruned, 0);
        assert_eq!(report.tasks_repaired, 0);
        assert_eq!(
            ws.task(TaskIdentifier::Id(open_unqueued_id))
                .unwrap()
                .attributes
                .get(STATUS_KEY),
            Some(&vec![STATUS_OPEN.to_string()])
        );
        assert_eq!(
            ws.task(TaskIdentifier::Id(done_queued_id))
                .unwrap()
                .attributes
                .get(STATUS_KEY),
            Some(&vec![STATUS_DONE.to_string()])
        );
        assert_eq!(
            ws.open_tasks()
                .unwrap()
                .into_iter()
                .map(|entry| entry.id)
                .collect::<Vec<_>>(),
            vec![open_unqueued_id]
        );
    }

    #[test]
    fn clean_still_prunes_orphan_queue_entries() {
        let (_d, ws) = fresh_workspace();
        let repo = ws.repo().unwrap();
        let orphan = StableId("0".repeat(40));
        queue::push_top(&repo, "tsk", orphan, "orphan-push").unwrap();

        let report = ws.clean().unwrap();
        assert_eq!(report.queue_entries_pruned, 1);
        assert_eq!(report.tasks_repaired, 0);
        assert!(queue::read(&repo, "tsk").unwrap().index.is_empty());
    }

    #[test]
    fn share_to_other_namespace() {
        let (_d, ws) = fresh_workspace();
        let t = ws.new_task("shared".into(), "".into()).unwrap();
        let id_in_tsk = t.id;
        let stable = t.stable.clone();
        ws.push_task(t).unwrap();
        let h = ws.share(TaskIdentifier::Id(id_in_tsk), "alpha").unwrap();
        ws.switch_namespace("alpha").unwrap();
        let task_in_alpha = ws.task(TaskIdentifier::Id(Id(h))).unwrap();
        assert_eq!(task_in_alpha.stable, stable);
        assert_eq!(task_in_alpha.title, "shared");
    }

    #[test]
    fn assign_moves_to_target_inbox() {
        let (_d, ws) = fresh_workspace();
        ws.create_queue("review", None).unwrap();
        let t = ws.new_task("for review".into(), "".into()).unwrap();
        let id = t.id;
        ws.push_task(t).unwrap();
        let key = ws
            .assign_to_queue(TaskIdentifier::Id(id), "review")
            .unwrap()
            .0;
        let stack = ws.read_stack().unwrap();
        assert!(stack.is_empty());
        ws.switch_queue("review").unwrap();
        let inbox = ws.list_inbox().unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].key, key);
        let accepted = ws.accept_inbox(&key).unwrap();
        assert_eq!(accepted.0, id.0);
        let stack = ws.read_stack().unwrap();
        assert_eq!(stack.len(), 1);
    }

    #[test]
    fn reject_returns_to_source_inbox() {
        let (_d, ws) = fresh_workspace();
        ws.create_queue("review", None).unwrap();
        let t = ws.new_task("bounce me".into(), "".into()).unwrap();
        let id = t.id;
        let stable = t.stable.clone();
        ws.push_task(t).unwrap();
        let assign_key = ws
            .assign_to_queue(TaskIdentifier::Id(id), "review")
            .unwrap()
            .0;
        ws.switch_queue("review").unwrap();
        ws.reject_inbox(&assign_key).unwrap();
        let inbox_here = ws.list_inbox().unwrap();
        assert!(
            inbox_here.is_empty(),
            "rejected item must leave receiver inbox"
        );
        ws.switch_queue("tsk").unwrap();
        let returned = ws.list_inbox().unwrap();
        assert_eq!(returned.len(), 1, "rejected item must land in sender inbox");
        assert_eq!(returned[0].source_queue, "review");
        assert_eq!(returned[0].stable, stable);
    }

    #[test]
    fn pull_only_when_can_pull() {
        let (_d, ws) = fresh_workspace();
        ws.create_queue("private", Some(false)).unwrap();
        ws.switch_queue("private").unwrap();
        let t = ws.new_task("private task".into(), "".into()).unwrap();
        let id = t.id;
        ws.push_task(t).unwrap();
        ws.switch_queue("tsk").unwrap();
        let r = ws.pull_from_queue("private", TaskIdentifier::Id(id));
        assert!(r.is_err(), "pull from can-pull=false queue must fail");
        ws.set_queue_can_pull("private", true).unwrap();
        let pulled = ws
            .pull_from_queue("private", TaskIdentifier::Id(id))
            .unwrap();
        assert_eq!(pulled.0, id.0);
        let stack = ws.read_stack().unwrap();
        assert_eq!(stack.len(), 1);
    }

    #[test]
    fn set_queue_can_pull_updates_existing_queue() {
        let (_d, ws) = fresh_workspace();
        ws.create_queue("review", Some(false)).unwrap();
        let repo = ws.repo().unwrap();
        assert!(!queue::read(&repo, "review").unwrap().can_pull);

        ws.set_queue_can_pull("review", true).unwrap();
        assert!(queue::read(&repo, "review").unwrap().can_pull);

        ws.set_queue_can_pull("review", false).unwrap();
        assert!(!queue::read(&repo, "review").unwrap().can_pull);
    }

    #[test]
    fn delete_queue_refuses_default_queue() {
        let (_d, ws) = fresh_workspace();
        let t = ws.new_task("default task".into(), "".into()).unwrap();
        ws.push_task(t).unwrap();

        let err = ws
            .delete_queue(queue::DEFAULT_QUEUE)
            .expect_err("default queue deletion must fail");
        assert!(
            format!("{err}").contains("Refusing to delete default queue"),
            "unexpected error: {err}"
        );

        let repo = ws.repo().unwrap();
        assert!(
            repo.find_reference(&queue::refname(queue::DEFAULT_QUEUE))
                .is_ok()
        );
        assert_eq!(ws.queue().unwrap(), queue::DEFAULT_QUEUE);
        assert_eq!(ws.read_stack().unwrap().len(), 1);
    }

    #[test]
    fn delete_queue_returns_false_for_missing_queue() {
        let (_d, ws) = fresh_workspace();

        assert!(!ws.delete_queue("missing").unwrap());
        assert!(!ws.delete_queue("missing").unwrap());
        assert_eq!(ws.queue().unwrap(), queue::DEFAULT_QUEUE);
        assert!(
            ws.repo()
                .unwrap()
                .find_reference(&queue::refname("missing"))
                .is_err()
        );
    }

    #[test]
    fn delete_active_queue_falls_back_to_default_selector() {
        let (_d, ws) = fresh_workspace();
        ws.create_queue("review", None).unwrap();
        ws.switch_queue("review").unwrap();
        assert_eq!(ws.queue().unwrap(), "review");

        assert!(ws.delete_queue("review").unwrap());

        let repo = ws.repo().unwrap();
        assert!(repo.find_reference(&queue::refname("review")).is_err());
        assert_eq!(ws.queue().unwrap(), queue::DEFAULT_QUEUE);
        assert_eq!(
            std::fs::read_to_string(ws.path.join(QUEUE_FILE)).unwrap(),
            queue::DEFAULT_QUEUE
        );
    }

    #[test]
    fn delete_queue_rejects_invalid_name() {
        let (_d, ws) = fresh_workspace();
        ws.create_queue("review", None).unwrap();

        let err = ws
            .delete_queue("bad/name")
            .expect_err("invalid queue name must fail");
        assert!(
            format!("{err}").contains("Queue 'bad/name'"),
            "unexpected error: {err}"
        );
        assert!(
            ws.repo()
                .unwrap()
                .find_reference(&queue::refname("review"))
                .is_ok()
        );
    }

    #[test]
    fn delete_queue_does_not_delete_tasks_namespaces_or_properties() {
        let (_d, ws) = fresh_workspace();
        ws.create_queue("review", None).unwrap();
        ws.create_queue("other", None).unwrap();
        ws.switch_queue("review").unwrap();

        let t = ws.new_task("keep refs".into(), "".into()).unwrap();
        let id = t.id;
        let stable = t.stable.clone();
        ws.push_task(t).unwrap();
        ws.set_property(TaskIdentifier::Id(id), "priority", vec!["high".to_string()])
            .unwrap();

        assert!(ws.delete_queue("review").unwrap());

        let repo = ws.repo().unwrap();
        assert!(repo.find_reference(&queue::refname("review")).is_err());
        assert!(repo.find_reference(&queue::refname("other")).is_ok());
        assert!(repo.find_reference(&stable.refname()).is_ok());
        assert_eq!(
            namespace::human_for(&repo, "tsk", &stable).unwrap(),
            Some(id.0)
        );
        assert_eq!(
            properties::read(&repo, "priority")
                .unwrap()
                .get(&stable)
                .cloned(),
            Some(vec!["high".to_string()])
        );
    }

    #[test]
    fn list_namespace_tasks_shows_all_bindings_including_dropped() {
        let (_d, ws) = fresh_workspace();
        let t1 = ws.new_task("alpha".into(), "".into()).unwrap();
        let id1 = t1.id;
        ws.push_task(t1).unwrap();
        let t2 = ws.new_task("beta".into(), "".into()).unwrap();
        let id2 = t2.id;
        ws.push_task(t2).unwrap();
        // Dropped tasks keep their namespace binding (per status property design).
        ws.drop(TaskIdentifier::Id(id1)).unwrap();

        let listed = ws.list_namespace_tasks("tsk").unwrap();
        let ids: Vec<_> = listed.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![id1, id2]);
        let titles: Vec<_> = listed.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, vec!["alpha", "beta"]);
    }

    #[test]
    fn log_task_walks_commit_chain_newest_first() {
        let (_d, ws) = fresh_workspace();
        let t = ws.new_task("v1".into(), "".into()).unwrap();
        let id = t.id;
        let stable = t.stable.clone();
        ws.push_task(t).unwrap();

        // Two edits (each appends a commit).
        let mut t = ws.task(TaskIdentifier::Id(id)).unwrap();
        t.title = "v2".into();
        ws.save_task(&t).unwrap();
        let mut t = ws.task(TaskIdentifier::Id(id)).unwrap();
        t.title = "v3".into();
        ws.save_task(&t).unwrap();

        let log = ws.log_task(TaskIdentifier::Id(id)).unwrap();
        // create + 2 edits = 3 commits.
        assert_eq!(log.len(), 3);
        // Newest first.
        assert_eq!(log[0].summary, "edit");
        assert_eq!(log[1].summary, "edit");
        assert_eq!(log[2].summary, format!("create tsk-{} {}", id.0, stable));
    }

    #[test]
    fn log_namespace_walks_id_assignments() {
        let (_d, ws) = fresh_workspace();
        let t1 = ws.new_task("a".into(), "".into()).unwrap();
        let s1 = t1.stable.clone();
        ws.push_task(t1).unwrap();
        let t2 = ws.new_task("b".into(), "".into()).unwrap();
        let s2 = t2.stable.clone();
        ws.push_task(t2).unwrap();

        let log = ws.log_namespace("tsk").unwrap();
        // Two id-assignments.
        assert!(log.len() >= 2, "got {}", log.len());
        assert_eq!(log[0].summary, format!("assign-id tsk-2 {s2}"));
        assert_eq!(log[1].summary, format!("assign-id tsk-1 {s1}"));
    }

    #[test]
    fn push_task_creation_logs_include_human_and_stable_ids() {
        let (_d, ws) = fresh_workspace();
        let t = ws.new_task("created by push".into(), "".into()).unwrap();
        let id = t.id;
        let stable = t.stable.clone();
        ws.push_task(t).unwrap();

        let task_log = ws.log_task(TaskIdentifier::Id(id)).unwrap();
        assert_eq!(
            task_log.last().map(|c| c.summary.clone()),
            Some(format!("create tsk-{} {}", id.0, stable))
        );

        let namespace_log = ws.log_namespace("tsk").unwrap();
        assert_eq!(
            namespace_log.first().map(|c| c.summary.clone()),
            Some(format!("assign-id tsk-{} {}", id.0, stable))
        );
    }

    #[test]
    fn push_reopen_logs_include_human_and_stable_ids() {
        let (_d, ws) = fresh_workspace();
        let t = ws.new_task("reopened by push".into(), "".into()).unwrap();
        let id = t.id;
        let stable = t.stable.clone();
        ws.push_task(t).unwrap();
        ws.drop(TaskIdentifier::Id(id)).unwrap();

        let reopened = ws.new_task("reopened by push".into(), "".into()).unwrap();
        assert_eq!(reopened.id, id);
        assert_eq!(reopened.stable, stable);

        let task_log = ws.log_task(TaskIdentifier::Id(id)).unwrap();
        assert_eq!(
            task_log.first().map(|c| c.summary.clone()),
            Some(format!("reopen tsk-{} {}", id.0, stable))
        );
    }

    #[test]
    fn log_queue_task_edits_include_human_and_stable_ids() {
        let (_d, ws) = fresh_workspace();
        let t = ws
            .new_task("tracked in queue log".into(), "".into())
            .unwrap();
        let id = t.id;
        let stable = t.stable.clone();
        ws.push_task(t).unwrap();
        ws.drop(TaskIdentifier::Id(id)).unwrap();

        let log = ws.log_queue("tsk").unwrap();
        assert_eq!(log[0].summary, format!("drop tsk-{} {}", id.0, stable));
        assert_eq!(log[1].summary, format!("push tsk-{} {}", id.0, stable));
    }

    #[test]
    fn log_queue_assignment_edits_include_human_and_stable_ids() {
        let (_d, ws) = fresh_workspace();
        ws.create_queue("review", None).unwrap();
        let t = ws
            .new_task("assign with context".into(), "".into())
            .unwrap();
        let id = t.id;
        let stable = t.stable.clone();
        ws.push_task(t).unwrap();

        ws.assign_to_queue(TaskIdentifier::Id(id), "review")
            .unwrap();

        let source_log = ws.log_queue("tsk").unwrap();
        assert_eq!(
            source_log[0].summary,
            format!("assigned-out tsk-{} {}", id.0, stable)
        );
        let target_log = ws.log_queue("review").unwrap();
        assert_eq!(
            target_log[0].summary,
            format!("assign tsk-{} {}", id.0, stable)
        );
    }

    #[test]
    fn clean_marks_legacy_tasks_open_and_skips_done() {
        let (_d, ws) = fresh_workspace();

        // Simulate a legacy task: bind a stable id with no status property.
        let repo = ws.repo().unwrap();
        let raw = object::Task::new("legacy task");
        let stable = object::create(&repo, &raw, "create").unwrap();
        let h_legacy =
            namespace::assign_id(&repo, &ws.namespace().unwrap(), stable.clone(), "assign")
                .unwrap();
        queue::push_top(&repo, &ws.queue().unwrap(), stable, "push").unwrap();

        // Plus a fresh task that already has status=open and a dropped one.
        let t_open = ws.new_task("fresh open".into(), "".into()).unwrap();
        let id_open = t_open.id;
        ws.push_task(t_open).unwrap();
        let t_done = ws.new_task("will drop".into(), "".into()).unwrap();
        let id_done = t_done.id;
        ws.push_task(t_done).unwrap();
        ws.drop(TaskIdentifier::Id(id_done)).unwrap();

        // Pre-condition: the legacy task has no status.
        let read = ws.task(TaskIdentifier::Id(Id(h_legacy))).unwrap();
        assert!(!read.attributes.contains_key(STATUS_KEY));

        let report = ws.clean().unwrap();
        assert_eq!(report.tasks_repaired, 1, "only the legacy task is repaired");

        // Legacy is now open, fresh-open stays open, dropped stays done.
        let read = ws.task(TaskIdentifier::Id(Id(h_legacy))).unwrap();
        assert_eq!(
            read.attributes.get(STATUS_KEY),
            Some(&vec![STATUS_OPEN.to_string()])
        );
        let read = ws.task(TaskIdentifier::Id(id_open)).unwrap();
        assert_eq!(
            read.attributes.get(STATUS_KEY),
            Some(&vec![STATUS_OPEN.to_string()])
        );
        let read = ws.task(TaskIdentifier::Id(id_done)).unwrap();
        assert_eq!(
            read.attributes.get(STATUS_KEY),
            Some(&vec![STATUS_DONE.to_string()])
        );

        // Re-running is a no-op.
        assert_eq!(ws.clean().unwrap(), CleanReport::default());
    }

    #[test]
    fn new_task_starts_open_drop_marks_done() {
        let (_d, ws) = fresh_workspace();
        let t = ws.new_task("a".into(), "".into()).unwrap();
        assert_eq!(
            t.attributes.get(STATUS_KEY),
            Some(&vec![STATUS_OPEN.to_string()])
        );
        let id = t.id;
        ws.push_task(t).unwrap();

        // Index reflects the new open task.
        let opens = ws.find_by_property(STATUS_KEY, Some(STATUS_OPEN)).unwrap();
        assert_eq!(opens.len(), 1);
        assert_eq!(opens[0].0, id);

        ws.drop(TaskIdentifier::Id(id)).unwrap();

        // Status flipped, queue empty, namespace binding kept.
        let read = ws.task(TaskIdentifier::Id(id)).unwrap();
        assert_eq!(
            read.attributes.get(STATUS_KEY),
            Some(&vec![STATUS_DONE.to_string()])
        );
        assert!(ws.read_stack().unwrap().is_empty());
        let dones = ws.find_by_property(STATUS_KEY, Some(STATUS_DONE)).unwrap();
        assert_eq!(dones.len(), 1);
        assert_eq!(dones[0].0, id);
    }

    #[test]
    fn init_does_not_create_files_in_working_tree() {
        let dir = tempfile::tempdir().unwrap();
        run_git_init(dir.path());
        Workspace::init(dir.path().to_path_buf()).unwrap();
        // The only directory entries in the working tree should be `.git`
        // (from `git init`) — no `.tsk` and nothing else.
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect();
        assert_eq!(
            entries,
            vec![".git".to_string()],
            "no user-local state should land in the working tree"
        );
        // The state files should live under <git-dir>/tsk/.
        assert!(dir.path().join(".git/tsk/namespace").exists());
        assert!(dir.path().join(".git/tsk/queue").exists());
    }

    #[test]
    fn namespace_reader_rejects_malformed_selector_file() {
        let (_d, ws) = fresh_workspace();
        std::fs::write(ws.path.join(NAMESPACE_FILE), "../bad").unwrap();

        let err = ws.namespace().expect_err("malformed namespace must error");
        assert!(
            format!("{err}").contains("Namespace '../bad'"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn queue_reader_rejects_malformed_selector_file() {
        let (_d, ws) = fresh_workspace();
        std::fs::write(ws.path.join(QUEUE_FILE), "bad/name").unwrap();

        let err = ws.queue().expect_err("malformed queue must error");
        assert!(
            format!("{err}").contains("Queue 'bad/name'"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn remote_reader_rejects_malformed_selector_file() {
        let (_d, ws) = fresh_workspace();
        std::fs::write(ws.path.join(REMOTE_FILE), "bad\nname").unwrap();

        let err = ws
            .default_remote()
            .expect_err("malformed remote must error");
        assert!(
            format!("{err}").contains("Remote 'bad\nname'"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn duplicate_content_in_active_ns_done_reopens() {
        let (_d, ws) = fresh_workspace();
        let t = ws.new_task("clean kitchen".into(), "".into()).unwrap();
        let original_id = t.id;
        let stable = t.stable.clone();
        ws.push_task(t).unwrap();
        ws.drop(TaskIdentifier::Id(original_id)).unwrap();
        // Task is now status=done. Re-creating with the same content should
        // reopen rather than mint a new id.
        let again = ws.new_task("clean kitchen".into(), "".into()).unwrap();
        assert_eq!(again.id, original_id, "reopened task keeps its human id");
        assert_eq!(again.stable, stable);
        assert_eq!(
            again.attributes.get(STATUS_KEY).unwrap(),
            &vec![STATUS_OPEN.to_string()],
            "reopen flips status back to open"
        );
    }

    #[test]
    fn duplicate_content_open_in_active_ns_is_idempotent() {
        let (_d, ws) = fresh_workspace();
        let first = ws.new_task("write report".into(), "".into()).unwrap();
        let id = first.id;
        ws.push_task(first).unwrap();
        let second = ws.new_task("write report".into(), "".into()).unwrap();
        assert_eq!(second.id, id, "same content returns the same id");
    }

    #[test]
    fn duplicate_content_bound_only_in_other_ns_errors() {
        let (_d, ws) = fresh_workspace();
        let t = ws.new_task("file taxes".into(), "".into()).unwrap();
        let id = t.id;
        ws.push_task(t).unwrap();
        // Move the binding from the default `tsk` namespace into `alpha`,
        // leaving the active `tsk` namespace without a binding.
        ws.share(TaskIdentifier::Id(id), "alpha").unwrap();
        // Manually unbind from `tsk` (simulating "this content lives only
        // in another namespace").
        let repo = ws.repo().unwrap();
        namespace::unassign_id(&repo, "tsk", id.0, "test-unbind").unwrap();
        // Now creating with the same content should refuse.
        let err = ws
            .new_task("file taxes".into(), "".into())
            .expect_err("must error when content lives only in another ns");
        let msg = format!("{err}");
        assert!(
            msg.contains("alpha-"),
            "error should reference the foreign binding: {msg}"
        );
    }

    #[test]
    fn duplicate_content_unbound_everywhere_binds_in_active_ns() {
        let (_d, ws) = fresh_workspace();
        let t = ws.new_task("legacy task".into(), "".into()).unwrap();
        let id = t.id;
        let stable = t.stable.clone();
        ws.push_task(t).unwrap();
        // Forcibly unbind everywhere to simulate an orphaned task ref.
        let repo = ws.repo().unwrap();
        namespace::unassign_id(&repo, "tsk", id.0, "test-unbind").unwrap();
        // Same content again should re-bind into active ns with a new id.
        let again = ws.new_task("legacy task".into(), "".into()).unwrap();
        assert_eq!(
            again.stable, stable,
            "stable id must match the orphaned ref"
        );
        assert_ne!(
            again.id, id,
            "rebinding allocates a fresh human id from `next`"
        );
    }

    #[test]
    fn gc_refs_prunes_all_drift_classes() {
        let (_d, ws) = fresh_workspace();
        let repo = ws.repo().unwrap();

        // 1. Empty non-default queue → pruned.
        ws.create_queue("empty", None).unwrap();

        // 2. Orphan property index entry pointing at a missing task ref.
        let orphan = StableId("0".repeat(40));
        properties::set(&repo, "ghost", &orphan, &["x".into()], "test").unwrap();

        // 3. Ghost namespace binding: assign_id binds before the task ref
        //    exists (simulating a partial multi-ref write).
        namespace::assign_id(&repo, "tsk", orphan.clone(), "ghost-bind").unwrap();

        // 4. Orphan queue index entry pointing at the same missing stable.
        queue::push_top(&repo, "tsk", orphan.clone(), "orphan-push").unwrap();

        let (report, _) = ws.gc_refs().unwrap();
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
        assert!(repo.find_reference(&queue::refname("empty")).is_err());
        assert!(repo.find_reference(&properties::refname("ghost")).is_err());
        assert!(
            namespace::human_for(&repo, "tsk", &orphan)
                .unwrap()
                .is_none()
        );

        // Idempotent: second pass changes nothing.
        assert_eq!(ws.gc_refs().unwrap().0, CleanReport::default());
    }

    #[test]
    fn clean_prunes_all_stale_ref_drift_classes() {
        let (_d, ws) = fresh_workspace();
        let repo = ws.repo().unwrap();

        ws.create_queue("empty", None).unwrap();
        let orphan = StableId("0".repeat(40));
        properties::set(&repo, "ghost", &orphan, &["x".into()], "test").unwrap();
        namespace::assign_id(&repo, "tsk", orphan.clone(), "ghost-bind").unwrap();
        queue::push_top(&repo, "tsk", orphan.clone(), "orphan-push").unwrap();

        let report = ws.clean().unwrap();
        assert_eq!(report.queues_pruned, 1, "empty queue pruned");
        assert_eq!(
            report.property_orphans_pruned, 1,
            "orphan property entry pruned"
        );
        assert_eq!(
            report.ghost_bindings_pruned, 1,
            "ghost namespace binding dropped"
        );
        assert_eq!(report.queue_entries_pruned, 1, "orphan queue entry pruned");
        assert!(repo.find_reference(&queue::refname("empty")).is_err());
        assert!(repo.find_reference(&properties::refname("ghost")).is_err());
        assert!(
            namespace::human_for(&repo, "tsk", &orphan)
                .unwrap()
                .is_none()
        );

        assert_eq!(ws.clean().unwrap(), CleanReport::default());
    }

    #[test]
    fn clean_checks_queues_before_delete() {
        let (_dir, ws) = fresh_workspace();
        ws.create_queue("empty", None).unwrap();
        let repo = ws.repo().unwrap();
        let broken = repo.blob(b"not a queue commit").unwrap();
        repo.reference(&queue::refname("zzz"), broken, true, "fixture")
            .unwrap();

        assert!(ws.clean().is_err());
        assert!(repo.find_reference(&queue::refname("empty")).is_ok());
    }

    #[test]
    fn clean_keeps_history_and_status() {
        let (_d, ws) = fresh_workspace();
        let repo = ws.repo().unwrap();
        let queued = object::create(&repo, &object::Task::new("queued legacy"), "create").unwrap();
        let inbox = object::create(&repo, &object::Task::new("inbox legacy"), "create").unwrap();
        let orphan = StableId("0".repeat(40));

        // Keep a live index and an inbox-only queue; delete an orphan-only queue.
        queue::push_top(&repo, "review", queued.clone(), "push").unwrap();
        queue::push_top(&repo, "review", orphan.clone(), "orphan-push").unwrap();
        let mut pending = queue::Queue::new("pending");
        pending.inbox.insert("review-1".into(), inbox.clone());
        pending.inbox_order.push("review-1".into());
        queue::write(&repo, "pending", &pending, "offer").unwrap();
        queue::push_top(&repo, "stale", orphan.clone(), "orphan-push").unwrap();
        queue::push_top(&repo, "tsk", orphan, "orphan-push").unwrap();
        let review_before = repo.refname_to_id(&queue::refname("review")).unwrap();
        let pending_before = repo.refname_to_id(&queue::refname("pending")).unwrap();
        let queued_before = repo.refname_to_id(&queued.refname()).unwrap();

        assert_eq!(
            ws.clean().unwrap(),
            CleanReport {
                tasks_repaired: 2,
                queue_entries_pruned: 3,
                queues_pruned: 1,
                ..CleanReport::default()
            }
        );
        assert_eq!(
            queue::read(&repo, "review").unwrap().index,
            vec![queued.clone()]
        );
        assert_eq!(queue::read(&repo, "pending").unwrap(), pending);
        assert!(repo.find_reference(&queue::refname("stale")).is_err());
        assert!(repo.find_reference(&queue::refname("tsk")).is_ok());
        assert!(queue::read(&repo, "tsk").unwrap().index.is_empty());
        assert_eq!(
            repo.refname_to_id(&queue::refname("pending")).unwrap(),
            pending_before
        );

        // Inbox placement is not index membership for legacy lifecycle inference.
        for (stable, status) in [(&queued, STATUS_OPEN), (&inbox, STATUS_DONE)] {
            let task = object::read(&repo, stable).unwrap().unwrap();
            assert_eq!(task.properties[STATUS_KEY], vec![status.to_string()]);
        }
        let review_after = repo.refname_to_id(&queue::refname("review")).unwrap();
        let review_commit = repo.find_commit(review_after).unwrap();
        assert_eq!(review_commit.parent_id(0).unwrap(), review_before);
        assert_eq!(review_commit.summary().unwrap(), Some("gc-orphan-queue"));
        let queued_after = repo.refname_to_id(&queued.refname()).unwrap();
        assert!(
            repo.graph_descendant_of(queued_after, queued_before)
                .unwrap()
        );

        assert_eq!(ws.clean().unwrap(), CleanReport::default());
        assert_eq!(
            repo.refname_to_id(&queue::refname("review")).unwrap(),
            review_after
        );
        assert_eq!(repo.refname_to_id(&queued.refname()).unwrap(), queued_after);
    }

    #[test]
    fn rot_tor_swap_round_trip() {
        let (_d, ws) = fresh_workspace();
        let mut ids = Vec::new();
        for n in 0..3 {
            let t = ws.new_task(format!("t{n}"), "".into()).unwrap();
            ids.push(t.id);
            ws.push_task(t).unwrap();
        }
        ws.swap_top().unwrap();
        let s = ws.read_stack().unwrap();
        assert_eq!(
            s.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![ids[1], ids[2], ids[0]]
        );
        ws.swap_top().unwrap();
        ws.rot().unwrap();
        ws.tor().unwrap();
        let s = ws.read_stack().unwrap();
        assert_eq!(
            s.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![ids[2], ids[1], ids[0]]
        );
    }
}
