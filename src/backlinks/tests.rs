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

fn fail_locked_save(
    repo: &Repository,
    ws: &Workspace,
    lock_ref: &str,
    task: &crate::workspace::Task,
) {
    let mut lock = repo.transaction().unwrap();
    lock.lock_ref(lock_ref).unwrap();
    assert!(ws.save_task(task).is_err());
}

fn race_expected(
    ws: &Workspace,
    repo: &Repository,
    edit: &CompetingEdit,
    target: &crate::workspace::Task,
    other: &crate::workspace::Task,
    body: &str,
) -> BTreeMap<crate::object::StableId, Vec<String>> {
    match edit {
        CompetingEdit::SameTarget => {
            BTreeMap::from([(target.stable.clone(), vec!["[[tsk-3]]".into()])])
        }
        CompetingEdit::OtherTarget => {
            BTreeMap::from([(other.stable.clone(), vec!["[[tsk-3]]".into()])])
        }
        CompetingEdit::TargetBody => {
            assert_eq!(ws.task(target.id.into()).unwrap().body, body);
            BTreeMap::new()
        }
        CompetingEdit::ReplayVsRemoval => {
            assert!(
                properties::read(repo, properties::REFERENCES_KEY)
                    .unwrap()
                    .is_empty()
            );
            BTreeMap::new()
        }
    }
}

fn stage_a(
    repo: &Repository,
    ws: &Workspace,
    target_ref: &str,
    mut a: crate::workspace::Task,
    edit: &CompetingEdit,
) -> crate::workspace::Task {
    a.body = "removed".into();
    if matches!(edit, CompetingEdit::ReplayVsRemoval) {
        fail_locked_save(repo, ws, target_ref, &a);
        return ws.task(a.id.into()).unwrap();
    }
    a
}

fn race(edit: CompetingEdit) {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let ws = Workspace::from_path(dir.path().into(), Access::Write).unwrap();
    let target = ws.new_task("T".into(), "".into()).unwrap();
    let raw_a = ws.new_task("A".into(), "[[tsk-1]]".into()).unwrap();
    let init_body = if matches!(edit, CompetingEdit::ReplayVsRemoval) {
        "[[tsk-1]]"
    } else {
        ""
    };
    let b = ws.new_task("B".into(), init_body.into()).unwrap();
    let other = ws.new_task("U".into(), "".into()).unwrap();
    let index = properties::refname(REFERENCED_BY_KEY);
    let record = format!("{BACKLINK_REPAIR_PREFIX}{}", raw_a.stable);
    let a = stage_a(&repo, &ws, &target.stable.refname(), raw_a, &edit);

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
    assert_race_conflict(
        &repo,
        &edit,
        &record,
        &index,
        &target.stable.refname(),
        &before,
        &after,
        failure,
    );

    let retry = || ws.save_task(&ws.task(a.id.into()).unwrap()).unwrap();
    assert!(!retry(), "retry rewrote the source");
    let repaired = tips(&repo);
    assert_race_repaired(
        &repo,
        &record,
        &index,
        &target.stable.refname(),
        &after,
        &repaired,
    );

    let expected = race_expected(&ws, &repo, &edit, &target, &other, body);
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

#[allow(clippy::too_many_arguments)]
fn assert_race_conflict(
    repo: &Repository,
    edit: &CompetingEdit,
    record: &str,
    index: &str,
    target_ref: &str,
    before: &BTreeMap<String, Oid>,
    after: &BTreeMap<String, Oid>,
    failure: crate::errors::Result<bool>,
) {
    assert_eq!(before.get(record), after.get(record));
    assert!(after.contains_key(record));
    assert_eq!(
        before[target_ref] != after[target_ref],
        !matches!(edit, CompetingEdit::OtherTarget)
    );
    assert_eq!(
        before[index] != after[index],
        !matches!(edit, CompetingEdit::TargetBody)
    );
    let failed = tips(repo);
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
}

fn assert_race_repaired(
    repo: &Repository,
    record: &str,
    index: &str,
    target_ref: &str,
    after: &BTreeMap<String, Oid>,
    repaired: &BTreeMap<String, Oid>,
) {
    assert!(!repaired.contains_key(record));
    let changed: Vec<_> = after
        .keys()
        .filter(|k| after.get(*k) != repaired.get(*k))
        .collect();
    assert_eq!(changed.len(), 3);
    for name in [record, index, target_ref] {
        assert!(changed.iter().any(|k| k.as_str() == name));
    }
    assert_eq!(
        repo.find_commit(repaired[target_ref])
            .unwrap()
            .parent_id(0)
            .unwrap(),
        after[target_ref]
    );
    if let Some(tip) = repaired.get(index) {
        assert_eq!(
            repo.find_commit(*tip).unwrap().parent_id(0).unwrap(),
            after[index]
        );
    }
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

fn write_partial_target(repo: &Repository, stable: &crate::object::StableId, kept: &[String]) {
    let mut obj = crate::object::read(repo, stable).unwrap().unwrap();
    obj.properties
        .insert(REFERENCED_BY_KEY.into(), kept.to_vec());
    crate::object::update(repo, stable, &obj, "partial").unwrap();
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

        a.body.clear();
        fail_locked_save(&repo, &ws, &target, &a);
        let kept = vec!["[[tsk-3]]".to_owned()];
        let missing = if first == "target" {
            write_partial_target(&repo, &t.stable, &kept);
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
        assert_partial_repaired(partial, &final_tips, &record, missing);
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

fn assert_partial_repaired(
    mut expected: BTreeMap<String, Oid>,
    final_tips: &BTreeMap<String, Oid>,
    record: &str,
    missing: &String,
) {
    expected.remove(record);
    assert_ne!(
        expected.insert(missing.clone(), final_tips[missing]),
        Some(final_tips[missing])
    );
    assert_eq!(&expected, final_tips);
}
