//! Mbox-format patch series for offline task transfer.
//!
//! Each task commit is one mbox entry (`From <sha> Mon Sep 17 00:00:00 2001`
//! separator + RFC-822 headers + body). The body holds the commit message,
//! a `---tsk-tree---` marker, then a length-prefixed dump of every file in
//! the task tree, terminated by `---end---`. Length-prefix avoids any need
//! to escape mbox `From ` lines inside file contents.
//!
//! Stable id is content-addressed (= SHA-1 of the root `content` blob), so
//! `import_task` recomputes it and rejects mismatches — tampering is
//! detectable.

use crate::errors::{Error, Result};
use crate::object::{CONTENT_FILE, StableId, TITLE_FILE};
use git2::{Oid, Repository, Signature, Time};
use std::collections::BTreeMap;
use std::fmt::Write as _;

const MBOX_DATE: &str = "Mon Sep 17 00:00:00 2001";
const TREE_DELIM: &str = "---tsk-tree---";
const END_DELIM: &str = "---end---";

/// Standard mbox `From `-mangling: any line matching `^>*From ` gets one
/// extra `>` on export so a strict mbox reader can't mistake it for an
/// entry separator. Inverse on import.
fn mangle_from(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for line in s.split_inclusive('\n') {
        let arrows = line.bytes().take_while(|b| *b == b'>').count();
        if line.len() >= arrows + 5 && &line.as_bytes()[arrows..arrows + 5] == b"From " {
            out.push('>');
        }
        out.push_str(line);
    }
    out
}

fn unmangle_from(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for line in s.split_inclusive('\n') {
        let arrows = line.bytes().take_while(|b| *b == b'>').count();
        if arrows >= 1
            && line.len() >= arrows + 5
            && &line.as_bytes()[arrows..arrows + 5] == b"From "
        {
            out.push_str(&line[1..]);
        } else {
            out.push_str(line);
        }
    }
    out
}

pub struct ExportOpts {
    /// If set, embed `X-Tsk-Namespace: <ns>-<human>` on the root entry so
    /// the recipient can opt in to binding the task into their namespace.
    pub bind: Option<(String, u32)>,
}

fn collect_chain(repo: &Repository, tip: Oid) -> Result<Vec<Oid>> {
    let root = repo.find_commit(tip)?;
    let mut chain: Vec<Oid> = std::iter::successors(Some(root), |c| c.parent(0).ok())
        .map(|c| c.id())
        .collect();
    chain.reverse();
    Ok(chain)
}

pub fn export_task(repo: &Repository, stable: &StableId, opts: &ExportOpts) -> Result<String> {
    let r = repo.find_reference(&stable.refname())?;
    let tip = r
        .target()
        .ok_or_else(|| Error::Parse("task ref empty".into()))?;
    // Collect root → tip.
    let chain = collect_chain(repo, tip)?;
    let mut out = String::new();
    for (idx, oid) in chain.iter().enumerate() {
        let commit = repo.find_commit(*oid)?;
        let parent = commit.parent(0).ok().map(|p| p.id());
        let bind = (idx == 0).then_some(opts.bind.as_ref()).flatten();
        write_entry(&mut out, repo, &commit, parent, stable, bind)?;
    }
    Ok(out)
}

fn fmt_git_time(t: Time) -> String {
    let off = t.offset_minutes();
    let sign = if off >= 0 { '+' } else { '-' };
    let off = off.abs();
    format!("{} {}{:02}{:02}", t.seconds(), sign, off / 60, off % 60)
}

fn parse_git_time(s: &str) -> Result<Time> {
    let (secs, offset) = s
        .split_once(' ')
        .ok_or_else(|| Error::Parse(format!("bad date: {s}")))?;
    let secs: i64 = secs
        .parse()
        .map_err(|_| Error::Parse(format!("bad date secs: {secs}")))?;
    let (sign, rest) = offset
        .split_at_checked(1)
        .ok_or_else(|| Error::Parse(format!("bad offset: {offset}")))?;
    let off_min: i32 = if rest.len() == 4 {
        let h: i32 = rest[..2]
            .parse()
            .map_err(|_| Error::Parse(format!("bad offset: {offset}")))?;
        let m: i32 = rest[2..]
            .parse()
            .map_err(|_| Error::Parse(format!("bad offset: {offset}")))?;
        h * 60 + m
    } else {
        return Err(Error::Parse(format!("bad offset: {offset}")));
    };
    let off_min = if sign == "-" { -off_min } else { off_min };
    Ok(Time::new(secs, off_min))
}

fn write_entry(
    out: &mut String,
    repo: &Repository,
    commit: &git2::Commit,
    parent: Option<Oid>,
    stable: &StableId,
    bind: Option<&(String, u32)>,
) -> Result<()> {
    let author = commit.author();
    let summary = commit.summary().ok().flatten().unwrap_or("");
    let message = commit.message().unwrap_or("");
    writeln!(out, "From {} {MBOX_DATE}", commit.id()).unwrap();
    writeln!(
        out,
        "From: {} <{}>",
        author.name().unwrap_or(""),
        author.email().unwrap_or("")
    )
    .unwrap();
    writeln!(out, "Date: {}", fmt_git_time(author.when())).unwrap();
    writeln!(out, "Subject: [PATCH tsk] {summary}").unwrap();
    writeln!(out, "X-Tsk-Stable-Id: {stable}").unwrap();
    writeln!(
        out,
        "X-Tsk-Parent: {}",
        parent
            .map(|o| o.to_string())
            .unwrap_or_else(|| "none".into())
    )
    .unwrap();
    if let Some((ns, human)) = bind {
        writeln!(out, "X-Tsk-Namespace: {ns}-{human}").unwrap();
    }
    writeln!(out).unwrap();
    let mangled_msg = mangle_from(message);
    out.push_str(&mangled_msg);
    if !mangled_msg.ends_with('\n') {
        out.push('\n');
    }
    writeln!(out).unwrap();
    writeln!(out, "{TREE_DELIM}").unwrap();
    let tree = commit.tree()?;
    // Iterate in tree order (already sorted by name).
    for entry in tree.iter() {
        let Ok(name) = entry.name() else { continue };
        if name == TITLE_FILE {
            // title is a cache; reconstructible from content. Skip.
            continue;
        }
        let blob = entry.to_object(repo)?.peel_to_blob()?;
        let bytes = blob.content();
        let as_str = std::str::from_utf8(bytes).map_err(|e| Error::Parse(e.to_string()))?;
        let mangled = mangle_from(as_str);
        writeln!(out, "file: {name}").unwrap();
        writeln!(out, "size: {}", mangled.len()).unwrap();
        // Mangled bytes; size counts post-mangling. Importer reads `size`
        // bytes verbatim then runs the inverse unmangle.
        out.push_str(&mangled);
        out.push('\n');
    }
    writeln!(out, "{END_DELIM}").unwrap();
    writeln!(out).unwrap();
    Ok(())
}

#[derive(Debug)]
struct Entry {
    author_name: String,
    author_email: String,
    when: Time,
    message: String,
    stable: String,
    ns_bind: Option<(String, u32)>,
    files: BTreeMap<String, Vec<u8>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommitCount(pub usize);

impl std::fmt::Display for CommitCount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Debug)]
pub struct ImportResult {
    pub stable: StableId,
    pub commits_imported: CommitCount,
    /// Hint from the sender: namespace + human id under which they had this
    /// task bound. Currently unused by the workspace layer (recipient decides
    /// binding) but parsed and exposed so future commands can honor it.
    #[allow(dead_code)]
    pub ns_bind: Option<(String, u32)>,
}

/// Convenience wrapper for the single-task path: parse the mbox, expect
/// exactly one task's chain, import it.
#[cfg(test)]
fn import_task(repo: &Repository, mbox: &str) -> Result<ImportResult> {
    let mut all = import_mbox(repo, mbox)?;
    if all.len() > 1 {
        return Err(Error::Parse(format!(
            "expected one task; mbox contained {}",
            all.len()
        )));
    }
    all.pop()
        .ok_or_else(|| Error::Parse("no patch entries found".into()))
}

fn group_entries(entries: Vec<Entry>) -> Vec<Vec<Entry>> {
    // Group consecutive entries by stable id.
    let mut groups: Vec<Vec<Entry>> = Vec::new();
    for e in entries {
        match groups.last_mut() {
            Some(g) if g[0].stable == e.stable => g.push(e),
            _ => groups.push(vec![e]),
        }
    }
    groups
}

/// Import every task in an mbox stream. Entries are grouped by their
/// `X-Tsk-Stable-Id` header (consecutive entries with the same stable id
/// belong to the same task's chain) and each group is imported in order.
pub fn import_mbox(repo: &Repository, mbox: &str) -> Result<Vec<ImportResult>> {
    let entries = parse_mbox(mbox)?;
    if entries.is_empty() {
        return Err(Error::Parse("no patch entries found".into()));
    }
    group_entries(entries)
        .into_iter()
        .map(|group| import_one_chain(repo, &group))
        .collect()
}

fn check_root_stable(idx: usize, stable_hex: &str, content_oid: Oid) -> Result<()> {
    if idx == 0 && content_oid.to_string() != stable_hex {
        return Err(Error::Parse(format!(
            "stable id verification failed: expected {stable_hex}, content sha is {content_oid}"
        )));
    }
    Ok(())
}

fn insert_entry_files(
    repo: &Repository,
    tb: &mut git2::TreeBuilder<'_>,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<()> {
    for (name, bytes) in files {
        if name == CONTENT_FILE || name == TITLE_FILE {
            continue;
        }
        let oid = repo.blob(bytes)?;
        tb.insert(name.as_str(), oid, 0o100644)?;
    }
    Ok(())
}

fn build_entry_tree(repo: &Repository, stable_hex: &str, idx: usize, e: &Entry) -> Result<Oid> {
    let content = e
        .files
        .get(CONTENT_FILE)
        .ok_or_else(|| Error::Parse("entry missing 'content' file".into()))?;
    // Validate content without a title cache; preserve property bytes below.
    std::str::from_utf8(content).map_err(|err| Error::Parse(err.to_string()))?;
    let content_oid = repo.blob(content)?;
    check_root_stable(idx, stable_hex, content_oid)?;
    let mut tb = repo.treebuilder(None)?;
    tb.insert(CONTENT_FILE, content_oid, 0o100644)?;
    insert_entry_files(repo, &mut tb, &e.files)?;
    Ok(tb.write()?)
}

fn commit_entry(repo: &Repository, e: &Entry, tree_oid: Oid, prev: Option<Oid>) -> Result<Oid> {
    // Author = original sender (from the From: / Date: headers).
    // Committer = local user — same shape as `git rebase`, so the
    // history records who applied the import while preserving authorship.
    let author = Signature::new(&e.author_name, &e.author_email, &e.when)?;
    let committer = crate::ref_store::signature(repo);
    let parent = prev.map(|o| repo.find_commit(o)).transpose()?;
    let parent_refs: Vec<&git2::Commit> = parent.iter().collect();
    Ok(repo.commit(
        None,
        &author,
        &committer,
        &e.message,
        &repo.find_tree(tree_oid)?,
        &parent_refs,
    )?)
}

fn import_one_chain(repo: &Repository, entries: &[Entry]) -> Result<ImportResult> {
    let stable_hex = entries[0].stable.clone();
    let ns_bind = entries[0].ns_bind.clone();
    let mut prev: Option<Oid> = None;
    for (idx, e) in entries.iter().enumerate() {
        if e.stable != stable_hex {
            return Err(Error::Parse(format!(
                "stable id mismatch within chain: {} vs {}",
                stable_hex, e.stable
            )));
        }
        let tree_oid = build_entry_tree(repo, &stable_hex, idx, e)?;
        prev = Some(commit_entry(repo, e, tree_oid, prev)?);
    }
    let stable = StableId(stable_hex);
    repo.reference(&stable.refname(), prev.unwrap(), true, "import")?;
    Ok(ImportResult {
        stable,
        commits_imported: CommitCount(entries.len()),
        ns_bind,
    })
}

fn mbox_boundaries(s: &str) -> Vec<usize> {
    // Split on lines starting with "From " (the mbox separator). The "From "
    // line is part of the entry it introduces.
    let bytes = s.as_bytes();
    let mut starts: Vec<usize> = bytes
        .starts_with(b"From ")
        .then_some(0)
        .into_iter()
        .chain(
            bytes
                .windows(6)
                .enumerate()
                .filter(|(_, w)| w[0] == b'\n' && &w[1..6] == b"From ")
                .map(|(i, _)| i + 1),
        )
        .collect();
    starts.push(bytes.len());
    starts
}

fn parse_mbox(s: &str) -> Result<Vec<Entry>> {
    mbox_boundaries(s)
        .windows(2)
        .map(|win| &s[win[0]..win[1]])
        .filter(|chunk| !chunk.trim().is_empty())
        .map(parse_entry)
        .collect()
}

/// Consume one `\n`-terminated line; trailing `\r` is stripped.
fn pop_line<'a>(rest: &mut &'a [u8], eof_msg: &str) -> Result<&'a str> {
    let nl = rest
        .iter()
        .position(|b| *b == b'\n')
        .ok_or_else(|| Error::Parse(eof_msg.into()))?;
    let line = std::str::from_utf8(&rest[..nl])
        .map_err(|e| Error::Parse(e.to_string()))?
        .trim_end_matches('\r');
    *rest = &rest[nl + 1..];
    Ok(line)
}

enum ParsedDate {
    Missing,
    Set(Time),
}

struct HeaderState {
    author_name: String,
    author_email: String,
    when: ParsedDate,
    subject: String,
    stable: String,
    ns_bind: Option<(String, u32)>,
}

fn parse_from_header(v: &str) -> (String, String) {
    if let Some((n, rest)) = v.split_once(" <") {
        (n.to_string(), rest.trim_end_matches('>').to_string())
    } else {
        (v.to_string(), String::new())
    }
}

fn parse_ns_bind(val: &str) -> Option<(String, u32)> {
    let (ns, h) = val.rsplit_once('-')?;
    let human = h.parse::<u32>().ok()?;
    Some((ns.to_string(), human))
}

fn apply_header(state: &mut HeaderState, line: &str) -> Result<()> {
    let Some((key, val)) = line.split_once(": ") else {
        return Ok(());
    };
    match key {
        "From" => (state.author_name, state.author_email) = parse_from_header(val),
        "Date" => state.when = ParsedDate::Set(parse_git_time(val)?),
        "Subject" => state.subject = val.strip_prefix("[PATCH tsk] ").unwrap_or(val).to_string(),
        "X-Tsk-Stable-Id" => state.stable = val.to_string(),
        "X-Tsk-Namespace" => state.ns_bind = parse_ns_bind(val),
        _ => {}
    }
    Ok(())
}

fn split_after_blank_line(s: &str) -> (&str, &str) {
    let mut pos = 0;
    for line in s.split_inclusive('\n') {
        let end = pos + line.len();
        if line.trim_end_matches(['\n', '\r']).is_empty() {
            return (&s[..pos], &s[end..]);
        }
        pos = end;
    }
    (s, "")
}

fn parse_headers(header_text: &str) -> Result<HeaderState> {
    let mut state = HeaderState {
        author_name: String::new(),
        author_email: String::new(),
        when: ParsedDate::Missing,
        subject: String::new(),
        stable: String::new(),
        ns_bind: None,
    };
    for line in header_text.split_inclusive('\n') {
        apply_header(&mut state, line.trim_end_matches(['\n', '\r']))?;
    }
    Ok(state)
}

fn split_body_and_files(s: &str) -> Result<(&str, &str)> {
    let mut pos = 0;
    for line in s.split_inclusive('\n') {
        let end = pos + line.len();
        if line.trim_end_matches(['\n', '\r']) == TREE_DELIM {
            return Ok((&s[..pos], &s[end..]));
        }
        pos = end;
    }
    Err(Error::Parse("missing tree delimiter".into()))
}

fn decode_message(body: &str, subject: String) -> String {
    // If the message is just the subject line (no body), use subject.
    if body.trim().is_empty() {
        subject
    } else {
        unmangle_from(body.trim_end_matches('\n'))
    }
}

fn pop_file_size(rest: &mut &[u8]) -> Result<usize> {
    let size_line = pop_line(rest, "unexpected eof reading size")?;
    size_line
        .strip_prefix("size: ")
        .ok_or_else(|| Error::Parse(format!("expected 'size:' got: {size_line:?}")))?
        .parse()
        .map_err(|_| Error::Parse(format!("bad size: {size_line}")))
}

fn parse_file_block(rest: &mut &[u8]) -> Result<Option<(String, Vec<u8>)>> {
    let line = pop_line(rest, "unexpected eof in tree")?;
    if line == END_DELIM {
        return Ok(None);
    }
    let name = line
        .strip_prefix("file: ")
        .ok_or_else(|| Error::Parse(format!("expected 'file:' got: {line:?}")))?
        .to_string();
    let size = pop_file_size(rest)?;
    if rest.len() < size + 1 {
        return Err(Error::Parse("truncated file body".into()));
    }
    let mangled = std::str::from_utf8(&rest[..size]).map_err(|e| Error::Parse(e.to_string()))?;
    if rest[size] != b'\n' {
        return Err(Error::Parse("missing newline after file body".into()));
    }
    *rest = &rest[size + 1..];
    Ok(Some((name, unmangle_from(mangled).into_bytes())))
}

fn parse_files(text: &str) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut rest = text.as_bytes();
    std::iter::from_fn(|| parse_file_block(&mut rest).transpose()).collect()
}

fn parse_entry(chunk: &str) -> Result<Entry> {
    // Skip first line: "From <oid> Mon Sep 17 ..."
    let after_from = chunk.split_once('\n').map_or("", |(_, rest)| rest);
    let (header_text, rest) = split_after_blank_line(after_from);
    let headers = parse_headers(header_text)?;
    if headers.stable.is_empty() {
        return Err(Error::Parse("missing X-Tsk-Stable-Id".into()));
    }
    let ParsedDate::Set(when) = headers.when else {
        return Err(Error::Parse("missing Date".into()));
    };
    let (body, files_text) = split_body_and_files(rest)?;
    let message = decode_message(body, headers.subject);
    let files = parse_files(files_text)?;
    Ok(Entry {
        author_name: headers.author_name,
        author_email: headers.author_email,
        when,
        message,
        stable: headers.stable,
        ns_bind: headers.ns_bind,
        files,
    })
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::object::{self, Task};
    use std::path::Path;

    fn init_repo(p: &Path) -> Repository {
        let r = Repository::init(p).unwrap();
        let mut cfg = r.config().unwrap();
        cfg.set_str("user.name", "Tester").unwrap();
        cfg.set_str("user.email", "t@e").unwrap();
        r
    }

    #[test]
    fn round_trip_preserves_trees() {
        let src_dir = tempfile::tempdir().unwrap();
        let src = init_repo(src_dir.path());
        let task = Task {
            content: "Title\n\nFrom source\n>From quoted\n".into(),
            properties: BTreeMap::from([("status".into(), vec!["open".into()])]),
        };
        let stable = object::create(&src, &task, "create").unwrap();
        let root = src
            .find_reference(&stable.refname())
            .unwrap()
            .peel_to_commit()
            .unwrap();

        // Preserve legacy and noncanonical property bytes, not just decoded values.
        let mut builder = src.treebuilder(Some(&root.tree().unwrap())).unwrap();
        for (name, bytes) in [
            ("legacy", "one\n\nFrom sender\n>From quoted\n"),
            ("json", "[ \"one\", \"two\\nlines\" ]\n"),
            (CONTENT_FILE, "Edited title\n\nEdited body"),
        ] {
            builder
                .insert(name, src.blob(bytes.as_bytes()).unwrap(), 0o100644)
                .unwrap();
        }
        let tree = src.find_tree(builder.write().unwrap()).unwrap();
        let sig = crate::ref_store::signature(&src);
        let tip = src
            .commit(
                Some(&stable.refname()),
                &sig,
                &sig,
                "edit raw properties",
                &tree,
                &[&root],
            )
            .unwrap();
        let mbox = export_task(&src, &stable, &ExportOpts { bind: None }).unwrap();
        let dst_dir = tempfile::tempdir().unwrap();
        let dst = init_repo(dst_dir.path());
        let result = import_mbox(&dst, &mbox).unwrap();
        assert_eq!(result[0].stable, stable);
        assert_eq!(result[0].commits_imported, CommitCount(2));
        let imported = dst
            .find_reference(&stable.refname())
            .unwrap()
            .peel_to_commit()
            .unwrap();

        assert_eq!(imported.tree_id(), src.find_commit(tip).unwrap().tree_id());
        assert_eq!(imported.parent(0).unwrap().tree_id(), root.tree_id());
        assert!(imported.tree().unwrap().get_name(TITLE_FILE).is_none());
    }

    #[test]
    fn legacy_title_is_discarded() {
        let src_dir = tempfile::tempdir().unwrap();
        let src = init_repo(src_dir.path());
        let task = Task::new("Canonical title\n\nbody");
        let stable = object::create(&src, &task, "create").unwrap();
        let canonical = src
            .find_reference(&stable.refname())
            .unwrap()
            .peel_to_commit()
            .unwrap();
        let mut builder = src.treebuilder(Some(&canonical.tree().unwrap())).unwrap();
        builder
            .insert(TITLE_FILE, src.blob(b"stale cache").unwrap(), 0o100644)
            .unwrap();
        let sig = crate::ref_store::signature(&src);
        src.commit(
            Some(&stable.refname()),
            &sig,
            &sig,
            "legacy cache",
            &src.find_tree(builder.write().unwrap()).unwrap(),
            &[&canonical],
        )
        .unwrap();

        let mbox = export_task(&src, &stable, &ExportOpts { bind: None }).unwrap();
        assert!(!mbox.contains("file: title\n"));
        // Old senders can include a stale cache; content remains authoritative.
        let legacy_mbox = mbox.replace(
            END_DELIM,
            &format!("file: title\nsize: 11\nstale cache\n{END_DELIM}"),
        );
        for input in [&mbox, &legacy_mbox] {
            let dst_dir = tempfile::tempdir().unwrap();
            let dst = init_repo(dst_dir.path());
            import_mbox(&dst, input).unwrap();
            let imported = dst
                .find_reference(&stable.refname())
                .unwrap()
                .peel_to_commit()
                .unwrap();
            assert_eq!(imported.tree_id(), canonical.tree_id());
            assert_eq!(object::read(&dst, &stable).unwrap().unwrap(), task);
        }
    }

    #[test]
    fn import_rejects_invalid_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let stable = object::create(&repo, &Task::new("é"), "create").unwrap();
        let mbox = export_task(&repo, &stable, &ExportOpts { bind: None }).unwrap();
        let corrupted = mbox.replacen("size: 2\n", "size: 1\n", 1);

        let err = import_mbox(&repo, &corrupted).unwrap_err();
        assert!(err.to_string().contains("utf-8"), "{err}");
    }

    #[test]
    fn round_trip_single_commit() {
        let dir = tempfile::tempdir().unwrap();
        let src = init_repo(dir.path());
        let mut t = Task::new("Hello\n\nbody text");
        t.properties.insert("status".into(), vec!["open".into()]);
        let stable = object::create(&src, &t, "create").unwrap();

        let mbox = export_task(&src, &stable, &ExportOpts { bind: None }).unwrap();
        assert!(mbox.starts_with("From "));
        assert!(mbox.contains("X-Tsk-Stable-Id:"));
        assert!(mbox.contains(TREE_DELIM));

        let dst_dir = tempfile::tempdir().unwrap();
        let dst = init_repo(dst_dir.path());
        let res = import_task(&dst, &mbox).unwrap();
        assert_eq!(res.stable, stable);
        let read_back = object::read(&dst, &res.stable).unwrap().unwrap();
        assert_eq!(read_back.content, t.content);
        assert_eq!(read_back.properties, t.properties);
    }

    #[test]
    fn round_trip_preserves_history() {
        let dir = tempfile::tempdir().unwrap();
        let src = init_repo(dir.path());
        let t = Task::new("v1");
        let stable = object::create(&src, &t, "create").unwrap();
        object::update(&src, &stable, &Task::new("v2"), "edit-2").unwrap();
        object::update(&src, &stable, &Task::new("v3"), "edit-3").unwrap();

        let mbox = export_task(&src, &stable, &ExportOpts { bind: None }).unwrap();

        let dst_dir = tempfile::tempdir().unwrap();
        let dst = init_repo(dst_dir.path());
        let res = import_task(&dst, &mbox).unwrap();
        assert_eq!(res.commits_imported, CommitCount(3));

        let head = dst
            .find_reference(&res.stable.refname())
            .unwrap()
            .target()
            .unwrap();
        let tip = dst.find_commit(head).unwrap();
        assert_eq!(tip.summary().unwrap(), Some("edit-3"));
        let mid = tip.parent(0).unwrap();
        assert_eq!(mid.summary().unwrap(), Some("edit-2"));
        let root = mid.parent(0).unwrap();
        assert_eq!(root.summary().unwrap(), Some("create"));
    }

    #[test]
    fn tamper_detected_via_stable_id_check() {
        let dir = tempfile::tempdir().unwrap();
        let src = init_repo(dir.path());
        let stable = object::create(&src, &Task::new("original content"), "create").unwrap();
        let mbox = export_task(&src, &stable, &ExportOpts { bind: None }).unwrap();
        // Flip the content body without updating the stable id header.
        // Equal-length substitution so size-prefix parsing still aligns; only
        // the SHA check should reject it.
        let tampered = mbox.replace("original content", "OVERRIDDEN BYTES");
        assert_eq!("original content".len(), "OVERRIDDEN BYTES".len());
        let dst_dir = tempfile::tempdir().unwrap();
        let dst = init_repo(dst_dir.path());
        let err = import_task(&dst, &tampered).unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("stable id verification failed"),
            "expected verification error, got: {msg}"
        );
    }

    #[test]
    fn from_mangling_round_trip() {
        // Content has both a bare `From ` line and an already-quoted one.
        let src_dir = tempfile::tempdir().unwrap();
        let src = init_repo(src_dir.path());
        let s = "preamble\nFrom the desk of...\n>From me\nbody\n";
        let stable = object::create(&src, &Task::new(s), "create").unwrap();
        let mbox = export_task(&src, &stable, &ExportOpts { bind: None }).unwrap();
        assert!(
            mbox.contains("\n>From the desk of...\n>>From me\n"),
            "every ^>*From  line gets one extra '>': {mbox}"
        );
        let dst_dir = tempfile::tempdir().unwrap();
        let dst = init_repo(dst_dir.path());
        let res = import_task(&dst, &mbox).unwrap();
        assert_eq!(object::read(&dst, &res.stable).unwrap().unwrap().content, s);
    }

    #[test]
    fn export_survives_strict_mbox_split() {
        // A naive mbox parser splits entries on `\n` followed by `From `.
        // Confirm the export only contains exactly one such boundary per
        // commit, no matter what's in the body.
        let dir = tempfile::tempdir().unwrap();
        let src = init_repo(dir.path());
        let stable = object::create(
            &src,
            &Task::new("evil\n\nFrom the desk of darth vader\nFrom another rogue line"),
            "create",
        )
        .unwrap();
        let mbox = export_task(&src, &stable, &ExportOpts { bind: None }).unwrap();

        // Count `\nFrom ` occurrences (real entry boundaries). For our
        // single-commit export there should be exactly zero (the `From `
        // separator at the very start of the mbox isn't preceded by `\n`).
        let interior_boundaries = mbox.match_indices("\nFrom ").count();
        assert_eq!(
            interior_boundaries, 0,
            "no spurious entry boundaries should appear in the body: {mbox}"
        );

        // And the round-trip still reconstructs the original content.
        let dst_dir = tempfile::tempdir().unwrap();
        let dst = init_repo(dst_dir.path());
        let res = import_task(&dst, &mbox).unwrap();
        let task = object::read(&dst, &res.stable).unwrap().unwrap();
        assert!(task.content.contains("From the desk"));
        assert!(task.content.contains("From another rogue"));
    }

    fn init_repo_as(p: &Path, name: &str, email: &str) -> Repository {
        let r = Repository::init(p).unwrap();
        let mut cfg = r.config().unwrap();
        cfg.set_str("user.name", name).unwrap();
        cfg.set_str("user.email", email).unwrap();
        r
    }

    #[test]
    fn import_preserves_author_sets_local_committer() {
        // Alice creates → exports. Bob imports.
        let alice_dir = tempfile::tempdir().unwrap();
        let alice_repo = init_repo_as(alice_dir.path(), "Alice", "a@x");
        let stable = object::create(&alice_repo, &Task::new("from alice"), "create").unwrap();
        let mbox = export_task(&alice_repo, &stable, &ExportOpts { bind: None }).unwrap();

        let bob_dir = tempfile::tempdir().unwrap();
        let bob_repo = init_repo_as(bob_dir.path(), "Bob", "b@x");
        let res = import_task(&bob_repo, &mbox).unwrap();
        let head = bob_repo
            .find_reference(&res.stable.refname())
            .unwrap()
            .target()
            .unwrap();
        let commit = bob_repo.find_commit(head).unwrap();
        assert_eq!(commit.author().name().unwrap(), "Alice");
        assert_eq!(commit.committer().name().unwrap(), "Bob");
    }

    #[test]
    fn rebase_style_authorship_across_import_chain() {
        // Alice creates v1 → exports. Bob imports, edits, exports.
        // Alice imports Bob's mbox: root commit still authored by Alice,
        // second commit authored by Bob.
        let alice_dir = tempfile::tempdir().unwrap();
        let alice_repo = init_repo_as(alice_dir.path(), "Alice", "a@x");
        let stable = object::create(&alice_repo, &Task::new("from alice"), "create").unwrap();
        let alice_mbox = export_task(&alice_repo, &stable, &ExportOpts { bind: None }).unwrap();

        let bob_dir = tempfile::tempdir().unwrap();
        let bob_repo = init_repo_as(bob_dir.path(), "Bob", "b@x");
        import_task(&bob_repo, &alice_mbox).unwrap();
        // Bob edits — append a property without changing content (so the
        // stable id stays the same).
        let mut bobs_task = object::read(&bob_repo, &stable).unwrap().unwrap();
        bobs_task
            .properties
            .insert("priority".into(), vec!["high".into()]);
        object::update(&bob_repo, &stable, &bobs_task, "bob's edit").unwrap();
        let bob_mbox = export_task(&bob_repo, &stable, &ExportOpts { bind: None }).unwrap();

        // Alice imports Bob's mbox into a fresh clone. Force-overwrite is fine
        // because the import deliberately replaces the task ref.
        let alice2_dir = tempfile::tempdir().unwrap();
        let alice2_repo = init_repo_as(alice2_dir.path(), "Alice", "a@x");
        let res = import_task(&alice2_repo, &bob_mbox).unwrap();
        let head = alice2_repo
            .find_reference(&res.stable.refname())
            .unwrap()
            .target()
            .unwrap();
        let tip = alice2_repo.find_commit(head).unwrap();
        assert_eq!(
            tip.author().name().unwrap(),
            "Bob",
            "the edit commit's author must be Bob"
        );
        assert_eq!(
            tip.committer().name().unwrap(),
            "Alice",
            "Alice imported, so the committer is Alice"
        );
        let root = tip.parent(0).unwrap();
        assert_eq!(
            root.author().name().unwrap(),
            "Alice",
            "the root commit's author must still be Alice across two hops"
        );
    }

    #[test]
    fn multi_task_mbox_imports_all_chains() {
        let dir = tempfile::tempdir().unwrap();
        let src = init_repo(dir.path());
        let s1 = object::create(&src, &Task::new("first task"), "create").unwrap();
        let s2 = object::create(&src, &Task::new("second task"), "create").unwrap();
        // Add an edit to s2 so it has a multi-commit chain — the grouping
        // logic must keep both of s2's entries together.
        let mut t2 = object::read(&src, &s2).unwrap().unwrap();
        t2.properties.insert("priority".into(), vec!["low".into()]);
        object::update(&src, &s2, &t2, "edit-second").unwrap();

        let mbox1 = export_task(&src, &s1, &ExportOpts { bind: None }).unwrap();
        let mbox2 = export_task(&src, &s2, &ExportOpts { bind: None }).unwrap();
        let combined = format!("{mbox1}{mbox2}");

        let dst_dir = tempfile::tempdir().unwrap();
        let dst = init_repo(dst_dir.path());
        let outcomes = import_mbox(&dst, &combined).unwrap();
        assert_eq!(outcomes.len(), 2, "two chains must yield two outcomes");
        assert_eq!(outcomes[0].stable, s1);
        assert_eq!(outcomes[0].commits_imported, CommitCount(1));
        assert_eq!(outcomes[1].stable, s2);
        assert_eq!(outcomes[1].commits_imported, CommitCount(2));
        // Both task refs landed in the destination repo.
        assert!(dst.find_reference(&s1.refname()).is_ok());
        assert!(dst.find_reference(&s2.refname()).is_ok());
    }

    #[test]
    fn ns_bind_header_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let src = init_repo(dir.path());
        let stable = object::create(&src, &Task::new("bind me"), "create").unwrap();
        let mbox = export_task(
            &src,
            &stable,
            &ExportOpts {
                bind: Some(("alpha".into(), 7)),
            },
        )
        .unwrap();
        assert!(mbox.contains("X-Tsk-Namespace: alpha-7"));
        let dst_dir = tempfile::tempdir().unwrap();
        let dst = init_repo(dst_dir.path());
        let res = import_task(&dst, &mbox).unwrap();
        assert_eq!(res.ns_bind, Some(("alpha".to_string(), 7)));
    }
}
