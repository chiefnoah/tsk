use super::fresh_workspace;
use crate::id::Id;
use crate::properties::{self, REFERENCED_BY_KEY, STATUS_KEY};
use crate::workspace::{QueueEnd, Task, TaskIdentifier};
use crate::{namespace, ref_store};
use git2::Oid;
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn clean_after_target_deletion() {
    let (_dir, ws) = fresh_workspace();
    let repo = ws.repo().unwrap();
    let target = ws
        .create_and_queue("target".into(), "".into(), QueueEnd::Top)
        .unwrap()
        .stable;
    let source = ws
        .create_and_queue("source".into(), "[[tsk-1]]".into(), QueueEnd::Top)
        .unwrap()
        .stable;
    let _replacement = ws
        .create_and_queue("other".into(), "".into(), QueueEnd::Top)
        .unwrap();
    let tips = || -> BTreeMap<String, Oid> {
        repo.references()
            .unwrap()
            .map(Result::unwrap)
            .map(|r| (r.name().unwrap().to_owned(), r.target().unwrap()))
            .collect()
    };
    let retry = |id| {
        let task = ws.task(TaskIdentifier::Id(Id(id))).unwrap();
        let edited = Task {
            body: "removed".into(),
            ..task
        };
        ws.save_task(&edited)
    };
    let record = format!("{}{source}", ref_store::BACKLINK_REPAIR_PREFIX);
    let locked = repo.path().join(format!("{}.lock", target.refname()));
    std::fs::write(&locked, b"fixture").unwrap();
    assert!(retry(2).is_err());
    std::fs::remove_file(locked).unwrap();
    let pending_tip = repo.refname_to_id(&record).unwrap();

    repo.find_reference(&target.refname())
        .unwrap()
        .delete()
        .unwrap();
    let blocked = retry(2).unwrap_err().to_string();
    assert!(
        blocked.contains(&format!("pending backlink target {target} is missing")),
        "{blocked}"
    );

    let index = properties::refname(REFERENCED_BY_KEY);
    let index_lock = repo.path().join(format!("{index}.lock"));
    std::fs::write(&index_lock, b"fixture").unwrap();
    assert!(ws.clean().is_err());
    assert_eq!(repo.refname_to_id(&record).unwrap(), pending_tip);
    std::fs::remove_file(index_lock).unwrap();

    // The unlocked retry can change only refs whose data is still stale and the repair record.
    let before = tips();
    ws.clean().unwrap();
    let actual = tips();
    assert!(
        !actual.contains_key(&record),
        "clean left a reconciled record"
    );
    assert!(!actual.contains_key(&target.refname()));
    assert!(!actual.contains_key(&index));
    assert!(
        namespace::lookup(&repo, "tsk", namespace::HumanId(1))
            .unwrap()
            .is_none()
    );
    let expected = BTreeSet::from([
        record,
        index,
        namespace::refname("tsk"),
        properties::refname(STATUS_KEY),
    ]);
    let moved: BTreeSet<_> = before
        .keys()
        .chain(actual.keys())
        .filter(|k| before.get(*k) != actual.get(*k))
        .cloned()
        .collect();
    assert_eq!(moved, expected);
    assert!(!retry(2).unwrap());
    ws.clean().unwrap();
    assert_eq!(tips(), actual);
}

#[test]
fn clean_after_source_rebind() {
    let (_dir, ws) = fresh_workspace();
    let repo = ws.repo().unwrap();
    let target = ws
        .create_and_queue("target".into(), "".into(), QueueEnd::Top)
        .unwrap()
        .stable;
    let source = ws
        .create_and_queue("source".into(), "[[tsk-1]]".into(), QueueEnd::Top)
        .unwrap()
        .stable;
    let replacement = ws
        .create_and_queue("other".into(), "[[tsk-1]]".into(), QueueEnd::Top)
        .unwrap()
        .stable;
    let tips = || -> BTreeMap<String, Oid> {
        repo.references()
            .unwrap()
            .map(Result::unwrap)
            .map(|r| (r.name().unwrap().to_owned(), r.target().unwrap()))
            .collect()
    };
    let retry = |id| {
        let task = ws.task(TaskIdentifier::Id(Id(id))).unwrap();
        let edited = Task {
            body: "removed".into(),
            ..task
        };
        ws.save_task(&edited)
    };
    let record = format!("{}{source}", ref_store::BACKLINK_REPAIR_PREFIX);
    let locked = repo.path().join(format!("{}.lock", target.refname()));
    std::fs::write(&locked, b"fixture").unwrap();
    assert!(retry(2).is_err());
    std::fs::remove_file(locked).unwrap();
    let pending_tip = repo.refname_to_id(&record).unwrap();

    // The recorded spelling now denotes a different source that still links to target.
    let mut ns = namespace::read(&repo, "tsk").unwrap();
    ns.mapping.insert(2, replacement);
    ns.mapping.insert(3, source);
    namespace::write(&repo, "tsk", &ns, "swap bindings").unwrap();

    let blocked = retry(3).unwrap_err().to_string();
    assert!(
        blocked.contains("pending backlink source [[tsk-2]] changed binding"),
        "{blocked}"
    );
    let index = properties::refname(REFERENCED_BY_KEY);
    let index_lock = repo.path().join(format!("{index}.lock"));
    std::fs::write(&index_lock, b"fixture").unwrap();
    assert!(ws.clean().is_err());
    assert_eq!(repo.refname_to_id(&record).unwrap(), pending_tip);
    std::fs::remove_file(index_lock).unwrap();

    // The unlocked retry can change only refs whose data is still stale and the repair record.
    let before = tips();
    ws.clean().unwrap();
    let actual = tips();
    assert!(
        !actual.contains_key(&record),
        "clean left a reconciled record"
    );
    assert_eq!(
        properties::read(&repo, REFERENCED_BY_KEY).unwrap()[&target],
        ["[[tsk-2]]"]
    );
    assert_eq!(
        ws.task(TaskIdentifier::Id(Id(1))).unwrap().attributes[REFERENCED_BY_KEY],
        ["[[tsk-2]]"]
    );
    let expected = BTreeSet::from([record, index]);
    let moved: BTreeSet<_> = before
        .keys()
        .chain(actual.keys())
        .filter(|k| before.get(*k) != actual.get(*k))
        .cloned()
        .collect();
    assert_eq!(moved, expected);
    assert!(!retry(3).unwrap());
    ws.clean().unwrap();
    assert_eq!(tips(), actual);
}

#[test]
fn clean_refuses_unreadable_task() {
    let (_dir, ws) = fresh_workspace();
    let repo = ws.repo().unwrap();
    let target = ws
        .create_and_queue("target".into(), "".into(), QueueEnd::Top)
        .unwrap()
        .stable;
    let source = ws
        .create_and_queue("source".into(), "[[tsk-1]]".into(), QueueEnd::Top)
        .unwrap()
        .stable;
    let edit = Task {
        body: "removed".into(),
        ..ws.task(TaskIdentifier::Id(Id(2))).unwrap()
    };
    let locked = repo.path().join(format!("{}.lock", target.refname()));
    std::fs::write(&locked, b"fixture").unwrap();
    assert!(ws.save_task(&edit).is_err());
    std::fs::remove_file(locked).unwrap();

    // A symbolic ref exists for GC but does not provide a direct tip to the domain reader.
    let name = target.refname();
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
    assert!(repo.find_reference(&record).is_err());
}

#[test]
fn clean_refuses_unreadable_bindings() {
    let (_dir, ws) = fresh_workspace();
    let repo = ws.repo().unwrap();
    let target = ws
        .create_and_queue("target".into(), "".into(), QueueEnd::Top)
        .unwrap()
        .stable;
    let source = ws
        .create_and_queue("source".into(), "[[tsk-1]]".into(), QueueEnd::Top)
        .unwrap()
        .stable;
    let edit = Task {
        body: "removed".into(),
        ..ws.task(TaskIdentifier::Id(Id(2))).unwrap()
    };
    let locked = repo.path().join(format!("{}.lock", target.refname()));
    std::fs::write(&locked, b"fixture").unwrap();
    assert!(ws.save_task(&edit).is_err());
    std::fs::remove_file(locked).unwrap();

    // A symbolic ref exists for GC but does not provide a direct tip to the domain reader.
    let name = namespace::refname("tsk");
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
    assert!(repo.find_reference(&record).is_err());
}
