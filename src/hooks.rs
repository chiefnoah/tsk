//! Workspace hooks stored in `refs/tsk/hooks`.
//!
//! Tree layout:
//!   index/<op>  → executable script run before index-modifying operations
//!   prop/<key>  → executable script run before property mutations on `<key>`
//!
//! Hooks sync with `refs/tsk/*`, so execution requires local approval in
//! `<git-dir>/tsk/trusted-hooks`. Local create and edit commands auto-trust
//! the new blob OID. Pulled or changed hooks fail closed until trusted.

use crate::errors::{Error, Result};
use crate::object::{self, StableId};
use git2::{Oid, Repository};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

pub const HOOKS_REF: &str = "refs/tsk/hooks";
pub const TRUST_FILE: &str = "trusted-hooks";
pub const HOOK_HELP: &str = "\
Hook names:
  Index hooks (run before queue-index operations):
    index/push
    index/append
    index/drop
    index/abandon
    index/reopen
    index/prioritize
    index/deprioritize
    index/swap
    index/rot
    index/tor

  Property hooks (run before `tsk prop add|set|unset` on <key>):
    prop/<key>   (any valid property name, e.g. prop/review)";

const INDEX_DIR: &str = "index";
const PROP_DIR: &str = "prop";
const EXEC_MODE: i32 = 0o100755;
const TREE_MODE: i32 = 0o040000;
const SHORT_OID_LEN: usize = 12;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HookPolicy {
    #[default]
    Run,
    Skip,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrustState {
    Trusted,
    Untrusted,
}

impl fmt::Display for TrustState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Trusted => f.write_str("trusted"),
            Self::Untrusted => f.write_str("untrusted"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum IndexOp {
    Push,
    Append,
    Drop,
    Abandon,
    Reopen,
    Prioritize,
    Deprioritize,
    Swap,
    Rot,
    Tor,
}

impl IndexOp {
    pub const ALL: &'static [Self] = &[
        Self::Push,
        Self::Append,
        Self::Drop,
        Self::Abandon,
        Self::Reopen,
        Self::Prioritize,
        Self::Deprioritize,
        Self::Swap,
        Self::Rot,
        Self::Tor,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Push => "push",
            Self::Append => "append",
            Self::Drop => "drop",
            Self::Abandon => "abandon",
            Self::Reopen => "reopen",
            Self::Prioritize => "prioritize",
            Self::Deprioritize => "deprioritize",
            Self::Swap => "swap",
            Self::Rot => "rot",
            Self::Tor => "tor",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|op| op.as_str() == s)
            .ok_or_else(|| {
                let valid = Self::ALL
                    .iter()
                    .map(|op| op.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                Error::Parse(format!("Unknown index hook '{s}'. Valid: {valid}"))
            })
    }
}

impl fmt::Display for IndexOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PropOp {
    Add,
    Set,
    Unset,
}

impl PropOp {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Set => "set",
            Self::Unset => "unset",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum HookId {
    Index(IndexOp),
    Prop(String),
}

impl HookId {
    /// Parse a hook identifier of the form `index/<op>` or `prop/<key>`.
    pub fn parse(raw: &str) -> Result<Self> {
        let Some((kind, name)) = raw.split_once('/') else {
            return Err(Error::Parse(format!(
                "Invalid hook '{raw}'. Expected 'index/<op>' or 'prop/<key>'"
            )));
        };
        match kind {
            INDEX_DIR => Ok(Self::Index(IndexOp::parse(name)?)),
            PROP_DIR => {
                validate_prop_name(name)?;
                Ok(Self::Prop(name.to_string()))
            }
            _ => Err(Error::Parse(format!(
                "Unknown hook category '{kind}'. Expected 'index' or 'prop'"
            ))),
        }
    }

    pub fn path(&self) -> String {
        match self {
            Self::Index(op) => format!("{INDEX_DIR}/{}", op.as_str()),
            Self::Prop(key) => format!("{PROP_DIR}/{key}"),
        }
    }

    pub fn dir_and_name(&self) -> (&'static str, &str) {
        match self {
            Self::Index(op) => (INDEX_DIR, op.as_str()),
            Self::Prop(key) => (PROP_DIR, key.as_str()),
        }
    }
}

impl fmt::Display for HookId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.path())
    }
}

fn validate_prop_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::Parse("Property hook name cannot be empty".into()));
    }
    let bad = name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name == "."
        || name == ".."
        || name.chars().any(char::is_whitespace);
    if bad {
        return Err(Error::Parse(format!("Invalid property hook name '{name}'")));
    }
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HookEntry {
    pub id: HookId,
    pub oid: Oid,
    pub trust: TrustState,
}

#[derive(Clone, Debug)]
pub struct IndexContext {
    pub op: IndexOp,
    pub queue: String,
    pub namespace: String,
    pub task_id: Option<String>,
    pub stable_id: Option<StableId>,
    pub title: Option<String>,
    pub stdin: String,
}

#[derive(Clone, Debug)]
pub struct PropContext {
    pub op: PropOp,
    pub key: String,
    pub queue: String,
    pub namespace: String,
    pub task_id: String,
    pub stable_id: StableId,
    pub old_values: Vec<String>,
    pub new_values: Vec<String>,
}

/// Pure invocation spec built from a hook context so tests can verify the
/// contract without spawning a process.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HookSpec {
    pub hook_id: HookId,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub stdin: Vec<u8>,
}

pub fn build_index_spec(git_dir: &Path, ctx: &IndexContext) -> HookSpec {
    let hook_id = HookId::Index(ctx.op);
    let task_id = ctx.task_id.clone().unwrap_or_default();
    let stable_id = ctx
        .stable_id
        .as_ref()
        .map(|s| s.0.clone())
        .unwrap_or_default();

    let args = vec![
        ctx.op.as_str().to_string(),
        ctx.queue.clone(),
        task_id.clone(),
        stable_id.clone(),
    ];

    let mut env = base_env(&hook_id, git_dir, &ctx.namespace, &ctx.queue);
    env.insert("TSK_OP".into(), ctx.op.as_str().to_string());
    if !task_id.is_empty() {
        env.insert("TSK_TASK_ID".into(), task_id);
    }
    if !stable_id.is_empty() {
        env.insert("TSK_STABLE_ID".into(), stable_id);
    }
    if let Some(title) = &ctx.title {
        env.insert("TSK_TITLE".into(), title.clone());
    }

    HookSpec {
        hook_id,
        args,
        env,
        stdin: ctx.stdin.as_bytes().to_vec(),
    }
}

pub fn build_prop_spec(git_dir: &Path, ctx: &PropContext) -> HookSpec {
    let hook_id = HookId::Prop(ctx.key.clone());
    let args = vec![
        ctx.key.clone(),
        ctx.op.as_str().to_string(),
        ctx.task_id.clone(),
        ctx.stable_id.0.clone(),
    ];

    let mut env = base_env(&hook_id, git_dir, &ctx.namespace, &ctx.queue);
    env.insert("TSK_TASK_ID".into(), ctx.task_id.clone());
    env.insert("TSK_STABLE_ID".into(), ctx.stable_id.0.clone());
    env.insert("TSK_PROP_KEY".into(), ctx.key.clone());
    env.insert("TSK_PROP_ACTION".into(), ctx.op.as_str().to_string());
    env.insert(
        "TSK_PROP_OLD_COUNT".into(),
        ctx.old_values.len().to_string(),
    );
    env.insert(
        "TSK_PROP_NEW_COUNT".into(),
        ctx.new_values.len().to_string(),
    );
    env.insert(
        "TSK_PROP_OLD".into(),
        ctx.old_values.first().cloned().unwrap_or_default(),
    );
    env.insert(
        "TSK_PROP_NEW".into(),
        ctx.new_values.first().cloned().unwrap_or_default(),
    );

    let mut stdin = String::new();
    for v in &ctx.old_values {
        stdin.push_str("old: ");
        stdin.push_str(v);
        stdin.push('\n');
    }
    for v in &ctx.new_values {
        stdin.push_str("new: ");
        stdin.push_str(v);
        stdin.push('\n');
    }

    HookSpec {
        hook_id,
        args,
        env,
        stdin: stdin.into_bytes(),
    }
}

fn base_env(
    hook_id: &HookId,
    git_dir: &Path,
    namespace: &str,
    queue: &str,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    env.insert("TSK_HOOK".into(), hook_id.path());
    env.insert("TSK_ROOT".into(), git_dir.to_string_lossy().into_owned());
    env.insert("TSK_NAMESPACE".into(), namespace.to_string());
    env.insert("TSK_QUEUE".into(), queue.to_string());
    env
}

pub fn parse_trust(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((oid, path)) = trimmed.split_once(' ') {
            let path = path.trim();
            if !oid.is_empty() && !path.is_empty() {
                map.insert(path.to_string(), oid.to_string());
            }
        }
    }
    map
}

pub fn encode_trust(map: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    for (path, oid) in map {
        out.push_str(oid);
        out.push(' ');
        out.push_str(path);
        out.push('\n');
    }
    out
}

pub fn read_trust(state_dir: &Path) -> Result<BTreeMap<String, String>> {
    let path = state_dir.join(TRUST_FILE);
    if !path.exists() {
        return Ok(BTreeMap::new());
    }
    let text = fs::read_to_string(path)?;
    Ok(parse_trust(&text))
}

pub fn write_trust(state_dir: &Path, map: &BTreeMap<String, String>) -> Result<()> {
    let path = state_dir.join(TRUST_FILE);
    fs::write(path, encode_trust(map).as_bytes())?;
    Ok(())
}

pub fn trust_state(map: &BTreeMap<String, String>, id: &HookId, oid: Oid) -> TrustState {
    if map
        .get(&id.path())
        .is_some_and(|saved| saved == &oid.to_string())
    {
        TrustState::Trusted
    } else {
        TrustState::Untrusted
    }
}

pub fn trust_hook(state_dir: &Path, id: &HookId, oid: Oid) -> Result<()> {
    let mut map = read_trust(state_dir)?;
    map.insert(id.path(), oid.to_string());
    write_trust(state_dir, &map)
}

pub fn untrust_hook(state_dir: &Path, id: &HookId) -> Result<bool> {
    let mut map = read_trust(state_dir)?;
    let removed = map.remove(&id.path()).is_some();
    if removed {
        write_trust(state_dir, &map)?;
    }
    Ok(removed)
}

/// Read all hooks currently stored in `refs/tsk/hooks`.
pub fn read_all(repo: &Repository) -> Result<BTreeMap<HookId, (Oid, Vec<u8>)>> {
    let mut out = BTreeMap::new();
    let Some(target) = repo.find_reference(HOOKS_REF).ok().and_then(|r| r.target()) else {
        return Ok(out);
    };
    let tree = repo.find_commit(target)?.tree()?;
    read_dir(repo, &tree, INDEX_DIR, &mut out)?;
    read_dir(repo, &tree, PROP_DIR, &mut out)?;
    Ok(out)
}

fn read_dir(
    repo: &Repository,
    root: &git2::Tree<'_>,
    dir: &str,
    out: &mut BTreeMap<HookId, (Oid, Vec<u8>)>,
) -> Result<()> {
    let Some(entry) = root.get_name(dir) else {
        return Ok(());
    };
    let subtree = entry.to_object(repo)?.peel_to_tree()?;
    for item in subtree.iter() {
        let Ok(name) = item.name() else { continue };
        let Ok(id) = HookId::parse(&format!("{dir}/{name}")) else {
            continue;
        };
        let blob = item.to_object(repo)?.peel_to_blob()?;
        out.insert(id, (blob.id(), blob.content().to_vec()));
    }
    Ok(())
}

pub fn list(repo: &Repository, state_dir: &Path) -> Result<Vec<HookEntry>> {
    let trust = read_trust(state_dir)?;
    let entries = read_all(repo)?;
    Ok(entries
        .into_iter()
        .map(|(id, (oid, _))| {
            let state = trust_state(&trust, &id, oid);
            HookEntry {
                id,
                oid,
                trust: state,
            }
        })
        .collect())
}

pub fn read(repo: &Repository, id: &HookId) -> Result<Option<(Oid, Vec<u8>)>> {
    let Some(target) = repo.find_reference(HOOKS_REF).ok().and_then(|r| r.target()) else {
        return Ok(None);
    };
    let tree = repo.find_commit(target)?.tree()?;
    let (dir, name) = id.dir_and_name();
    let Some(dir_entry) = tree.get_name(dir) else {
        return Ok(None);
    };
    let subtree = dir_entry.to_object(repo)?.peel_to_tree()?;
    let Some(item) = subtree.get_name(name) else {
        return Ok(None);
    };
    let blob = item.to_object(repo)?.peel_to_blob()?;
    Ok(Some((blob.id(), blob.content().to_vec())))
}

pub fn write(repo: &Repository, id: &HookId, script: &[u8], message: &str) -> Result<Oid> {
    let mut entries = read_all(repo)?;
    let blob_oid = repo.blob(script)?;
    entries.insert(id.clone(), (blob_oid, script.to_vec()));
    commit_tree(repo, &entries, message)?;
    Ok(blob_oid)
}

pub fn delete(repo: &Repository, id: &HookId, message: &str) -> Result<bool> {
    let mut entries = read_all(repo)?;
    if entries.remove(id).is_none() {
        return Ok(false);
    }
    commit_tree(repo, &entries, message)?;
    Ok(true)
}

fn commit_tree(
    repo: &Repository,
    entries: &BTreeMap<HookId, (Oid, Vec<u8>)>,
    message: &str,
) -> Result<()> {
    let mut index_items: Vec<(&str, Oid)> = Vec::new();
    let mut prop_items: Vec<(&str, Oid)> = Vec::new();

    for (id, (oid, _)) in entries {
        match id {
            HookId::Index(op) => index_items.push((op.as_str(), *oid)),
            HookId::Prop(key) => prop_items.push((key.as_str(), *oid)),
        }
    }

    let mut root_tb = repo.treebuilder(None)?;
    insert_subdir(repo, &mut root_tb, INDEX_DIR, &index_items)?;
    insert_subdir(repo, &mut root_tb, PROP_DIR, &prop_items)?;
    let tree_oid = root_tb.write()?;

    let parent = repo
        .find_reference(HOOKS_REF)
        .ok()
        .and_then(|r| r.target())
        .and_then(|oid| repo.find_commit(oid).ok());
    if let Some(p) = &parent
        && p.tree_id() == tree_oid
    {
        return Ok(());
    }

    let sig = object::signature(repo);
    let parents: Vec<&git2::Commit> = parent.iter().collect();
    let commit = repo.commit(
        None,
        &sig,
        &sig,
        message,
        &repo.find_tree(tree_oid)?,
        &parents,
    )?;
    repo.reference(HOOKS_REF, commit, true, message)?;
    Ok(())
}

fn insert_subdir(
    repo: &Repository,
    root: &mut git2::TreeBuilder<'_>,
    dir: &str,
    items: &[(&str, Oid)],
) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let mut tb = repo.treebuilder(None)?;
    for (name, oid) in items {
        tb.insert(*name, *oid, EXEC_MODE)?;
    }
    let sub_oid = tb.write()?;
    root.insert(dir, sub_oid, TREE_MODE)?;
    Ok(())
}

/// Execute a hook if it exists and policy allows it.
///
/// Unapproved hooks fail closed so pulled scripts never run without local
/// consent. Non-zero exit codes print the hook's stderr and abort the caller.
pub fn run(repo: &Repository, state_dir: &Path, policy: HookPolicy, spec: &HookSpec) -> Result<()> {
    if policy == HookPolicy::Skip {
        return Ok(());
    }
    let Some((oid, script)) = read(repo, &spec.hook_id)? else {
        return Ok(());
    };

    let trust = read_trust(state_dir)?;
    if trust_state(&trust, &spec.hook_id, oid) == TrustState::Untrusted {
        let oid_str = oid.to_string();
        let short = &oid_str[..oid_str.len().min(SHORT_OID_LEN)];
        let path = spec.hook_id.path();
        return Err(Error::Parse(format!(
            "Hook '{path}' (blob {short}) is not trusted. \
             Inspect with `tsk hook show {path}`, approve with `tsk hook trust {path}`, \
             or bypass with `--no-hooks`."
        )));
    }

    let temp_dir = TempHookDir::create()?;
    let script_path = temp_dir.write_script(&spec.hook_id, &script)?;

    let mut cmd = Command::new(&script_path);
    cmd.args(&spec.args)
        .envs(&spec.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|err| {
        Error::Parse(format!(
            "Hook '{}' failed to start (ensure it has a #! shebang): {err}",
            spec.hook_id
        ))
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&spec.stdin);
    }

    let output = child.wait_with_output()?;
    if !output.stdout.is_empty() {
        let _ = io::stdout().write_all(&output.stdout);
    }
    if !output.stderr.is_empty() {
        let _ = io::stderr().write_all(&output.stderr);
    }

    if !output.status.success() {
        let code = output
            .status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".to_string());
        return Err(Error::Parse(format!(
            "Hook '{}' rejected operation (exit {code})",
            spec.hook_id
        )));
    }
    Ok(())
}

/// Private temporary directory for executing a materialized hook script.
/// Cleaned up automatically on drop.
struct TempHookDir {
    path: PathBuf,
}

impl TempHookDir {
    fn create() -> Result<Self> {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("tsk-hook-{}-{nanos}-{seq}", std::process::id()));

        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir)?;
        Ok(Self { path: dir })
    }

    fn write_script(&self, id: &HookId, script: &[u8]) -> Result<PathBuf> {
        let (_, name) = id.dir_and_name();
        let file_path = self.path.join(name);

        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o700);
        }
        let mut file = opts.open(&file_path)?;
        file.write_all(script)?;
        file.sync_all()?;
        // File drops here before exec to avoid ETXTBSY on Linux.
        Ok(file_path)
    }
}

impl Drop for TempHookDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub fn default_template(id: &HookId) -> String {
    match id {
        HookId::Index(op) => format!(
            "#!/bin/sh\n\
             # tsk index hook: index/{op}\n\
             # Args: $1=op $2=queue $3=task_id $4=stable_id\n\
             # Env:  TSK_HOOK TSK_ROOT TSK_NAMESPACE TSK_QUEUE TSK_OP TSK_TASK_ID TSK_STABLE_ID TSK_TITLE\n\
             # Exit 0 to allow; exit non-zero to cancel.\n\n"
        ),
        HookId::Prop(key) => format!(
            "#!/bin/sh\n\
             # tsk property hook: prop/{key}\n\
             # Args: $1=key $2=action $3=task_id $4=stable_id\n\
             # Env:  TSK_PROP_KEY TSK_PROP_ACTION TSK_PROP_OLD TSK_PROP_NEW TSK_PROP_OLD_COUNT TSK_PROP_NEW_COUNT\n\
             # Stdin: 'old: <val>' lines followed by 'new: <val>' lines.\n\
             # Exit 0 to allow; exit non-zero to cancel.\n\n"
        ),
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn init_repo(path: &Path) -> Repository {
        let repo = Repository::init(path).unwrap();
        let mut cfg = repo.config().unwrap();
        cfg.set_str("user.name", "Test").unwrap();
        cfg.set_str("user.email", "test@example.com").unwrap();
        repo
    }

    #[test]
    fn parse_valid_and_invalid_hook_ids() {
        assert_eq!(
            HookId::parse("index/drop").unwrap(),
            HookId::Index(IndexOp::Drop)
        );
        assert_eq!(
            HookId::parse("prop/review").unwrap(),
            HookId::Prop("review".into())
        );
        assert!(HookId::parse("index/unknown").is_err());
        assert!(HookId::parse("other/drop").is_err());
        assert!(HookId::parse("drop").is_err());
        assert!(HookId::parse("prop/").is_err());
        assert!(HookId::parse("prop/a/b").is_err());
        assert!(HookId::parse("prop/..").is_err());
    }

    #[test]
    fn trust_round_trip() {
        let mut map = BTreeMap::new();
        map.insert("index/drop".into(), "abc123".into());
        map.insert("prop/review".into(), "def456".into());
        let encoded = encode_trust(&map);
        assert_eq!(parse_trust(&encoded), map);
    }

    #[test]
    fn write_read_list_delete_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let state_dir = dir.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();

        let id = HookId::parse("prop/review").unwrap();
        let script = b"#!/bin/sh\nexit 0\n";
        let oid = write(&repo, &id, script, "create prop/review").unwrap();

        let (read_oid, bytes) = read(&repo, &id).unwrap().unwrap();
        assert_eq!(read_oid, oid);
        assert_eq!(bytes, script);

        let listed = list(&repo, &state_dir).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].trust, TrustState::Untrusted);

        trust_hook(&state_dir, &id, oid).unwrap();
        let listed = list(&repo, &state_dir).unwrap();
        assert_eq!(listed[0].trust, TrustState::Trusted);

        assert!(delete(&repo, &id, "delete prop/review").unwrap());
        assert!(read(&repo, &id).unwrap().is_none());
        assert!(!delete(&repo, &id, "delete again").unwrap());
    }

    #[test]
    fn build_prop_spec_sets_args_env_and_stdin() {
        let ctx = PropContext {
            op: PropOp::Set,
            key: "review".into(),
            queue: "tsk".into(),
            namespace: "tsk".into(),
            task_id: "tsk-4".into(),
            stable_id: StableId("deadbeef".into()),
            old_values: vec!["requested".into()],
            new_values: vec!["submitted".into()],
        };
        let spec = build_prop_spec(Path::new("/repo/.git"), &ctx);
        assert_eq!(spec.args, vec!["review", "set", "tsk-4", "deadbeef"]);
        assert_eq!(spec.env.get("TSK_PROP_OLD").unwrap(), "requested");
        assert_eq!(spec.env.get("TSK_PROP_NEW").unwrap(), "submitted");
        assert_eq!(spec.env.get("TSK_PROP_OLD_COUNT").unwrap(), "1");
        assert_eq!(spec.env.get("TSK_PROP_NEW_COUNT").unwrap(), "1");
        assert_eq!(
            String::from_utf8(spec.stdin).unwrap(),
            "old: requested\nnew: submitted\n"
        );
    }

    #[test]
    fn untrusted_hook_fails_closed_unless_bypassed() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let state_dir = dir.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();

        let id = HookId::Index(IndexOp::Swap);
        let oid = write(&repo, &id, b"#!/bin/sh\nexit 0\n", "add swap").unwrap();

        let ctx = IndexContext {
            op: IndexOp::Swap,
            queue: "tsk".into(),
            namespace: "tsk".into(),
            task_id: None,
            stable_id: None,
            title: None,
            stdin: String::new(),
        };
        let spec = build_index_spec(dir.path(), &ctx);

        let err = run(&repo, &state_dir, HookPolicy::Run, &spec).unwrap_err();
        assert!(err.to_string().contains("not trusted"));

        // Bypass skips untrusted hook.
        run(&repo, &state_dir, HookPolicy::Skip, &spec).unwrap();

        // Trusting allows it to run and succeed.
        trust_hook(&state_dir, &id, oid).unwrap();
        run(&repo, &state_dir, HookPolicy::Run, &spec).unwrap();
    }
}
