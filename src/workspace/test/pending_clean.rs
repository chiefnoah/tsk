use super::fresh_workspace;
use crate::object::StableId;
use crate::properties::{self, REFERENCED_BY_KEY, STATUS_KEY};
use crate::workspace::{QueueEnd, TaskIdentifier, Workspace};
use crate::{namespace, ref_store};
use git2::{Oid, Repository};
use std::collections::{BTreeMap, BTreeSet};

enum Drift {
    DeletedTarget,
    ReboundSource,
}

fn tips(repo: &Repository) -> BTreeMap<String, Oid> {
    repo.references()
        .unwrap()
        .map(|r| {
            let r = r.unwrap();
            (r.name().unwrap().to_owned(), r.target().unwrap())
        })
        .collect()
}

fn lock(repo: &Repository, name: &str) -> std::path::PathBuf {
    let path = repo.path().join(format!("{name}.lock"));
    std::fs::write(&path, b"fixture").unwrap();
    path
}

fn create(ws: &Workspace, title: &str, body: &str) -> StableId {
    ws.create_and_queue(title.into(), body.into(), QueueEnd::Top)
        .unwrap()
        .stable
}

#[test]
fn clean_after_target_deletion() {
    check_retirement(Drift::DeletedTarget);
}

#[test]
fn clean_after_source_rebind() {
    check_retirement(Drift::ReboundSource);
}

#[test]
fn clean_refuses_unreadable_task() {
    check_unreadable(StableId::refname);
}

#[test]
fn clean_refuses_unreadable_bindings() {
    check_unreadable(|_| namespace::refname("tsk"));
}

fn check_unreadable(refname: impl FnOnce(&StableId) -> String) {
    let (_dir, ws) = fresh_workspace();
    let repo = ws.repo().unwrap();
    let target = create(&ws, "target", "");
    let source = create(&ws, "source", "[[tsk-1]]");
    let mut edit = ws.task(TaskIdentifier::Id(crate::id::Id(2))).unwrap();
    edit.body = "removed".into();
    let locked = lock(&repo, &target.refname());
    assert!(ws.save_task(&edit).is_err());
    std::fs::remove_file(locked).unwrap();

    // A symbolic ref exists for GC but does not provide a direct tip to the domain reader.
    let name = refname(&target);
    let original = repo.refname_to_id(&name).unwrap();
    let backing = "refs/fixture/backing";
    repo.reference(backing, original, false, "fixture").unwrap();
    repo.reference_symbolic(&name, backing, true, "fixture")
        .unwrap();
    let record = format!("{}{source}", ref_store::BACKLINK_REPAIR_PREFIX);
    let before = repo.refname_to_id(&record).unwrap();
    assert!(ws.clean().is_err());
    assert_eq!(repo.refname_to_id(&record).unwrap(), before);
    repo.reference(&name, original, true, "restore readable ref")
        .unwrap();
    ws.clean().unwrap();
    assert!(!tips(&repo).contains_key(&record));
}

fn check_retirement(drift: Drift) {
    let (_dir, ws) = fresh_workspace();
    let repo = ws.repo().unwrap();
    let target = create(&ws, "target", "");
    let source = create(&ws, "source", "[[tsk-1]]");
    let replacement = create(
        &ws,
        "other",
        match drift {
            Drift::DeletedTarget => "",
            Drift::ReboundSource => "[[tsk-1]]",
        },
    );
    let retry = |id| {
        let mut task = ws.task(TaskIdentifier::Id(crate::id::Id(id))).unwrap();
        task.body = "removed".into();
        ws.save_task(&task)
    };
    let record = format!("{}{source}", ref_store::BACKLINK_REPAIR_PREFIX);
    let locked = lock(&repo, &target.refname());
    assert!(retry(2).is_err());
    std::fs::remove_file(locked).unwrap();
    let pending_tip = repo.refname_to_id(&record).unwrap();

    let source_id = match drift {
        Drift::DeletedTarget => {
            repo.find_reference(&target.refname())
                .unwrap()
                .delete()
                .unwrap();
            2
        }
        Drift::ReboundSource => {
            // The recorded spelling now denotes a different source that still links to target.
            let mut ns = namespace::read(&repo, "tsk").unwrap();
            ns.mapping.insert(2, replacement);
            ns.mapping.insert(3, source);
            namespace::write(&repo, "tsk", &ns, "swap bindings").unwrap();
            3
        }
    };
    let blocked = retry(source_id).unwrap_err().to_string();
    match drift {
        Drift::DeletedTarget => assert!(
            blocked.contains(&format!("pending backlink target {target} is missing")),
            "{blocked}"
        ),
        Drift::ReboundSource => assert!(
            blocked.contains("pending backlink source [[tsk-2]] changed binding"),
            "{blocked}"
        ),
    }
    let index = properties::refname(REFERENCED_BY_KEY);
    let index_lock = lock(&repo, &index);
    assert!(ws.clean().is_err());
    assert_eq!(repo.refname_to_id(&record).unwrap(), pending_tip);
    std::fs::remove_file(index_lock).unwrap();

    // The unlocked retry can change only refs whose data is still stale and the repair record.
    let before = tips(&repo);
    ws.clean().unwrap();
    let actual = tips(&repo);
    assert!(
        !actual.contains_key(&record),
        "clean left a reconciled record"
    );
    let mut expected = BTreeSet::from([record, index.clone()]);
    match drift {
        Drift::DeletedTarget => {
            assert!(!actual.contains_key(&target.refname()));
            assert!(!actual.contains_key(&index));
            assert!(namespace::lookup(&repo, "tsk", 1).unwrap().is_none());
            expected.extend([namespace::refname("tsk"), properties::refname(STATUS_KEY)]);
        }
        Drift::ReboundSource => {
            assert_eq!(
                properties::read(&repo, REFERENCED_BY_KEY).unwrap()[&target],
                ["[[tsk-2]]"]
            );
            assert_eq!(
                ws.task(TaskIdentifier::Id(crate::id::Id(1)))
                    .unwrap()
                    .attributes[REFERENCED_BY_KEY],
                ["[[tsk-2]]"]
            );
        }
    }
    let moved: BTreeSet<_> = before
        .keys()
        .chain(actual.keys())
        .filter(|k| before.get(*k) != actual.get(*k))
        .cloned()
        .collect();
    assert_eq!(moved, expected);
    assert!(!retry(source_id).unwrap());
    ws.clean().unwrap();
    assert_eq!(tips(&repo), actual);
}
