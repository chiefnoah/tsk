use super::{CleanCheckpoint, HEADER, Pending, tip};
use crate::object::StableId;
use crate::ref_store::BACKLINK_REPAIR_PREFIX;
use crate::references::Refresh;
use git2::{Oid, Repository};

fn record(repo: &Repository, source: &[u8], target: &[u8]) -> (String, Oid) {
    let name = format!("{BACKLINK_REPAIR_PREFIX}{}", repo.blob(source).unwrap());
    let data = format!("{HEADER}\n{}\t[[tsk-1]]\n", repo.blob(target).unwrap());
    let oid = repo.blob(data.as_bytes()).unwrap();
    repo.reference(&name, oid, true, "pending").unwrap();
    (name, oid)
}

#[test]
fn same_record_cannot_cross_clean() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let (name, oid) = record(&repo, b"source", b"target");
    let stable = StableId(repo.blob(b"source").unwrap().to_string());
    let change = Refresh {
        source_ref: "[[tsk-1]]".into(),
        old_refs: Default::default(),
        new_refs: Default::default(),
    };
    let save = || Pending::prepare(&repo, &stable, &change);
    let in_flight = save().unwrap().unwrap();
    assert!(CleanCheckpoint::capture(&repo).is_err());
    drop(in_flight);
    let cleaning = CleanCheckpoint::capture(&repo).unwrap();
    assert!(save().is_err());
    assert_eq!(tip(&repo, &name).unwrap(), Some(oid));
    cleaning.retire(&repo).unwrap();
    assert!(save().unwrap().is_none());
}

#[test]
fn retire_only_observed_tips() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let (first, original) = record(&repo, b"source A", b"target A");
    let (second, _) = record(&repo, b"source B", b"target B");
    let snapshot = CleanCheckpoint::capture(&repo).unwrap();
    let (_, changed) = record(&repo, b"source B", b"new target");
    assert!(snapshot.retire(&repo).is_err());
    assert_eq!(tip(&repo, &first).unwrap(), Some(original));
    assert_eq!(tip(&repo, &second).unwrap(), Some(changed));

    let snapshot = CleanCheckpoint::capture(&repo).unwrap();
    let (later, oid) = record(&repo, b"later source", b"target C");
    snapshot.retire(&repo).unwrap();
    assert_eq!(tip(&repo, &first).unwrap(), None);
    assert_eq!(tip(&repo, &second).unwrap(), None);
    assert_eq!(tip(&repo, &later).unwrap(), Some(oid));
}

#[test]
fn locked_record_keeps_batch() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let mut records = [
        record(&repo, b"first", b"A"),
        record(&repo, b"second", b"B"),
    ];
    records.sort();
    let checkpoint = CleanCheckpoint::capture(&repo).unwrap();
    let lock = repo.path().join(format!("{}.lock", records[1].0));
    std::fs::write(&lock, b"fixture").unwrap();
    assert!(checkpoint.retire(&repo).is_err());
    for (name, oid) in &records {
        assert_eq!(tip(&repo, name).unwrap(), Some(*oid));
    }
    std::fs::remove_file(lock).unwrap();
    CleanCheckpoint::capture(&repo)
        .unwrap()
        .retire(&repo)
        .unwrap();
    for (name, _) in records {
        assert_eq!(tip(&repo, &name).unwrap(), None);
    }
}
