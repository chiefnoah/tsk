use crate::id::Id;
use crate::properties::{self, REFERENCED_BY_KEY};
use crate::ref_store::BACKLINK_REPAIR_PREFIX;
use crate::workspace::{Access, Task, Workspace};
use git2::{Oid, Repository};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

thread_local! {
    static AFTER_SCAN: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
}

pub(super) fn after_scan() {
    if let Some(f) = AFTER_SCAN.take() {
        f();
    }
}

#[test]
fn save_during_clean() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let repo = Repository::init(path).unwrap();
    let ws = Workspace::from_path(path.into(), Access::Write).unwrap();
    let target = ws.new_task("target".into(), "".into()).unwrap();
    let a = ws.new_task("A".into(), "[[tsk-1]]".into()).unwrap();
    let b = ws.new_task("B".into(), "".into()).unwrap();
    let record = format!("{BACKLINK_REPAIR_PREFIX}{}", a.stable);
    let tips = || -> BTreeMap<String, Oid> {
        repo.references()
            .unwrap()
            .map(Result::unwrap)
            .map(|r| (r.name().unwrap().to_owned(), r.target().unwrap()))
            .collect()
    };

    {
        let mut lock = repo.transaction().unwrap();
        lock.lock_ref(&target.stable.refname()).unwrap();
        let cleared = Task {
            body: String::new(),
            ..a
        };
        assert!(ws.save_task(&cleared).is_err());
    }
    drop(ws);
    let before = tips();
    assert!(before.contains_key(&record));

    let writer_path = path.to_owned();
    let save = move || -> crate::errors::Result<()> {
        let ws = Workspace::from_path(writer_path.clone(), Access::Write)?;
        let task = ws.task(Id(3).into())?;
        let linked = Task {
            body: "[[tsk-1]]".into(),
            ..task
        };
        ws.save_task(&linked)?;
        Ok(())
    };
    let retry = save.clone();
    let attempted = std::rc::Rc::new(RefCell::new(None));
    let result = attempted.clone();
    let reader_path = path.to_owned();
    AFTER_SCAN.set(Some(Box::new(move || {
        let reader = Workspace::from_path(reader_path.clone(), Access::Read).unwrap();
        assert_eq!(reader.task(Id(3).into()).unwrap().title, "B");
        assert!(matches!(
            Workspace::clean_at(reader_path),
            Err(crate::errors::Error::CleanConflict)
        ));
        *result.borrow_mut() = Some(
            std::thread::spawn(move || save().map_err(|e| e.to_string()))
                .join()
                .unwrap(),
        );
    })));
    let cleaner = Workspace::from_path(path.into(), Access::Read).unwrap();
    Workspace::clean_at(path.into()).unwrap();
    let after = tips();
    assert!(
        attempted
            .take()
            .unwrap()
            .unwrap_err()
            .contains("clean conflict")
    );
    assert_eq!(before[&b.stable.refname()], after[&b.stable.refname()]);
    let moved: BTreeSet<_> = before
        .keys()
        .chain(after.keys())
        .filter(|k| before.get(*k) != after.get(*k))
        .cloned()
        .collect();
    assert_eq!(
        moved,
        BTreeSet::from([
            record.clone(),
            target.stable.refname(),
            properties::refname(REFERENCED_BY_KEY)
        ])
    );
    assert!(!after.contains_key(&properties::refname(REFERENCED_BY_KEY)));
    assert!(!after.contains_key(&record));
    assert!(
        !cleaner
            .task(target.id.into())
            .unwrap()
            .attributes
            .contains_key(REFERENCED_BY_KEY)
    );

    retry().unwrap();
    assert_eq!(
        cleaner.task(target.id.into()).unwrap().attributes[REFERENCED_BY_KEY],
        ["[[tsk-3]]"]
    );
    assert_eq!(
        properties::read(&repo, REFERENCED_BY_KEY).unwrap()[&target.stable],
        ["[[tsk-3]]"]
    );
    let saved = tips();
    Workspace::clean_at(path.into()).unwrap();
    assert_eq!(tips(), saved);
}
