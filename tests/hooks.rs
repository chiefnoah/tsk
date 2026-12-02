use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn tsk_bin() -> &'static str {
    env!("CARGO_BIN_EXE_tsk")
}

fn init_git_repo(dir: &Path) {
    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "Tester"][..],
        &["config", "user.email", "tester@example.com"][..],
    ] {
        let status = Command::new("git")
            .current_dir(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }
}

fn run_tsk(dir: &Path, args: &[&str], stdin: Option<&str>) -> Output {
    let mut cmd = Command::new(tsk_bin());
    cmd.arg("-C").arg(dir).args(args);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd.spawn().unwrap();
    if let Some(input) = stdin {
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    }
    child.wait_with_output().unwrap()
}

fn review_state_machine_script() -> &'static str {
    r#"#!/bin/sh
if [ "$TSK_PROP_NEW_COUNT" -gt 1 ]; then
  echo "review allows at most one value" >&2
  exit 1
fi
case "$TSK_PROP_OLD:$TSK_PROP_NEW" in
  :requested) exit 0 ;;
  requested:submitted|requested:cancelled) exit 0 ;;
  submitted:cancelled|submitted:pending) exit 0 ;;
  *)
    echo "invalid review transition: ${TSK_PROP_OLD:-unset} -> ${TSK_PROP_NEW:-unset}" >&2
    exit 1
    ;;
esac
"#
}

#[test]
fn property_hook_enforces_state_machine_and_bypass_flag() {
    let tmp = tempfile::tempdir().unwrap();
    init_git_repo(tmp.path());

    assert!(
        run_tsk(tmp.path(), &["push", "--", "Ship hooks"], None)
            .status
            .success()
    );

    let create = run_tsk(
        tmp.path(),
        &["hook", "create", "prop/review", "-f", "-"],
        Some(review_state_machine_script()),
    );
    assert!(
        create.status.success(),
        "create failed: {}",
        String::from_utf8_lossy(&create.stderr)
    );

    // Invalid initial state is rejected and prints hook stderr.
    let bad_init = run_tsk(
        tmp.path(),
        &["prop", "set", "-t", "1", "review", "submitted"],
        None,
    );
    assert!(!bad_init.status.success());
    let stderr = String::from_utf8_lossy(&bad_init.stderr);
    assert!(
        stderr.contains("invalid review transition: unset -> submitted"),
        "stderr: {stderr}"
    );

    // Property was not written.
    let get = run_tsk(tmp.path(), &["prop", "get", "-t", "1", "review"], None);
    assert!(!get.status.success());

    // Valid transition: unset -> requested -> submitted -> pending.
    assert!(
        run_tsk(
            tmp.path(),
            &["prop", "set", "-t", "1", "review", "requested"],
            None
        )
        .status
        .success()
    );
    assert!(
        run_tsk(
            tmp.path(),
            &["prop", "set", "-t", "1", "review", "submitted"],
            None
        )
        .status
        .success()
    );
    assert!(
        run_tsk(
            tmp.path(),
            &["prop", "set", "-t", "1", "review", "pending"],
            None
        )
        .status
        .success()
    );

    // Invalid transition from pending is rejected.
    let bad_next = run_tsk(
        tmp.path(),
        &["prop", "set", "-t", "1", "review", "requested"],
        None,
    );
    assert!(!bad_next.status.success());

    // Bypass with --no-hooks succeeds.
    let bypassed = run_tsk(
        tmp.path(),
        &[
            "--no-hooks",
            "prop",
            "set",
            "-t",
            "1",
            "review",
            "requested",
        ],
        None,
    );
    assert!(bypassed.status.success());

    // Bypass alias --no-verify also succeeds.
    let bypassed_alias = run_tsk(
        tmp.path(),
        &["prop", "set", "--no-verify", "-t", "1", "review", "done"],
        None,
    );
    assert!(bypassed_alias.status.success());
}

#[test]
fn index_hooks_cancel_before_mutation_and_forward_warnings() {
    let tmp = tempfile::tempdir().unwrap();
    init_git_repo(tmp.path());

    // Reject push when title contains "BLOCK".
    let push_hook = r#"#!/bin/sh
case "$TSK_TITLE" in
  *BLOCK*)
    echo "blocked by push hook" >&2
    exit 1
    ;;
esac
echo "push hook warning" >&2
exit 0
"#;
    assert!(
        run_tsk(
            tmp.path(),
            &["hook", "create", "index/push", "-f", "-"],
            Some(push_hook),
        )
        .status
        .success()
    );

    // Blocked push creates no task.
    let blocked = run_tsk(tmp.path(), &["push", "--", "BLOCK this"], None);
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("blocked by push hook"));
    let list = run_tsk(tmp.path(), &["list"], None);
    assert!(String::from_utf8_lossy(&list.stdout).contains("*No tasks*"));

    // Allowed push forwards stderr warning and creates task.
    let ok_push = run_tsk(tmp.path(), &["push", "--", "Allow this"], None);
    assert!(ok_push.status.success());
    assert!(String::from_utf8_lossy(&ok_push.stderr).contains("push hook warning"));

    // Create a second task, then install a failing swap hook.
    assert!(
        run_tsk(tmp.path(), &["push", "--", "Second task"], None)
            .status
            .success()
    );
    let swap_hook = "#!/bin/sh\necho 'no swapping' >&2\nexit 1\n";
    assert!(
        run_tsk(
            tmp.path(),
            &["hook", "create", "index/swap", "-f", "-"],
            Some(swap_hook),
        )
        .status
        .success()
    );

    let before = String::from_utf8(run_tsk(tmp.path(), &["list", "-i"], None).stdout).unwrap();
    let swap = run_tsk(tmp.path(), &["swap"], None);
    assert!(!swap.status.success());
    assert!(String::from_utf8_lossy(&swap.stderr).contains("no swapping"));
    let after = String::from_utf8(run_tsk(tmp.path(), &["list", "-i"], None).stdout).unwrap();
    assert_eq!(before, after);

    // Failing drop hook leaves task on queue and open.
    let drop_hook = "#!/bin/sh\necho 'drop denied' >&2\nexit 1\n";
    assert!(
        run_tsk(
            tmp.path(),
            &["hook", "create", "index/drop", "-f", "-"],
            Some(drop_hook),
        )
        .status
        .success()
    );
    let drop = run_tsk(tmp.path(), &["drop", "-t", "1"], None);
    assert!(!drop.status.success());
    assert!(String::from_utf8_lossy(&drop.stderr).contains("drop denied"));
    let status = run_tsk(tmp.path(), &["prop", "get", "-t", "1", "status"], None);
    assert_eq!(String::from_utf8_lossy(&status.stdout).trim(), "open");
}

#[test]
fn hook_crud_and_log_history() {
    let tmp = tempfile::tempdir().unwrap();
    init_git_repo(tmp.path());

    assert!(
        run_tsk(
            tmp.path(),
            &["hook", "create", "index/rot", "-f", "-"],
            Some("#!/bin/sh\nexit 0\n"),
        )
        .status
        .success()
    );

    let listed = run_tsk(tmp.path(), &["hook", "list", "--headers"], None);
    let list_out = String::from_utf8_lossy(&listed.stdout);
    assert!(list_out.contains("hook\ttrust\tblob"));
    assert!(list_out.contains("index/rot\ttrusted\t"));

    let shown = run_tsk(tmp.path(), &["hook", "show", "index/rot"], None);
    assert_eq!(
        String::from_utf8_lossy(&shown.stdout),
        "#!/bin/sh\nexit 0\n"
    );

    assert!(
        run_tsk(
            tmp.path(),
            &["hook", "edit", "index/rot", "-f", "-"],
            Some("#!/bin/sh\necho edited >&2\nexit 0\n"),
        )
        .status
        .success()
    );
    let shown2 = run_tsk(tmp.path(), &["hook", "show", "index/rot"], None);
    assert!(String::from_utf8_lossy(&shown2.stdout).contains("echo edited"));

    assert!(
        run_tsk(tmp.path(), &["hook", "delete", "index/rot"], None)
            .status
            .success()
    );
    let empty_list = run_tsk(tmp.path(), &["hook", "list"], None);
    assert!(String::from_utf8_lossy(&empty_list.stdout).contains("*No hooks*"));

    // All three commits (create, edit, delete) are recorded in `tsk log hooks`.
    let log = run_tsk(tmp.path(), &["log", "hooks"], None);
    let log_out = String::from_utf8_lossy(&log.stdout);
    assert!(log_out.contains("delete hook index/rot"));
    assert!(log_out.contains("edit hook index/rot"));
    assert!(log_out.contains("create hook index/rot"));
}

#[test]
fn pulled_hooks_require_explicit_local_trust() {
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("remote.git");
    let clone_a = tmp.path().join("clone_a");
    let clone_b = tmp.path().join("clone_b");

    assert!(
        Command::new("git")
            .args(["init", "--bare", "-q"])
            .arg(&bare)
            .status()
            .unwrap()
            .success()
    );
    for clone in [&clone_a, &clone_b] {
        assert!(
            Command::new("git")
                .args(["clone", "-q"])
                .arg(&bare)
                .arg(clone)
                .status()
                .unwrap()
                .success()
        );
        for args in [
            &["config", "user.name", "Tester"][..],
            &["config", "user.email", "tester@example.com"][..],
        ] {
            assert!(
                Command::new("git")
                    .current_dir(clone)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }

    // Clone A creates a task + hook and pushes.
    assert!(
        run_tsk(&clone_a, &["push", "--", "Shared task"], None)
            .status
            .success()
    );
    assert!(
        run_tsk(
            &clone_a,
            &["hook", "create", "prop/review", "-f", "-"],
            Some(review_state_machine_script()),
        )
        .status
        .success()
    );
    assert!(run_tsk(&clone_a, &["git-push"], None).status.success());

    // Clone B pulls; hook is untrusted and blocks until trusted.
    assert!(run_tsk(&clone_b, &["git-pull"], None).status.success());
    let listed = run_tsk(&clone_b, &["hook", "list"], None);
    assert!(String::from_utf8_lossy(&listed.stdout).contains("prop/review\tuntrusted\t"));

    let blocked = run_tsk(
        &clone_b,
        &["prop", "set", "-t", "1", "review", "requested"],
        None,
    );
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("not trusted"));

    // Trusting in Clone B allows valid transitions and enforces rules.
    assert!(
        run_tsk(&clone_b, &["hook", "trust", "prop/review"], None)
            .status
            .success()
    );
    assert!(
        run_tsk(
            &clone_b,
            &["prop", "set", "-t", "1", "review", "requested"],
            None
        )
        .status
        .success()
    );

    // Clone A edits the hook and pushes; Clone B pulls -> untrusted again.
    assert!(
        run_tsk(
            &clone_a,
            &["hook", "edit", "prop/review", "-f", "-"],
            Some("#!/bin/sh\nexit 0\n"),
        )
        .status
        .success()
    );
    assert!(run_tsk(&clone_a, &["git-push"], None).status.success());
    assert!(run_tsk(&clone_b, &["git-pull"], None).status.success());

    let blocked_after_edit = run_tsk(
        &clone_b,
        &["prop", "set", "-t", "1", "review", "submitted"],
        None,
    );
    assert!(!blocked_after_edit.status.success());
    assert!(String::from_utf8_lossy(&blocked_after_edit.stderr).contains("not trusted"));
}
