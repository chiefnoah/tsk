use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};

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

fn spawn_tsk(dir: &Path, args: &[&str], stdin: Option<&str>) -> Child {
    let mut cmd = Command::new(tsk_bin());
    cmd.arg("-C").arg(dir).args(args);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.spawn().unwrap()
}

fn run_tsk(dir: &Path, args: &[&str], stdin: Option<&str>) -> Output {
    let mut child = spawn_tsk(dir, args, stdin);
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

fn review_workflow_prop_script() -> &'static str {
    r#"#!/bin/sh
if [ "$TSK_PROP_NEW_COUNT" -ne 1 ]; then
  echo "review requires one value" >&2
  exit 1
fi
case "$TSK_PROP_OLD:$TSK_PROP_NEW" in
  *:complete) exit 0 ;;
  :requested) exit 0 ;;
  requested:pending) exit 0 ;;
  *)
    echo "invalid review transition: ${TSK_PROP_OLD:-unset} -> ${TSK_PROP_NEW:-unset}" >&2
    exit 1
    ;;
esac
"#
}

fn checked_tsk(dir: &Path, args: &[&str], stdin: Option<&str>) -> Output {
    let output = run_tsk(dir, args, stdin);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[test]
fn clean_refuses_active_writer() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    init_git_repo(dir);
    for args in [
        &["commit", "--allow-empty", "-qm", "fixture"][..],
        &["worktree", "add", "--detach", "-q", "peer"],
    ] {
        assert!(
            Command::new("git")
                .current_dir(dir)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    checked_tsk(dir, &["push", "target"], None);
    checked_tsk(dir, &["push", "-b", "[[tsk-1]]", "--", "source"], None);
    checked_tsk(dir, &["push", "unrelated"], None);
    let stable = |id| {
        String::from_utf8(checked_tsk(dir, &["show", "-t", id, "-i"], None).stdout)
            .unwrap()
            .trim()
            .to_owned()
    };
    let record = format!("refs/tsk-local/backlink-removals/{}", stable("2"));
    let target = format!("refs/tsk/tasks/{}", stable("1"));
    let lock = dir.join(".git").join(format!("{target}.lock"));
    std::fs::write(&lock, "").unwrap();
    assert_eq!(
        run_tsk(dir, &["edit", "-t", "2", "-b", "removed"], None)
            .status
            .code(),
        Some(2)
    );
    std::fs::remove_file(lock).unwrap();
    let pre = r#"#!/bin/sh
set -eu
"$TSK_BIN" --no-hooks prop set -t 3 tag touched
cd "$TSK_ROOT/.."
git for-each-ref --format='%(refname) %(objectname)' > "$TSK_ROOT/before-clean"
unset TSK_ROLLBACK_FAMILY
rc=0
"$TSK_BIN" -C peer clean 2>"$TSK_ROOT/clean-error" || rc=$?
echo "$rc" > "$TSK_ROOT/clean-exit"
git for-each-ref --format='%(refname) %(objectname)' > "$TSK_ROOT/after-clean"
exit 7
"#;
    checked_tsk(
        dir,
        &["hook", "create", "pre/prop/stage", "-f", "-"],
        Some(pre),
    );
    let repo = git2::Repository::open(dir).unwrap();
    let pending_tip = repo.refname_to_id(&record).unwrap();
    let before = task_ref_tips(&repo);
    let output = run_tsk(dir, &["prop", "set", "-t", "3", "stage", "ready"], None);
    let read = |name| std::fs::read_to_string(repo.path().join(name)).unwrap();
    assert_eq!(read("clean-exit"), "2\n");
    assert!(read("clean-error").contains("clean conflict"));
    assert_eq!(read("after-clean"), read("before-clean"));
    assert_eq!(output.status.code(), Some(2));
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("exit 7") && !err.contains("rollback conflict"),
        "{err}"
    );
    assert_eq!(
        task_ref_tips(&repo),
        before,
        "child write did not roll back"
    );
    assert_eq!(repo.refname_to_id(&record).unwrap(), pending_tip);

    // Fail retirement after the shared rebuild. A later writer must be able to enter.
    let retirement_lock = repo.path().join(format!("{record}.lock"));
    std::fs::write(&retirement_lock, "").unwrap();
    assert_eq!(
        run_tsk(&dir.join("peer"), &["clean"], None).status.code(),
        Some(2)
    );
    assert_eq!(repo.refname_to_id(&record).unwrap(), pending_tip);
    std::fs::remove_file(retirement_lock).unwrap();
    checked_tsk(
        dir,
        &[
            "--no-hooks",
            "prop",
            "set",
            "-t",
            "3",
            "note",
            "after failure",
        ],
        None,
    );
    let before_retire = task_ref_tips(&repo);
    checked_tsk(&dir.join("peer"), &["clean"], None);
    assert_eq!(
        task_ref_tips(&repo),
        before_retire,
        "retry changed rebuilt shared refs"
    );
    assert!(repo.find_reference(&record).is_err());
    assert!(
        repo.find_reference("refs/tsk/properties/referenced-by")
            .is_err()
    );
    let repaired = task_ref_tips(&repo);
    assert_ne!(repaired[&target], before[&target]);
    checked_tsk(dir, &["clean"], None);
    assert_eq!(task_ref_tips(&repo), repaired);
}

#[test]
fn queued_content_and_pre_hook() {
    // Each CLI process owns its script writes and execs, outside multithreaded libtest.
    for op in ["push", "append"] {
        for (body, expected) in [
            ("", "title"),
            (" \t\n", "title\n\n"),
            (" \n body text \t\n", "title\n\nbody text"),
            (" \n needs [> child <] \t\n", "title\n\nneeds [> child <]"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            init_git_repo(tmp.path());
            let script = r#"#!/bin/sh
set -e
[ -e "$TSK_ROOT/pre-content" ] && exit 0
cat > "$TSK_ROOT/pre-content"
printf '%s' "$TSK_STABLE_ID" > "$TSK_ROOT/pre-stable"
"#;
            checked_tsk(
                tmp.path(),
                &["hook", "create", &format!("pre/index/{op}"), "-f", "-"],
                Some(script),
            );
            // Explicit -b preserves the empty/whitespace body distinction at the CLI boundary.
            checked_tsk(tmp.path(), &[op, "-b", body, "--", " \t title \n"], None);
            let repo = git2::Repository::open(tmp.path()).unwrap();
            assert_eq!(
                std::fs::read_to_string(repo.path().join("pre-content")).unwrap(),
                expected
            );
            let birth = repo.blob(expected.as_bytes()).unwrap();
            assert_eq!(
                std::fs::read_to_string(repo.path().join("pre-stable")).unwrap(),
                birth.to_string()
            );
            let stable = checked_tsk(tmp.path(), &["show", "-t", "1", "-i"], None);
            assert_eq!(
                String::from_utf8_lossy(&stable.stdout).trim(),
                birth.to_string()
            );
            let tree = repo
                .find_reference(&format!("refs/tsk/tasks/{birth}"))
                .unwrap()
                .peel_to_tree()
                .unwrap();
            let content = tree.get_name("content").unwrap();
            let blob = repo.find_blob(content.id()).unwrap();
            assert_eq!(
                blob.content(),
                expected.replace("[> child <]", "[[tsk-2]]").as_bytes()
            );
            let queue = checked_tsk(tmp.path(), &["list", "-i"], None);
            assert!(
                String::from_utf8_lossy(&queue.stdout)
                    .lines()
                    .any(|id| id == "tsk-1")
            );
        }
    }
}

#[test]
fn retry_partial_dependency_birth() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    init_git_repo(dir);
    checked_tsk(
        dir,
        &["hook", "create", "pre/index/push", "-f", "-"],
        Some("#!/bin/sh\necho 'child refused' >&2\nexit 1\n"),
    );

    // The child's push hook runs after both births, before either task joins the queue.
    let args = ["append", "-b", "[> child <]", "--", "parent"];
    let failed = run_tsk(dir, &args, None);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("child refused"));
    assert_eq!(
        checked_tsk(dir, &["list", "-i"], None).stdout,
        b"*No tasks*\n"
    );
    assert_eq!(
        checked_tsk(dir, &["prop", "get", "-t", "2", "blocks"], None).stdout,
        b"[[tsk-1]]\n"
    );

    // A retry expands the existing parent and preserves its pre-expansion stable ID.
    let oid = git2::Oid::hash_object(git2::ObjectType::Blob, b"parent\n\n[> child <]").unwrap();
    let parent_id = || checked_tsk(dir, &["show", "-t", "1", "-i"], None).stdout;
    assert_eq!(parent_id(), format!("{oid}\n").as_bytes());
    checked_tsk(dir, &["hook", "delete", "pre/index/push"], None);
    checked_tsk(dir, &args, None);
    assert_eq!(parent_id(), format!("{oid}\n").as_bytes());
    assert_eq!(
        checked_tsk(dir, &["list", "-i"], None).stdout,
        b"tsk-2\ntsk-1\n"
    );
    assert_eq!(
        checked_tsk(dir, &["prop", "get", "-t", "1", "depends-on"], None).stdout,
        b"[[tsk-2]]\n"
    );
}

// Replace only the current content; a placeholder still resolves through the original birth ID.
fn seed_pending(repo: &git2::Repository, birth: &str, body: &str) -> String {
    let stable = git2::Oid::hash_object(git2::ObjectType::Blob, birth.as_bytes()).unwrap();
    let name = format!("refs/tsk/tasks/{stable}");
    let parent = repo
        .find_reference(&name)
        .unwrap()
        .peel_to_commit()
        .unwrap();
    let mut tree = repo.treebuilder(Some(&parent.tree().unwrap())).unwrap();
    let content = repo.blob(format!("{birth}\n\n{body}").as_bytes()).unwrap();
    tree.insert("content", content, 0o100644).unwrap();
    let tree = repo.find_tree(tree.write().unwrap()).unwrap();
    let sig = repo.signature().unwrap();
    repo.commit(
        Some(&name),
        &sig,
        &sig,
        "seed pending text",
        &tree,
        &[&parent],
    )
    .unwrap();
    name
}

fn task_ref_tips(repo: &git2::Repository) -> std::collections::BTreeMap<String, git2::Oid> {
    repo.references_glob("refs/tsk/*")
        .unwrap()
        .map(|r| {
            let r = r.unwrap();
            (r.name().unwrap().to_owned(), r.target().unwrap())
        })
        .collect()
}

#[test]
fn recover_deleted_parent() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    init_git_repo(dir);
    checked_tsk(dir, &["push", "--", "parent"], None);
    let repo = git2::Repository::open(dir).unwrap();
    let stable = git2::Oid::hash_object(git2::ObjectType::Blob, b"parent").unwrap();
    let parent = format!("refs/tsk/tasks/{stable}");
    let original = task_ref_tips(&repo)[&parent];

    // Save the hook's own revision, then delete that exact tip after the child joins the queue.
    record_index_hooks(
        dir,
        r#"
if [ "$TSK_HOOK_PHASE/$TSK_OP $TSK_TITLE" = 'post/push leaf' ] && [ ! -e "$TSK_ROOT/deleted-tip" ]; then
    cd "$TSK_ROOT/.."
    "$TSK_BIN" --no-hooks prop set -t 1 note from-hook
    ref="refs/tsk/tasks/$("$TSK_BIN" show -t 1 -i)"
    tip=$(git rev-parse "$ref")
    printf '%s\n' "$tip" > "$TSK_ROOT/deleted-tip"
    git update-ref -d "$ref" "$tip"
fi"#,
    );
    let edit = ["edit", "-t", "1", "-b", "[>leaf<]"];
    let failed = run_tsk(dir, &edit, None);
    assert_eq!(failed.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains(&format!("task {stable} content missing"))
    );
    let tips = task_ref_tips(&repo);
    assert!(!tips.contains_key(&parent));
    assert_eq!(
        checked_tsk(dir, &["list", "-i"], None).stdout,
        b"tsk-2\ntsk-1\n"
    );
    assert_eq!(
        checked_tsk(dir, &["prop", "get", "-t", "2", "blocks"], None).stdout,
        b"[[tsk-1]]\n"
    );

    // Retrying the edit alone neither runs the child hooks nor recreates the parent.
    let events = repo.path().join("events");
    let child_hooks = "pre/push leaf\npost/push leaf\n";
    let retry = run_tsk(dir, &edit, None);
    assert_eq!(retry.status.code(), Some(2));
    assert_eq!(task_ref_tips(&repo), tips);
    assert_eq!(std::fs::read_to_string(&events).unwrap(), child_hooks);

    // Explicit recovery restores the deleted lineage, not the outer edit's stale snapshot.
    let saved = std::fs::read_to_string(repo.path().join("deleted-tip")).unwrap();
    let saved = git2::Oid::from_str(saved.trim()).unwrap();
    assert!(repo.graph_descendant_of(saved, original).unwrap());
    repo.reference(&parent, saved, false, "restore deleted parent")
        .unwrap();
    let recovered = checked_tsk(dir, &edit, None);
    assert_eq!(recovered.stderr, b"Created blocking task [[tsk-2]]\tleaf\n");
    assert_eq!(
        std::fs::read_to_string(events).unwrap(),
        child_hooks.repeat(2)
    );
    assert!(
        repo.graph_descendant_of(task_ref_tips(&repo)[&parent], saved)
            .unwrap()
    );
    assert_eq!(
        checked_tsk(dir, &["prop", "get", "-t", "1", "note"], None).stdout,
        b"from-hook\n"
    );
    assert_eq!(
        checked_tsk(dir, &["show", "-t", "1", "-R"], None).stdout,
        b"parent\n\n[[tsk-2]]\n"
    );
}

fn ancestor_repo() -> (tempfile::TempDir, git2::Repository) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    init_git_repo(dir);
    for title in ["ancestor", "child"] {
        checked_tsk(dir, &["push", "--", title], None);
    }
    let repo = git2::Repository::open(dir).unwrap();
    (tmp, repo)
}

fn record_index_hooks(dir: &Path, check: &str) {
    let hook = format!(
        r#"#!/bin/sh
set -eu
printf '%s/%s %s\n' "$TSK_HOOK_PHASE" "$TSK_OP" "$TSK_TITLE" >> "$TSK_ROOT/events"
{check}
"#
    );
    for name in [
        "pre/index/append",
        "post/index/append",
        "pre/index/push",
        "post/index/push",
    ] {
        checked_tsk(dir, &["hook", "create", name, "-f", "-"], Some(&hook));
    }
}

#[test]
fn nested_link_removal() {
    let (tmp, _) = ancestor_repo();
    let dir = tmp.path();
    checked_tsk(dir, &["push", "-b", "[[tsk-1]]", "--", "observer"], None);
    // The observer drops its link; a transient ancestor edit links to child instead.
    record_index_hooks(
        dir,
        r#"
if [ "$TSK_HOOK_PHASE/$TSK_OP $TSK_TITLE" = 'pre/push leaf' ]; then
    "$TSK_BIN" -C "$TSK_ROOT/.." --no-hooks edit -t 3 -b removed
    "$TSK_BIN" -C "$TSK_ROOT/.." --no-hooks edit -t 1 -b '[[tsk-2]]'
fi"#,
    );
    checked_tsk(dir, &["edit", "-t", "1", "-b", "[>leaf<]"], None);
    assert_eq!(
        checked_tsk(dir, &["prop", "find", "referenced-by", "[[tsk-1]]"], None).stdout,
        b"tsk-4\tleaf\n"
    );
    assert!(
        checked_tsk(dir, &["prop", "find", "referenced-by", "[[tsk-3]]"], None)
            .stdout
            .is_empty()
    );
}

#[test]
fn stored_ancestor_revisit() {
    let (tmp, repo) = ancestor_repo();
    let dir = tmp.path();
    let ancestor = seed_pending(&repo, "ancestor", "[>marker<] [>child<]");
    let child = seed_pending(&repo, "child", "[>ancestor<]");

    // The first child witnesses each visit. Stop on its second pre-hook, before another descent.
    record_index_hooks(
        dir,
        r#"
if [ "$TSK_HOOK_PHASE/$TSK_OP $TSK_TITLE" = 'pre/push marker' ]; then
    mkdir "$TSK_ROOT/seen-marker" 2>/dev/null || { echo 'fixture: repeated marker' >&2; exit 1; }
fi"#,
    );
    let tips = || task_ref_tips(&repo);
    let events = repo.path().join("events");
    let seen = repo.path().join("seen-marker");
    let args = ["append", "--", "ancestor"];
    let before = tips();
    let attempt = || {
        std::fs::write(&events, "").unwrap();
        let output = run_tsk(dir, &args, None);
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("fixture: repeated marker"));
        assert_eq!(
            std::fs::read_to_string(&events).unwrap(),
            "pre/append ancestor\npre/push marker\npost/push marker\npre/push marker\n"
        );
        std::fs::remove_dir(&seen).unwrap();
        tips()
    };
    let failed = attempt();
    assert_eq!(failed[&ancestor], before[&ancestor]);
    assert_eq!(failed[&child], before[&child]);
    assert_eq!(
        checked_tsk(dir, &["list", "-i"], None).stdout,
        b"tsk-3\ntsk-2\ntsk-1\n"
    );
    assert_eq!(
        checked_tsk(dir, &["prop", "get", "-t", "3", "blocks"], None).stdout,
        b"[[tsk-1]]\n"
    );
    assert_eq!(attempt(), failed, "identical retry changed tsk ref tips");

    // Remove just the stored return edge. The same invocation can now publish the ancestor.
    checked_tsk(dir, &["edit", "-t", "2", "-b", "resolved"], None);
    std::fs::write(&events, "").unwrap();
    checked_tsk(dir, &args, None);
    assert_eq!(
        std::fs::read_to_string(&events).unwrap(),
        "pre/append ancestor\npre/push marker\npost/push marker\npre/push child\npost/push child\npost/append ancestor\n"
    );
    assert_eq!(
        checked_tsk(dir, &["show", "-t", "1", "-R"], None).stdout,
        b"ancestor\n\n[[tsk-3]] [[tsk-2]]\n"
    );
}

#[test]
fn hook_finishes_stored_revisit() {
    let (tmp, repo) = ancestor_repo();
    let dir = tmp.path();
    seed_pending(&repo, "ancestor", "[>marker<] [>child<]");
    seed_pending(&repo, "child", "[>ancestor<]");
    // The second visit clears the return edge. Reject a third visit to bound the fixture.
    record_index_hooks(
        dir,
        r#"
if [ "$TSK_HOOK_PHASE/$TSK_OP $TSK_TITLE" = 'pre/push marker' ]; then
    mkdir "$TSK_ROOT/first" 2>/dev/null && exit 0
    mkdir "$TSK_ROOT/second" 2>/dev/null || exit 1
    "$TSK_BIN" -C "$TSK_ROOT/.." --no-hooks edit -t 2 -b resolved
fi"#,
    );
    checked_tsk(dir, &["append", "--", "ancestor"], None);
    let events = std::fs::read_to_string(repo.path().join("events")).unwrap();
    assert_eq!(
        events
            .lines()
            .filter(|&line| line == "pre/push marker")
            .count(),
        2
    );
    assert!(events.ends_with("post/append ancestor\n"));
    assert_eq!(
        checked_tsk(dir, &["show", "-t", "1", "-R"], None).stdout,
        b"ancestor\n\n[[tsk-3]] [[tsk-2]]\n"
    );
}

#[test]
fn nested_noop_set_intent() {
    let (tmp, repo) = ancestor_repo();
    let dir = tmp.path();
    checked_tsk(dir, &["prop", "set", "-t", "1", "color", "original"], None);
    seed_pending(&repo, "ancestor", "[>leaf<]");

    // Resolve the stored text first so the hook's own property write cannot revisit the parent.
    record_index_hooks(
        dir,
        r#"
if [ "$TSK_HOOK_PHASE/$TSK_OP $TSK_TITLE" = 'pre/push leaf' ]; then
    "$TSK_BIN" -C "$TSK_ROOT/.." --no-hooks edit -t 1 -b resolved
    "$TSK_BIN" -C "$TSK_ROOT/.." --no-hooks prop set -t 1 color nested
    "$TSK_BIN" -C "$TSK_ROOT/.." prop get -t 1 color > "$TSK_ROOT/nested-value"
fi"#,
    );
    checked_tsk(
        dir,
        &["hook", "create", "post/prop/color", "-f", "-"],
        Some(
            r#"#!/bin/sh
set -eu
printf '%s\n' "$TSK_PROP_NEW" >> "$TSK_ROOT/post-values"
"$TSK_BIN" -C "$TSK_ROOT/.." prop get -t 1 color >> "$TSK_ROOT/post-values"
"#,
        ),
    );

    // A repeated set still requests the original value. The post-hook must observe it.
    checked_tsk(dir, &["prop", "set", "-t", "1", "color", "original"], None);
    assert_eq!(
        std::fs::read(repo.path().join("nested-value")).unwrap(),
        b"nested\n"
    );
    assert_eq!(
        std::fs::read(repo.path().join("post-values")).unwrap(),
        b"original\noriginal\n"
    );
    assert_eq!(
        checked_tsk(dir, &["prop", "find", "color", "original"], None).stdout,
        b"tsk-1\tancestor\n"
    );
}

#[test]
fn unsaved_ancestor_revisit() {
    let (tmp, repo) = ancestor_repo();
    let dir = tmp.path();
    seed_pending(&repo, "child", "[>ancestor<]");
    record_index_hooks(dir, "");
    let events = repo.path().join("events");
    let edit = || {
        std::fs::write(&events, "").unwrap();
        let output = checked_tsk(dir, &["edit", "-t", "1", "-b", "[>child<]"], None);
        assert_eq!(output.stderr, b"Created blocking task [[tsk-2]]\tchild\n");
        std::fs::read_to_string(&events).unwrap()
    };

    // The nested lookup sees the stored birth, not the active edit.
    assert_eq!(
        edit(),
        "pre/push ancestor\npost/push ancestor\npre/push child\npost/push child\n"
    );
    let first = task_ref_tips(&repo);
    let stable = git2::Oid::hash_object(git2::ObjectType::Blob, b"ancestor").unwrap();
    let ancestor = format!("refs/tsk/tasks/{stable}");
    let tree = repo.find_commit(first[&ancestor]).unwrap().tree().unwrap();
    assert_eq!(
        checked_tsk(dir, &["prop", "get", "-t", "1", "depends-on"], None).stdout,
        b"[[tsk-2]]\n"
    );
    assert_eq!(
        checked_tsk(dir, &["prop", "get", "-t", "2", "depends-on"], None).stdout,
        b"[[tsk-1]]\n"
    );
    for key in ["blocks", "referenced-by"] {
        let entry = tree.get_name(key).expect("ancestor lost a nested property");
        assert_eq!(
            repo.find_blob(entry.id()).unwrap().content(),
            b"size: 9\n[[tsk-2]]\n"
        );
        assert_eq!(
            checked_tsk(dir, &["prop", "find", key, "[[tsk-2]]"], None).stdout,
            b"tsk-1\tancestor\n"
        );
    }

    // The child hooks still run, but neither the task nor its indices need a repair.
    assert_eq!(edit(), "pre/push child\npost/push child\n");
    assert_eq!(task_ref_tips(&repo), first);
}

#[test]
fn failed_dependency_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    init_git_repo(dir);
    checked_tsk(dir, &["push", "-b", "original body", "parent"], None);
    let parent = || checked_tsk(dir, &["show", "-t", "1", "-x", "-R"], None).stdout;
    let before = parent();

    // The second child fails after its queue write, before the parent edit is saved.
    checked_tsk(
        dir,
        &["hook", "create", "post/index/push", "-f", "-"],
        Some("#!/bin/sh\n[ \"$TSK_TITLE\" != second ] || { echo 'second refused' >&2; exit 1; }\n"),
    );
    let failed = run_tsk(dir, &["edit", "-t", "1", "-b", "[>first<][>second<]"], None);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("second refused"));
    assert_eq!(parent(), before);
    assert_eq!(
        checked_tsk(dir, &["list", "-i"], None).stdout,
        b"tsk-3\ntsk-2\ntsk-1\n"
    );
    for id in ["2", "3"] {
        assert_eq!(
            checked_tsk(dir, &["prop", "get", "-t", id, "blocks"], None).stdout,
            b"[[tsk-1]]\n"
        );
    }
}

fn prop_payload(action: &str, old: &[&str], new: &[&str]) -> String {
    let mut payload = format!("{action}|{}|{}\n", old.len(), new.len());
    for value in old {
        payload.push_str(&format!("old: {value}\n"));
    }
    for value in new {
        payload.push_str(&format!("new: {value}\n"));
    }
    payload
}

#[test]
fn prop_hooks_reload_child_edits() {
    let cases = [
        (
            "add",
            vec!["next"],
            vec!["old", "next"],
            vec!["child", "old", "next"],
        ),
        (
            "set",
            vec!["next", "next"],
            vec!["next", "next"],
            vec!["next", "next"],
        ),
        ("set", vec![], vec![], vec![]),
        ("unset", vec!["old"], vec![], vec!["child"]),
        ("unset", vec![], vec![], vec![]),
    ];
    for (action, values, proposed, final_values) in cases {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        checked_tsk(tmp.path(), &["push", "--", "Property hooks"], None);
        checked_tsk(tmp.path(), &["prop", "set", "-t", "1", "tag", "old"], None);
        let pre = r#"#!/bin/sh
set -e
cd "$TSK_ROOT/.."
printf '%s|%s|%s\n' "$TSK_PROP_ACTION" "$TSK_PROP_OLD_COUNT" "$TSK_PROP_NEW_COUNT" > pre.txt
cat >> pre.txt
"$TSK_BIN" --no-hooks prop set -T "$TSK_TASK_ID" tag child old
"$TSK_BIN" --no-hooks prop set -T "$TSK_TASK_ID" other preserved
"#;
        let post = r#"#!/bin/sh
cd "$TSK_ROOT/.."
printf '%s|%s|%s\n' "$TSK_PROP_ACTION" "$TSK_PROP_OLD_COUNT" "$TSK_PROP_NEW_COUNT" > post.txt
cat >> post.txt
"#;
        checked_tsk(
            tmp.path(),
            &["hook", "create", "pre/prop/tag", "-f", "-"],
            Some(pre),
        );
        checked_tsk(
            tmp.path(),
            &["hook", "create", "post/prop/tag", "-f", "-"],
            Some(post),
        );
        let mut args = vec!["prop", action, "-t", "1", "tag"];
        args.extend(values);
        checked_tsk(tmp.path(), &args, None);

        // Pre uses the proposal; post uses the result after child edits.
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("pre.txt")).unwrap(),
            prop_payload(action, &["old"], &proposed)
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("post.txt")).unwrap(),
            prop_payload(action, &["old"], &final_values)
        );
        let get = run_tsk(tmp.path(), &["prop", "get", "-t", "1", "tag"], None);
        assert_eq!(
            String::from_utf8_lossy(&get.stdout)
                .lines()
                .collect::<Vec<_>>(),
            final_values
        );
        let other = checked_tsk(tmp.path(), &["prop", "get", "-t", "1", "other"], None);
        assert_eq!(String::from_utf8_lossy(&other.stdout).trim(), "preserved");
    }
}

#[test]
fn prop_noops_still_run_hooks() {
    for (action, values) in [
        ("add", vec!["old"]),
        ("set", vec!["old"]),
        ("unset", vec!["absent"]),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        checked_tsk(tmp.path(), &["push", "--", "No-op hooks"], None);
        checked_tsk(tmp.path(), &["prop", "set", "-t", "1", "tag", "old"], None);
        let script = "#!/bin/sh\ncd \"$TSK_ROOT/..\"\nprintf '%s\\n' \"$TSK_HOOK_PHASE\" >> phases.txt\ncat >> payload.txt\n";
        for phase in ["pre", "post"] {
            checked_tsk(
                tmp.path(),
                &["hook", "create", &format!("{phase}/prop/tag"), "-f", "-"],
                Some(script),
            );
        }
        let mut args = vec!["prop", action, "-t", "1", "tag"];
        args.extend(values);
        checked_tsk(tmp.path(), &args, None);
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("phases.txt")).unwrap(),
            "pre\npost\n"
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("payload.txt")).unwrap(),
            "old: old\nnew: old\nold: old\nnew: old\n"
        );
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OtherProp {
    Present,
    Absent,
}

fn check_prop_failure_case(
    action: &str,
    phase: &str,
    value: &str,
    expected: &str,
    expect_other: OtherProp,
) {
    let tmp = tempfile::tempdir().unwrap();
    init_git_repo(tmp.path());
    checked_tsk(tmp.path(), &["push", "--", "Failure hooks"], None);
    checked_tsk(tmp.path(), &["prop", "set", "-t", "1", "tag", "old"], None);
    let script = r#"#!/bin/sh
set -e
"$TSK_BIN" --no-hooks prop set -T "$TSK_TASK_ID" other child
echo "property hook failed" >&2
exit 1
"#;
    checked_tsk(
        tmp.path(),
        &["hook", "create", &format!("{phase}/prop/tag"), "-f", "-"],
        Some(script),
    );
    let result = run_tsk(tmp.path(), &["prop", action, "-t", "1", "tag", value], None);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("property hook failed"));
    let get = run_tsk(tmp.path(), &["prop", "get", "-t", "1", "tag"], None);
    assert_eq!(String::from_utf8_lossy(&get.stdout).trim(), expected);
    let other = run_tsk(tmp.path(), &["prop", "get", "-t", "1", "other"], None);
    assert_eq!(other.status.success(), expect_other == OtherProp::Present);
}

#[test]
fn prop_hook_failure_boundaries() {
    const CASES: [(&str, &str, &str, &str, OtherProp); 6] = [
        ("add", "pre", "next", "old", OtherProp::Absent),
        ("add", "post", "next", "old\nnext", OtherProp::Present),
        ("set", "pre", "next", "old", OtherProp::Absent),
        ("set", "post", "next", "next", OtherProp::Present),
        ("unset", "pre", "old", "old", OtherProp::Absent),
        ("unset", "post", "old", "", OtherProp::Present),
    ];
    for (action, phase, value, expected, expect_other) in CASES {
        check_prop_failure_case(action, phase, value, expected, expect_other);
    }
}

#[test]
fn locked_index_skips_post_hook() {
    const INDEX: &str = "refs/tsk/properties/tag";
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    init_git_repo(dir);
    checked_tsk(dir, &["push", "task"], None);
    checked_tsk(dir, &["prop", "set", "-t", "1", "tag", "old"], None);
    checked_tsk(
        dir,
        &["hook", "create", "post/prop/tag", "-f", "-"],
        Some("#!/bin/sh\ntouch \"$TSK_ROOT/post-ran\"\n"),
    );

    // The task write precedes the index write. Post runs only after both succeed.
    let repo = git2::Repository::open(dir).unwrap();
    let before = repo.refname_to_id(INDEX).unwrap();
    let lock = repo.path().join(format!("{INDEX}.lock"));
    let marker = repo.path().join("post-ran");
    std::fs::write(&lock, b"").unwrap();
    let args = ["prop", "set", "-t", "1", "tag", "next"];
    assert!(!run_tsk(dir, &args, None).status.success());
    assert_eq!(
        checked_tsk(dir, &["prop", "get", "-t", "1", "tag"], None).stdout,
        b"next\n"
    );
    assert_eq!(repo.refname_to_id(INDEX).unwrap(), before);
    assert!(!marker.exists());

    // Retry the same value. The save repairs the stale index without another task change.
    std::fs::remove_file(lock).unwrap();
    checked_tsk(dir, &args, None);
    assert_eq!(
        checked_tsk(dir, &["prop", "values", "tag"], None).stdout,
        b"next\n"
    );
    assert!(marker.exists());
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
        &["hook", "create", "pre/prop/review", "-f", "-"],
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
            None,
        )
        .status
        .success()
    );
    assert!(
        run_tsk(
            tmp.path(),
            &["prop", "set", "-t", "1", "review", "submitted"],
            None,
        )
        .status
        .success()
    );
    assert!(
        run_tsk(
            tmp.path(),
            &["prop", "set", "-t", "1", "review", "pending"],
            None,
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
            &["hook", "create", "pre/index/push", "-f", "-"],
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
            &["hook", "create", "pre/index/swap", "-f", "-"],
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
            &["hook", "create", "pre/index/drop", "-f", "-"],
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
            &["hook", "create", "pre/index/rot", "-f", "-"],
            Some("#!/bin/sh\nexit 0\n"),
        )
        .status
        .success()
    );

    let listed = run_tsk(tmp.path(), &["hook", "list", "--headers"], None);
    let list_out = String::from_utf8_lossy(&listed.stdout);
    assert!(list_out.contains("hook\ttrust\tblob"));
    assert!(list_out.contains("pre/index/rot\ttrusted\t"));

    let shown = run_tsk(tmp.path(), &["hook", "show", "pre/index/rot"], None);
    assert_eq!(
        String::from_utf8_lossy(&shown.stdout),
        "#!/bin/sh\nexit 0\n"
    );

    assert!(
        run_tsk(
            tmp.path(),
            &["hook", "edit", "pre/index/rot", "-f", "-"],
            Some("#!/bin/sh\necho edited >&2\nexit 0\n"),
        )
        .status
        .success()
    );
    let shown2 = run_tsk(tmp.path(), &["hook", "show", "pre/index/rot"], None);
    assert!(String::from_utf8_lossy(&shown2.stdout).contains("echo edited"));

    assert!(
        run_tsk(tmp.path(), &["hook", "delete", "pre/index/rot"], None)
            .status
            .success()
    );
    let empty_list = run_tsk(tmp.path(), &["hook", "list"], None);
    assert!(String::from_utf8_lossy(&empty_list.stdout).contains("*No hooks*"));

    // All three commits (create, edit, delete) are recorded in `tsk log hooks`.
    let log = run_tsk(tmp.path(), &["log", "hooks"], None);
    let log_out = String::from_utf8_lossy(&log.stdout);
    assert!(log_out.contains("delete hook pre/index/rot"));
    assert!(log_out.contains("edit hook pre/index/rot"));
    assert!(log_out.contains("create hook pre/index/rot"));
}

#[test]
fn shared_write_precedes_trust() {
    const HOOK: &str = "pre/index/rot";
    const SCRIPT: &str = "#!/bin/sh\nexit 0\n";
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    init_git_repo(dir);
    checked_tsk(dir, &["init"], None);

    // Block the local approval. The script must still be readable from the shared ref.
    let repo = git2::Repository::open(dir).unwrap();
    let trust = repo.path().join("tsk/trusted-hooks");
    std::fs::create_dir(&trust).unwrap();
    let result = run_tsk(dir, &["hook", "create", HOOK, "-f", "-"], Some(SCRIPT));
    assert!(!result.status.success());
    assert_eq!(
        checked_tsk(dir, &["hook", "show", HOOK], None).stdout,
        SCRIPT.as_bytes()
    );
    let tip = repo.refname_to_id("refs/tsk/hooks").unwrap();

    // A same-byte edit approves the existing blob without adding a history entry.
    std::fs::remove_dir(trust).unwrap();
    let list = || String::from_utf8(checked_tsk(dir, &["hook", "list"], None).stdout).unwrap();
    assert!(list().starts_with("pre/index/rot\tuntrusted\t"));
    checked_tsk(dir, &["hook", "edit", HOOK, "-f", "-"], Some(SCRIPT));
    assert!(list().starts_with("pre/index/rot\ttrusted\t"));
    assert_eq!(repo.refname_to_id("refs/tsk/hooks").unwrap(), tip);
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
            &["hook", "create", "pre/prop/review", "-f", "-"],
            Some(review_state_machine_script()),
        )
        .status
        .success()
    );
    assert!(run_tsk(&clone_a, &["git-push"], None).status.success());

    // Clone B pulls; hook is untrusted and blocks until trusted.
    assert!(run_tsk(&clone_b, &["git-pull"], None).status.success());
    let listed = run_tsk(&clone_b, &["hook", "list"], None);
    assert!(String::from_utf8_lossy(&listed.stdout).contains("pre/prop/review\tuntrusted\t"));

    let blocked = run_tsk(
        &clone_b,
        &["prop", "set", "-t", "1", "review", "requested"],
        None,
    );
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("not trusted"));

    // Trusting in Clone B allows valid transitions and enforces rules.
    assert!(
        run_tsk(&clone_b, &["hook", "trust", "pre/prop/review"], None)
            .status
            .success()
    );
    assert!(
        run_tsk(
            &clone_b,
            &["prop", "set", "-t", "1", "review", "requested"],
            None,
        )
        .status
        .success()
    );

    // Clone A edits the hook and pushes; Clone B pulls -> untrusted again.
    assert!(
        run_tsk(
            &clone_a,
            &["hook", "edit", "pre/prop/review", "-f", "-"],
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

#[test]
fn review_workflow_uses_post_create_and_pre_drop_tsk_commands() {
    let tmp = tempfile::tempdir().unwrap();
    init_git_repo(tmp.path());

    for hook in ["post/index/push", "post/index/append"] {
        assert!(
            run_tsk(
                tmp.path(),
                &["hook", "create", hook, "-f", "-"],
                Some("#!/bin/sh\n\"$TSK_BIN\" prop set -T \"$TSK_TASK_ID\" review requested\n"),
            )
            .status
            .success()
        );
    }
    assert!(
        run_tsk(
            tmp.path(),
            &["hook", "create", "pre/index/drop", "-f", "-"],
            Some("#!/bin/sh\n\"$TSK_BIN\" prop set -T \"$TSK_TASK_ID\" review complete\n"),
        )
        .status
        .success()
    );
    assert!(
        run_tsk(
            tmp.path(),
            &["hook", "create", "pre/prop/review", "-f", "-"],
            Some(review_workflow_prop_script()),
        )
        .status
        .success()
    );

    // Push and append start tasks in review=requested.
    assert!(
        run_tsk(tmp.path(), &["push", "--", "First review"], None)
            .status
            .success()
    );
    assert!(
        run_tsk(tmp.path(), &["append", "--", "Second review"], None)
            .status
            .success()
    );

    for id in ["1", "2"] {
        let rev = run_tsk(tmp.path(), &["prop", "get", "-t", id, "review"], None);
        assert_eq!(String::from_utf8_lossy(&rev.stdout).trim(), "requested");
    }

    // requested -> pending succeeds; pending -> requested is rejected.
    assert!(
        run_tsk(
            tmp.path(),
            &["prop", "set", "-t", "1", "review", "pending"],
            None,
        )
        .status
        .success()
    );
    let bad = run_tsk(
        tmp.path(),
        &["prop", "set", "-t", "1", "review", "requested"],
        None,
    );
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("pending -> requested"));
    let still_pending = run_tsk(tmp.path(), &["prop", "get", "-t", "1", "review"], None);
    assert_eq!(
        String::from_utf8_lossy(&still_pending.stdout).trim(),
        "pending"
    );

    // Dropping tsk-1 (pending -> complete) and tsk-2 (requested -> complete)
    // reloads the task after pre/index/drop so both status=done and review=complete persist.
    assert!(
        run_tsk(tmp.path(), &["drop", "-t", "1"], None)
            .status
            .success()
    );
    assert!(
        run_tsk(tmp.path(), &["drop", "-t", "2"], None)
            .status
            .success()
    );

    for id in ["1", "2"] {
        let status = run_tsk(tmp.path(), &["prop", "get", "-t", id, "status"], None);
        assert_eq!(String::from_utf8_lossy(&status.stdout).trim(), "done");
        let rev = run_tsk(tmp.path(), &["prop", "get", "-t", id, "review"], None);
        assert_eq!(String::from_utf8_lossy(&rev.stdout).trim(), "complete");
    }

    // Any arbitrary state can transition to complete.
    assert!(
        run_tsk(
            tmp.path(),
            &["--no-hooks", "prop", "set", "-t", "1", "review", "custom"],
            None,
        )
        .status
        .success()
    );
    assert!(
        run_tsk(
            tmp.path(),
            &["prop", "set", "-t", "1", "review", "complete"],
            None,
        )
        .status
        .success()
    );
}

#[test]
fn pre_hook_rolls_back_child_tsk_writes_on_failure() {
    let tmp = tempfile::tempdir().unwrap();
    init_git_repo(tmp.path());

    assert!(
        run_tsk(tmp.path(), &["push", "--", "Task one"], None)
            .status
            .success()
    );
    assert!(
        run_tsk(
            tmp.path(),
            &["hook", "create", "pre/prop/review", "-f", "-"],
            Some(review_workflow_prop_script()),
        )
        .status
        .success()
    );
    assert!(
        run_tsk(
            tmp.path(),
            &["prop", "set", "-t", "1", "review", "requested"],
            None,
        )
        .status
        .success()
    );

    // pre/index/drop writes a valid tag property, then fails on a rejected review transition.
    let drop_script = r#"#!/bin/sh
set -e
"$TSK_BIN" prop set -T "$TSK_TASK_ID" tag touched
"$TSK_BIN" prop set -T "$TSK_TASK_ID" review bogus
"#;
    assert!(
        run_tsk(
            tmp.path(),
            &["hook", "create", "pre/index/drop", "-f", "-"],
            Some(drop_script),
        )
        .status
        .success()
    );

    let failed_drop = run_tsk(tmp.path(), &["drop", "-t", "1"], None);
    assert!(!failed_drop.status.success());
    assert!(String::from_utf8_lossy(&failed_drop.stderr).contains("requested -> bogus"));

    // Child `tag=touched` write was rolled back, and task remains open on the queue.
    assert!(
        !run_tsk(tmp.path(), &["prop", "get", "-t", "1", "tag"], None)
            .status
            .success()
    );
    let rev = run_tsk(tmp.path(), &["prop", "get", "-t", "1", "review"], None);
    assert_eq!(String::from_utf8_lossy(&rev.stdout).trim(), "requested");
    let status = run_tsk(tmp.path(), &["prop", "get", "-t", "1", "status"], None);
    assert_eq!(String::from_utf8_lossy(&status.stdout).trim(), "open");
    let queue_list = run_tsk(tmp.path(), &["list", "-i"], None);
    assert!(String::from_utf8_lossy(&queue_list.stdout).contains("tsk-1"));
}

#[test]
fn rot_uses_order_after_pre_hook() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    init_git_repo(dir);
    checked_tsk(dir, &["push", "first"], None);
    checked_tsk(dir, &["push", "second"], None);

    // The pre-hook supplies the third task. Capture both hook inputs to check their order.
    checked_tsk(
        dir,
        &["hook", "create", "pre/index/rot", "-f", "-"],
        Some("#!/bin/sh\ncat > \"$TSK_ROOT/pre-order\"\n\"$TSK_BIN\" push third\n"),
    );
    checked_tsk(
        dir,
        &["hook", "create", "post/index/rot", "-f", "-"],
        Some("#!/bin/sh\ncat > \"$TSK_ROOT/post-order\"\n"),
    );
    checked_tsk(dir, &["rot"], None);

    let stable = |id| checked_tsk(dir, &["show", "-T", id, "-i"], None).stdout;
    let (first, second, third) = (stable("tsk-1"), stable("tsk-2"), stable("tsk-3"));
    let repo = git2::Repository::open(dir).unwrap();
    assert_eq!(
        std::fs::read(repo.path().join("pre-order")).unwrap(),
        [second.as_slice(), &first].concat(),
    );
    assert_eq!(
        std::fs::read(repo.path().join("post-order")).unwrap(),
        [first, third, second].concat(),
    );
    assert_eq!(
        checked_tsk(dir, &["list", "-i"], None).stdout,
        b"tsk-1\ntsk-3\ntsk-2\n"
    );
}

#[test]
fn failed_post_keeps_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    init_git_repo(dir);
    checked_tsk(dir, &["push", "target"], None);
    checked_tsk(dir, &["push", "other"], None);

    // Both commands report the post-hook error after the task and queue writes.
    for (op, status, queue) in [
        ("drop", "done\n", "tsk-2\n"),
        ("reopen", "open\n", "tsk-1\ntsk-2\n"),
    ] {
        let hook = format!("post/index/{op}");
        checked_tsk(
            dir,
            &["hook", "create", &hook, "-f", "-"],
            Some("#!/bin/sh\necho 'post hook refused' >&2\nexit 1\n"),
        );
        let output = run_tsk(dir, &[op, "-T", "tsk-1"], None);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("post hook refused"));
        assert_eq!(
            checked_tsk(dir, &["prop", "get", "-T", "tsk-1", "status"], None).stdout,
            status.as_bytes()
        );
        assert_eq!(
            checked_tsk(dir, &["list", "-i"], None).stdout,
            queue.as_bytes()
        );
    }
}

#[test]
fn post_hook_failure_keeps_commit_and_recursion_cap_stops_loops() {
    let tmp = tempfile::tempdir().unwrap();
    init_git_repo(tmp.path());

    // Failing post/index/push keeps the newly created task and exits non-zero.
    assert!(
        run_tsk(
            tmp.path(),
            &["hook", "create", "post/index/push", "-f", "-"],
            Some("#!/bin/sh\necho 'post hook failed' >&2\nexit 1\n"),
        )
        .status
        .success()
    );
    let res = run_tsk(tmp.path(), &["push", "--", "Persisted task"], None);
    assert!(!res.status.success());
    assert!(String::from_utf8_lossy(&res.stderr).contains("post hook failed"));
    let list = run_tsk(tmp.path(), &["list"], None);
    assert!(String::from_utf8_lossy(&list.stdout).contains("Persisted task"));

    // Recursive post/index/push hits the TSK_HOOK_DEPTH cap instead of looping forever.
    assert!(
        run_tsk(
            tmp.path(),
            &["hook", "edit", "post/index/push", "-f", "-"],
            Some("#!/bin/sh\n\"$TSK_BIN\" push -- \"loop-$TSK_HOOK_DEPTH\"\n"),
        )
        .status
        .success()
    );
    let loop_res = run_tsk(tmp.path(), &["push", "--", "loop-start"], None);
    assert!(!loop_res.status.success());
    assert!(String::from_utf8_lossy(&loop_res.stderr).contains("recursion depth limit"));
}
