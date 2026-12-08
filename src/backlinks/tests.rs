use crate::id::Id;
use crate::properties::{self, REFERENCED_BY_KEY};
use crate::ref_store::BACKLINK_REPAIR_PREFIX;
use crate::workspace::{Access, Workspace};
use git2::{Oid, Repository};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

thread_local! {
    static BEFORE_LOCK: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
}

pub(super) fn interleave() {
    let hook = BEFORE_LOCK.take();
    if let Some(hook) = hook {
        hook();
    }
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

enum CompetingEdit {
    SameTarget,
    OtherTarget,
    TargetBody,
    ReplayVsRemoval,
}

#[test]
fn competing_addition_survives_removal() {
    race(CompetingEdit::SameTarget);
}

#[test]
fn changed_index_alone_blocks_removal() {
    race(CompetingEdit::OtherTarget);
}

#[test]
fn changed_target_alone_blocks_removal() {
    race(CompetingEdit::TargetBody);
}

#[test]
fn stale_replay_keeps_pending() {
    race(CompetingEdit::ReplayVsRemoval);
}

fn race(edit: CompetingEdit) {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let ws = Workspace::from_path(dir.path().into(), Access::Write).unwrap();
    let target = ws.new_task("T".into(), "".into()).unwrap();
    let mut a = ws.new_task("A".into(), "[[tsk-1]]".into()).unwrap();
    let body = if matches!(edit, CompetingEdit::ReplayVsRemoval) {
        "[[tsk-1]]"
    } else {
        ""
    };
    let b = ws.new_task("B".into(), body.into()).unwrap();
    let other = ws.new_task("U".into(), "".into()).unwrap();
    let index = properties::refname(REFERENCED_BY_KEY);
    let record = format!("{BACKLINK_REPAIR_PREFIX}{}", a.stable);
    a.body = "removed".into();
    if matches!(edit, CompetingEdit::ReplayVsRemoval) {
        let mut lock = repo.transaction().unwrap();
        lock.lock_ref(&target.stable.refname()).unwrap();
        assert!(ws.save_task(&a).is_err());
        drop(lock);
        a = ws.task(a.id.into()).unwrap();
    }

    // Run B from an independent workspace after A's observation and before A's first lock.
    let path = dir.path().to_owned();
    let checkpoints = Arc::new(Mutex::new(None));
    let saved = checkpoints.clone();
    let (id, body) = match edit {
        CompetingEdit::SameTarget => (b.id, "[[tsk-1]]"),
        CompetingEdit::OtherTarget => (b.id, "[[tsk-4]]"),
        CompetingEdit::TargetBody => (target.id, "B's edit"),
        CompetingEdit::ReplayVsRemoval => (b.id, "also removed"),
    };
    BEFORE_LOCK.set(Some(Box::new(move || {
        std::thread::spawn(move || {
            let repo = Repository::open(&path).unwrap();
            let before = tips(&repo);
            let other = Workspace::from_path(path, Access::Write).unwrap();
            let mut task = other.task(id.into()).unwrap();
            task.body = body.into();
            other.save_task(&task).unwrap();
            *saved.lock().unwrap() = Some((before, tips(&repo)));
        })
        .join()
        .unwrap();
    })));
    let failure = ws.save_task(&a);
    let (before, after) = checkpoints.lock().unwrap().take().unwrap();
    assert_eq!(before.get(&record), after.get(&record));
    assert!(after.contains_key(&record));
    assert_eq!(
        before[&target.stable.refname()] != after[&target.stable.refname()],
        !matches!(edit, CompetingEdit::OtherTarget)
    );
    assert_eq!(
        before[&index] != after[&index],
        !matches!(edit, CompetingEdit::TargetBody)
    );
    let failed = tips(&repo);
    let changed: std::collections::BTreeSet<_> = failed
        .keys()
        .chain(after.keys())
        .filter(|k| failed.get(*k) != after.get(*k))
        .collect();
    assert!(changed.is_empty(), "A moved refs after B: {changed:?}");
    assert!(
        failure
            .unwrap_err()
            .to_string()
            .contains("backlink conflict")
    );

    let retry = || ws.save_task(&ws.task(a.id.into()).unwrap()).unwrap();
    assert!(!retry(), "retry rewrote the source");
    let repaired = tips(&repo);
    assert!(!repaired.contains_key(&record));
    let target_ref = target.stable.refname();
    let changed: Vec<_> = after
        .keys()
        .filter(|k| after.get(*k) != repaired.get(*k))
        .collect();
    assert_eq!(changed.len(), 3);
    for name in [&record, &index, &target_ref] {
        assert!(changed.contains(&name));
    }
    assert_eq!(
        repo.find_commit(repaired[&target_ref])
            .unwrap()
            .parent_id(0)
            .unwrap(),
        after[&target_ref]
    );
    if let Some(tip) = repaired.get(&index) {
        assert_eq!(
            repo.find_commit(*tip).unwrap().parent_id(0).unwrap(),
            after[&index]
        );
    }
    let mut expected = BTreeMap::new();
    match edit {
        CompetingEdit::SameTarget => {
            expected.insert(target.stable.clone(), vec!["[[tsk-3]]".into()]);
        }
        CompetingEdit::OtherTarget => {
            expected.insert(other.stable.clone(), vec!["[[tsk-3]]".into()]);
        }
        CompetingEdit::TargetBody => assert_eq!(ws.task(target.id.into()).unwrap().body, body),
        CompetingEdit::ReplayVsRemoval => assert!(
            properties::read(&repo, properties::REFERENCES_KEY)
                .unwrap()
                .is_empty()
        ),
    }
    assert_eq!(
        properties::read(&repo, REFERENCED_BY_KEY).unwrap(),
        expected
    );
    for id in [Id(1), Id(4)] {
        let task = ws.task(id.into()).unwrap();
        assert_eq!(
            task.attributes.get(REFERENCED_BY_KEY),
            expected.get(&task.stable)
        );
    }
    assert!(!retry());
    assert_eq!(tips(&repo), repaired);
}

#[test]
fn stale_reindex_uses_current_edges() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let ws = Workspace::from_path(dir.path().into(), Access::Write).unwrap();
    let target = ws.new_task("T".into(), "".into()).unwrap();
    let mut source = ws.new_task("S".into(), "".into()).unwrap();
    source.body = "[[tsk-1]]".into();
    ws.save_task(&source).unwrap();
    let before = tips(&repo);
    // A reindex started before the edit must not remove the new forward or reverse entry.
    for stale in [source, target] {
        properties::reindex_task(&repo, &stale.stable, &stale.attributes).unwrap();
    }
    assert_eq!(tips(&repo), before);
}

#[test]
fn replay_repairs_each_half() {
    // Model either visible prefix of a libgit2 transaction. This is not a process-kill test.
    for first in ["target", "index"] {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let ws = Workspace::from_path(dir.path().into(), Access::Write).unwrap();
        let t = ws.new_task("T".into(), "".into()).unwrap();
        let mut a = ws.new_task("A".into(), "[[tsk-1]]".into()).unwrap();
        ws.new_task("B".into(), "[[tsk-1]]".into()).unwrap();
        let record = format!("{BACKLINK_REPAIR_PREFIX}{}", a.stable);
        let index = properties::refname(REFERENCED_BY_KEY);
        let target = t.stable.refname();

        let mut lock = repo.transaction().unwrap();
        lock.lock_ref(&target).unwrap();
        a.body.clear();
        assert!(ws.save_task(&a).is_err());
        drop(lock);
        let kept = vec!["[[tsk-3]]".to_owned()];
        let missing = if first == "target" {
            let mut obj = crate::object::read(&repo, &t.stable).unwrap().unwrap();
            obj.properties
                .insert(REFERENCED_BY_KEY.into(), kept.clone());
            crate::object::update(&repo, &t.stable, &obj, "partial").unwrap();
            &index
        } else {
            properties::set(&repo, REFERENCED_BY_KEY, &t.stable, &kept, "partial").unwrap();
            &target
        };
        let partial = tips(&repo);
        assert!(partial.contains_key(&record));
        let retry = || ws.save_task(&ws.task(a.id.into()).unwrap()).unwrap();
        assert!(!retry());
        let final_tips = tips(&repo);
        let mut expected = partial;
        expected.remove(&record);
        assert_ne!(
            expected.insert(missing.clone(), final_tips[missing]),
            Some(final_tips[missing])
        );
        assert_eq!(expected, final_tips);
        assert_eq!(
            ws.task(t.id.into()).unwrap().attributes[REFERENCED_BY_KEY],
            kept
        );
        assert_eq!(
            properties::read(&repo, REFERENCED_BY_KEY).unwrap()[&t.stable],
            kept
        );
        assert!(!retry());
        assert_eq!(tips(&repo), final_tips);
    }
}
