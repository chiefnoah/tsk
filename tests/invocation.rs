use std::path::Path;
use std::process::{Command, Output};

fn command(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tsk"));
    command.current_dir(dir).env_remove("TSK_ROOT");
    command
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn repo(dir: &Path) {
    let repo = git2::Repository::init(dir).unwrap();
    let mut config = repo.config().unwrap();
    config.set_str("user.name", "Test").unwrap();
    config.set_str("user.email", "test@example.com").unwrap();
}

#[test]
fn non_repo_commands_stay_lazy() {
    let dir = tempfile::tempdir().unwrap();
    for args in [&["completion", "-s", "bash"][..], &["skill"]] {
        success(command(dir.path()).args(args).output().unwrap());
    }
    assert!(
        !command(dir.path())
            .arg("init")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!dir.path().join(".git").exists());

    repo(dir.path());
    success(command(dir.path()).arg("init").output().unwrap());
    assert!(dir.path().join(".git/tsk/namespace").exists());
}

#[test]
fn invalid_input_skips_bootstrap() {
    use std::io::Write;
    use std::process::Stdio;

    for op in ["push", "append"] {
        let dir = tempfile::tempdir().unwrap();
        repo(dir.path());
        let mut child = command(dir.path())
            .args([op, "-"])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&[0xff]).unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(!result.status.success());
        assert!(!dir.path().join(".git/tsk").exists(), "{op} created state");
    }
}

fn invalid_selector_reason(kind: &str, invalid: &str) -> String {
    if invalid.is_empty() {
        format!("{kind} name cannot be empty")
    } else {
        format!("{kind} '{invalid}' must contain only alphanumerics, '-', or '_'")
    }
}

fn check_selector_contract(dir: &Path, selector: &str, kind: &str) {
    const SELECTED: &str = "équipe-東京_2";
    const ERROR_EXIT: i32 = 2;
    let run = |args: &[&str]| command(dir).args(args).output().unwrap();
    assert_eq!(
        success(run(&[selector, "switch", SELECTED])),
        format!("Switched to {selector} '{SELECTED}'\n")
    );

    // A decomposed accent is not a Unicode alphanumeric character.
    for invalid in ["", "bad/name", "e\u{301}"] {
        let reason = invalid_selector_reason(kind, invalid);
        let out = run(&[selector, "switch", invalid]);
        assert_eq!(out.status.code(), Some(ERROR_EXIT));
        assert!(out.stdout.is_empty());
        assert_eq!(
            out.stderr,
            format!("General parsing error: {reason}\n").as_bytes()
        );
        assert_eq!(
            success(run(&[selector, "current"])),
            format!("{SELECTED}\n")
        );
    }
}

#[test]
fn selector_name_contract() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    for (selector, kind) in [("namespace", "Namespace"), ("queue", "Queue")] {
        check_selector_contract(dir.path(), selector, kind);
    }
}

#[test]
fn root_precedence() {
    let outside = tempfile::tempdir().unwrap();
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    repo(first.path());
    repo(second.path());
    success(
        command(outside.path())
            .env("TSK_ROOT", first.path())
            .args(["push", "First"])
            .output()
            .unwrap(),
    );
    success(
        command(outside.path())
            .env("TSK_ROOT", first.path())
            .arg("-C")
            .arg(second.path())
            .args(["push", "Second"])
            .output()
            .unwrap(),
    );
    for (dir, expected, excluded) in [
        (first.path(), "First", "Second"),
        (second.path(), "Second", "First"),
    ] {
        let list = success(command(dir).arg("list").output().unwrap());
        assert!(list.contains(expected));
        assert!(!list.contains(excluded));
    }
}

#[test]
fn follow_keeps_workspace() {
    let dir = tempfile::tempdir().unwrap();
    repo(dir.path());
    for args in [
        &["-q", "selected", "push", "Target", "-b", "Original"][..],
        &["-q", "selected", "push", "Source", "-b", "[[tsk-1]]"],
    ] {
        success(command(dir.path()).args(args).output().unwrap());
    }
    let shown = success(
        command(dir.path())
            .args(["-q", "selected", "follow", "-l", "1"])
            .output()
            .unwrap(),
    );
    assert!(shown.contains("Target"));
    assert!(shown.contains("Original"));
}

#[cfg(feature = "mcp")]
fn write_mcp_init(mut stdin: std::process::ChildStdin) -> std::process::ChildStdin {
    use std::io::Write;
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-03-26","capabilities":{{}},"clientInfo":{{"name":"test","version":"1"}}}}}}"#
    )
    .unwrap();
    stdin
}

#[cfg(feature = "mcp")]
fn read_line_from(stdout: std::process::ChildStdout) -> String {
    use std::io::{BufRead, BufReader};
    let mut response = String::new();
    BufReader::new(stdout).read_line(&mut response).unwrap();
    response
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_starts_outside_repository() {
    use std::process::Stdio;

    let dir = tempfile::tempdir().unwrap();
    let mut child = command(dir.path())
        .args(["--no-hooks", "-q", "selected", "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = write_mcp_init(child.stdin.take().unwrap());
    // A successful handshake proves that MCP does not open a workspace at startup.
    let response = read_line_from(child.stdout.take().unwrap());
    assert!(response.contains("\"result\""), "{response}");
    assert!(!dir.path().join(".git").exists());
    drop(stdin);
    child.kill().unwrap();
    child.wait().unwrap();
}
