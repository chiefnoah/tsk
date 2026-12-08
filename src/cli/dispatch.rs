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
use std::path::PathBuf;

fn default_dir() -> Result<PathBuf> {
    Ok(current_dir()?)
}

fn access(command: &Commands) -> Access {
    // Unknown operations default to writers. Inbox can pull even when it only lists entries.
    match command {
        Commands::Lsp
        | Commands::List { .. }
        | Commands::Open
        | Commands::Find { .. }
        | Commands::Show { .. }
        | Commands::Follow { edit: false, .. }
        | Commands::Log { .. }
        | Commands::Export { .. }
        | Commands::Serv { .. }
        | Commands::Remote {
            action: RemoteAction::Default | RemoteAction::SetDefault { .. },
        }
        | Commands::GitSetup { .. }
        | Commands::Namespace {
            action:
                NamespaceAction::List { .. }
                | NamespaceAction::Current { .. }
                | NamespaceAction::Switch { .. }
                | NamespaceAction::Tasks { .. }
                | NamespaceAction::Props { .. },
        }
        | Commands::Switch { .. }
        | Commands::Queue {
            action: QueueAction::List | QueueAction::Current,
        }
        | Commands::Hook {
            action:
                HookAction::List
                | HookAction::Show { .. }
                | HookAction::Trust { .. }
                | HookAction::Untrust { .. },
        }
        | Commands::Prop {
            action:
                PropAction::List { .. }
                | PropAction::Get { .. }
                | PropAction::Keys { .. }
                | PropAction::Values { .. }
                | PropAction::Find { .. },
        } => Access::Read,
        _ => Access::Write,
    }
}

fn dispatch(cli: Cli) -> Result<()> {
    let hook_policy = if cli.no_hooks {
        hooks::HookPolicy::Skip
    } else {
        hooks::HookPolicy::Run
    };
    let dir = match cli.dir.clone() {
        Some(d) => d,
        None => default_dir()?,
    };
    // Open only for repository commands; completion, skill, and MCP stay lazy.
    let access = access(&cli.command);
    let open = || Workspace::configured(dir.clone(), cli.queue.clone(), hook_policy, access);
    match cli.command {
        Commands::Lsp => lsp::serve(cli.dir, dir),
        Commands::Init => Workspace::init(dir),
        Commands::Push { edit, body, title } => {
            commands::command_push(open, edit, body, title, workspace::QueueEnd::Top)
        }
        Commands::Append { edit, body, title } => {
            commands::command_push(open, edit, body, title, workspace::QueueEnd::Bottom)
        }
        Commands::List {
            all,
            count,
            ids_only,
        } => commands::command_list(&open()?, all, count, ids_only, cli.headers),
        Commands::Open => commands::command_open(&open()?, cli.headers),
        Commands::Find { multi, all, body } => commands::command_find(&open()?, multi, all, body),
        Commands::Show {
            task_id,
            show_attrs,
            stable_id,
            latest_commit,
            raw,
        } => commands::command_show(&open()?, task_id, show_attrs, stable_id, latest_commit, raw),
        Commands::Follow {
            task_id,
            link_index,
            select,
            edit,
        } => commands::command_follow(&open()?, task_id, link_index, select, edit),
        Commands::Edit { body, task_id } => commands::command_edit(&open()?, task_id, body),
        Commands::Drop {
            closed_on_commit,
            task_id,
        } => commands::command_drop(&open()?, task_id, closed_on_commit),
        Commands::Abandon { task_id } => commands::command_abandon(&open()?, task_id),
        Commands::Reopen {
            body,
            no_queue,
            task_id,
        } => commands::command_reopen(&open()?, task_id, body, no_queue),
        Commands::Swap => open()?.swap_top(),
        Commands::Rot => open()?.rot(),
        Commands::Tor => open()?.tor(),
        Commands::Prioritize { task_id } => commands::command_prioritize(&open()?, task_id),
        Commands::Deprioritize { task_id } => commands::command_deprioritize(&open()?, task_id),
        Commands::Clean => commands::clean(dir),
        Commands::Export {
            ids,
            r#where,
            all,
            bind,
        } => commands::command_export(&open()?, ids, r#where, all, bind),
        Commands::Import { bind } => commands::command_import(&open()?, bind),
        Commands::Log { target } => commands::command_log(&open()?, target),
        Commands::GitSetup { remote } => commands::git_setup(&open()?, remote),
        Commands::GitPush { remote } => commands::git_push(&open()?, remote),
        Commands::GitPull { remote, rebase } => commands::git_pull(&open()?, remote, rebase),
        Commands::Share { target, task_id } => commands::command_share(&open()?, target, task_id),
        Commands::Assign {
            target,
            task_id,
            remote,
        } => commands::command_assign(&open()?, target, task_id, remote),
        Commands::Pull { source, task_id } => commands::command_pull(&open()?, source, task_id),
        Commands::Inbox { remote } => commands::command_inbox(&open()?, remote, cli.headers),
        Commands::Accept {
            key,
            task_id,
            remote,
        } => commands::command_accept(&open()?, key, task_id, remote),
        Commands::Reject { key, remote } => commands::command_reject(&open()?, key, remote),
        Commands::Prop { action } => commands::command_prop(&open()?, action, cli.headers),
        Commands::Namespace { action } => {
            commands::command_namespace(&open()?, action, cli.headers)
        }
        Commands::Queue { action } => commands::command_queue(&open()?, action, cli.headers),
        Commands::Remote { action } => commands::command_remote(&open()?, action),
        Commands::Hook { action } => commands::command_hook(&open()?, action, cli.headers),
        Commands::Switch { name } => commands::resolve_and_switch_namespace(&open()?, name),
        Commands::Completion { shell } => {
            generate(shell, &mut Cli::command(), "tsk", &mut io::stdout());
            Ok(())
        }
        Commands::Skill => {
            io::stdout().write_all(include_bytes!("../../SKILL.md"))?;
            Ok(())
        }
        Commands::Serv { args } => serv::serve(open()?, args),
        #[cfg(feature = "mcp")]
        Commands::Mcp => mcp::serve(dir, cli.queue),
    }
}

/// Parse the CLI from `std::env::args()` and execute. Returns the process
/// exit code so callers (the `tsk` and `git-tsk` bins) can hand it to
/// `std::process::exit`.
pub fn run() -> i32 {
    result_exit_code(dispatch(Cli::parse()))
}

fn result_exit_code(result: Result<()>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            2
        }
    }
}

/// Dedicated entry point for the `tsk-serv` binary.
pub fn run_serv() -> i32 {
    result_exit_code(serv::run())
}

#[cfg(test)]
mod invocation_tests {
    use super::*;

    #[test]
    fn invocation_state_is_local() {
        let dir = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(dir.path()).unwrap();
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "Test").unwrap();
        config.set_str("user.email", "test@example.com").unwrap();
        let ws = Workspace::from_path(dir.path().to_path_buf(), Access::Write).unwrap();
        let hook = hooks::HookId::index(hooks::HookPhase::Pre, hooks::IndexOp::Push);
        ws.create_hook(&hook, b"#!/bin/sh\nexit 1\n").unwrap();
        // Test policy reset without script execution in multithreaded libtest.
        ws.untrust_hook(&hook).unwrap();

        let invoke = |args: &[&str]| {
            let cli = Cli::try_parse_from(
                ["tsk", "-C", dir.path().to_str().unwrap()]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
            .unwrap();
            dispatch(cli)
        };

        invoke(&["--queue", "first", "--no-hooks", "push", "First"]).unwrap();
        invoke(&["--queue", "second", "--no-hooks", "push", "Second"]).unwrap();
        assert_eq!(ws.read_queue_stack("first").unwrap().len(), 1);
        assert_eq!(ws.read_queue_stack("second").unwrap().len(), 1);
        assert_eq!(ws.queue().unwrap(), "tsk");
        assert!(ws.read_stack().unwrap().is_empty());

        // A fresh workspace and a later invocation must enforce hook trust again.
        let fresh = Workspace::from_path(dir.path().to_path_buf(), Access::Write).unwrap();
        assert!(
            fresh
                .create_and_queue("Blocked".into(), String::new(), workspace::QueueEnd::Top)
                .unwrap_err()
                .to_string()
                .contains("not trusted")
        );
        assert!(
            invoke(&["push", "Blocked"])
                .unwrap_err()
                .to_string()
                .contains("not trusted")
        );
        assert!(ws.read_stack().unwrap().is_empty());
    }
}
