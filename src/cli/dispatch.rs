//! Translate parsed commands into handler calls. Open a workspace only when needed.

#[cfg(feature = "mcp")]
use super::mcp;
use super::{Cli, Commands, HookAction, NamespaceAction, PropAction, QueueAction, RemoteAction};
use crate::errors::Result;
use crate::workspace::{Access, Workspace};
use crate::{commands, hooks, lsp, serv, workspace};
use clap::{CommandFactory, Parser};
use clap_complete::generate;
use std::env::current_dir;
use std::io::{self, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

type WsStep = fn(Commands, &Workspace, bool) -> ControlFlow<Result<()>, Commands>;

const EXIT_FAILURE_CODE: u8 = 2;

fn default_dir() -> Result<PathBuf> {
    Ok(current_dir()?)
}

fn resolve_dir(override_dir: Option<PathBuf>) -> Result<PathBuf> {
    override_dir.map_or_else(default_dir, Ok)
}

fn remote_access(action: &RemoteAction) -> Access {
    match action {
        RemoteAction::Default | RemoteAction::SetDefault { .. } => Access::Read,
    }
}

fn ns_access(action: &NamespaceAction) -> Access {
    match action {
        NamespaceAction::List { .. }
        | NamespaceAction::Current { .. }
        | NamespaceAction::Switch { .. }
        | NamespaceAction::Tasks { .. }
        | NamespaceAction::Props { .. } => Access::Read,
    }
}

fn queue_access(action: &QueueAction) -> Access {
    match action {
        QueueAction::List | QueueAction::Current => Access::Read,
        _ => Access::Write,
    }
}

fn hook_access(action: &HookAction) -> Access {
    match action {
        HookAction::List
        | HookAction::Show { .. }
        | HookAction::Trust { .. }
        | HookAction::Untrust { .. } => Access::Read,
        _ => Access::Write,
    }
}

fn prop_access(action: &PropAction) -> Access {
    match action {
        PropAction::List { .. }
        | PropAction::Get { .. }
        | PropAction::Keys { .. }
        | PropAction::Values { .. }
        | PropAction::Find { .. } => Access::Read,
        _ => Access::Write,
    }
}

fn query_access(command: &Commands) -> Option<Access> {
    match command {
        Commands::Lsp
        | Commands::List { .. }
        | Commands::Open
        | Commands::Find { .. }
        | Commands::Show { .. }
        | Commands::Follow { edit: false, .. } => Some(Access::Read),
        _ => None,
    }
}

fn ref_read_access(command: &Commands) -> Option<Access> {
    match command {
        Commands::Log { .. }
        | Commands::Export { .. }
        | Commands::Serv { .. }
        | Commands::GitSetup { .. }
        | Commands::Switch { .. } => Some(Access::Read),
        Commands::Remote { action } => Some(remote_access(action)),
        _ => None,
    }
}

fn group_access(command: &Commands) -> Option<Access> {
    match command {
        Commands::Namespace { action } => Some(ns_access(action)),
        Commands::Queue { action } => Some(queue_access(action)),
        Commands::Hook { action } => Some(hook_access(action)),
        Commands::Prop { action } => Some(prop_access(action)),
        _ => None,
    }
}

fn access(command: &Commands) -> Access {
    // Unknown operations default to writers. Inbox can pull even when it only lists entries.
    query_access(command)
        .or_else(|| ref_read_access(command))
        .or_else(|| group_access(command))
        .unwrap_or(Access::Write)
}

fn write_completion(shell: clap_complete::Shell) -> Result<()> {
    generate(shell, &mut Cli::command(), "tsk", &mut io::stdout());
    Ok(())
}

fn write_skill() -> Result<()> {
    io::stdout().write_all(include_bytes!("../../SKILL.md"))?;
    Ok(())
}

fn dispatch_eager(
    command: Commands,
    dir: &Path,
    override_dir: Option<PathBuf>,
    queue: Option<String>,
) -> Result<Option<Commands>> {
    let _ = &queue;
    match command {
        Commands::Lsp => lsp::serve(override_dir, dir.to_path_buf()).map(|()| None),
        Commands::Init => Workspace::init(dir.to_path_buf()).map(|()| None),
        Commands::Clean => commands::clean(dir.to_path_buf()).map(|()| None),
        Commands::Completion { shell } => write_completion(shell).map(|()| None),
        Commands::Skill => write_skill().map(|()| None),
        #[cfg(feature = "mcp")]
        Commands::Mcp => mcp::serve(dir.to_path_buf(), queue).map(|()| None),
        other => Ok(Some(other)),
    }
}

fn dispatch_lazy(
    command: Commands,
    open: impl FnOnce() -> Result<Workspace>,
) -> Result<Option<Commands>> {
    match command {
        Commands::Push { edit, body, title } => {
            commands::command_push(open, edit, body, title, workspace::QueueEnd::Top).map(|()| None)
        }
        Commands::Append { edit, body, title } => {
            commands::command_push(open, edit, body, title, workspace::QueueEnd::Bottom)
                .map(|()| None)
        }
        Commands::Serv { args } => serv::serve(open()?, args).map(|()| None),
        other => Ok(Some(other)),
    }
}

fn dispatch_view_cmds(
    command: Commands,
    ws: &Workspace,
    headers: bool,
) -> ControlFlow<Result<()>, Commands> {
    match command {
        Commands::List {
            all,
            count,
            ids_only,
        } => ControlFlow::Break(commands::command_list(ws, all, count, ids_only, headers)),
        Commands::Open => ControlFlow::Break(commands::command_open(ws, headers)),
        Commands::Find { multi, all, body } => {
            ControlFlow::Break(commands::command_find(ws, multi, all, body))
        }
        Commands::Show {
            task_id,
            show_attrs,
            stable_id,
            latest_commit,
            raw,
        } => ControlFlow::Break(commands::command_show(
            ws,
            task_id,
            show_attrs,
            stable_id,
            latest_commit,
            raw,
        )),
        Commands::Follow {
            task_id,
            link_index,
            select,
            edit,
        } => ControlFlow::Break(commands::command_follow(
            ws, task_id, link_index, select, edit,
        )),
        Commands::Log { target } => ControlFlow::Break(commands::command_log(ws, target)),
        other => ControlFlow::Continue(other),
    }
}

fn dispatch_task_cmds(
    command: Commands,
    ws: &Workspace,
    _headers: bool,
) -> ControlFlow<Result<()>, Commands> {
    match command {
        Commands::Edit { body, task_id } => {
            ControlFlow::Break(commands::command_edit(ws, task_id, body))
        }
        Commands::Drop {
            closed_on_commit,
            task_id,
        } => ControlFlow::Break(commands::command_drop(ws, task_id, closed_on_commit)),
        Commands::Abandon { task_id } => ControlFlow::Break(commands::command_abandon(ws, task_id)),
        Commands::Reopen {
            body,
            no_queue,
            task_id,
        } => ControlFlow::Break(commands::command_reopen(ws, task_id, body, no_queue)),
        Commands::Prioritize { task_id } => {
            ControlFlow::Break(commands::command_prioritize(ws, task_id))
        }
        Commands::Deprioritize { task_id } => {
            ControlFlow::Break(commands::command_deprioritize(ws, task_id))
        }
        other => ControlFlow::Continue(other),
    }
}

fn dispatch_queue_ops(
    command: Commands,
    ws: &Workspace,
    _headers: bool,
) -> ControlFlow<Result<()>, Commands> {
    match command {
        Commands::Swap => ControlFlow::Break(ws.swap_top()),
        Commands::Rot => ControlFlow::Break(ws.rot()),
        Commands::Tor => ControlFlow::Break(ws.tor()),
        Commands::Export {
            ids,
            r#where,
            all,
            bind,
        } => ControlFlow::Break(commands::command_export(ws, ids, r#where, all, bind)),
        Commands::Import { bind } => ControlFlow::Break(commands::command_import(ws, bind)),
        other => ControlFlow::Continue(other),
    }
}

fn dispatch_git_cmds(
    command: Commands,
    ws: &Workspace,
    _headers: bool,
) -> ControlFlow<Result<()>, Commands> {
    match command {
        Commands::GitSetup { remote } => ControlFlow::Break(commands::git_setup(ws, remote)),
        Commands::GitPush { remote } => ControlFlow::Break(commands::git_push(ws, remote)),
        Commands::GitPull { remote, rebase } => {
            ControlFlow::Break(commands::git_pull(ws, remote, rebase))
        }
        Commands::Share { target, task_id } => {
            ControlFlow::Break(commands::command_share(ws, target, task_id))
        }
        Commands::Assign {
            target,
            task_id,
            remote,
        } => ControlFlow::Break(commands::command_assign(ws, target, task_id, remote)),
        Commands::Pull { source, task_id } => {
            ControlFlow::Break(commands::command_pull(ws, source, task_id))
        }
        other => ControlFlow::Continue(other),
    }
}

fn dispatch_inbox_cmds(
    command: Commands,
    ws: &Workspace,
    headers: bool,
) -> ControlFlow<Result<()>, Commands> {
    match command {
        Commands::Inbox { remote } => {
            ControlFlow::Break(commands::command_inbox(ws, remote, headers))
        }
        Commands::Accept {
            key,
            task_id,
            remote,
        } => ControlFlow::Break(commands::command_accept(ws, key, task_id, remote)),
        Commands::Reject { key, remote } => {
            ControlFlow::Break(commands::command_reject(ws, key, remote))
        }
        other => ControlFlow::Continue(other),
    }
}

fn dispatch_meta_cmds(command: Commands, ws: &Workspace, headers: bool) -> Result<()> {
    match command {
        Commands::Prop { action } => commands::command_prop(ws, action, headers),
        Commands::Namespace { action } => commands::command_namespace(ws, action, headers),
        Commands::Queue { action } => commands::command_queue(ws, action, headers),
        Commands::Remote { action } => commands::command_remote(ws, action),
        Commands::Hook { action } => commands::command_hook(ws, action, headers),
        Commands::Switch { name } => commands::resolve_and_switch_namespace(ws, name),
        _ => unreachable!("all workspace commands are handled by dispatch steps"),
    }
}

fn dispatch_ws(command: Commands, ws: &Workspace, headers: bool) -> Result<()> {
    const STEPS: &[WsStep] = &[
        dispatch_view_cmds,
        dispatch_task_cmds,
        dispatch_queue_ops,
        dispatch_git_cmds,
        dispatch_inbox_cmds,
    ];
    let mut pending = command;
    for step in STEPS {
        match step(pending, ws, headers) {
            ControlFlow::Break(result) => return result,
            ControlFlow::Continue(rest) => pending = rest,
        }
    }
    dispatch_meta_cmds(pending, ws, headers)
}

fn dispatch(cli: Cli) -> Result<()> {
    let hook_policy: hooks::HookPolicy = cli.hooks.policy();
    let access = access(&cli.command);
    let override_dir = cli.dir.dir;
    let dir = resolve_dir(override_dir.clone())?;
    let queue = cli.queue.queue;
    let headers = cli.headers.headers;
    // Open only for repository commands; completion, skill, and MCP stay lazy.
    let Some(command) = dispatch_eager(cli.command, &dir, override_dir, queue.clone())? else {
        return Ok(());
    };
    let open = || Workspace::configured(dir.clone(), queue.clone(), hook_policy, access);
    let Some(command) = dispatch_lazy(command, open)? else {
        return Ok(());
    };
    dispatch_ws(command, &open()?, headers)
}

/// Parse the CLI from `std::env::args()` and execute. Return the process exit code.
pub fn run() -> ExitCode {
    report_and_exit(dispatch(Cli::parse()))
}

fn exit_code_for(result: &Result<()>) -> ExitCode {
    if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(EXIT_FAILURE_CODE)
    }
}

fn report_and_exit(result: Result<()>) -> ExitCode {
    let code = exit_code_for(&result);
    if let Err(e) = result {
        eprintln!("{e}");
    }
    code
}

/// Dedicated entry point for the `tsk-serv` binary.
pub fn run_serv() -> ExitCode {
    report_and_exit(serv::run())
}
