use super::{PAGE_SIZE, fresh_workspace, namespace, render_namespace};
use crate::object::StableId;
use git2::Repository;

#[test]
fn missing_rows_count_and_descend() {
    let (dir, ws) = fresh_workspace();
    let repo = Repository::open(dir.path()).unwrap();
    let count = PAGE_SIZE + 2;
    for id in 1..=count {
        let stable = StableId(format!("{id:040x}"));
        namespace::assign_id(&repo, "tsk", stable, "Missing task").unwrap();
    }

    for (page, ids) in [(1, (3..=count).rev().collect::<Vec<_>>()), (2, vec![2, 1])] {
        let html = render_namespace(&ws, "tsk", page).unwrap();
        assert!(html.contains(&format!("Page {page} of 2 ({count} entries)")));
        let rows = html.split("<tbody>").nth(1).unwrap();
        let rows = rows.split("</tbody>").next().unwrap();
        assert_eq!(rows.matches("<tr>").count(), ids.len());

        let mut previous = 0;
        for id in ids {
            let stable = format!("{id:040x}");
            let row = format!(
                "<tr><td>tsk-{id} </td><td><a href=\"/tasks/{stable}\">&lt;missing&gt;</a></td>\
                 <td><code title=\"{stable}\">{}</code></td></tr>",
                &stable[..12]
            );
            let position = rows.find(&row).unwrap();
            assert!(position >= previous);
            previous = position + row.len();
        }
        assert!(!rows.contains("href=\"/commits/"));
        assert!(!rows.contains("<missing>"));
    }
}

#[test]
fn corrupt_task_errors_only_on_page() {
    let (dir, ws) = fresh_workspace();
    let task = ws.new_task("Corrupt task".into(), "".into()).unwrap();
    let stable = task.stable.clone();
    ws.push_task(task).unwrap();
    let repo = Repository::open(dir.path()).unwrap();

    // A blob ref cannot supply a task commit, even though the ref exists.
    let blob = repo.blob(b"Not a commit").unwrap();
    repo.reference(&stable.refname(), blob, true, "Corrupt task")
        .unwrap();
    for id in 1..=PAGE_SIZE {
        let missing = StableId(format!("{id:040x}"));
        namespace::assign_id(&repo, "tsk", missing, "Missing task").unwrap();
    }

    let first = render_namespace(&ws, "tsk", 1).unwrap();
    assert!(first.contains("Page 1 of 2"));
    assert!(!first.contains(&format!("/tasks/{}", stable.0)));
    assert!(render_namespace(&ws, "tsk", 2).is_err());

    // Removing the corrupt ref turns the same visible binding into a missing row.
    repo.find_reference(&stable.refname())
        .unwrap()
        .delete()
        .unwrap();
    let second = render_namespace(&ws, "tsk", 2).unwrap();
    assert!(second.contains("tsk-1 "));
    assert!(second.contains("&lt;missing&gt;"));
}
