use lsp_server::Message;
use serde_json::{Value, json};
use std::io::{Cursor, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use url::Url;

fn task(dir: &Path, args: &[&str]) {
    let output = Command::new(env!("CARGO_BIN_EXE_tsk"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn request(id: i32, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params})
}

fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0", "method":method, "params":params})
}

fn spawn_lsp(cwd: &Path, pinned: Option<&Path>) -> Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tsk"));
    if let Some(path) = pinned {
        command.arg("-C").arg(path);
    }
    command
        .current_dir(cwd)
        .arg("lsp")
        .env_remove("TSK_ROOT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn write_lsp_messages(mut input: impl Write, messages: Vec<Value>) {
    for message in messages {
        let body = message.to_string();
        write!(input, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    }
}

fn read_lsp_replies(stdout: Vec<u8>) -> Vec<Value> {
    let mut stream = Cursor::new(stdout);
    std::iter::from_fn(|| Message::read(&mut stream).unwrap())
        .map(|message| serde_json::to_value(message).unwrap())
        .collect()
}

fn transcript(cwd: &Path, pinned: Option<&Path>, messages: Vec<Value>) -> Vec<Value> {
    let mut child = spawn_lsp(cwd, pinned);
    write_lsp_messages(child.stdin.take().unwrap(), messages);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    read_lsp_replies(output.stdout)
}

fn exchange(cwd: &Path, pinned: Option<&Path>, messages: Vec<Value>) -> Vec<Value> {
    transcript(cwd, pinned, messages)
        .into_iter()
        .filter(|m| m.get("id").is_some())
        .collect()
}

#[test]
fn diagnostics_follow_unsaved_changes() {
    let project = tempfile::tempdir().unwrap();
    git2::Repository::init(project.path()).unwrap();
    task(project.path(), &["push", "Local task"]);
    task(project.path(), &["namespace", "switch", "review"]);
    task(project.path(), &["push", "Review task"]);
    task(project.path(), &["drop", "-T", "tsk-1"]);
    task(project.path(), &["namespace", "switch", "tsk"]);
    task(project.path(), &["push", "Only in the active namespace"]);
    let cwd = tempfile::tempdir().unwrap();
    let uri = "untitled:draft.tsk";
    let change = |version, text| {
        notification(
            "textDocument/didChange",
            json!({
                "textDocument":{"uri":uri,"version":version}, "contentChanges":[{"text":text}]
            }),
        )
    };
    let messages = transcript(
        cwd.path(),
        Some(project.path()),
        vec![
            request(0, "initialize", json!({"capabilities":{}})),
            notification("initialized", json!({})),
            notification(
                "textDocument/didOpen",
                json!({"textDocument":{
                    "uri":uri,"languageId":"tsk","version":1,
                    "text":"[[tsk-2]]\r\n😀 [[review/tsk-2]] [[jira-9]] [[tsk-"
                }}),
            ),
            change(2, "[[review/tsk-1]] [[tsk-2]]"),
            change(3, "[[tsk-9]] [[tsk-9]]"),
            notification("textDocument/didClose", json!({"textDocument":{"uri":uri}})),
            request(1, "shutdown", Value::Null),
            notification("exit", Value::Null),
        ],
    );
    let reports: Vec<_> = messages
        .iter()
        .filter(|m| m["method"] == "textDocument/publishDiagnostics")
        .map(|m| &m["params"])
        .collect();
    assert_eq!(reports.len(), 4);
    assert!(reports.iter().all(|r| r["uri"] == uri));
    let warnings = reports[0]["diagnostics"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(reports[0]["version"], 1);
    assert_eq!(warnings[0]["severity"], 2);
    assert!(
        warnings[0]["message"]
            .as_str()
            .unwrap()
            .contains("review/tsk-2")
    );
    assert_eq!(
        warnings[0]["range"],
        json!({"start":{"line":1,"character":3},"end":{"line":1,"character":19}})
    );
    assert_eq!(reports[1]["version"], 2);
    assert_eq!(reports[1]["diagnostics"], json!([]));
    assert_eq!(reports[2]["diagnostics"].as_array().unwrap().len(), 2);
    assert_eq!(reports[3]["diagnostics"], json!([]));
}

#[test]
fn quickfix_lists_only_live_targets_for_the_selected_link() {
    let project = tempfile::tempdir().unwrap();
    git2::Repository::init(project.path()).unwrap();
    task(project.path(), &["push", "Local title"]);
    task(project.path(), &["namespace", "switch", "archive"]);
    task(project.path(), &["push", "Archived title"]);
    task(project.path(), &["drop", "-T", "tsk-1"]);
    task(project.path(), &["namespace", "switch", "tsk"]);
    let uri = "untitled:draft.tsk";
    let actions = |id, start, end, kind| {
        request(
            id,
            "textDocument/codeAction",
            json!({
                "textDocument":{"uri":uri},"context":{"diagnostics":[],"only":[kind]},
                "range":{"start":{"line":0,"character":start},"end":{"line":0,"character":end}}
            }),
        )
    };
    let replies = exchange(
        project.path(),
        None,
        vec![
            request(
                0,
                "initialize",
                json!({"capabilities":{"workspace":{"workspaceEdit":{"documentChanges":true}}}}),
            ),
            notification("initialized", json!({})),
            notification(
                "textDocument/didOpen",
                json!({"textDocument":{"uri":uri,"version":4,"languageId":"tsk","text":"Draft"}}),
            ),
            notification(
                "textDocument/didChange",
                json!({"textDocument":{"uri":uri,"version":5},"contentChanges":[{
                    "text":"😀 [[review/tsk-1]] [[tsk-1]] [[tsk-9]] [[jira-1]] [[tsk-"}]}),
            ),
            actions(1, 3, 19, "quickfix"),
            actions(2, 4, 4, "refactor"),
            actions(3, 21, 21, "quickfix"),
            actions(4, 32, 32, "quickfix"),
            actions(5, 41, 41, "quickfix"),
            actions(6, 54, 54, "quickfix"),
            actions(7, 3, 29, "quickfix"),
            request(8, "shutdown", Value::Null),
            notification("exit", Value::Null),
        ],
    );
    let fixes = replies[1]["result"]
        .as_array()
        .expect("expected quick fixes");
    assert_eq!(fixes.len(), 2);
    for (fix, (name, title)) in fixes
        .iter()
        .zip([("archive", "Archived title"), ("tsk", "Local title")])
    {
        let link = format!("[[{name}/tsk-1]]");
        let label = fix["title"].as_str().unwrap();
        assert!(label.contains(&link) && label.contains(title));
        assert_eq!(fix["kind"], "quickfix");
        assert_eq!(
            fix["edit"]["documentChanges"],
            json!([{"textDocument":{"uri":uri,"version":5},
            "edits":[{"newText":link,"range":{"start":{"line":0,"character":3},"end":{"line":0,"character":19}}}]}])
        );
    }
    for reply in &replies[2..=7] {
        assert_eq!(reply["result"], json!([]), "{reply}");
    }
}

#[test]
fn editor_completes_and_colors_unsaved_links() {
    let project = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init(project.path()).unwrap();
    repo.config()
        .unwrap()
        .set_str("user.name", "Tester")
        .unwrap();
    repo.config()
        .unwrap()
        .set_str("user.email", "tester@example.invalid")
        .unwrap();
    task(project.path(), &["push", "Publish release"]);
    task(project.path(), &["namespace", "switch", "review"]);
    task(project.path(), &["push", "Check release"]);
    task(project.path(), &["namespace", "switch", "tsk"]);

    // The editor process and unsaved buffer are both outside the project.
    let cwd = tempfile::tempdir().unwrap();
    let doc = json!({"uri":"untitled:task.tsk"});
    let change = |text: &str, version| {
        notification(
            "textDocument/didChange",
            json!({
                "textDocument":{"uri":doc["uri"],"version":version}, "contentChanges":[{"text":text}]
            }),
        )
    };
    let complete = |id, line, character| {
        request(
            id,
            "textDocument/completion",
            json!({
                "textDocument":doc, "position":{"line":line, "character":character}
            }),
        )
    };
    let highlight = |id| {
        request(
            id,
            "textDocument/semanticTokens/full",
            json!({"textDocument":doc}),
        )
    };
    let replies = exchange(
        cwd.path(),
        None,
        vec![
            request(
                0,
                "initialize",
                json!({"capabilities":{}, "rootUri":Url::from_directory_path(project.path()).unwrap()}),
            ),
            notification("initialized", json!({})),
            notification(
                "textDocument/didOpen",
                json!({"textDocument":{"uri":doc["uri"], "languageId":"tsk", "version":1,
            "text":"😀 [[tsk-1]] [[review/tsk-1]] [[jira-9]]\r\n[[tsk-42]]"}}),
            ),
            highlight(1),
            complete(2, 0, 9),
            change("😀 [[review/tsk-]]", 2),
            complete(3, 0, 16),
            change("before [[pub", 3),
            complete(4, 0, 12),
            complete(5, 0, 2),
            highlight(6),
            notification("textDocument/didClose", json!({"textDocument":doc})),
            highlight(7),
            request(8, "shutdown", Value::Null),
            notification("exit", Value::Null),
        ],
    );
    assert_eq!(replies.len(), 9);
    let caps = &replies[0]["result"]["capabilities"];
    assert_eq!(caps["semanticTokensProvider"]["full"], true);
    assert_eq!(
        caps["completionProvider"]["triggerCharacters"],
        json!(["[", "/"])
    );
    assert_eq!(
        replies[1]["result"]["data"],
        json!([0, 3, 9, 0, 0, 0, 10, 16, 0, 0, 1, 0, 10, 0, 0])
    );
    let local = &replies[2]["result"]["items"][0];
    assert_eq!(local["label"], "tsk-1");
    assert_eq!(local["detail"], "Publish release");
    assert_eq!(
        local["textEdit"],
        json!({"range":{"start":{"line":0,"character":5},"end":{"line":0,"character":12}},"newText":"tsk-1]]"})
    );
    let qualified = &replies[3]["result"]["items"][0];
    assert_eq!(qualified["detail"], "Check release");
    assert_eq!(qualified["textEdit"]["newText"], "review/tsk-1]]");
    assert_eq!(
        replies[4]["result"]["items"][0]["textEdit"]["newText"],
        "tsk-1]]"
    );
    assert!(replies[5]["result"].is_null());
    assert_eq!(replies[6]["result"]["data"], json!([]));
    assert!(replies[7]["result"].is_null());
    assert!(replies[8]["error"].is_null());
}

#[test]
fn fuzzy_search_preserves_namespace_and_id_edits() {
    let project = tempfile::tempdir().unwrap();
    git2::Repository::init(project.path()).unwrap();
    task(
        project.path(),
        &["push", "Queue policy\n\nRetry with exponential backoff."],
    );
    task(project.path(), &["push", "Retry backoff"]);
    task(project.path(), &["namespace", "switch", "review"]);
    task(
        project.path(),
        &["push", "Review policy\n\nRetry via delayed backoff."],
    );
    task(project.path(), &["namespace", "switch", "tsk"]);
    let uri = "untitled:links.tsk";
    let lines = [
        "😀 [[RTY bkof",
        "[[review/rty bkof",
        "[[tsk-1]]",
        "[[review/tsk-1]]",
        "[[missing/rty bkof",
    ];
    let mut messages = vec![
        request(0, "initialize", json!({"capabilities":{}})),
        notification("initialized", json!({})),
        notification(
            "textDocument/didOpen",
            json!({"textDocument":{"uri":uri,"languageId":"tsk","version":1,"text":lines.join("\n")}}),
        ),
    ];
    for (line, text) in lines.iter().enumerate() {
        messages.push(request(line as i32 + 1, "textDocument/completion", json!({"textDocument":{"uri":uri},
            "position":{"line":line,"character":text.trim_end_matches(']').encode_utf16().count()}})));
    }
    messages.extend([
        request(6, "shutdown", Value::Null),
        notification("exit", Value::Null),
    ]);
    let replies = exchange(project.path(), None, messages);
    let items = |i: usize| replies[i]["result"]["items"].as_array().unwrap();
    assert_eq!(items(1).len(), 2);
    assert_eq!(items(1)[0]["label"], "tsk-2");
    let body = &items(1)[1];
    assert!(body["detail"].as_str().unwrap().contains("Queue policy"));
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("exponential backoff")
    );
    assert_eq!(
        body["textEdit"],
        json!({"range":{"start":{"line":0,"character":5},"end":{"line":0,"character":13}},"newText":"tsk-1]]"})
    );
    assert_eq!(items(2).len(), 1);
    assert_eq!(items(2)[0]["textEdit"]["newText"], "review/tsk-1]]");
    assert!(
        items(2)[0]["detail"]
            .as_str()
            .unwrap()
            .contains("Review policy")
    );
    for i in [3, 4] {
        assert_eq!(items(i)[0]["textEdit"]["newText"], lines[i - 1][2..]);
        assert_eq!(
            items(i)[0]["textEdit"]["range"]["end"]["character"],
            lines[i - 1].len()
        );
    }
    assert!(items(5).is_empty());
}

#[test]
fn hover_and_definition_resolve_the_link_namespace() {
    let project = tempfile::tempdir().unwrap();
    git2::Repository::init(project.path()).unwrap();
    task(project.path(), &["push", "Local task"]);
    task(project.path(), &["namespace", "switch", "review"]);
    task(project.path(), &["push", "Review *draft*"]);
    task(project.path(), &["drop", "-T", "tsk-1"]);
    task(project.path(), &["namespace", "switch", "tsk"]);

    let doc = json!({"uri":"untitled:hover.tsk"});
    let at = |id, method, character| {
        request(
            id,
            method,
            json!({
                "textDocument":doc, "position":{"line":1,"character":character}
            }),
        )
    };
    let hover = |id, character| at(id, "textDocument/hover", character);
    let definition = |id, character| at(id, "textDocument/definition", character);
    let replies = exchange(
        project.path(),
        None,
        vec![
            request(0, "initialize", json!({"capabilities":{}})),
            notification("initialized", json!({})),
            notification(
                "textDocument/didOpen",
                json!({"textDocument":{
                    "uri":doc["uri"], "languageId":"tsk", "version":1, "text":"draft"
                }}),
            ),
            notification(
                "textDocument/didChange",
                json!({
                    "textDocument":{"uri":doc["uri"],"version":2},
                    "contentChanges":[{"text":"draft\r\n😀 [[tsk-1]] [[review/tsk-1]] [[jira-9]] [[tsk-2]] [[tsk-"}]
                }),
            ),
            hover(1, 3),
            hover(2, 28),
            hover(3, 29),
            hover(4, 35),
            hover(5, 43),
            hover(6, 54),
            definition(7, 3),
            definition(8, 28),
            definition(9, 14),
            definition(10, 43),
            definition(11, 35),
            notification("textDocument/didClose", json!({"textDocument":doc})),
            hover(12, 3),
            definition(13, 3),
            request(14, "shutdown", Value::Null),
            notification("exit", Value::Null),
        ],
    );
    assert_eq!(replies[0]["result"]["capabilities"]["hoverProvider"], true);
    assert_eq!(
        replies[0]["result"]["capabilities"]["definitionProvider"],
        true
    );
    let preview = |start, end, value| {
        json!({
            "contents":{"kind":"plaintext","value":value},
            "range":{"start":{"line":1,"character":start},"end":{"line":1,"character":end}}
        })
    };
    assert_eq!(
        replies[1]["result"],
        preview(3, 12, "Local task\nStatus: open")
    );
    assert_eq!(
        replies[2]["result"],
        preview(13, 29, "Review *draft*\nStatus: done")
    );
    let local = &replies[7]["result"];
    let qualified = &replies[8]["result"];
    assert_ne!(local["uri"], qualified["uri"]);
    assert_eq!(qualified, &replies[9]["result"]);
    for location in [local, qualified] {
        let uri = Url::parse(location["uri"].as_str().unwrap()).unwrap();
        assert!(
            !uri.to_file_path().unwrap().exists(),
            "Snapshot survived shutdown"
        );
        assert_eq!(location["range"]["start"], json!({"line":0,"character":0}));
    }
    for reply in replies[3..=6].iter().chain(&replies[10..=13]) {
        assert!(
            reply["error"].is_null() && reply["result"].is_null(),
            "{reply}"
        );
    }
}

#[test]
#[ignore = "requires Neovim 0.11 or later"]
fn neovim_completes_body_and_id_links() {
    let project = tempfile::tempdir().unwrap();
    git2::Repository::init(project.path()).unwrap();
    task(
        project.path(),
        &["push", "Queue policy\n\nRetry with exponential backoff."],
    );
    task(project.path(), &["namespace", "switch", "review"]);
    task(
        project.path(),
        &["push", "Review policy\n\nRetry after backoff."],
    );
    task(project.path(), &["namespace", "switch", "tsk"]);
    run_neovim(project.path(), "completion.lua");
}

#[test]
#[ignore = "requires Neovim 0.11 or later"]
fn neovim_follows_link_and_returns() {
    let project = tempfile::tempdir().unwrap();
    git2::Repository::init(project.path()).unwrap();
    task(project.path(), &["push", "Local task"]);
    task(project.path(), &["namespace", "switch", "review"]);
    task(project.path(), &["push", "Review task\n\nReview body"]);
    task(project.path(), &["namespace", "switch", "tsk"]);
    run_neovim(project.path(), "definition.lua");
}

#[test]
#[ignore = "requires Neovim 0.11 or later"]
fn neovim_applies_and_undoes_quickfix() {
    let project = tempfile::tempdir().unwrap();
    git2::Repository::init(project.path()).unwrap();
    task(project.path(), &["push", "Local task"]);
    task(project.path(), &["namespace", "switch", "archive"]);
    task(project.path(), &["push", "Archive task"]);
    run_neovim(project.path(), "quickfix.lua");
}

#[test]
#[ignore = "requires Neovim 0.11 or later"]
fn neovim_clears_link_warning() {
    let project = tempfile::tempdir().unwrap();
    git2::Repository::init(project.path()).unwrap();
    task(project.path(), &["push", "Local task"]);
    run_neovim(project.path(), "diagnostics.lua");
}

fn run_neovim(project: &Path, script: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let bin = Path::new(env!("CARGO_BIN_EXE_tsk")).parent().unwrap();
    let paths = std::env::var_os("PATH").unwrap_or_default();
    let paths = std::iter::once(bin.to_owned()).chain(std::env::split_paths(&paths));
    let output = Command::new("nvim")
        .args(["--headless", "--clean", "-l"])
        .arg(root.join("tests/editors").join(script))
        .current_dir(project)
        .env("TSK_NVIM_CONFIG", root.join("docs/editors/neovim.lua"))
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env_remove("TSK_ROOT")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn hover_remains_available_during_clean() {
    let project = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init(project.path()).unwrap();
    task(project.path(), &["push", "Original title"]);

    // Hold the same exclusive lease as clean for the duration of both CLI calls.
    let lease = std::fs::File::options()
        .read(true)
        .write(true)
        .open(repo.commondir().join("tsk/clean-writers"))
        .unwrap();
    lease.lock().unwrap();
    let rejected = Command::new(env!("CARGO_BIN_EXE_tsk"))
        .arg("-C")
        .arg(project.path())
        .args(["edit", "-t", "1", "-b", "blocked"])
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("clean conflict"));

    let uri = "untitled:reader.tsk";
    let replies = exchange(
        project.path(),
        Some(project.path()),
        vec![
            request(0, "initialize", json!({"capabilities":{}})),
            notification("initialized", json!({})),
            notification(
                "textDocument/didOpen",
                json!({"textDocument":{
                    "uri":uri, "version":1, "languageId":"tsk", "text":"[[tsk-1]]"
                }}),
            ),
            request(
                1,
                "textDocument/hover",
                json!({"textDocument":{"uri":uri},"position":{"line":0,"character":4}}),
            ),
            request(2, "shutdown", Value::Null),
            notification("exit", Value::Null),
        ],
    );
    assert_eq!(
        replies[1]["result"]["contents"]["value"],
        "Original title\nStatus: open"
    );
}

#[test]
fn explicit_root_is_read_only() {
    let empty = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init(empty.path()).unwrap();
    let other = tempfile::tempdir().unwrap();
    git2::Repository::init(other.path()).unwrap();
    task(other.path(), &["push", "Not in the selected repository"]);
    let doc = json!({"uri": Url::from_file_path(other.path().join("notes.tsk")).unwrap()});
    let replies = exchange(
        other.path(),
        Some(empty.path()),
        vec![
            request(
                0,
                "initialize",
                json!({"capabilities":{}, "workspaceFolders":[
            {"uri":Url::from_directory_path(other.path()).unwrap(), "name":"other"}]}),
            ),
            notification("initialized", json!({})),
            notification(
                "textDocument/didOpen",
                json!({"textDocument":{
            "uri":doc["uri"], "version":1, "languageId":"tsk", "text":"[["}}),
            ),
            request(
                1,
                "textDocument/completion",
                json!({"textDocument":doc,"position":{"line":0,"character":2}}),
            ),
            request(2, "shutdown", Value::Null),
            notification("exit", Value::Null),
        ],
    );
    assert_eq!(replies[1]["result"]["items"], json!([]));
    assert!(!repo.path().join("tsk").exists());
}
