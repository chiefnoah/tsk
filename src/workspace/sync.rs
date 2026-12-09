//! Git remote selection, ref transport, and pull reconciliation.

use super::{DEFAULT_REMOTE, REMOTE_FILE, Workspace};
use crate::errors::{Error, Result};
use crate::{merge, queue};
use git2::{Remote, Repository};
use std::collections::BTreeSet;

impl Workspace {
    /// Resolve the default remote for a command that requires one.
    pub fn default_remote(&self) -> Result<String> {
        self.default_remote_optional()?.ok_or_else(|| {
            Error::Parse(
                "no git remote configured; add one with `git remote add`, run \
                 `tsk remote set-default <name>`, or pass `-R \"\"` to skip auto-sync"
                    .into(),
            )
        })
    }

    /// Best-effort default remote for automatic sync paths. Returns `None`
    /// when the repo has no usable default instead of forcing the historical
    /// `origin` fallback and letting git print a low-level fatal error.
    pub fn default_remote_optional(&self) -> Result<Option<String>> {
        let configured = std::fs::read_to_string(self.path.join(REMOTE_FILE))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Some(name) = configured {
            validate_remote_name(&name)?;
            return Ok(self
                .git_remotes()?
                .into_iter()
                .any(|r| r == name)
                .then_some(name));
        }

        let remotes = self.git_remotes()?;
        if remotes.iter().any(|r| r == DEFAULT_REMOTE) {
            Ok(Some(DEFAULT_REMOTE.to_string()))
        } else {
            Ok(None)
        }
    }

    /// Persist `name` as the default remote. Errors if `name` isn't a
    /// configured git remote — tsk only ever uses remotes the host repo
    /// already knows about.
    pub fn set_default_remote(&self, name: &str) -> Result<()> {
        let known = self.git_remotes()?;
        if !known.iter().any(|r| r == name) {
            return Err(Error::Parse(format!(
                "no such git remote '{name}'; configured: {}",
                if known.is_empty() {
                    "<none>".into()
                } else {
                    known.join(", ")
                }
            )));
        }
        validate_remote_name(name)?;
        std::fs::write(self.path.join(REMOTE_FILE), name.as_bytes())?;
        Ok(())
    }

    pub fn git_remotes(&self) -> Result<Vec<String>> {
        let out = self.git().arg("remote").output()?;
        if !out.status.success() {
            return Err(Error::Parse("git remote failed".into()));
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect())
    }

    fn git(&self) -> std::process::Command {
        let mut c = std::process::Command::new("git");
        c.arg("--git-dir").arg(&self.git_dir);
        c
    }

    pub fn configure_git_remote_refspecs(&self, remote: &str) -> Result<()> {
        for (key, value) in [
            (format!("remote.{remote}.push"), "refs/tsk/*:refs/tsk/*"),
            (format!("remote.{remote}.fetch"), "+refs/tsk/*:refs/tsk/*"),
        ] {
            let existing = self.git().args(["config", "--get-all", &key]).output()?;
            if String::from_utf8_lossy(&existing.stdout)
                .lines()
                .any(|l| l.trim() == value)
            {
                continue;
            }
            if !self
                .git()
                .args(["config", "--add", &key, value])
                .status()?
                .success()
            {
                return Err(Error::Parse("git config failed".into()));
            }
        }
        Ok(())
    }

    pub fn git_push(&self, remote: &str) -> Result<()> {
        if !self
            .git()
            .args(["push", remote, "refs/tsk/*:refs/tsk/*"])
            .status()?
            .success()
        {
            return Err(Error::Parse("git push failed".into()));
        }
        Ok(())
    }

    /// Push only the named refs to `remote`. Each ref is sent as its own
    /// `<ref>:<ref>` refspec (no force) so the operation refuses
    /// non-fast-forward updates the same way `git_push` does.
    pub fn git_push_refs(&self, remote: &str, refs: &[String]) -> Result<()> {
        if refs.is_empty() {
            return Ok(());
        }
        let mut cmd = self.git();
        cmd.args(["push", remote]);
        for r in refs {
            cmd.arg(format!("{r}:{r}"));
        }
        if !cmd.status()?.success() {
            return Err(Error::Parse("git push failed".into()));
        }
        Ok(())
    }

    pub fn git_delete_queue(&self, remote: &str, name: &str) -> Result<()> {
        let refname = queue::refname(name);
        if !self
            .git()
            .args(["push", remote, &format!(":{refname}")])
            .status()?
            .success()
        {
            return Err(Error::Parse("git push failed".into()));
        }
        Ok(())
    }

    /// Fetch only the named refs from `remote`, force-updating each. Used
    /// by paths (e.g. `tsk inbox`) that need a single ref refreshed without
    /// the wire cost of a full `git_pull`.
    pub fn git_fetch_refs(&self, remote: &str, refs: &[String]) -> Result<()> {
        if refs.is_empty() {
            return Ok(());
        }
        let mut cmd = self.git();
        cmd.args(["fetch", "--refmap=", remote]);
        for r in refs {
            cmd.arg(format!("+{r}:{r}"));
        }
        if !cmd.status()?.success() {
            return Err(Error::Parse("git fetch failed".into()));
        }
        Ok(())
    }

    /// Fetch into shadow refs before reconciling tasks, namespaces, and queues.
    pub fn git_pull_with_strategy(
        &self,
        remote: &str,
        strategy: merge::Strategy,
    ) -> Result<merge::PullOutcome> {
        let repo = self.repo()?;
        let deleted_queues = self.fetch_shadow_refs(&repo, remote)?;
        self.reconcile_fetched(&repo, remote, strategy, &deleted_queues)
    }

    fn fetch_shadow_refs(&self, repo: &Repository, remote: &str) -> Result<BTreeSet<String>> {
        let old_shadow_queues = queue_shadow_names(repo, remote)?;
        // `--refmap=` disables the remote's configured fetch refspec so our
        // explicit refspec is the *only* one applied; otherwise git also
        // performs the configured `+refs/tsk/*:refs/tsk/*` mapping and
        // clobbers local task refs before we get a chance to reconcile.
        let refspec = format!("+refs/tsk/*:{}{remote}/*", merge::FETCH_PREFIX);
        if !self
            .git()
            .args(["fetch", "--prune", "--refmap=", remote])
            .arg(&refspec)
            .status()?
            .success()
        {
            return Err(Error::Parse("git fetch failed".into()));
        }
        let new_shadow_queues = queue_shadow_names(repo, remote)?;
        Ok(old_shadow_queues
            .difference(&new_shadow_queues)
            .cloned()
            .collect())
    }

    fn reconcile_fetched(
        &self,
        repo: &Repository,
        remote: &str,
        strategy: merge::Strategy,
        deleted_queues: &BTreeSet<String>,
    ) -> Result<merge::PullOutcome> {
        let tasks =
            merge::reconcile_task_refs_in_namespace(repo, remote, &self.namespace()?, strategy)?;
        let namespaces = merge::reconcile_namespace_refs(repo, remote)?;
        let queues = merge::reconcile_queue_refs_with_deletions(repo, remote, deleted_queues)?;
        merge::fast_forward_non_task_refs(repo, remote)?;
        self.reset_deleted_active_queue(repo)?;
        Ok(merge::PullOutcome {
            tasks,
            namespaces,
            queues,
        })
    }

    fn reset_deleted_active_queue(&self, repo: &Repository) -> Result<()> {
        let active = self.queue()?;
        if active != queue::DEFAULT_QUEUE && repo.find_reference(&queue::refname(&active)).is_err()
        {
            self.switch_queue(queue::DEFAULT_QUEUE)?;
        }
        Ok(())
    }
}

fn queue_shadow_names(repo: &Repository, remote: &str) -> Result<BTreeSet<String>> {
    let prefix = format!("{}queues/", merge::fetched_prefix(remote));
    let mut names = BTreeSet::new();
    for r in repo.references_glob(&format!("{prefix}*"))? {
        let r = r?;
        if let Ok(name) = r.name()
            && let Some(rest) = name.strip_prefix(prefix.as_str())
        {
            names.insert(rest.to_string());
        }
    }
    Ok(names)
}

fn validate_remote_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::Parse("Remote name cannot be empty".into()));
    }
    if !Remote::is_valid_name(name) {
        return Err(Error::Parse(format!(
            "Remote '{name}' is not a valid git remote name"
        )));
    }
    Ok(())
}
