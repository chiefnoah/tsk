//! Session-local completion text. Namespace refs select bindings; task refs select contents.

use crate::errors::Result;
use crate::id::Id;
use crate::{namespace, object, ref_store};
use git2::{Oid, Repository};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};

// Keep recent namespaces warm without retaining every repository an editor opens.
const RECENT_NAMESPACES: usize = 4;

#[derive(Default)]
pub(crate) struct TextCache(VecDeque<NamespaceText>);

struct NamespaceText {
    repo: PathBuf,
    name: String,
    tip: Option<Oid>,
    rows: BTreeMap<u32, CachedTask>,
}

#[derive(Default)]
struct CachedTask {
    refname: String,
    tip: Option<Oid>,
    text: object::Task,
}

impl TextCache {
    pub(super) fn visit(
        &mut self,
        repo: &Repository,
        name: &str,
        mut visit: impl FnMut(Id, &str, &str),
    ) -> Result<()> {
        let Some(tip) = ref_store::direct_tip(repo, &namespace::refname(name)) else {
            return Ok(());
        };
        let entry = self.namespace(repo.path(), name);
        if entry.tip != Some(tip) {
            entry.rebind(repo, tip)?;
        }
        for (&id, row) in &mut entry.rows {
            row.refresh(repo)?;
            visit(Id(id), row.text.title(), row.text.body());
        }
        Ok(())
    }

    fn namespace(&mut self, repo: &Path, name: &str) -> &mut NamespaceText {
        let pos = self.0.iter().position(|s| s.repo == repo && s.name == name);
        let entry = pos
            .and_then(|i| self.0.remove(i))
            .unwrap_or_else(|| NamespaceText {
                repo: repo.to_owned(),
                name: name.to_owned(),
                tip: None,
                rows: BTreeMap::new(),
            });
        self.0.push_front(entry);
        self.0.truncate(RECENT_NAMESPACES);
        self.0.front_mut().unwrap()
    }
}

impl NamespaceText {
    fn rebind(&mut self, repo: &Repository, tip: Oid) -> Result<()> {
        let mapping = namespace::read_at_commit(repo, tip)?.mapping;
        self.rows = mapping
            .into_iter()
            .map(|(id, stable)| {
                let refname = stable.refname();
                let row = self
                    .rows
                    .remove(&id)
                    .filter(|row| row.refname == refname)
                    .unwrap_or_else(|| CachedTask {
                        refname,
                        ..Default::default()
                    });
                (id, row)
            })
            .collect();
        self.tip = Some(tip);
        Ok(())
    }
}

impl CachedTask {
    fn refresh(&mut self, repo: &Repository) -> Result<()> {
        let tip = ref_store::direct_tip(repo, &self.refname);
        if tip == self.tip {
            return Ok(());
        }
        // Load the observed commit, even if the ref moves again during this request.
        self.text = match tip {
            Some(oid) => object::Task::new(object::read_at_commit(repo, oid)?.content),
            None => object::Task::default(),
        };
        self.tip = tip;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_task_and_namespace_refs_independently() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let first = object::create(&repo, &object::Task::new("A\n\nold"), "create").unwrap();
        let second = object::create(&repo, &object::Task::new("B\n\nother"), "create").unwrap();
        let name = namespace::DEFAULT_NS;
        let id = namespace::assign_id(&repo, name, first.clone(), "bind").unwrap();
        let mut cache = TextCache::default();
        let mut rows = || {
            let mut result = Vec::new();
            cache
                .visit(&repo, name, |id, title, body| {
                    result.push((id.0, format!("{title}/{body}")));
                })
                .unwrap();
            result
        };
        assert_eq!(rows(), [(id, "A/old".into())]);
        object::update(&repo, &first, &object::Task::new("A\n\nnew"), "edit").unwrap();
        assert_eq!(rows(), [(id, "A/new".into())]);

        // A missing task still has an ID, but no searchable text.
        let mut task_ref = repo.find_reference(&first.refname()).unwrap();
        let saved = task_ref.target().unwrap();
        task_ref.delete().unwrap();
        assert_eq!(rows(), [(id, "/".into())]);
        repo.reference(&first.refname(), saved, false, "restore")
            .unwrap();
        assert_eq!(rows(), [(id, "A/new".into())]);

        let mut ns = namespace::read(&repo, name).unwrap();
        ns.mapping.insert(id, second);
        namespace::write(&repo, name, &ns, "rebind").unwrap();
        assert_eq!(rows(), [(id, "B/other".into())]);
        namespace::unassign_id(&repo, name, id, "unbind").unwrap();
        assert!(rows().is_empty());
    }
}
