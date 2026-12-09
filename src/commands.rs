use crate::cli::{
    HookAction, LogTarget, NamespaceAction, PropAction, QueueAction, RemoteAction, TaskId, Title,
    parse_id,
};
use crate::errors::{self, Result};
use crate::hooks::{self, HookId};
use crate::id::Id;
use crate::presentation::format_unix;
use crate::workspace::{
    self, InboxItem, LogCommit, QueueEnd, QueueOffset, TaskIdentifier, Workspace,
};
use crate::{fzf, merge, task};
use edit::{Builder, edit as open_editor, edit_with_builder};
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::io::{self, IsTerminal, Read, Write};
use std::process::{Command, Stdio, exit};

const NEW_NS_SENTINEL: &str = "<new>";

pub(crate) fn clean(path: std::path::PathBuf) -> Result<()> {
    let report = Workspace::clean_at(path)?;
    println!(
        "clean: repaired {} task(s), pruned {} queue entries, {} empty queues, \
         {} orphan property entries, {} ghost namespace bindings",
        report.tasks_repaired,
        report.queue_entries_pruned,
        report.queues_pruned,
        report.property_orphans_pruned,
        report.ghost_bindings_pruned
    );
    Ok(())
}

pub(crate) fn git_setup(ws: &Workspace, remote: Option<String>) -> Result<()> {
    let r = remote.unwrap_or(ws.default_remote()?);
    ws.configure_git_remote_refspecs(&r)
}

pub(crate) fn git_push(ws: &Workspace, remote: Option<String>) -> Result<()> {
    let r = remote.unwrap_or(ws.default_remote()?);
    ws.git_push(&r)
}

fn pull_strategy(rebase: bool) -> merge::Strategy {
    if rebase {
        merge::Strategy::Rebase
    } else {
        merge::Strategy::Merge
    }
}

pub(crate) fn git_pull(ws: &Workspace, remote: Option<String>, rebase: bool) -> Result<()> {
    let r = remote.unwrap_or(ws.default_remote()?);
    let outcome = ws.git_pull_with_strategy(&r, pull_strategy(rebase))?;
    print_pull_outcome(&r, &outcome);
    Ok(())
}

fn print_pull_outcome(remote: &str, outcome: &merge::PullOutcome) {
    for rec in &outcome.tasks {
        if !matches!(rec.kind, merge::ReconKind::Unchanged) {
            println!("{:?} {}", rec.kind, rec.stable.short());
        }
    }
    for nr in &outcome.namespaces {
        for (old, new) in &nr.renumbers {
            println!(
                "{}-{} \u{2192} {}-{} (conflict with {remote})",
                nr.namespace, old, nr.namespace, new
            );
        }
    }
    for qr in &outcome.queues {
        match qr.kind {
            merge::QueueReconKind::Merged => println!("merged queue {}", qr.name),
            merge::QueueReconKind::Deleted => println!("deleted queue {}", qr.name),
        }
    }
}

fn effective_remote(ws: &Workspace, supplied: Option<String>) -> Result<Option<String>> {
    match supplied {
        Some(s) if s.is_empty() => Ok(None),
        Some(s) => Ok(Some(s)),
        None => ws.default_remote_optional(),
    }
}

/// Scoped push (best-effort, silent on `-R ""`).
fn auto_push_refs(ws: &Workspace, remote: Option<String>, refs: Vec<String>) -> Result<()> {
    if let Some(r) = effective_remote(ws, remote)? {
        let _ = ws.git_push_refs(&r, &refs);
    }
    Ok(())
}

fn print_two_col_row(left: impl std::fmt::Display, right: impl std::fmt::Display) {
    println!("{left}\t{right}");
}

fn print_header(cols: &[&str]) {
    println!("{}", cols.join("\t"));
}

fn render_two_col_row(left: impl std::fmt::Display, right: impl std::fmt::Display) -> String {
    format!("{left}\t{right}")
}

fn print_key_value_row(key: impl std::fmt::Display, value: impl std::fmt::Display) {
    println!("{key}\t{value}");
}

fn print_indented_block(s: &str) {
    if s.is_empty() {
        return;
    }
    println!();
    for line in s.split_inclusive('\n') {
        print!("    {line}");
    }
    if !s.ends_with('\n') {
        println!();
    }
}

fn print_inbox_row(item: &InboxItem) {
    println!("{}\tfrom {}\t{}", item.key, item.source_queue, item.title);
}

fn print_log_row(commit: &LogCommit) {
    // git-log --oneline-style: short oid, summary, then author + date below.
    let short = &commit.oid[..commit.oid.len().min(8)];
    println!("{short} {}", commit.summary);
    println!(
        "    {} ({})",
        commit.author,
        format_unix(commit.timestamp.0)
    );
}

// Give task buffers a file type that editors can associate with the language server.
fn edit_task_text(text: String) -> std::io::Result<String> {
    edit_with_builder(text, Builder::new().suffix(".tsk"))
}

fn read_stdin_string() -> Result<String> {
    let mut content = String::new();
    io::stdin().read_to_string(&mut content)?;
    Ok(content)
}

fn raw_title(title_arg: Title) -> String {
    match title_arg {
        Title::Flag(t) => t,
        Title::Positional(ts) => ts.join(" "),
    }
}

fn split_task_text(text: &str) -> (String, String) {
    match text.split_once('\n') {
        Some((t, rest)) => (t.to_string(), rest.trim_start_matches('\n').to_string()),
        None => (text.to_string(), String::new()),
    }
}

fn split_inline_title(raw: String) -> (String, String) {
    match raw.split_once('\n') {
        Some((first, rest)) => (first.to_string(), rest.to_string()),
        None => (raw, String::new()),
    }
}

fn resolve_title_body(raw: String, body: Option<String>) -> Result<(String, String)> {
    // `-` as title reads title + body from stdin; `-b -` reads body from stdin.
    match body {
        None if raw == "-" => Ok(split_task_text(&read_stdin_string()?)),
        None => Ok(split_inline_title(raw)),
        Some(b) if b == "-" => Ok((raw, read_stdin_string()?)),
        Some(b) => Ok((raw, b)),
    }
}

fn apply_editor_to_task(title: String, body: String) -> Result<(String, String)> {
    let new_content = edit_task_text(format!("{title}\n\n{body}"))?;
    Ok(match new_content.split_once('\n') {
        Some(_) => split_task_text(&new_content),
        None => (title, body),
    })
}

fn read_title_and_body(
    edit: bool,
    body: Option<String>,
    title_arg: Title,
) -> Result<(String, String)> {
    let (title, body) = resolve_title_body(raw_title(title_arg), body)?;
    if !edit {
        return Ok((title.replace(['\n', '\r'], " "), body));
    }
    let (title, body) = apply_editor_to_task(title, body)?;
    Ok((title.replace(['\n', '\r'], " "), body))
}

pub(crate) fn command_push(
    open: impl FnOnce() -> Result<Workspace>,
    edit: bool,
    body: Option<String>,
    title: Title,
    end: QueueEnd,
) -> Result<()> {
    // Invalid stdin or editor input must not initialize the repository.
    let (title, body) = read_title_and_body(edit, body, title)?;
    open()?.create_and_queue(title, body, end)?;
    Ok(())
}

#[derive(Clone, Copy)]
enum ListFormat {
    IdsOnly,
    WithTitles,
}

fn print_list_header(format: ListFormat) {
    match format {
        ListFormat::IdsOnly => print_header(&["id"]),
        ListFormat::WithTitles => print_header(&["id", "title"]),
    }
}

fn print_list_entry(format: ListFormat, entry: &workspace::TaskRow) {
    match format {
        ListFormat::IdsOnly => println!("{}", entry.id),
        ListFormat::WithTitles => print_two_col_row(entry.id, &entry.title),
    }
}

pub(crate) fn command_list(
    ws: &Workspace,
    all: bool,
    count: usize,
    ids_only: bool,
    headers: bool,
) -> Result<()> {
    let stack = ws.read_stack()?;
    if stack.is_empty() {
        println!("*No tasks*");
        return Ok(());
    }
    let format = list_format(ids_only);
    if headers {
        print_list_header(format);
    }
    let limit = list_limit(all, stack.len(), count);
    for entry in stack.iter().take(limit) {
        print_list_entry(format, entry);
    }
    Ok(())
}

fn list_format(ids_only: bool) -> ListFormat {
    if ids_only {
        ListFormat::IdsOnly
    } else {
        ListFormat::WithTitles
    }
}

fn list_limit(all: bool, total: usize, count: usize) -> usize {
    if all { total } else { count }
}

fn format_queues(queues: &[String]) -> String {
    if queues.is_empty() {
        "none".to_string()
    } else {
        queues.join(",")
    }
}

pub(crate) fn command_open(ws: &Workspace, headers: bool) -> Result<()> {
    let tasks = ws.open_tasks()?;
    if tasks.is_empty() {
        println!("*No open tasks*");
        return Ok(());
    }
    if headers {
        print_header(&["id", "queues", "title"]);
    }
    for task in tasks {
        println!(
            "{}\t{}\t{}",
            task.id,
            format_queues(&task.queues),
            task.title
        );
    }
    Ok(())
}

pub(crate) fn command_find(ws: &Workspace, multi: bool, all: bool, body: bool) -> Result<()> {
    let entries = if all {
        ws.list_namespace_tasks(&ws.namespace()?)?
    } else {
        ws.read_stack()?
    };
    if entries.is_empty() {
        return Err(errors::Error::NoTasks);
    }

    for id in select_task_ids(ws.dir(), ws, entries, body, multi)? {
        println!("{id}");
    }
    Ok(())
}

fn task_search_lines(
    ws: &Workspace,
    entries: impl IntoIterator<Item = workspace::TaskRow>,
    body: bool,
) -> Result<Vec<String>> {
    entries
        .into_iter()
        .map(|entry| {
            let base = render_two_col_row(entry.id, single_line(&entry.title));
            if !body {
                return Ok(base);
            }
            let task = ws.task(TaskIdentifier::Id(entry.id))?;
            Ok(format!("{base}\t{}", single_line(&task.body)))
        })
        .collect()
}

fn task_search_args(dir: &std::path::Path, body: bool, multi: bool) -> Result<Vec<OsString>> {
    let preview = format!(
        "CLICOLOR_FORCE=1 {} -C {} show -x -T {{1}}",
        shell_quote(&std::env::current_exe()?.to_string_lossy()),
        shell_quote(&dir.to_string_lossy()),
    );
    let mut args: Vec<OsString> = vec![
        "--ansi".into(),
        "--delimiter".into(),
        "\t".into(),
        "--with-nth".into(),
        if body { "1,2,3" } else { "1,2" }.into(),
        "--nth".into(),
        if body { "1,2,3" } else { "1,2" }.into(),
        "--preview".into(),
        preview.into(),
        "--preview-window".into(),
        "up:60%:wrap".into(),
        "--prompt".into(),
        "task> ".into(),
    ];
    if multi {
        args.push("--multi".into());
    }
    Ok(args)
}

enum TaskPickScope {
    Namespace,
    ActiveQueue,
    Queue(String),
}

enum EmptyPick {
    TopOfStack,
    PromptTitle,
    PromptWithBody,
}

fn load_pick_entries(ws: &Workspace, scope: TaskPickScope) -> Result<Vec<workspace::TaskRow>> {
    let entries = match scope {
        TaskPickScope::Namespace => ws.list_namespace_tasks(&ws.namespace()?)?,
        TaskPickScope::ActiveQueue => ws.read_stack()?,
        TaskPickScope::Queue(queue) => ws.read_queue_stack(&queue)?,
    };
    if entries.is_empty() {
        return Err(errors::Error::NoTasks);
    }
    Ok(entries)
}

impl TaskId {
    /// True when the user passed none of `-t`, `-T`, `-r`, `-f`, or `-F`.
    /// Commands with fuzzy default behavior use this to decide whether to
    /// prompt; commands that prefer "top of stack" treat this as `Relative(0)`.
    fn is_empty(&self) -> bool {
        !self.has_id_selector() && !self.is_fuzzy()
    }

    fn resolve(
        self,
        dir: &std::path::Path,
        ws: &Workspace,
        scope: TaskPickScope,
    ) -> Result<TaskIdentifier> {
        self.resolve_inner(dir, ws, scope, EmptyPick::TopOfStack)
    }

    fn resolve_or_pick(
        self,
        dir: &std::path::Path,
        ws: &Workspace,
        scope: TaskPickScope,
        body: bool,
    ) -> Result<TaskIdentifier> {
        let empty = if body {
            EmptyPick::PromptWithBody
        } else {
            EmptyPick::PromptTitle
        };
        self.resolve_inner(dir, ws, scope, empty)
    }

    fn resolve_inner(
        self,
        dir: &std::path::Path,
        ws: &Workspace,
        scope: TaskPickScope,
        empty: EmptyPick,
    ) -> Result<TaskIdentifier> {
        if self.has_id_selector() {
            return Ok(self.into());
        }
        if !self.is_fuzzy() && matches!(empty, EmptyPick::TopOfStack) {
            return Ok(TaskIdentifier::Relative(QueueOffset(0)));
        }
        if !task_picker_allowed() {
            return Err(errors::Error::Parse(
                "task selection requires an interactive terminal".into(),
            ));
        }
        let entries = load_pick_entries(ws, scope)?;
        let include_body =
            matches!(self, Self::FuzzyBody) || matches!(empty, EmptyPick::PromptWithBody);
        let id = select_task_ids(dir, ws, entries, include_body, false)?
            .into_iter()
            .next()
            .ok_or_else(|| errors::Error::Parse("No task selected".into()))?;
        Ok(TaskIdentifier::Id(id))
    }

    fn has_id_selector(&self) -> bool {
        matches!(self, Self::Id(_) | Self::TskId(_) | Self::Relative(_))
    }

    fn is_fuzzy(&self) -> bool {
        matches!(self, Self::Fuzzy | Self::FuzzyBody)
    }
}

fn task_picker_allowed() -> bool {
    io::stdin().is_terminal() || std::env::var_os("TSK_TEST_ALLOW_FZF").is_some()
}

impl From<TaskId> for TaskIdentifier {
    fn from(v: TaskId) -> Self {
        match v {
            TaskId::Id(id) => TaskIdentifier::Id(id.into()),
            TaskId::TskId(id) => TaskIdentifier::Id(id),
            TaskId::Relative(offset) => TaskIdentifier::Relative(QueueOffset(offset)),
            TaskId::Fuzzy | TaskId::FuzzyBody | TaskId::None => {
                TaskIdentifier::Relative(QueueOffset(0))
            }
        }
    }
}

fn select_task_ids(
    dir: &std::path::Path,
    ws: &Workspace,
    entries: Vec<workspace::TaskRow>,
    body: bool,
    multi: bool,
) -> Result<Vec<Id>> {
    let lines = task_search_lines(ws, entries, body)?;
    let args = task_search_args(dir, body, multi)?;

    fzf::select_raw(lines, args)?
        .into_iter()
        .filter_map(|selected| {
            selected
                .split('\t')
                .next()
                .filter(|id| !id.is_empty())
                .map(parse_id)
        })
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| errors::Error::Parse(err.to_string()))
}

fn single_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn command_reopen(
    ws: &Workspace,
    task_id: TaskId,
    body: bool,
    no_queue: bool,
) -> Result<()> {
    let identifier = task_id.resolve_or_pick(ws.dir(), ws, TaskPickScope::Namespace, body)?;
    let id = ws.reopen(identifier, !no_queue)?;
    println!("Reopened {id}");
    Ok(())
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

enum ShowMode {
    Rich,
    Raw,
}

fn print_show_attrs(attributes: &BTreeMap<String, Vec<String>>) {
    if attributes.is_empty() {
        return;
    }
    println!("---");
    for (k, vs) in attributes {
        print_attr_values(k, vs);
    }
    println!("---");
}

fn print_attr_values(key: &str, values: &[String]) {
    for v in values {
        println!("{key}: \"{v}\"");
    }
}

fn print_show_footnotes(ws: &Workspace, links: &[task::ParsedLink]) {
    if links.is_empty() {
        return;
    }
    println!();
    for (i, link) in links.iter().enumerate() {
        println!("\n{} {}", task::super_num(i + 1), render_link(ws, link));
    }
}

fn print_show_body(ws: &Workspace, plain: &str, mode: ShowMode) {
    let parsed = match mode {
        ShowMode::Rich => task::parse(plain),
        ShowMode::Raw => None,
    };
    let Some(parsed) = parsed else {
        println!("{plain}");
        return;
    };
    print!("{}", parsed.content);
    // Footnote section: resolve each [[...]] link against the active
    // namespace (or just echo for foreign / external links).
    print_show_footnotes(ws, &parsed.links);
    println!();
}

pub(crate) fn command_show(
    ws: &Workspace,
    task_id: TaskId,
    show_attrs: bool,
    stable_id: bool,
    latest_commit: bool,
    raw: bool,
) -> Result<()> {
    let task = ws.task(task_id.resolve(ws.dir(), ws, TaskPickScope::Namespace)?)?;
    if stable_id {
        println!("{}", task.stable);
        return Ok(());
    }
    if latest_commit {
        let commits = ws.log_ref(&task.stable.refname())?;
        let commit = commits
            .first()
            .ok_or_else(|| errors::Error::Parse(format!("task {} has no commits", task.stable)))?;
        println!("{}", commit.oid);
        return Ok(());
    }
    if show_attrs {
        print_show_attrs(&task.attributes);
    }
    print_show_body(ws, &task.to_string(), show_mode(raw));
    Ok(())
}

fn show_mode(raw: bool) -> ShowMode {
    if raw { ShowMode::Raw } else { ShowMode::Rich }
}

fn render_internal_link(ws: &Workspace, id: Id) -> String {
    if let Ok(t) = ws.task(id.into()) {
        return format!("{id}: {}", t.title);
    }
    match ws.namespace() {
        Ok(ns) => format!("{id}: <not bound in '{ns}'>"),
        Err(e) => format!("{id}: <invalid namespace: {e}>"),
    }
}

fn render_link(ws: &Workspace, link: &task::ParsedLink) -> String {
    use task::ParsedLink::*;
    match link {
        Internal(id) => render_internal_link(ws, *id),
        Namespaced { namespace, id } => format!("{namespace}/{id}"),
        Foreign { prefix, id } => format!("{prefix}-{id} (foreign)"),
        External(url) => url.to_string(),
    }
}

fn render_follow_link(link: &task::ParsedLink) -> String {
    use task::ParsedLink::*;
    match link {
        Internal(id) => format!("[[{id}]]"),
        Namespaced { namespace, id } => format!("[[{namespace}/{id}]]"),
        Foreign { prefix, id } => format!("[[{prefix}-{id}]]"),
        External(url) => url.to_string(),
    }
}

fn taskid_from_id(id: Id) -> TaskId {
    TaskId::TskId(id)
}

#[derive(Clone, Copy)]
enum FollowAction {
    Show,
    Edit,
}

enum LinkChoice {
    Index(usize),
    Pick,
    List,
}

impl LinkChoice {
    fn from_args(link_index: Option<usize>, select: bool) -> Self {
        match (link_index, select) {
            (Some(n), _) => Self::Index(n),
            (None, true) => Self::Pick,
            (None, false) => Self::List,
        }
    }
}

fn pick_follow_index(links: &[task::ParsedLink]) -> Result<usize> {
    let lines: Vec<String> = links
        .iter()
        .enumerate()
        .map(|(i, link)| render_two_col_row(i + 1, render_follow_link(link)))
        .collect();
    let selected = fzf::select_raw(
        lines,
        [
            "--delimiter",
            "\t",
            "--with-nth",
            "1,2",
            "--nth",
            "1,2",
            "--prompt",
            "link> ",
        ],
    )?;
    Ok(selected
        .first()
        .and_then(|line| line.split('\t').next())
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or_else(|| {
            eprintln!("No link selected.");
            exit(1);
        }))
}

fn print_follow_links(links: &[task::ParsedLink]) {
    for (i, link) in links.iter().enumerate() {
        print_two_col_row(i + 1, render_follow_link(link));
    }
}

fn resolve_follow_index(links: &[task::ParsedLink], choice: LinkChoice) -> Result<Option<usize>> {
    match choice {
        LinkChoice::Index(n) => Ok(Some(n)),
        LinkChoice::Pick => Ok(Some(pick_follow_index(links)?)),
        LinkChoice::List => {
            print_follow_links(links);
            Ok(None)
        }
    }
}

fn open_namespaced_link(
    ws: &Workspace,
    namespace: &str,
    id: Id,
    action: FollowAction,
) -> Result<()> {
    if matches!(action, FollowAction::Edit) {
        eprintln!("Editing namespaced links is not supported.");
        exit(1);
    }
    let task = ws.task_in_namespace(namespace, id)?;
    let plain = task.to_string();
    match task::parse(&plain) {
        Some(parsed) => println!("{}", parsed.content),
        None => println!("{plain}"),
    }
    Ok(())
}

fn open_follow_link(ws: &Workspace, link: &task::ParsedLink, action: FollowAction) -> Result<()> {
    match link {
        task::ParsedLink::External(url) => open_detached(url.as_str()),
        task::ParsedLink::Internal(id) => match action {
            FollowAction::Edit => command_edit(ws, taskid_from_id(*id), None),
            FollowAction::Show => command_show(ws, taskid_from_id(*id), false, false, false, false),
        },
        task::ParsedLink::Namespaced { namespace, id } => {
            open_namespaced_link(ws, namespace, *id, action)
        }
        task::ParsedLink::Foreign { prefix, id } => Err(errors::Error::Parse(format!(
            "foreign link resolution is not supported in this storage backend: {prefix}-{id}"
        ))),
    }
}

pub(crate) fn command_follow(
    ws: &Workspace,
    task_id: TaskId,
    link_index: Option<usize>,
    select: bool,
    edit: bool,
) -> Result<()> {
    let task = ws.task(task_id.resolve(ws.dir(), ws, TaskPickScope::Namespace)?)?;
    let Some(parsed_task) = task::parse(&task.to_string()) else {
        eprintln!("Unable to parse any links from body.");
        exit(1);
    };
    if parsed_task.links.is_empty() {
        eprintln!("No links found in {}.", task.id);
        return Ok(());
    }
    let choice = LinkChoice::from_args(link_index, select);
    let Some(idx) = resolve_follow_index(&parsed_task.links, choice)? else {
        return Ok(());
    };
    if idx == 0 || idx > parsed_task.links.len() {
        eprintln!("Link index out of bounds.");
        exit(1);
    }
    open_follow_link(ws, &parsed_task.links[idx - 1], follow_action(edit))
}

fn follow_action(edit: bool) -> FollowAction {
    if edit {
        FollowAction::Edit
    } else {
        FollowAction::Show
    }
}

fn detached_program() -> (&'static str, &'static [&'static str]) {
    #[cfg(target_os = "macos")]
    return ("open", &[]);
    #[cfg(target_os = "windows")]
    return ("cmd", &["/C", "start", ""]);
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    return ("xdg-open", &[]);
}

fn open_detached(target: &str) -> Result<()> {
    let (program, prefix) = detached_program();
    Command::new(program)
        .args(prefix)
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

fn resolve_body_arg(body: String) -> Result<String> {
    if body == "-" {
        read_stdin_string()
    } else {
        Ok(body)
    }
}

pub(crate) fn command_edit(ws: &Workspace, task_id: TaskId, body: Option<String>) -> Result<()> {
    let mut task = ws.task(task_id.resolve(ws.dir(), ws, TaskPickScope::Namespace)?)?;
    if let Some(body) = body {
        task.body = resolve_body_arg(body)?;
        return save_edited_task(ws, &task);
    }

    let new_content = edit_task_text(format!("{}\n\n{}", task.title.trim(), task.body.trim()))?;
    if let Some((title, body)) = new_content.split_once('\n') {
        task.title = title.replace(['\n', '\r'], " ");
        task.body = body.trim_start_matches('\n').to_string();
        save_edited_task(ws, &task)?;
    }
    Ok(())
}

fn save_edited_task(ws: &Workspace, task: &workspace::Task) -> Result<()> {
    let outcome = ws.save_task_with_outcome(task)?;
    for dependency in outcome.created_dependencies {
        eprintln!(
            "Created blocking task {}\t{}",
            dependency.task_ref, dependency.title
        );
    }
    Ok(())
}

pub(crate) fn command_drop(ws: &Workspace, task_id: TaskId, closed_on_commit: bool) -> Result<()> {
    let identifier = task_id.resolve(ws.dir(), ws, TaskPickScope::ActiveQueue)?;
    let dropped = if closed_on_commit {
        let closed_on = ws.head_commit()?;
        ws.drop_with_closed_on(identifier, Some(closed_on))?
    } else {
        ws.drop(identifier)?
    };
    if let Some(id) = dropped {
        println!("Dropped {id}");
        Ok(())
    } else {
        eprintln!("No task to drop.");
        exit(1);
    }
}

pub(crate) fn command_abandon(ws: &Workspace, task_id: TaskId) -> Result<()> {
    let id = ws.abandon(task_id.resolve(ws.dir(), ws, TaskPickScope::ActiveQueue)?)?;
    println!("Abandoned {id}");
    Ok(())
}

pub(crate) fn command_prioritize(ws: &Workspace, task_id: TaskId) -> Result<()> {
    ws.prioritize(task_id.resolve_or_pick(ws.dir(), ws, TaskPickScope::ActiveQueue, false)?)
}

pub(crate) fn command_deprioritize(ws: &Workspace, task_id: TaskId) -> Result<()> {
    ws.deprioritize(task_id.resolve(ws.dir(), ws, TaskPickScope::ActiveQueue)?)
}

pub(crate) fn command_share(ws: &Workspace, target: String, task_id: TaskId) -> Result<()> {
    let h = ws.share(
        task_id.resolve(ws.dir(), ws, TaskPickScope::Namespace)?,
        &target,
    )?;
    println!("Shared as {target}/tsk-{h}");
    Ok(())
}

pub(crate) fn command_assign(
    ws: &Workspace,
    target: Option<String>,
    task_id: TaskId,
    remote: Option<String>,
) -> Result<()> {
    let target = match target {
        Some(t) => t,
        None => pick_assign_target(ws)?,
    };
    let (key, stable) = ws.assign_to_queue(
        task_id.resolve(ws.dir(), ws, TaskPickScope::ActiveQueue)?,
        &target,
    )?;
    println!("Assigned to {target} as {key}");
    auto_push_refs(ws, remote, ws.refs_for_assign_out(&target, &stable)?)?;
    Ok(())
}

fn pick_assign_target(ws: &Workspace) -> Result<String> {
    let cur = ws.queue()?;
    let candidates: Vec<String> = ws
        .list_queues()?
        .into_iter()
        .filter(|q| q != &cur)
        .collect();
    if candidates.is_empty() {
        return Err(errors::Error::Parse("No other queues to assign to".into()));
    }
    fzf::select::<_, String, _>(candidates, ["--prompt=assign to> "])?
        .ok_or_else(|| errors::Error::Parse("No queue selected".into()))
}

pub(crate) fn command_pull(ws: &Workspace, source: String, task_id: TaskId) -> Result<()> {
    // For pull, the task id is interpreted in the source queue's namespace
    // mapping context. Simplification: require the caller to use -T <stable>
    // form via human id in active namespace. For v1 we just resolve in
    // active namespace; sharing first lets the user reference foreign tasks.
    let identifier =
        task_id.resolve_or_pick(ws.dir(), ws, TaskPickScope::Queue(source.clone()), false)?;
    let id = ws.pull_from_queue(&source, identifier)?;
    println!("Pulled {id}");
    Ok(())
}

pub(crate) fn command_inbox(ws: &Workspace, remote: Option<String>, headers: bool) -> Result<()> {
    if let Some(r) = effective_remote(ws, remote)? {
        let refs = ws.refs_for_inbox_pull()?;
        let _ = ws.git_fetch_refs(&r, &refs);
    }
    let inbox = ws.list_inbox()?;
    if inbox.is_empty() {
        println!("*Empty*");
        return Ok(());
    }
    if headers {
        print_header(&["key", "source", "title"]);
    }
    for item in inbox {
        print_inbox_row(&item);
    }
    Ok(())
}

fn pick_inbox_key(ws: &Workspace, key: Option<String>) -> Result<String> {
    if let Some(k) = key {
        return Ok(k);
    }
    Ok(ws
        .list_inbox()?
        .into_iter()
        .next()
        .ok_or_else(|| errors::Error::Parse("Inbox is empty".into()))?
        .key)
}

fn accept_unassigned(
    ws: &Workspace,
    key: Option<String>,
    task_id: TaskId,
    remote: Option<String>,
) -> Result<()> {
    if key.is_some() {
        return Err(errors::Error::Parse(
            "accept takes either an inbox key or a task id, not both".into(),
        ));
    }
    let (id, stable) =
        ws.accept_unassigned(task_id.resolve(ws.dir(), ws, TaskPickScope::Namespace)?)?;
    println!("Accepted {id}");
    auto_push_refs(ws, remote, ws.refs_for_accept_unassigned(&stable)?)
}

pub(crate) fn command_accept(
    ws: &Workspace,
    key: Option<String>,
    task_id: TaskId,
    remote: Option<String>,
) -> Result<()> {
    if !task_id.is_empty() {
        return accept_unassigned(ws, key, task_id, remote);
    }
    let key = pick_inbox_key(ws, key)?;
    let id = ws.accept_inbox(&key)?;
    println!("Accepted as {id}");
    auto_push_refs(ws, remote, ws.refs_for_accept_inbox()?)
}

pub(crate) fn command_reject(
    ws: &Workspace,
    key: Option<String>,
    remote: Option<String>,
) -> Result<()> {
    let key = pick_inbox_key(ws, key)?;
    let Some(source) = ws.reject_inbox(&key)? else {
        println!("Rejected {key}");
        return Ok(());
    };
    println!("Rejected {key} (returned to '{source}' inbox)");
    auto_push_refs(ws, remote, ws.refs_for_reject_inbox(source)?)?;
    Ok(())
}

fn append_all_ids(ws: &Workspace, out: &mut Vec<TaskIdentifier>) -> Result<()> {
    for entry in ws.list_namespace_tasks(&ws.namespace()?)? {
        out.push(TaskIdentifier::Id(entry.id));
    }
    Ok(())
}

fn append_where_ids(ws: &Workspace, spec: &str, out: &mut Vec<TaskIdentifier>) -> Result<()> {
    let (key, value) = spec
        .split_once('=')
        .ok_or_else(|| errors::Error::Parse("expected --where KEY=VALUE".into()))?;
    for (id, _stable, _title) in ws.find_by_property(key, Some(value))? {
        out.push(TaskIdentifier::Id(id));
    }
    Ok(())
}

fn collect_export_ids(
    ws: &Workspace,
    ids: Vec<Id>,
    where_: Option<String>,
    all: bool,
) -> Result<Vec<TaskIdentifier>> {
    let mut identifiers: Vec<TaskIdentifier> = ids.into_iter().map(Into::into).collect();
    if all {
        append_all_ids(ws, &mut identifiers)?;
    }
    if let Some(spec) = where_ {
        append_where_ids(ws, &spec, &mut identifiers)?;
    }
    if identifiers.is_empty() {
        // Interactive fallback: fzf single-pick.
        identifiers.push(TaskId::default().resolve_or_pick(
            ws.dir(),
            ws,
            TaskPickScope::Namespace,
            false,
        )?);
    }
    Ok(identifiers)
}

fn dedupe_identifiers(identifiers: Vec<TaskIdentifier>) -> Vec<TaskIdentifier> {
    let mut seen: HashSet<u32> = HashSet::new();
    identifiers
        .into_iter()
        .filter(|i| !matches!(i, TaskIdentifier::Id(id) if !seen.insert(id.0)))
        .collect()
}

pub(crate) fn command_export(
    ws: &Workspace,
    ids: Vec<Id>,
    where_: Option<String>,
    all: bool,
    bind: bool,
) -> Result<()> {
    let identifiers = dedupe_identifiers(collect_export_ids(ws, ids, where_, all)?);
    let mbox = ws.export_tasks(&identifiers, bind)?;
    print!("{mbox}");
    Ok(())
}

pub(crate) fn command_import(ws: &Workspace, bind: bool) -> Result<()> {
    let buf = read_stdin_string()?;
    let outcomes = ws.import_task(&buf, bind)?;
    for res in &outcomes {
        let bound = if let Some(id) = res.bound_human {
            format!(" bound as {}-{}", ws.namespace()?, id)
        } else {
            String::new()
        };
        println!(
            "Imported {} commit(s) for task {}{bound}",
            res.commits_imported, res.stable
        );
    }
    Ok(())
}

fn or_active(name: Option<String>, fallback: impl FnOnce() -> Result<String>) -> Result<String> {
    match name {
        Some(n) => Ok(n),
        None => fallback(),
    }
}

fn resolve_log_commits(ws: &Workspace, target: LogTarget) -> Result<Vec<LogCommit>> {
    match target {
        LogTarget::Task { task_id } => {
            ws.log_task(task_id.resolve(ws.dir(), ws, TaskPickScope::Namespace)?)
        }
        LogTarget::Namespace { name } => ws.log_namespace(&or_active(name, || ws.namespace())?),
        LogTarget::Queue { name } => ws.log_queue(&or_active(name, || ws.queue())?),
        LogTarget::Hooks => ws.log_hooks(),
    }
}

pub(crate) fn command_log(ws: &Workspace, target: LogTarget) -> Result<()> {
    for commit in resolve_log_commits(ws, target)? {
        print_log_row(&commit);
    }
    Ok(())
}

fn print_prop_entry(key: &str, values: &[String]) {
    if values.is_empty() {
        println!("{key}");
        return;
    }
    for value in values {
        print_key_value_row(key, value);
    }
}

fn prop_list(ws: &Workspace, task_id: TaskId, headers: bool) -> Result<()> {
    let task = ws.task(task_id.resolve(ws.dir(), ws, TaskPickScope::Namespace)?)?;
    if headers && !task.attributes.is_empty() {
        print_header(&["key", "value"]);
    }
    for (key, values) in &task.attributes {
        print_prop_entry(key, values);
    }
    Ok(())
}

fn prop_get(ws: &Workspace, task_id: TaskId, key: &str) -> Result<()> {
    let task = ws.task(task_id.resolve(ws.dir(), ws, TaskPickScope::Namespace)?)?;
    let values = task
        .attributes
        .get(key)
        .ok_or_else(|| errors::Error::Parse(format!("Task {} has no property '{key}'", task.id)))?;
    print_lines(values);
    Ok(())
}

fn prop_keys(ws: &Workspace, task_id: TaskId, headers: bool) -> Result<()> {
    let task = ws.task(task_id.resolve(ws.dir(), ws, TaskPickScope::Namespace)?)?;
    if headers && !task.attributes.is_empty() {
        print_header(&["key"]);
    }
    print_lines(task.attributes.keys());
    Ok(())
}

fn prop_values(ws: &Workspace, key: &str, headers: bool) -> Result<()> {
    let values = ws.property_values(key)?;
    if headers && !values.is_empty() {
        print_header(&["value"]);
    }
    print_lines(values);
    Ok(())
}

fn pick_prop_key(ws: &Workspace, key: Option<String>) -> Result<String> {
    if let Some(k) = key {
        return Ok(k);
    }
    fzf::select::<_, String, _>(ws.property_keys()?, ["--prompt=key> "])?
        .ok_or_else(|| errors::Error::Parse("No key selected".into()))
}

fn pick_prop_value(ws: &Workspace, key: &str, value: Option<String>) -> Result<Option<String>> {
    match value {
        Some(v) if v == "<any>" => Ok(None),
        Some(v) => Ok(Some(v)),
        None => {
            let mut choices = ws.property_values(key)?;
            choices.insert(0, "<any>".to_string());
            let picked = fzf::select::<_, String, _>(choices, ["--prompt=value> "])?
                .ok_or_else(|| errors::Error::Parse("No value selected".into()))?;
            Ok((picked != "<any>").then_some(picked))
        }
    }
}

fn prop_find(
    ws: &Workspace,
    key: Option<String>,
    value: Option<String>,
    headers: bool,
) -> Result<()> {
    let key = pick_prop_key(ws, key)?;
    let value = pick_prop_value(ws, &key, value)?;
    let matches = ws.find_by_property(&key, value.as_deref())?;
    if headers && !matches.is_empty() {
        print_header(&["id", "title"]);
    }
    for (id, _stable, title) in matches {
        print_two_col_row(id, title);
    }
    Ok(())
}

fn prop_mutate(ws: &Workspace, action: PropAction) -> Result<()> {
    match action {
        PropAction::Add {
            task_id,
            key,
            value,
        } => ws.add_property_value(
            task_id.resolve(ws.dir(), ws, TaskPickScope::Namespace)?,
            &key,
            &value,
        ),
        PropAction::Set {
            task_id,
            key,
            values,
        } => ws.set_property(
            task_id.resolve(ws.dir(), ws, TaskPickScope::Namespace)?,
            &key,
            values,
        ),
        PropAction::Unset {
            task_id,
            key,
            value,
        } => ws.unset_property(
            task_id.resolve(ws.dir(), ws, TaskPickScope::Namespace)?,
            &key,
            value.as_deref(),
        ),
        _ => unreachable!("only property mutations reach prop_mutate"),
    }
}

fn prop_query(ws: &Workspace, action: PropAction, headers: bool) -> Result<()> {
    match action {
        PropAction::List { task_id } => prop_list(ws, task_id, headers),
        PropAction::Get { task_id, key } => prop_get(ws, task_id, &key),
        PropAction::Keys { task_id } => prop_keys(ws, task_id, headers),
        PropAction::Values { key } => prop_values(ws, &key, headers),
        PropAction::Find { key, value } => prop_find(ws, key, value, headers),
        _ => unreachable!("only property queries reach prop_query"),
    }
}

pub(crate) fn command_prop(ws: &Workspace, action: PropAction, headers: bool) -> Result<()> {
    match action {
        PropAction::Add { .. } | PropAction::Set { .. } | PropAction::Unset { .. } => {
            prop_mutate(ws, action)
        }
        other => prop_query(ws, other, headers),
    }
}

fn print_lines<I: std::fmt::Display>(items: impl IntoIterator<Item = I>) {
    for i in items {
        println!("{i}");
    }
}

#[derive(Clone, Copy)]
enum NsListMode {
    NamesOnly,
    WithHead,
}

fn print_ns_rows(ws: &Workspace, namespaces: Vec<String>, mode: NsListMode) -> Result<()> {
    if matches!(mode, NsListMode::NamesOnly) {
        print_lines(namespaces);
        return Ok(());
    }
    for name in namespaces {
        print_key_value_row(&name, ws.namespace_head_commit(&name)?);
    }
    Ok(())
}

fn ns_list(ws: &Workspace, mode: NsListMode, headers: bool) -> Result<()> {
    let namespaces = ws.list_namespaces()?;
    if headers && !namespaces.is_empty() {
        match mode {
            NsListMode::WithHead => print_header(&["namespace", "head"]),
            NsListMode::NamesOnly => print_header(&["namespace"]),
        }
    }
    print_ns_rows(ws, namespaces, mode)
}

fn ns_current(ws: &Workspace, mode: NsListMode) -> Result<()> {
    let name = ws.namespace()?;
    match mode {
        NsListMode::WithHead => println!("{}", ws.namespace_head_commit(&name)?),
        NsListMode::NamesOnly => println!("{name}"),
    }
    Ok(())
}

fn print_ns_task_body(
    ws: &Workspace,
    target: &str,
    entry: &workspace::TaskRow,
    index: usize,
) -> Result<()> {
    if index > 0 {
        println!();
    }
    let task = ws.task_in_namespace(target, entry.id)?;
    println!("{} {}", entry.id, entry.title);
    print_indented_block(&task.body);
    Ok(())
}

fn ns_tasks(ws: &Workspace, body: bool, name: Option<String>, headers: bool) -> Result<()> {
    let target = or_active(name, || ws.namespace())?;
    let entries = ws.list_namespace_tasks(&target)?;
    if headers && !body && !entries.is_empty() {
        print_header(&["id", "title"]);
    }
    for (i, entry) in entries.into_iter().enumerate() {
        if body {
            print_ns_task_body(ws, &target, &entry, i)?;
        } else {
            print_two_col_row(entry.id, entry.title);
        }
    }
    Ok(())
}

fn ns_props(ws: &Workspace, name: Option<String>, headers: bool) -> Result<()> {
    let target = or_active(name, || ws.namespace())?;
    let keys = ws.namespace_property_keys(&target)?;
    if headers && !keys.is_empty() {
        print_header(&["key"]);
    }
    print_lines(keys);
    Ok(())
}

fn ns_list_mode(head: bool) -> NsListMode {
    if head {
        NsListMode::WithHead
    } else {
        NsListMode::NamesOnly
    }
}

pub(crate) fn command_namespace(
    ws: &Workspace,
    action: NamespaceAction,
    headers: bool,
) -> Result<()> {
    match action {
        NamespaceAction::List { head } => ns_list(ws, ns_list_mode(head), headers),
        NamespaceAction::Current { head } => ns_current(ws, ns_list_mode(head)),
        NamespaceAction::Switch { name } => resolve_and_switch_namespace(ws, name),
        NamespaceAction::Tasks { body, name } => ns_tasks(ws, body, name, headers),
        NamespaceAction::Props { name } => ns_props(ws, name, headers),
    }
}

pub(crate) fn command_remote(ws: &Workspace, action: RemoteAction) -> Result<()> {
    match action {
        RemoteAction::Default => println!("{}", ws.default_remote()?),
        RemoteAction::SetDefault { name } => {
            ws.set_default_remote(&name)?;
            println!("Default remote set to '{name}'");
        }
    }
    Ok(())
}

fn queue_list(ws: &Workspace, headers: bool) -> Result<()> {
    let queues = ws.list_queues()?;
    if headers && !queues.is_empty() {
        print_header(&["queue"]);
    }
    print_lines(queues);
    Ok(())
}

fn queue_create(ws: &Workspace, name: &str, can_pull: bool) -> Result<()> {
    ws.create_queue(name, Some(can_pull))?;
    println!("Created queue '{name}' (can-pull={can_pull})");
    Ok(())
}

fn queue_can_pull(ws: &Workspace, name: &str, can_pull: &str) -> Result<()> {
    let can_pull = parse_bool_arg(can_pull, "can-pull")?;
    ws.set_queue_can_pull(name, can_pull)?;
    println!("Set queue '{name}' can-pull={can_pull}");
    Ok(())
}

fn queue_delete(ws: &Workspace, name: &str, remote: Option<String>) -> Result<()> {
    let deleted = ws.delete_queue(name)?;
    if !deleted {
        println!("Queue '{name}' did not exist");
        return Ok(());
    }
    println!("Deleted queue '{name}'");
    if let Some(remote_arg) = remote
        && let Some(r) = effective_remote(ws, Some(remote_arg))?
    {
        ws.git_delete_queue(&r, name)?;
    }
    Ok(())
}

pub(crate) fn command_queue(ws: &Workspace, action: QueueAction, headers: bool) -> Result<()> {
    match action {
        QueueAction::List => queue_list(ws, headers),
        QueueAction::Current => {
            println!("{}", ws.queue()?);
            Ok(())
        }
        QueueAction::Create { name, can_pull } => queue_create(ws, &name, can_pull),
        QueueAction::CanPull { name, can_pull } => queue_can_pull(ws, &name, &can_pull),
        QueueAction::Delete { name, remote } => queue_delete(ws, &name, remote),
        QueueAction::Switch { name } => resolve_and_switch_queue(ws, name),
    }
}

fn parse_bool_arg(value: &str, label: &str) -> Result<bool> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(errors::Error::Parse(format!(
            "{label} must be 'true' or 'false'"
        ))),
    }
}

fn switch_ns_target(ws: &Workspace, target: &str) -> Result<()> {
    ws.switch_namespace(target)?;
    println!("Switched to namespace '{target}'");
    Ok(())
}

pub(crate) fn resolve_and_switch_namespace(ws: &Workspace, name: Option<String>) -> Result<()> {
    if let Some(target) = name {
        return switch_ns_target(ws, &target);
    }
    let target = pick_with_new(&ws.list_namespaces()?, &ws.namespace()?, "namespace")?;
    switch_ns_target(ws, &target)
}

fn pick_or_create_queue(ws: &Workspace) -> Result<String> {
    let picked = pick_with_new(&ws.list_queues()?, &ws.queue()?, "queue")?;
    if !ws.list_queues()?.iter().any(|q| q == &picked) {
        ws.create_queue(&picked, None)?;
    }
    Ok(picked)
}

fn switch_queue_target(ws: &Workspace, target: &str) -> Result<()> {
    ws.switch_queue(target)?;
    println!("Switched to queue '{target}'");
    Ok(())
}

fn resolve_and_switch_queue(ws: &Workspace, name: Option<String>) -> Result<()> {
    if let Some(target) = name {
        return switch_queue_target(ws, &target);
    }
    let target = pick_or_create_queue(ws)?;
    switch_queue_target(ws, &target)
}

fn pick_with_new(existing: &[String], current: &str, label: &str) -> Result<String> {
    let entries = picker_entries(existing, current);
    let picked = fzf::select::<_, String, _>(entries, [format!("--prompt={label}> ")])?
        .ok_or_else(|| errors::Error::Parse(format!("No {label} selected")))?;
    let picked = strip_picker_marker(&picked);
    if picked == NEW_NS_SENTINEL {
        let name = prompt_line(&format!("New {label} name: "))?;
        if name.is_empty() {
            return Err(errors::Error::Parse(format!("Empty {label} name")));
        }
        Ok(name)
    } else {
        Ok(picked.to_string())
    }
}

/// Build the fzf input lines: every existing entry (active marked with
/// `* `, others with `  `) plus a trailing `<new>` sentinel for creating
/// one on the fly. The active entry is always present even when no refs
/// have been written yet.
fn picker_entries(existing: &[String], current: &str) -> Vec<String> {
    let mut entries: Vec<String> = existing
        .iter()
        .map(|n| {
            if n == current {
                format!("* {n}")
            } else {
                format!("  {n}")
            }
        })
        .collect();
    if !existing.iter().any(|n| n == current) {
        entries.insert(0, format!("* {current}"));
    }
    entries.push(NEW_NS_SENTINEL.to_string());
    entries
}

fn strip_picker_marker(s: &str) -> &str {
    s.strip_prefix("* ")
        .or_else(|| s.strip_prefix("  "))
        .unwrap_or(s)
}

fn prompt_line(prompt: &str) -> Result<String> {
    eprint!("{prompt}");
    io::stderr().flush()?;
    let mut s = String::new();
    io::stdin().read_line(&mut s)?;
    Ok(s.trim_end_matches(['\n', '\r']).to_string())
}

fn read_hook_script(file: Option<String>, initial: &str) -> Result<Vec<u8>> {
    let bytes = match file {
        Some(path) if path == "-" => {
            let mut buf = Vec::new();
            io::stdin().read_to_end(&mut buf)?;
            buf
        }
        Some(path) => std::fs::read(&path)?,
        None => open_editor(initial)?.into_bytes(),
    };
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Err(errors::Error::Parse("Hook script is empty; aborted".into()));
    }
    Ok(bytes)
}

fn hook_list(ws: &Workspace, headers: bool) -> Result<()> {
    let entries = ws.list_hooks()?;
    if entries.is_empty() {
        println!("*No hooks*");
        return Ok(());
    }
    if headers {
        print_header(&["hook", "trust", "blob"]);
    }
    for entry in entries {
        let oid = entry.oid.to_string();
        let short = &oid[..oid.len().min(12)];
        println!("{}\t{}\t{short}", entry.id, entry.trust);
    }
    Ok(())
}

fn hook_show(ws: &Workspace, hook: &str) -> Result<()> {
    let id = HookId::parse(hook)?;
    let bytes = ws
        .read_hook(&id)?
        .ok_or_else(|| errors::Error::Parse(format!("Hook '{id}' not found")))?;
    io::stdout().write_all(&bytes)?;
    Ok(())
}

fn hook_create(ws: &Workspace, hook: &str, file: Option<String>) -> Result<()> {
    let id = HookId::parse(hook)?;
    if ws.read_hook(&id)?.is_some() {
        return Err(errors::Error::Parse(format!(
            "Hook '{id}' already exists. Use `tsk hook edit {id}` to modify it."
        )));
    }
    let template = hooks::default_template(&id);
    let script = read_hook_script(file, &template)?;
    ws.create_hook(&id, &script)?;
    println!("Created and trusted hook {id}");
    Ok(())
}

fn hook_edit(ws: &Workspace, hook: &str, file: Option<String>) -> Result<()> {
    let id = HookId::parse(hook)?;
    let current = ws.read_hook(&id)?.ok_or_else(|| {
        errors::Error::Parse(format!(
            "Hook '{id}' does not exist. Use `tsk hook create {id}` first."
        ))
    })?;
    let current_text = String::from_utf8_lossy(&current);
    let script = read_hook_script(file, &current_text)?;
    ws.edit_hook(&id, &script)?;
    println!("Updated and trusted hook {id}");
    Ok(())
}

fn hook_delete(ws: &Workspace, hook: &str) -> Result<()> {
    let id = HookId::parse(hook)?;
    if ws.delete_hook(&id)? {
        println!("Deleted hook {id}");
    } else {
        println!("Hook {id} not found");
    }
    Ok(())
}

fn hook_trust(ws: &Workspace, hook: &str) -> Result<()> {
    let id = HookId::parse(hook)?;
    ws.trust_hook(&id)?;
    println!("Trusted hook {id}");
    Ok(())
}

fn hook_untrust(ws: &Workspace, hook: &str) -> Result<()> {
    let id = HookId::parse(hook)?;
    if ws.untrust_hook(&id)? {
        println!("Untrusted hook {id}");
    } else {
        println!("Hook {id} was not trusted");
    }
    Ok(())
}

pub(crate) fn command_hook(ws: &Workspace, action: HookAction, headers: bool) -> Result<()> {
    match action {
        HookAction::List => hook_list(ws, headers),
        HookAction::Show { hook } => hook_show(ws, &hook),
        HookAction::Create { hook, file } => hook_create(ws, &hook, file),
        HookAction::Edit { hook, file } => hook_edit(ws, &hook, file),
        HookAction::Delete { hook } => hook_delete(ws, &hook),
        HookAction::Trust { hook } => hook_trust(ws, &hook),
        HookAction::Untrust { hook } => hook_untrust(ws, &hook),
    }
}
