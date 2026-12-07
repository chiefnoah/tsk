use super::{PAGE_SIZE, Rendered, fresh_workspace, namespace, object, render_path};
use crate::object::StableId;
use crate::queue;
use git2::Repository;

fn route_html(ws: &crate::workspace::Workspace, path: &str) -> String {
    let Rendered::Html(html) = render_path(ws, path).unwrap() else {
        panic!("expected HTML for {path}");
    };
    html
}

#[test]
fn queue_reads_only_visible_tasks() {
    let (dir, ws) = fresh_workspace();
    let repo = Repository::open(dir.path()).unwrap();
    let visible = object::create(&repo, &object::Task::new("Visible <task>"), "Create").unwrap();
    let corrupt = StableId("corrupt".into());
    let blob = repo.blob(b"Not a task commit").unwrap();
    repo.reference(&corrupt.refname(), blob, true, "Corrupt task")
        .unwrap();
    let mut q = queue::Queue::new("paged");
    q.index = vec![visible.clone(); PAGE_SIZE];
    q.index.push(corrupt.clone());
    queue::write(&repo, "paged", &q, "Page tasks").unwrap();

    // An off-page invalid ref must not stop visible title and commit links.
    let html = route_html(&ws, "/queues/paged?page=1");
    let commit = object::commit_tip(&repo, &visible).unwrap();
    assert!(html.contains(&format!("Page 1 of 2 ({} entries)", PAGE_SIZE + 1)));
    assert_eq!(html.matches(">Visible &lt;task&gt;</a>").count(), PAGE_SIZE);
    assert_eq!(
        html.matches(&format!("href=\"/commits/{commit}\"")).count(),
        PAGE_SIZE
    );
    assert!(!html.contains("/tasks/corrupt"));
    assert!(render_path(&ws, "/queues/paged?page=2").is_err());

    repo.find_reference(&corrupt.refname())
        .unwrap()
        .delete()
        .unwrap();
    let html = route_html(&ws, "/queues/paged?page=999");
    assert!(html.contains("Page 2 of 2"));
    assert!(html.contains(&format!("<tr><td>{}</td>", PAGE_SIZE + 1)));
    assert!(html.contains("<a href=\"/tasks/corrupt\">&lt;missing&gt;</a>"));
    assert!(html.contains("<code title=\"corrupt\">corrupt</code>"));
    assert!(!html.contains("href=\"/commits/"));
}

#[test]
fn queue_inbox_order_and_bindings() {
    let (dir, ws) = fresh_workspace();
    let repo = Repository::open(dir.path()).unwrap();
    let task = object::create(&repo, &object::Task::new("Inbox & title"), "Create").unwrap();
    let missing = StableId("missing".into());
    namespace::assign_id(&repo, "zeta", task.clone(), "Bind task").unwrap();
    namespace::assign_id(&repo, "alpha", task.clone(), "Bind task").unwrap();
    let mut q = queue::Queue::new("paged");
    q.index = vec![missing.clone(); PAGE_SIZE];
    q.index.push(task.clone());
    q.inbox.insert("alpha-1".into(), missing);
    q.inbox.insert("zeta-1".into(), task.clone());
    q.inbox_order = vec!["zeta-1".into(), "alpha-1".into()];
    queue::write(&repo, "paged", &q, "Queue and inbox").unwrap();

    let inbox = format!(
        "<h2>Inbox</h2><ul><li>zeta-1: <a href=\"/tasks/{}\">Inbox &amp; title</a></li>\
         <li>alpha-1: <a href=\"/tasks/missing\">&lt;missing&gt;</a></li></ul>",
        task.0
    );
    let first = route_html(&ws, "/queues/paged");
    assert!(first.contains("<em>unbound</em>"));
    assert!(first.contains(&inbox));

    let second = route_html(&ws, "/queues/paged?page=2");
    assert!(second.contains(
        "<td><a href=\"/namespaces/alpha\">alpha-1</a>, \
         <a href=\"/namespaces/zeta\">zeta-1</a></td>"
    ));
    assert!(second.contains(&inbox));
    assert!(second.contains("<p>can-pull: <code>false</code></p>"));
}

#[test]
fn inbox_errors_even_off_page() {
    let (dir, ws) = fresh_workspace();
    let repo = Repository::open(dir.path()).unwrap();
    let corrupt = StableId("corrupt-inbox".into());
    let blob = repo.blob(b"Not a commit").unwrap();
    repo.reference(&corrupt.refname(), blob, true, "Corrupt inbox")
        .unwrap();
    let mut q = queue::Queue::new("paged");
    q.index = vec![StableId("missing".into()); PAGE_SIZE + 1];
    q.inbox.insert("source-1".into(), corrupt);
    q.inbox_order.push("source-1".into());
    queue::write(&repo, "paged", &q, "Inbox error").unwrap();

    for path in ["/queues/paged", "/queues/paged?page=2"] {
        assert!(render_path(&ws, path).is_err());
    }
}

#[test]
fn queue_resolution_and_errors() {
    let (dir, ws) = fresh_workspace();
    let repo = Repository::open(dir.path()).unwrap();
    let task = object::create(&repo, &object::Task::new("Target title"), "Create").unwrap();
    let alias = StableId("alias".into());
    repo.reference_symbolic(&alias.refname(), &task.refname(), true, "Alias")
        .unwrap();
    let mut q = queue::Queue::new("aliases");
    q.index.push(alias);
    queue::write(&repo, "aliases", &q, "Queue alias").unwrap();

    // Symbolic task refs stay missing; the browser does not resolve their targets.
    let html = route_html(&ws, "/queues/aliases");
    assert!(html.contains("<a href=\"/tasks/alias\">&lt;missing&gt;</a>"));
    assert!(html.contains("<code title=\"alias\">alias</code>"));
    assert!(!html.contains("Target title"));
    assert!(!html.contains("href=\"/commits/"));

    let empty = route_html(&ws, "/queues/absent");
    assert!(empty.contains("<em>No tasks</em>"));
    assert!(empty.contains("<em>Inbox empty</em>"));
    assert!(render_path(&ws, "/queues/invalid.name").is_err());

    let blob = repo.blob(b"Not a queue commit").unwrap();
    repo.reference(&queue::refname("broken"), blob, true, "Corrupt queue")
        .unwrap();
    assert!(render_path(&ws, "/queues/broken").is_err());
}

#[test]
fn empty_queue_checks_namespaces() {
    let (dir, ws) = fresh_workspace();
    let repo = Repository::open(dir.path()).unwrap();
    let broken = repo.blob(b"Not a namespace commit").unwrap();
    repo.reference(
        &namespace::refname("other"),
        broken,
        true,
        "Corrupt namespace",
    )
    .unwrap();

    assert!(render_path(&ws, "/queues/empty").is_err());
}
