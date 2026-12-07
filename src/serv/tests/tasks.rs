use super::{PAGE_SIZE, Rendered, fresh_workspace, namespace, object, render_path, route_html};
use crate::object::StableId;
use git2::Repository;

#[test]
fn detail_reads_latest_task() {
    let (dir, ws) = fresh_workspace();
    let repo = Repository::open(dir.path()).unwrap();
    let mut task = object::Task::new("Original\nOld body");
    let stable = object::create(&repo, &task, "Create").unwrap();
    namespace::assign_id(&repo, "zeta", stable.clone(), "Bind").unwrap();
    namespace::assign_id(&repo, "alpha", stable.clone(), "Bind").unwrap();
    task.content = "Latest <title>\nNew <body>".into();
    task.properties.insert("owner".into(), vec!["A & B".into()]);
    object::update(&repo, &stable, &task, "Edit").unwrap();
    let tip = object::commit_tip(&repo, &stable).unwrap();

    let html = route_html(&ws, &format!("/tasks/{}", stable.0));
    assert!(html.contains("<h1>Latest &lt;title&gt;</h1>"));
    assert!(html.contains("New &lt;body&gt;"));
    assert!(!html.contains("Old body"));
    assert!(html.contains("<td>owner</td><td>A &amp; B</td>"));
    assert!(html.contains(
        "Bindings: <a href=\"/namespaces/alpha\">alpha-1</a>, \
         <a href=\"/namespaces/zeta\">zeta-1</a>"
    ));
    assert!(html.contains(&format!("href=\"/commits/{tip}\"")));
    assert!(html.contains(&format!("<a href=\"/tasks/{}/log\">Log</a>", stable.0)));
}

#[test]
fn history_route_paginates_commits() {
    let (dir, ws) = fresh_workspace();
    let repo = Repository::open(dir.path()).unwrap();
    let mut task = object::Task::new("History <task>");
    let stable = object::create(&repo, &task, "Original <entry>").unwrap();
    let oldest = object::commit_tip(&repo, &stable).unwrap();
    for revision in 0..PAGE_SIZE {
        task.content = format!("History <task>\nRevision {revision}");
        object::update(&repo, &stable, &task, &format!("Edit {revision}")).unwrap();
    }
    let newest = object::commit_tip(&repo, &stable).unwrap();
    let path = format!("/tasks/{}/log", stable.0);

    let first = route_html(&ws, &path);
    assert!(first.contains("<h1>Task Log: History &lt;task&gt;</h1>"));
    assert!(first.contains(&format!(
        "<a href=\"/tasks/{}\">Back to History &lt;task&gt;</a>",
        stable.0
    )));
    assert!(first.contains(&format!("href=\"/commits/{newest}\"")));
    assert!(!first.contains(&format!("href=\"/commits/{oldest}\"")));
    assert_eq!(first.matches("<td>Edit ").count(), PAGE_SIZE);
    assert!(first.contains(&format!("<a href=\"{path}?page=2\">Next</a>")));

    let last = route_html(&ws, &format!("{path}?page=2"));
    assert!(last.contains("Page 2 of 2"));
    assert!(last.contains("<td>Original &lt;entry&gt;</td>"));
    assert!(last.contains(&format!("href=\"/commits/{oldest}\"")));
    assert!(!last.contains(&format!("href=\"/commits/{newest}\"")));
    assert!(last.contains(&format!("<a href=\"{path}?page=1\">Previous</a>")));
    // Compare page membership, not relative timestamps that change between requests.
    for (requested, included, excluded) in [(999, oldest, newest), (0, newest, oldest)] {
        let html = route_html(&ws, &format!("{path}?page={requested}"));
        assert!(html.contains(&format!("href=\"/commits/{included}\"")));
        assert!(!html.contains(&format!("href=\"/commits/{excluded}\"")));
    }
}

#[test]
fn missing_and_corrupt_routes() {
    let (dir, ws) = fresh_workspace();
    let repo = Repository::open(dir.path()).unwrap();

    // A missing detail is HTML; a missing history is a ref lookup error.
    let missing = route_html(&ws, "/tasks/absent");
    assert!(missing.contains("<h1>Task not found</h1><p><code>absent</code></p>"));
    assert!(!missing.contains("<h2>Content</h2>"));
    let error = render_path(&ws, "/tasks/absent/log").err().unwrap();
    assert!(
        error
            .to_string()
            .contains("ref refs/tsk/tasks/absent not found")
    );
    assert!(matches!(
        render_path(&ws, "/tasks/absent/unknown").unwrap(),
        Rendered::NotFound(_)
    ));

    let corrupt = StableId("corrupt".into());
    let blob = repo.blob(b"Not a task commit").unwrap();
    repo.reference(&corrupt.refname(), blob, true, "Corrupt task")
        .unwrap();
    for path in ["/tasks/corrupt", "/tasks/corrupt/log"] {
        assert!(render_path(&ws, path).is_err(), "{path}");
    }
}

#[test]
fn symbolic_refs_stay_unresolved() {
    let (dir, ws) = fresh_workspace();
    let repo = Repository::open(dir.path()).unwrap();
    let stable = object::create(&repo, &object::Task::new("Target title"), "Create").unwrap();
    let alias = StableId("alias".into());
    repo.reference_symbolic(&alias.refname(), &stable.refname(), true, "Alias")
        .unwrap();

    assert!(route_html(&ws, "/tasks/alias").contains("<h1>Task not found</h1>"));
    let log = route_html(&ws, "/tasks/alias/log");
    assert!(log.contains("<h1>Task Log: &lt;missing&gt;</h1>"));
    assert!(log.contains("<em>No commits</em>"));
    assert!(!log.contains("Target title"));
    assert!(!log.contains("href=\"/commits/"));
}
