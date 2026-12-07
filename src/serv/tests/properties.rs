use super::{PAGE_SIZE, fresh_workspace, namespace, render_path, route_html};
use crate::object::StableId;
use crate::properties;
use git2::Repository;

#[test]
fn detail_uses_trees_not_index() {
    let (dir, ws) = fresh_workspace();
    let matching = ws.new_task("Tree match".into(), "".into()).unwrap();
    ws.add_property_value(matching.id.into(), "priority", "secret value")
        .unwrap();
    let decoy = ws.new_task("Index decoy".into(), "".into()).unwrap();

    ws.switch_namespace("other").unwrap();
    let other = ws.new_task("Other match".into(), "".into()).unwrap();
    ws.add_property_value(other.id.into(), "priority", "other value")
        .unwrap();
    ws.switch_namespace("tsk").unwrap();
    ws.switch_queue("empty").unwrap();

    // Contradict both inclusion and exclusion without changing task trees.
    let repo = Repository::open(dir.path()).unwrap();
    properties::set(&repo, "priority", &matching.stable, &[], "Remove match").unwrap();
    properties::set(
        &repo,
        "priority",
        &decoy.stable,
        &["stale value".into()],
        "Add decoy",
    )
    .unwrap();
    let indexed = properties::find(&repo, "priority", None).unwrap();
    assert!(!indexed.contains(&matching.stable));
    assert!(indexed.contains(&decoy.stable));
    let index_ref = properties::refname("priority");
    let before = repo.refname_to_id(&index_ref).unwrap();

    let html = route_html(&ws, "/properties/priority");
    assert!(html.contains("Namespace <code>tsk</code>"));
    assert!(html.contains(&format!(
        "<li><a href=\"/tasks/{}\">tsk-1</a> Tree match</li>",
        matching.stable.0
    )));
    assert!(!html.contains("Index decoy"));
    assert!(!html.contains("Other match"));
    assert!(!html.contains("secret value"));

    ws.switch_namespace("other").unwrap();
    let html = route_html(&ws, "/properties/priority");
    assert!(html.contains("Namespace <code>other</code>"));
    assert!(html.contains("Other match"));
    assert!(!html.contains("Tree match"));
    assert_eq!(repo.refname_to_id(&index_ref).unwrap(), before);
}

#[test]
fn detail_skips_missing_then_pages() {
    let (dir, ws) = fresh_workspace();
    let repo = Repository::open(dir.path()).unwrap();
    let count = PAGE_SIZE + 2;
    let mut rows = Vec::new();
    for number in 1..=count {
        let task = ws.new_task(format!("Task {number}"), "".into()).unwrap();
        ws.add_property_value(task.id.into(), "priority", "high")
            .unwrap();
        rows.push(format!(
            "<li><a href=\"/tasks/{}\">{}</a> Task {number}</li>",
            task.stable.0, task.id
        ));

        // Interleave missing bindings so they cannot consume page slots.
        let missing = StableId(format!("{number:040x}"));
        namespace::assign_id(&repo, "tsk", missing, "Missing task").unwrap();
    }
    ws.new_task("No priority".into(), "".into()).unwrap();

    for (requested, page, expected) in [
        ("0", 1, &rows[..PAGE_SIZE]),
        ("1", 1, &rows[..PAGE_SIZE]),
        ("2", 2, &rows[PAGE_SIZE..]),
        ("999", 2, &rows[PAGE_SIZE..]),
    ] {
        let html = route_html(&ws, &format!("/properties/priority?page={requested}"));
        assert!(html.contains(&format!("Page {page} of 2 ({count} entries)")));
        assert!(
            html.contains(&format!("<ul>{}</ul>", expected.concat())),
            "{html}"
        );
        assert!(!html.contains("No priority"));
        assert!(!html.contains("&lt;missing&gt;"));
    }
}

#[test]
fn keys_sort_and_clamp() {
    let (_dir, ws) = fresh_workspace();
    let task = ws.new_task("Many keys".into(), "".into()).unwrap();
    let mut keys = Vec::new();
    for number in (0..PAGE_SIZE).rev() {
        let key = format!("key-{number:02}");
        ws.add_property_value(task.id.into(), &key, "value")
            .unwrap();
        keys.push(key);
    }
    keys.sort();
    keys.push(properties::STATUS_KEY.into());
    let rows: Vec<_> = keys
        .iter()
        .map(|key| format!("<li><a href=\"/properties/{key}\"><code>{key}</code></a></li>"))
        .collect();

    for (requested, page, expected) in
        [("0", 1, &rows[..PAGE_SIZE]), ("999", 2, &rows[PAGE_SIZE..])]
    {
        let html = route_html(&ws, &format!("/properties?page={requested}"));
        assert!(html.contains(&format!("Page {page} of 2 ({} entries)", rows.len())));
        assert!(html.contains(&format!("<ul>{}</ul>", expected.concat())));
    }
}

#[test]
fn detail_rejects_off_page_damage() {
    let (dir, ws) = fresh_workspace();
    for number in 0..PAGE_SIZE {
        let task = ws.new_task(format!("Match {number}"), "".into()).unwrap();
        ws.add_property_value(task.id.into(), "priority", "high")
            .unwrap();
    }
    let damaged = ws.new_task("Off-page task".into(), "".into()).unwrap();
    ws.add_property_value(damaged.id.into(), "priority", "high")
        .unwrap();
    let first = route_html(&ws, "/properties/priority");
    assert!(first.contains("Page 1 of 2"));
    assert!(!first.contains("Off-page task"));

    // Membership requires a full tree scan, including tasks beyond this page.
    let repo = Repository::open(dir.path()).unwrap();
    let blob = repo.blob(b"Not a task commit").unwrap();
    repo.reference(&damaged.stable.refname(), blob, true, "Corrupt task")
        .unwrap();
    assert!(render_path(&ws, "/properties/priority?page=1").is_err());
    assert!(render_path(&ws, "/properties?page=1").is_err());
}
