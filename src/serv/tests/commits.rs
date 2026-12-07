use super::{Rendered, Workspace, fresh_workspace, render_path};
use git2::{Oid, Repository, Signature};

fn commit(repo: &Repository, file: (&str, &[u8]), parents: &[Oid], message: &str) -> Oid {
    let mut builder = repo.treebuilder(None).unwrap();
    builder
        .insert(
            file.0,
            repo.blob(file.1).unwrap(),
            git2::FileMode::Blob.into(),
        )
        .unwrap();
    let tree = repo.find_tree(builder.write().unwrap()).unwrap();
    let signature = Signature::now("Author &", "author@example.com").unwrap();
    let parents: Vec<_> = parents
        .iter()
        .map(|oid| repo.find_commit(*oid).unwrap())
        .collect();
    // No ref is required: the browser accepts any commit stored in the host repository.
    repo.commit(
        None,
        &signature,
        &signature,
        message,
        &tree,
        &parents.iter().collect::<Vec<_>>(),
    )
    .unwrap()
}

fn commit_page(ws: &Workspace, oid: Oid) -> String {
    let Rendered::Html(html) = render_path(ws, &format!("/commits/{oid}")).unwrap() else {
        panic!("expected a commit page");
    };
    html
}

#[test]
fn root_text_escapes_html() {
    let (dir, ws) = fresh_workspace();
    let repo = Repository::open(dir.path()).unwrap();
    let oid = commit(
        &repo,
        ("file<&>.txt", b"<script>& text\n"),
        &[],
        "Root <&>\n\nBody <script>&\n",
    );
    let html = commit_page(&ws, oid);
    assert!(html.contains("Author &amp;"));
    assert!(html.contains("<h2>Root &lt;&amp;&gt;</h2>"));
    assert!(html.contains("Body &lt;script&gt;&amp;"));
    assert!(html.contains("<li><em>none</em></li>"));
    assert!(html.contains("file&lt;&amp;&gt;.txt"));
    assert!(html.contains("<code>+&lt;script&gt;&amp; text</code>"));
    assert!(!html.contains("<script>"));
}

#[test]
fn merge_diff_uses_first_parent() {
    let (dir, ws) = fresh_workspace();
    let repo = Repository::open(dir.path()).unwrap();
    let first = commit(&repo, ("choice.txt", b"first\n"), &[], "First parent");
    let file = ("choice.txt", &b"second\n"[..]);
    let second = commit(&repo, file, &[], "Second parent");
    let merge = commit(&repo, file, &[first, second], "Merge");
    let html = commit_page(&ws, merge);
    let parent_link = |oid| html.find(&format!("href=\"/commits/{oid}\"")).unwrap();
    assert!(parent_link(first) < parent_link(second));
    assert!(html.contains("<code>-first</code>"));
    assert!(html.contains("<code>+second</code>"));
}

#[test]
fn binary_and_empty_diffs() {
    let (dir, ws) = fresh_workspace();
    let repo = Repository::open(dir.path()).unwrap();
    let original = commit(&repo, ("data.bin", b"\0original"), &[], "Original binary");
    let file = ("data.bin", &b"\0changed"[..]);
    let changed = commit(&repo, file, &[original], "Changed binary");
    let empty = commit(&repo, file, &[changed], "No changes");
    let binary_html = commit_page(&ws, changed);
    let empty_html = commit_page(&ws, empty);
    // The baseline represents this binary delta with a patch that contains zero hunks.
    assert!(binary_html.contains("<code>data.bin</code>"));
    assert!(binary_html.contains("<ins>+0</ins> <del>-0</del>"));
    assert!(binary_html.contains("<tbody></tbody>"));
    assert!(!binary_html.contains("No file changes."));
    assert!(empty_html.contains("No file changes."));
    assert!(!empty_html.contains("<section class=\"diff-file\">"));
}

#[test]
fn host_and_unreferenced_commits() {
    let (dir, ws) = fresh_workspace();
    let repo = Repository::open(dir.path()).unwrap();
    let file = ("ordinary.txt", &b"not task data\n"[..]);
    let tip = commit(&repo, file, &[], "Ordinary repository commit");
    repo.reference("refs/heads/example", tip, true, "fixture")
        .unwrap();
    let dangling = commit(&repo, file, &[tip], "Unreferenced commit");
    for oid in [tip, dangling] {
        assert!(commit_page(&ws, oid).contains(&format!("Commit <code>{oid}</code>")));
    }
}
