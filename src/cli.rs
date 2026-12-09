//! Shared Clap schema for invocation parsing, shell completions, and MCP tool descriptions.

pub(super) mod dispatch;
#[cfg(feature = "mcp")]
mod mcp;

use crate::id::Id;
use crate::{hooks, serv};
use clap::{Args, FromArgMatches as _, Parser, Subcommand};
use clap_complete::Shell;
use std::path::PathBuf;
use std::str::FromStr as _;

pub(crate) fn parse_id(s: &str) -> std::result::Result<Id, &'static str> {
    Id::from_str(s).map_err(|_| "Unable to parse tsk- ID")
}

#[derive(Args)]
struct DirArg {
    /// Override the tsk root directory.
    #[arg(short = 'C', env = "TSK_ROOT", value_name = "DIR")]
    dir: Option<PathBuf>,
}

#[derive(Args)]
struct QueueArg {
    /// Override the active queue for this invocation only. Affects every
    /// command that reads/writes the active queue (push, drop, swap,
    /// rot/tor, prioritize/deprioritize, list, inbox, assign, accept,
    /// reject, export, ...).
    #[arg(short = 'q', long = "queue", value_name = "QUEUE", global = true)]
    queue: Option<String>,
}

#[derive(Args)]
struct HeadersArg {
    /// Print header rows for commands that emit tabular output.
    #[arg(long, global = true)]
    headers: bool,
}

#[derive(Args)]
struct HooksArg {
    /// Bypass tsk hook execution for this invocation.
    #[arg(
        long = "no-hooks",
        alias = "no-verify",
        global = true,
        default_value_t = false
    )]
    no_hooks: bool,
}

impl HooksArg {
    pub(super) fn policy(&self) -> hooks::HookPolicy {
        if self.no_hooks {
            hooks::HookPolicy::Skip
        } else {
            hooks::HookPolicy::Run
        }
    }
}

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(flatten)]
    dir: DirArg,
    #[command(flatten)]
    queue: QueueArg,
    #[command(flatten)]
    headers: HeadersArg,
    #[command(flatten)]
    hooks: HooksArg,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Bootstrap user-local state in `<git-dir>/tsk/`. (Auto-created on first use.)
    Init,
    /// Create a new task and push it onto the active queue.
    Push {
        /// Open $EDITOR before saving the new task.
        #[arg(
            short = 'e',
            long = "edit",
            default_value_t = false,
            help = "Open $EDITOR before saving the new task"
        )]
        edit: bool,
        /// Set the task body. Use `-b -` to read the body from stdin.
        #[arg(
            short = 'b',
            value_name = "BODY",
            help = "Set the task body. Use `-b -` to read stdin"
        )]
        body: Option<String>,
        #[command(flatten)]
        title: Title,
    },
    /// Create a new task and append it to the bottom of the active queue.
    Append {
        /// Open $EDITOR before saving the new task.
        #[arg(
            short = 'e',
            long = "edit",
            default_value_t = false,
            help = "Open $EDITOR before saving the new task"
        )]
        edit: bool,
        /// Set the task body. Use `-b -` to read the body from stdin.
        #[arg(
            short = 'b',
            value_name = "BODY",
            help = "Set the task body. Use `-b -` to read stdin"
        )]
        body: Option<String>,
        #[command(flatten)]
        title: Title,
    },
    /// Print the active queue's stack (top-of-stack first).
    List {
        /// Show all queued tasks instead of truncating at the default count.
        #[arg(short = 'a', default_value_t = false)]
        all: bool,
        /// Maximum number of queued tasks to print unless `--all` is set.
        #[arg(short = 'c', default_value_t = 10)]
        count: usize,
        /// Print only task ids.
        #[arg(short = 'i', default_value_t = false)]
        ids_only: bool,
    },
    /// Print open tasks in the active namespace, with queue membership.
    ///
    /// Queue membership is printed as a comma-separated list, or `none`
    /// when the open task is not currently in any queue index.
    Open,
    /// Fuzzy-find tasks and print the selected task id(s).
    Find {
        /// Allow selecting multiple tasks.
        #[arg(short, long, default_value_t = false)]
        multi: bool,
        /// Search every task in the active namespace instead of only the active queue.
        #[arg(short, long, default_value_t = false)]
        all: bool,
        /// Include task bodies in the search text.
        #[arg(short, long, default_value_t = false)]
        body: bool,
    },
    /// Show a task by id.
    Show {
        /// Print xattr-style YAML front-matter for the task's properties.
        #[arg(short = 'x', default_value_t = false)]
        show_attrs: bool,
        /// Print the task's stable id instead of its body.
        #[arg(short = 'i', long = "stable-id", default_value_t = false)]
        stable_id: bool,
        /// Print the task's latest commit instead of its body.
        #[arg(short = 'c', long = "latest-commit", default_value_t = false)]
        latest_commit: bool,
        /// Skip the rich-text parser and print the raw bytes verbatim.
        #[arg(short = 'R', default_value_t = false)]
        raw: bool,
        #[command(flatten)]
        task_id: TaskId,
    },
    /// List or follow a link parsed from a task's body.
    Follow {
        /// The task whose body will be searched for links.
        #[command(flatten)]
        task_id: TaskId,
        /// The index of the link to open. Omit with no -s to just list links.
        #[arg(short = 'l')]
        link_index: Option<usize>,
        /// fzf-pick a link to open instead of supplying -l.
        #[arg(short = 's', default_value_t = false)]
        select: bool,
        /// When opening an internal link, edit the addressed task instead of showing.
        #[arg(short = 'e', default_value_t = false)]
        edit: bool,
    },
    /// Open `$EDITOR` to modify a task.
    Edit {
        /// Replace the task body non-interactively. Use `-b -` to read stdin.
        #[arg(short = 'b')]
        body: Option<String>,
        #[command(flatten)]
        task_id: TaskId,
    },
    /// Drop a task (remove from queue + mark done, history retained).
    Drop {
        /// Record the enclosing git repo's current HEAD commit in `closed-on`.
        #[arg(
            short = 'x',
            long = "closed-on-commit",
            alias = "closed-on-head",
            default_value_t = false
        )]
        closed_on_commit: bool,
        #[command(flatten)]
        task_id: TaskId,
    },
    /// Remove a task from the active queue without changing its status.
    Abandon {
        #[command(flatten)]
        task_id: TaskId,
    },
    /// Flip a `done` task back to `open` and push it onto the active queue.
    Reopen {
        /// Include task bodies in the interactive search text.
        #[arg(short, long, default_value_t = false)]
        body: bool,
        /// Mark the task open without adding it to the active queue.
        #[arg(long, default_value_t = false)]
        no_queue: bool,
        #[command(flatten)]
        task_id: TaskId,
    },
    /// Swap the top two tasks.
    Swap,
    /// Rotate top 3: third → top.
    Rot,
    /// Reverse-rotate top 3: top → third.
    Tor,
    /// Move a task to the top of the stack.
    Prioritize {
        #[command(flatten)]
        task_id: TaskId,
    },
    /// Move a task to the bottom of the stack.
    Deprioritize {
        #[command(flatten)]
        task_id: TaskId,
    },
    /// Repair calculated properties and prune stale tsk refs.
    Clean,
    /// Export one or more tasks as a concatenated mbox-format patch series.
    /// With no -T / --where / --all, drops into fzf for a single-task pick.
    /// Pipe to a file for offline transfer; recipient runs `tsk import`.
    Export {
        /// Specific task by tsk-id. Repeatable for multi-task export.
        #[arg(short = 'T', value_parser = parse_id)]
        ids: Vec<Id>,
        /// Property filter: `--where status=open`. Combines with -T flags.
        #[arg(long, value_name = "KEY=VALUE")]
        r#where: Option<String>,
        /// Export every task bound in the active namespace.
        #[arg(long)]
        all: bool,
        /// Embed each task's namespace+human-id in its root entry so the
        /// recipient can opt in to mirroring the bindings on import.
        #[arg(long)]
        bind: bool,
    },
    /// Import a task from an mbox-format patch series (read from stdin).
    /// Verifies stable id; rejects tampered patches.
    Import {
        /// Bind the imported task into the active namespace, allocating a
        /// fresh human id (or reusing an existing binding to the same stable id).
        #[arg(long)]
        bind: bool,
    },
    /// Print the commit history of a tsk ref. Newest commit first.
    Log {
        #[command(subcommand)]
        target: LogTarget,
    },
    /// Print refspec/setup hints for `git push`/`git fetch` to include `refs/tsk/*`.
    GitSetup {
        /// Configure push/fetch refspecs on the named remote (default: origin).
        #[arg(short = 'r')]
        remote: Option<String>,
    },
    /// Push tsk refs to a git remote (default: origin).
    GitPush { remote: Option<String> },
    /// Fetch tsk refs from a git remote (default: origin) and reconcile
    /// divergent task histories. Default strategy is merge; pass --rebase
    /// to replay local-only commits onto the remote tip instead.
    GitPull {
        remote: Option<String>,
        #[arg(long)]
        rebase: bool,
    },
    /// Share a task into another namespace (binds same stable id under that namespace's next human id).
    Share {
        target: String,
        #[command(flatten)]
        task_id: TaskId,
    },
    /// Move a task from the active queue's index into another queue's inbox.
    Assign {
        /// Target queue. Omit to fzf-pick from existing queues.
        target: Option<String>,
        #[command(flatten)]
        task_id: TaskId,
        /// Auto-push refs to this remote after assigning. Empty string skips. Default: origin.
        #[arg(short = 'R')]
        remote: Option<String>,
    },
    /// Pull a task from another queue's index (only allowed if its can-pull is true).
    Pull {
        source: String,
        #[command(flatten)]
        task_id: TaskId,
    },
    /// List inbox items pending in the active queue.
    Inbox {
        /// Auto-pull from this remote first. Empty string skips. Default: origin.
        #[arg(short = 'R')]
        remote: Option<String>,
    },
    /// Accept an inbox item by key (no key = top item), or accept an unqueued task by id.
    Accept {
        key: Option<String>,
        #[command(flatten)]
        task_id: TaskId,
        /// Auto-push refs to this remote after accepting. Empty string skips. Default: origin.
        #[arg(short = 'R')]
        remote: Option<String>,
    },
    /// Reject an inbox item by key (no key = first item).
    Reject {
        key: Option<String>,
        /// Auto-push refs to this remote after rejecting. Empty string skips. Default: origin.
        #[arg(short = 'R')]
        remote: Option<String>,
    },
    /// Get/set/find tasks by property. Properties are zero-or-more text values
    /// stored as files in the task's tree object; each value is one line.
    Prop {
        #[command(subcommand)]
        action: PropAction,
    },
    /// Manage namespaces.
    Namespace {
        #[command(subcommand)]
        action: NamespaceAction,
    },
    /// Manage queues.
    Queue {
        #[command(subcommand)]
        action: QueueAction,
    },
    /// Manage git remotes that carry tsk refs.
    Remote {
        #[command(subcommand)]
        action: RemoteAction,
    },
    /// Manage workspace hooks (`<pre|post>/index/<op>` and `<pre|post>/prop/<key>`).
    #[command(after_help = hooks::HOOK_HELP)]
    Hook {
        #[command(subcommand)]
        action: HookAction,
    },
    /// Switch active namespace (shorthand). With no name, fzf-picks from
    /// existing namespaces (plus a `<new>` sentinel for creating one on
    /// the fly).
    Switch { name: Option<String> },
    /// Generate shell completion.
    Completion {
        #[arg(short = 's')]
        shell: Shell,
    },
    /// Print coding-agent usage guidance for tsk.
    Skill,
    /// Host a read-only HTTP browser for queues, namespaces, and tasks.
    Serv {
        #[command(flatten)]
        args: serv::ServeArgs,
    },
    /// Serve editor highlighting and completion for task links over stdio.
    Lsp,
    /// Host an MCP server over standard input and output.
    #[cfg(feature = "mcp")]
    Mcp,
}

#[derive(Subcommand)]
pub(crate) enum LogTarget {
    /// Edit history of a single task.
    Task {
        #[command(flatten)]
        task_id: TaskId,
    },
    /// Edit history of a namespace tree (id assignments, drops, shares).
    /// Defaults to the active namespace.
    Namespace { name: Option<String> },
    /// Edit history of a queue tree (pushes, drops, inbox moves).
    /// Defaults to the active queue.
    Queue { name: Option<String> },
    /// Edit history of workspace hooks (`refs/tsk/hooks`).
    Hooks,
}

#[derive(Subcommand)]
pub(crate) enum PropAction {
    /// List properties set on a task.
    List {
        #[command(flatten)]
        task_id: TaskId,
    },
    /// Print newline-delimited values for one property on a task.
    Get {
        #[command(flatten)]
        task_id: TaskId,
        key: String,
    },
    /// Append a value to a property on a task. Creates the property if absent.
    Add {
        #[command(flatten)]
        task_id: TaskId,
        key: String,
        value: String,
    },
    /// Replace the entire value list for a property. With no values, removes the property.
    Set {
        #[command(flatten)]
        task_id: TaskId,
        key: String,
        values: Vec<String>,
    },
    /// Remove a single value (or, with no value, the entire property).
    Unset {
        #[command(flatten)]
        task_id: TaskId,
        key: String,
        value: Option<String>,
    },
    /// List property keys set on a task.
    Keys {
        #[command(flatten)]
        task_id: TaskId,
    },
    /// List distinct values seen for a property key.
    Values { key: String },
    /// Find every task in the active namespace whose `key` is set (and equals
    /// `value`, if supplied). With both omitted, fzf-picks the key, then value.
    Find {
        key: Option<String>,
        value: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum NamespaceAction {
    List {
        /// Include each namespace ref's HEAD commit.
        #[arg(long)]
        head: bool,
    },
    Current {
        /// Print the active namespace ref's HEAD commit instead of its name.
        #[arg(long)]
        head: bool,
    },
    /// Switch active namespace. With no name, fzf-picks from existing
    /// namespaces (plus a `<new>` sentinel for creating one on the fly).
    Switch { name: Option<String> },
    /// List every task bound in a namespace (defaults to active),
    /// regardless of which queue (if any) it's on. One row per id.
    Tasks {
        /// Include each task's body as a third column.
        #[arg(short = 'b', long)]
        body: bool,
        name: Option<String>,
    },
    /// List unique property keys on tasks in a namespace (defaults to active).
    Props { name: Option<String> },
}

#[derive(Subcommand)]
pub(crate) enum QueueAction {
    List,
    Current,
    /// Create a new queue. By default `can-pull=false`; use `-p` to make it true.
    Create {
        name: String,
        #[arg(short = 'p', default_value_t = false)]
        can_pull: bool,
    },
    /// Change whether tasks can be pulled out of this queue.
    CanPull {
        name: String,
        can_pull: String,
    },
    /// Delete a queue. Refuses the default queue. Use -R to also delete it remotely.
    Delete {
        name: String,
        /// Also push the delete to this remote. Empty string skips.
        #[arg(short = 'R')]
        remote: Option<String>,
    },
    /// Switch active queue. With no name, fzf-picks from existing queues
    /// (plus a `<new>` sentinel for creating one on the fly).
    Switch {
        name: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum RemoteAction {
    /// Print the active default remote (the one used when no `-R` is given).
    Default,
    /// Persist the active default remote for this clone. Must already be
    /// a git remote — use `git remote add ...` (and `tsk git-setup -r
    /// <name>` to configure refspecs) first.
    SetDefault { name: String },
}

#[derive(Subcommand)]
pub(crate) enum HookAction {
    /// List hooks in `refs/tsk/hooks` and their local trust status.
    List,
    /// Print the script contents of a hook (`<pre|post>/index/<op>` or `<pre|post>/prop/<key>`).
    Show {
        /// Hook path (`<pre|post>/index/<op>` or `<pre|post>/prop/<key>`).
        hook: String,
    },
    /// Create a new hook script and trust it locally.
    Create {
        /// Hook path (`<pre|post>/index/<op>` or `<pre|post>/prop/<key>`).
        hook: String,
        /// Read script from a file path, or `-` for stdin. Omit to open `$EDITOR`.
        #[arg(short = 'f', long = "file", value_name = "PATH")]
        file: Option<String>,
    },
    /// Edit an existing hook script and trust the updated revision locally.
    Edit {
        /// Hook path (`<pre|post>/index/<op>` or `<pre|post>/prop/<key>`).
        hook: String,
        /// Replace script from a file path, or `-` for stdin. Omit to open `$EDITOR`.
        #[arg(short = 'f', long = "file", value_name = "PATH")]
        file: Option<String>,
    },
    /// Delete a hook script from `refs/tsk/hooks` and remove its local trust entry.
    Delete {
        /// Hook path (`<pre|post>/index/<op>` or `<pre|post>/prop/<key>`).
        hook: String,
    },
    /// Approve the current blob of a hook for local execution.
    Trust {
        /// Hook path (`<pre|post>/index/<op>` or `<pre|post>/prop/<key>`).
        hook: String,
    },
    /// Revoke local execution approval for a hook.
    Untrust {
        /// Hook path (`<pre|post>/index/<op>` or `<pre|post>/prop/<key>`).
        hook: String,
    },
}

#[derive(Args)]
struct TitleFlagArg {
    #[arg(
        short,
        value_name = "TITLE",
        help = "Task title. A multiline value is split at the first newline into title + body. Use `-` to read the full title + body from stdin"
    )]
    title: Option<String>,
}

#[derive(Args)]
struct TitlePosArg {
    #[arg(
        value_name = "TITLE",
        help = "Task title. A multiline value is split at the first newline into title + body. Use `-` to read the full title + body from stdin"
    )]
    title_simple: Option<Vec<String>>,
}

pub(crate) enum Title {
    Flag(String),
    Positional(Vec<String>),
}

impl clap::Args for Title {
    fn augment_args(cmd: clap::Command) -> clap::Command {
        let cmd = TitleFlagArg::augment_args(cmd);
        let cmd = TitlePosArg::augment_args(cmd);
        cmd.group(
            clap::ArgGroup::new("Title")
                .args(["title", "title_simple"])
                .required(true)
                .multiple(false),
        )
    }

    fn augment_args_for_update(cmd: clap::Command) -> clap::Command {
        let cmd = TitleFlagArg::augment_args_for_update(cmd);
        let cmd = TitlePosArg::augment_args_for_update(cmd);
        cmd.group(
            clap::ArgGroup::new("Title")
                .args(["title", "title_simple"])
                .required(false)
                .multiple(false),
        )
    }

    fn group_id() -> Option<clap::Id> {
        Some(clap::Id::from("Title"))
    }
}

fn try_title(matches: &clap::ArgMatches) -> std::result::Result<Option<Title>, clap::Error> {
    if let Some(title) = TitleFlagArg::from_arg_matches(matches)?.title {
        return Ok(Some(Title::Flag(title)));
    }
    if let Some(words) = TitlePosArg::from_arg_matches(matches)?.title_simple {
        return Ok(Some(Title::Positional(words)));
    }
    Ok(None)
}

impl clap::FromArgMatches for Title {
    fn from_arg_matches(matches: &clap::ArgMatches) -> std::result::Result<Self, clap::Error> {
        try_title(matches)?.ok_or_else(|| {
            clap::Error::raw(
                clap::error::ErrorKind::MissingRequiredArgument,
                "the following required arguments were not provided:\n  < -t <TITLE> | [TITLE]... >",
            )
        })
    }

    fn update_from_arg_matches(
        &mut self,
        matches: &clap::ArgMatches,
    ) -> std::result::Result<(), clap::Error> {
        if let Some(next) = try_title(matches)? {
            *self = next;
        }
        Ok(())
    }
}

#[derive(Args)]
struct IdArg {
    #[arg(short = 't', value_name = "ID")]
    id: Option<u32>,
}

#[derive(Args)]
struct TskIdArg {
    #[arg(short = 'T', value_name = "TSK-ID", value_parser = parse_id)]
    tsk_id: Option<Id>,
}

#[derive(Args)]
struct RelativeIdArg {
    #[arg(short = 'r', value_name = "RELATIVE")]
    relative_id: Option<u32>,
}

#[derive(Args)]
struct FuzzyArg {
    /// Fuzzy-find a task by title.
    #[arg(short = 'f', default_value_t = false)]
    fuzzy: bool,
}

#[derive(Args)]
struct FuzzyBodyArg {
    /// Fuzzy-find a task by title and body.
    #[arg(short = 'F', default_value_t = false)]
    fuzzy_body: bool,
}

#[derive(Default)]
pub(crate) enum TaskId {
    Id(u32),
    TskId(Id),
    Relative(u32),
    Fuzzy,
    FuzzyBody,
    #[default]
    None,
}

const TASK_ID_ARGS: &[&str] = &["id", "tsk_id", "relative_id", "fuzzy", "fuzzy_body"];

impl clap::Args for TaskId {
    fn augment_args(cmd: clap::Command) -> clap::Command {
        let cmd = IdArg::augment_args(cmd);
        let cmd = TskIdArg::augment_args(cmd);
        let cmd = RelativeIdArg::augment_args(cmd);
        let cmd = FuzzyArg::augment_args(cmd);
        let cmd = FuzzyBodyArg::augment_args(cmd);
        cmd.group(
            clap::ArgGroup::new("TaskId")
                .args(TASK_ID_ARGS)
                .required(false)
                .multiple(false),
        )
    }

    fn augment_args_for_update(cmd: clap::Command) -> clap::Command {
        let cmd = IdArg::augment_args_for_update(cmd);
        let cmd = TskIdArg::augment_args_for_update(cmd);
        let cmd = RelativeIdArg::augment_args_for_update(cmd);
        let cmd = FuzzyArg::augment_args_for_update(cmd);
        let cmd = FuzzyBodyArg::augment_args_for_update(cmd);
        cmd.group(
            clap::ArgGroup::new("TaskId")
                .args(TASK_ID_ARGS)
                .required(false)
                .multiple(false),
        )
    }

    fn group_id() -> Option<clap::Id> {
        Some(clap::Id::from("TaskId"))
    }
}

fn fuzzy_from_matches(matches: &clap::ArgMatches) -> std::result::Result<TaskId, clap::Error> {
    if FuzzyArg::from_arg_matches(matches)?.fuzzy {
        return Ok(TaskId::Fuzzy);
    }
    if FuzzyBodyArg::from_arg_matches(matches)?.fuzzy_body {
        return Ok(TaskId::FuzzyBody);
    }
    Ok(TaskId::None)
}

impl clap::FromArgMatches for TaskId {
    fn from_arg_matches(matches: &clap::ArgMatches) -> std::result::Result<Self, clap::Error> {
        if let Some(id) = IdArg::from_arg_matches(matches)?.id {
            return Ok(Self::Id(id));
        }
        if let Some(id) = TskIdArg::from_arg_matches(matches)?.tsk_id {
            return Ok(Self::TskId(id));
        }
        if let Some(rel) = RelativeIdArg::from_arg_matches(matches)?.relative_id {
            return Ok(Self::Relative(rel));
        }
        fuzzy_from_matches(matches)
    }

    fn update_from_arg_matches(
        &mut self,
        matches: &clap::ArgMatches,
    ) -> std::result::Result<(), clap::Error> {
        let parsed = Self::from_arg_matches(matches)?;
        if !matches!(parsed, Self::None) {
            *self = parsed;
        }
        Ok(())
    }
}
