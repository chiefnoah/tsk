use crate::errors::Result;
use crate::id::Id;
use crate::object::StableId;
use crate::page::{EntryCount, Page, PageNumber};
use crate::presentation::format_unix;
use crate::properties::CLOSED_ON_KEY;
use crate::task_link::{self, Target};
use crate::workspace::commit::{ChangeLine, CommitLookup, FileChange, Hunk, LineKind};
use crate::workspace::task_page::TaskReader;
use crate::workspace::{Access, LogCommit, Workspace};
use clap::{Args, Parser};
use pulldown_cmark::{CowStr, Event, Options, Parser as MarkdownParser, html};
use std::collections::BTreeSet;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use url::{Url, form_urlencoded};

const MISSING_TASK_TITLE: &str = "<missing>";
const MAX_REQUEST_LINE_BYTES: u64 = 8192;

#[derive(Args, Clone)]
pub struct ServeArgs {
    /// Address to bind.
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    /// Port to bind.
    #[arg(short, long, default_value_t = 7935)]
    port: u16,
}

#[derive(Parser)]
#[command(version, about = "Host a read-only HTTP browser for tsk")]
struct ServeCli {
    /// Override the tsk root directory.
    #[arg(short = 'C', env = "TSK_ROOT", value_name = "DIR")]
    dir: Option<PathBuf>,
    #[command(flatten)]
    args: ServeArgs,
}

pub fn run() -> Result<()> {
    let cli = ServeCli::parse();
    let dir = cli.dir.unwrap_or(std::env::current_dir()?);
    serve(Workspace::from_path(dir, Access::Read)?, cli.args)
}

pub fn serve(ws: Workspace, args: ServeArgs) -> Result<()> {
    let bind = format!("{}:{}", args.host, args.port);
    let listener = TcpListener::bind(&bind)?;
    eprintln!("Serving tsk read-only browser at http://{bind}/");
    for stream in listener.incoming() {
        accept_stream(&ws, stream);
    }
    Ok(())
}

fn accept_stream(ws: &Workspace, stream: std::io::Result<TcpStream>) {
    match stream {
        Ok(stream) => serve_stream(ws, stream),
        Err(err) => eprintln!("connection failed: {err}"),
    }
}

fn serve_stream(ws: &Workspace, stream: TcpStream) {
    if let Err(err) = handle_connection(ws, stream) {
        eprintln!("request failed: {err}");
    }
}

#[derive(Clone, Copy)]
enum HttpMethod {
    Get,
    Head,
}

fn parse_http_method(method: &str) -> Option<HttpMethod> {
    match method {
        "GET" => Some(HttpMethod::Get),
        "HEAD" => Some(HttpMethod::Head),
        _ => None,
    }
}

fn read_request_line(stream: &TcpStream) -> Result<Option<String>> {
    let limited = Read::take(stream, MAX_REQUEST_LINE_BYTES);
    let Some(bytes) = std::io::BufReader::new(limited).split(b'\n').next() else {
        return Ok(None);
    };
    let bytes = bytes?;
    let line = String::from_utf8_lossy(&bytes);
    Ok(Some(line.trim_end_matches('\r').to_owned()))
}

fn send_rendered(
    stream: &mut TcpStream,
    rendered: Result<Rendered>,
    http_method: HttpMethod,
) -> Result<()> {
    let body = match rendered {
        Ok(Rendered::Html(html)) => {
            return write_response(
                stream,
                200,
                "OK",
                "text/html; charset=utf-8",
                &html,
                http_method,
            );
        }
        Ok(Rendered::Redirect(location)) => {
            return write_redirect(stream, &location, http_method);
        }
        Ok(Rendered::NotFound(message)) => message,
        Err(err) => format!("{err}\n"),
    };
    write_response(
        stream,
        404,
        "Not Found",
        "text/plain; charset=utf-8",
        &body,
        http_method,
    )
}

fn parse_request_line(line: &str) -> (&str, &str) {
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    (method, target)
}

fn handle_connection(ws: &Workspace, mut stream: TcpStream) -> Result<()> {
    let Some(line) = read_request_line(&stream)? else {
        return Ok(());
    };
    let (method, target) = parse_request_line(&line);
    let Some(http_method) = parse_http_method(method) else {
        return write_response(
            &mut stream,
            405,
            "Method Not Allowed",
            "text/plain; charset=utf-8",
            "read-only server supports GET and HEAD\n",
            HttpMethod::Get,
        );
    };
    send_rendered(&mut stream, render_path(ws, target), http_method)
}

enum Rendered {
    Html(String),
    Redirect(String),
    NotFound(String),
}

fn render_collection_path(ws: &Workspace, parts: &[&str], page: usize) -> Option<Result<Rendered>> {
    match parts {
        ["queues"] => Some(render_queues(ws).map(Rendered::Html)),
        ["queues", name, "log"] => Some(render_queue_log(ws, name, page).map(Rendered::Html)),
        ["queues", name] => Some(render_queue(ws, name, page).map(Rendered::Html)),
        ["namespaces"] => Some(render_namespaces(ws).map(Rendered::Html)),
        ["namespaces", name, "log"] => {
            Some(render_namespace_log(ws, name, page).map(Rendered::Html))
        }
        ["namespaces", name] => Some(render_namespace(ws, name, page).map(Rendered::Html)),
        _ => None,
    }
}

fn render_detail_path(ws: &Workspace, parts: &[&str], page: usize) -> Result<Rendered> {
    match parts {
        ["commits", oid] => render_commit(ws, oid).map(Rendered::Html),
        ["properties"] => render_properties(ws, page).map(Rendered::Html),
        ["properties", key] => render_property(ws, key, page).map(Rendered::Html),
        ["tasks", stable, "log"] => render_task_log(ws, stable, page).map(Rendered::Html),
        ["tasks", stable] => render_task(ws, stable).map(Rendered::Html),
        _ => Ok(Rendered::NotFound("not found\n".to_string())),
    }
}

fn render_path(ws: &Workspace, target: &str) -> Result<Rendered> {
    let page = page_from_target(target);
    let path = target.split('?').next().unwrap_or("/");
    let path = path.trim_end_matches('/').trim_start_matches('/');
    if path.is_empty() {
        return Ok(Rendered::Redirect(format!("/queues/{}", ws.queue()?)));
    }
    let parts: Vec<&str> = path.split('/').collect();
    if let Some(result) = render_collection_path(ws, parts.as_slice(), page) {
        return result;
    }
    render_detail_path(ws, parts.as_slice(), page)
}

fn render_nav_item(section: &str, name: &str, active: &str) -> String {
    let marker = if name == active {
        " <small>active</small>"
    } else {
        ""
    };
    format!(
        "<li><a href=\"/{section}/{0}\">{0}</a>{marker}</li>",
        h(name)
    )
}

fn render_queues(ws: &Workspace) -> Result<String> {
    let mut names = ws.list_queues()?;
    let active_queue = ws.queue()?;
    include_current(&mut names, &active_queue);
    let items: String = names
        .into_iter()
        .map(|name| render_nav_item("queues", &name, &active_queue))
        .collect();
    page(ws, "Queues", &format!("<h1>Queues</h1><ul>{items}</ul>"))
}

fn render_queue(ws: &Workspace, name: &str, page_num: usize) -> Result<String> {
    let queue = ws.queue_page(name, page_num)?;
    let start = queue.window.range.start;
    let rows: String = queue
        .rows
        .into_iter()
        .enumerate()
        .map(|(offset, row)| {
            table_row([
                (start + offset + 1).to_string(),
                binding_links(&row.bindings),
                task_title_link(&row.task.stable, row.task.title.as_deref()),
                task_commit_link(&row.task.stable, row.task.commit.as_deref()),
            ])
        })
        .collect();
    let rows = if rows.is_empty() {
        empty_table_row(4, "No tasks")
    } else {
        rows
    };
    let inbox = if queue.inbox.is_empty() {
        "<p><em>Inbox empty</em></p>".to_string()
    } else {
        let items: String = queue
            .inbox
            .into_iter()
            .map(|item| {
                format!(
                    "<li>{}: {}</li>",
                    h(&item.key),
                    task_title_link(&item.stable, item.title.as_deref())
                )
            })
            .collect();
        format!("<ul>{items}</ul>")
    };
    let pagination = pagination_nav(&format!("/queues/{}", h(name)), &queue.window);
    page(
        ws,
        &format!("Queue {name}"),
        &format!(
            "<h1>Queue {}</h1><p><a href=\"/queues/{}/log\">Log</a></p>\
             <p>can-pull: <code>{}</code></p>\
             {pagination}\
             <table><thead><tr><th>#</th><th>Binding</th><th>Title</th><th>Stable</th></tr></thead><tbody>{rows}</tbody></table>\
             {pagination}\
             <h2>Inbox</h2>{inbox}",
            h(name),
            h(name),
            queue.can_pull
        ),
    )
}

fn render_queue_log(ws: &Workspace, name: &str, page: usize) -> Result<String> {
    render_log_page(
        ws,
        &format!("Queue {name} Log"),
        &format!("Queue {} Log", h(name)),
        (
            &format!("/queues/{}", h(name)),
            &format!("Queue {}", h(name)),
        ),
        &format!("/queues/{}/log", h(name)),
        ws.queue_page_log(name)?,
        page,
    )
}

fn render_namespaces(ws: &Workspace) -> Result<String> {
    let mut names = ws.list_namespaces()?;
    let active_namespace = ws.namespace()?;
    include_current(&mut names, &active_namespace);
    let items: String = names
        .into_iter()
        .map(|name| render_nav_item("namespaces", &name, &active_namespace))
        .collect();
    page(
        ws,
        "Namespaces",
        &format!("<h1>Namespaces</h1><ul>{items}</ul>"),
    )
}

fn render_namespace(ws: &Workspace, name: &str, page_num: usize) -> Result<String> {
    let (window, bindings) = ws.namespace_page(name, page_num)?;
    let rows: String = bindings
        .into_iter()
        .map(|row| {
            table_row([
                format!("{}-{} ", h(name), row.human.0),
                task_title_link(&row.task.stable, row.task.title.as_deref()),
                task_commit_link(&row.task.stable, row.task.commit.as_deref()),
            ])
        })
        .collect();
    let rows = if rows.is_empty() {
        empty_table_row(3, "No tasks")
    } else {
        rows
    };
    let pagination = pagination_nav(&format!("/namespaces/{}", h(name)), &window);
    page(
        ws,
        &format!("Namespace {name}"),
        &format!(
            "<h1>Namespace {}</h1><p><a href=\"/namespaces/{}/log\">Log</a></p>\
             {pagination}\
             <table><thead><tr><th>ID</th><th>Title</th><th>Stable</th></tr></thead><tbody>{rows}</tbody></table>\
             {pagination}",
            h(name),
            h(name)
        ),
    )
}

fn render_namespace_log(ws: &Workspace, name: &str, page: usize) -> Result<String> {
    render_log_page(
        ws,
        &format!("Namespace {name} Log"),
        &format!("Namespace {} Log", h(name)),
        (
            &format!("/namespaces/{}", h(name)),
            &format!("Namespace {}", h(name)),
        ),
        &format!("/namespaces/{}/log", h(name)),
        ws.namespace_page_log(name)?,
        page,
    )
}

fn render_properties(ws: &Workspace, page_num: usize) -> Result<String> {
    let namespace_name = ws.namespace()?;
    let entries = ws.namespace_property_keys(&namespace_name)?;

    let window = Page::new(EntryCount(entries.len()), PageNumber(page_num));
    let mut items = String::new();
    for key in &entries[window.range.clone()] {
        items.push_str(&format!(
            "<li><a href=\"/properties/{}\"><code>{}</code></a></li>",
            property_path_segment(key),
            h(key)
        ));
    }
    if items.is_empty() {
        items.push_str("<li><em>No properties</em></li>");
    }
    let pagination = pagination_nav("/properties", &window);
    page(
        ws,
        "Properties",
        &format!(
            "<h1>Properties</h1><p class=\"meta\">Namespace <code>{}</code></p>\
             {pagination}\
             <ul>{items}</ul>\
             {pagination}",
            h(&namespace_name)
        ),
    )
}

fn render_property(ws: &Workspace, key: &str, page_num: usize) -> Result<String> {
    let key = decode_path_segment(key);
    let property = ws.property_page(&key, page_num)?;
    let mut items = String::new();
    for row in property.rows {
        items.push_str(&format!(
            "<li>{} {}</li>",
            task_anchor(&row.stable, row.id.to_string()),
            h(&row.title)
        ));
    }
    if items.is_empty() {
        items.push_str("<li><em>No tasks</em></li>");
    }
    let href = format!("/properties/{}", property_path_segment(&key));
    let pagination = pagination_nav(&href, &property.window);
    page(
        ws,
        &format!("Property {key}"),
        &format!(
            "<h1>Property <code>{}</code></h1>\
             <p><a href=\"/properties\">Back to Properties</a></p>\
             <p class=\"meta\">Namespace <code>{}</code></p>\
             {pagination}\
             <ul>{items}</ul>\
             {pagination}",
            h(&key),
            h(&property.namespace)
        ),
    )
}

fn render_task(ws: &Workspace, stable: &str) -> Result<String> {
    let stable = StableId(stable.to_string());
    let reader = ws.task_reader()?;
    let Some(task) = reader.detail(&stable)? else {
        return page(
            ws,
            "Task not found",
            &format!(
                "<h1>Task not found</h1><p><code>{}</code></p>",
                h(&stable.0)
            ),
        );
    };
    let mut props = String::new();
    for (key, values) in &task.properties {
        let rendered_values = values
            .iter()
            .map(|v| render_property_value(&reader, key, v))
            .collect::<Result<Vec<_>>>()?
            .join(", ");
        props.push_str(&table_row([h(key), rendered_values]));
    }
    if props.is_empty() {
        props.push_str(&empty_table_row(2, "No properties"));
    }
    let (content_class, rendered_content) = render_task_content(&reader, &task.content)?;
    let body = format!(
        "<h1>{}</h1>\
         <p class=\"meta\">Stable {}</p>\
         <p><a href=\"/tasks/{}/log\">Log</a></p>\
         <p>Bindings: {}</p>\
         <h2>Content</h2><div class=\"{content_class}\">{rendered_content}</div>\
         <h2>Properties</h2>\
         <table><thead><tr><th>Key</th><th>Values</th></tr></thead><tbody>{props}</tbody></table>",
        h(&task.title),
        task_commit_link(&stable, reader.task_tip(&stable).as_deref()),
        h(&stable.0),
        binding_links(&task.bindings)
    );
    page(ws, &task.title, &body)
}

fn render_task_log(ws: &Workspace, stable: &str, page: usize) -> Result<String> {
    let stable = StableId(stable.to_string());
    let (title, history) = ws.task_reader()?.history(&stable)?;
    let title = title.as_deref().unwrap_or(MISSING_TASK_TITLE);
    render_log_page(
        ws,
        &format!("{title} Log"),
        &format!("Task Log: {}", h(title)),
        (&format!("/tasks/{}", h(&stable.0)), title),
        &format!("/tasks/{}/log", h(&stable.0)),
        history,
        page,
    )
}

fn render_commit_parents(parent_oids: &[String]) -> String {
    if parent_oids.is_empty() {
        return "<li><em>none</em></li>".to_string();
    }
    parent_oids
        .iter()
        .map(|parent_oid| {
            format!(
                "<li><a href=\"/commits/{0}\"><code>{1}</code></a></li>",
                h(parent_oid),
                h(&parent_oid[..parent_oid.len().min(12)])
            )
        })
        .collect()
}

fn render_commit(ws: &Workspace, oid: &str) -> Result<String> {
    let mut diff = String::new();
    let lookup = ws.read_commit(oid, |file| {
        if diff.is_empty() {
            diff.push_str("<div class=\"commit-diff\">");
        }
        render_file_change(&mut diff, file);
    })?;
    let commit = match lookup {
        CommitLookup::Found(commit) => commit,
        CommitLookup::Missing(label) => {
            return page(
                ws,
                "Commit not found",
                &format!("<h1>Commit not found</h1><p><code>{}</code></p>", h(&label)),
            );
        }
    };
    if diff.is_empty() {
        diff.push_str("<p><em>No file changes.</em></p>");
    } else {
        diff.push_str("</div>");
    }

    let parents = render_commit_parents(&commit.parents);
    page(
        ws,
        &format!("Commit {}", &commit.oid[..12]),
        &format!(
            "<h1>Commit <code>{}</code></h1>\
             <p class=\"meta\">{} &lt;{}&gt; ({})</p>\
             <h2>{}</h2>\
             <pre>{}</pre>\
             <h2>Parents</h2><ul>{parents}</ul>\
             <h2>Changes</h2>{diff}",
            h(&commit.oid),
            h(&commit.author),
            h(&commit.email),
            h(&format_unix(commit.timestamp.0)),
            h(&commit.summary),
            h(&commit.message)
        ),
    )
}

fn render_change_line(line: ChangeLine) -> String {
    let (class, marker) = match line.kind {
        LineKind::Added(_) => ("diff-add", "+"),
        LineKind::Deleted(_) => ("diff-del", "-"),
        LineKind::Note => ("diff-note", "\\"),
        LineKind::Context(_, _) => ("diff-context", " "),
    };
    format!(
        "<tr class=\"{class}\"><td class=\"diff-line-no\">{}</td>\
         <td class=\"diff-line-no\">{}</td><td class=\"diff-code\"><code>{marker}{}</code></td></tr>",
        line.old_number().map(|n| n.to_string()).unwrap_or_default(),
        line.new_number().map(|n| n.to_string()).unwrap_or_default(),
        h(&line.content)
    )
}

fn render_hunk(out: &mut String, hunk: Hunk) {
    out.push_str(&format!(
        "<tr class=\"diff-hunk\"><td colspan=\"3\"><code>{}</code></td></tr>",
        h(&hunk.header)
    ));
    for line in hunk.lines {
        out.push_str(&render_change_line(line));
    }
}

fn render_file_change(out: &mut String, file: FileChange) {
    out.push_str(&format!(
        "<section class=\"diff-file\"><header><code>{}</code>",
        h(&file.path)
    ));
    let Some(patch) = file.patch else {
        out.push_str(
            "</header><p class=\"diff-binary\"><em>Binary file changed</em></p></section>",
        );
        return;
    };

    out.push_str(&format!(
        "<span class=\"diff-stat\"><ins>+{}</ins> <del>-{}</del></span></header>\
         <div class=\"diff-scroll\"><table aria-label=\"File diff\"><tbody>",
        patch.additions, patch.deletions
    ));
    for hunk in patch.hunks {
        render_hunk(out, hunk);
    }
    out.push_str("</tbody></table></div></section>");
}

fn render_log_page(
    ws: &Workspace,
    title: &str,
    heading: &str,
    (back_href, back_label): (&str, &str),
    page_href: &str,
    commits: Vec<LogCommit>,
    page_num: usize,
) -> Result<String> {
    let window = Page::new(EntryCount(commits.len()), PageNumber(page_num));
    let mut rows = String::new();
    for commit in &commits[window.range.clone()] {
        let short = &commit.oid[..commit.oid.len().min(8)];
        rows.push_str(&table_row([
            commit_anchor(&commit.oid, format!("<code>{}</code>", h(short))),
            h(&commit.summary),
            h(&commit.author),
            h(&format_unix(commit.timestamp)),
        ]));
    }
    if rows.is_empty() {
        rows.push_str(&empty_table_row(4, "No commits"));
    }
    let pagination = pagination_nav(page_href, &window);
    page(
        ws,
        title,
        &format!(
            "<h1>{heading}</h1><p><a href=\"{}\">Back to {}</a></p>\
             {pagination}\
             <table><thead><tr><th>Commit</th><th>Summary</th><th>Author</th><th>When</th></tr></thead><tbody>{rows}</tbody></table>\
             {pagination}",
            h(back_href),
            h(back_label)
        ),
    )
}

fn table_row<const N: usize>(cells: [String; N]) -> String {
    format!(
        "<tr>{}</tr>",
        cells
            .into_iter()
            .map(|cell| format!("<td>{cell}</td>"))
            .collect::<String>()
    )
}

fn empty_table_row(colspan: usize, label: &str) -> String {
    format!(
        "<tr><td colspan=\"{colspan}\"><em>{}</em></td></tr>",
        h(label)
    )
}

fn task_anchor(stable: &StableId, label_html: String) -> String {
    anchor(&format!("/tasks/{}", stable.0), label_html)
}

fn commit_anchor(oid: &str, label_html: String) -> String {
    anchor(&format!("/commits/{oid}"), label_html)
}

fn anchor(href: &str, label_html: String) -> String {
    format!("<a href=\"{}\">{label_html}</a>", h(href))
}

fn render_task_content(reader: &TaskReader<'_>, input: &str) -> Result<(&'static str, String)> {
    if looks_like_markdown(input) {
        Ok((
            "task-content task-content-markdown",
            render_markdown(reader, input)?,
        ))
    } else {
        Ok((
            "task-content task-content-plain",
            render_tsk_markup(reader, input)?,
        ))
    }
}

fn looks_like_markdown(input: &str) -> bool {
    input.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("# ")
            || trimmed.starts_with("## ")
            || trimmed.starts_with("### ")
            || trimmed.starts_with("```")
            || trimmed.starts_with("- ")
            || trimmed.starts_with("* ")
            || is_ordered_list_item(trimmed)
    }) || input.contains("**")
}

fn collect_markdown_events<'a>(reader: &TaskReader<'_>, input: &'a str) -> Result<Vec<Event<'a>>> {
    let options = Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_HEADING_ATTRIBUTES;
    let parser = MarkdownParser::new_ext(input, options);
    let mut events = Vec::new();
    for event in parser {
        push_markdown_event(reader, event, &mut events)?;
    }
    Ok(events)
}

fn push_markdown_event<'a>(
    reader: &TaskReader<'_>,
    event: Event<'a>,
    events: &mut Vec<Event<'a>>,
) -> Result<()> {
    match event {
        Event::Text(text) => events.extend(collect_markdown_text_events(reader, &text)?),
        Event::Html(raw) | Event::InlineHtml(raw) => {
            events.push(Event::Text(CowStr::Boxed(raw.to_string().into_boxed_str())));
        }
        other => events.push(other),
    }
    Ok(())
}

fn render_markdown(reader: &TaskReader<'_>, input: &str) -> Result<String> {
    let events = collect_markdown_events(reader, input)?;
    let mut out = String::new();
    html::push_html(&mut out, events.into_iter());
    Ok(out)
}

fn next_markdown_text_chunk<'a>(reader: &TaskReader<'_>, rest: &str) -> Result<(Event<'a>, usize)> {
    if let Some((html, consumed)) = render_internal_link(reader, rest)? {
        return Ok((Event::Html(CowStr::Boxed(html.into_boxed_str())), consumed));
    }
    let next_link = rest.find("[[").unwrap_or(rest.len());
    if next_link > 0 {
        let text = rest[..next_link].to_string().into_boxed_str();
        return Ok((Event::Text(CowStr::Boxed(text)), next_link));
    }
    let ch = rest.chars().next().expect("non-empty markdown text");
    Ok((
        Event::Text(CowStr::Boxed(ch.to_string().into_boxed_str())),
        ch.len_utf8(),
    ))
}

fn step_markdown_text<'a>(reader: &TaskReader<'_>, rest: &mut &str) -> Option<Result<Event<'a>>> {
    if rest.is_empty() {
        return None;
    }
    match next_markdown_text_chunk(reader, rest) {
        Ok((event, consumed)) => {
            *rest = &rest[consumed..];
            Some(Ok(event))
        }
        Err(err) => {
            *rest = "";
            Some(Err(err))
        }
    }
}

fn collect_markdown_text_events<'a>(reader: &TaskReader<'_>, text: &str) -> Result<Vec<Event<'a>>> {
    let mut rest = text;
    std::iter::from_fn(|| step_markdown_text(reader, &mut rest)).collect()
}

fn is_ordered_list_item(input: &str) -> bool {
    let Some(dot) = input.find(". ") else {
        return false;
    };
    dot > 0 && input[..dot].chars().all(|c| c.is_ascii_digit())
}

const INLINE_DELIMITERS: &[(char, &str)] = &[
    ('!', "strong"),
    ('*', "em"),
    ('_', "u"),
    ('~', "s"),
    ('=', "mark"),
    ('`', "code"),
];

fn render_inline_token(rest: &str) -> Option<(String, usize)> {
    if let Some(hit) = render_markdown_link(rest).or_else(|| render_raw_link(rest)) {
        return Some(hit);
    }
    INLINE_DELIMITERS
        .iter()
        .find_map(|&(delim, tag)| render_delimited(rest, delim, tag))
}

fn next_tsk_token(reader: &TaskReader<'_>, rest: &str) -> Result<(String, usize)> {
    if let Some(hit) = render_internal_link(reader, rest)? {
        return Ok(hit);
    }
    if let Some(hit) = render_inline_token(rest) {
        return Ok(hit);
    }
    let ch = rest.chars().next().expect("non-empty tsk markup");
    Ok((h(&ch.to_string()), ch.len_utf8()))
}

fn step_tsk_markup(reader: &TaskReader<'_>, rest: &mut &str) -> Option<Result<String>> {
    if rest.is_empty() {
        return None;
    }
    match next_tsk_token(reader, rest) {
        Ok((fragment, consumed)) => {
            *rest = &rest[consumed..];
            Some(Ok(fragment))
        }
        Err(err) => {
            *rest = "";
            Some(Err(err))
        }
    }
}

fn render_tsk_markup(reader: &TaskReader<'_>, input: &str) -> Result<String> {
    let mut rest = input;
    std::iter::from_fn(|| step_tsk_markup(reader, &mut rest)).collect()
}

fn render_property_value(reader: &TaskReader<'_>, key: &str, value: &str) -> Result<String> {
    if key == CLOSED_ON_KEY
        && let Some(oid) = reader.resolve_commit(value)
    {
        return Ok(commit_link(&oid, value));
    }
    render_tsk_markup(reader, value)
}

fn task_commit_link(stable: &StableId, commit: Option<&str>) -> String {
    match commit {
        Some(oid) => commit_link(oid, &stable.0),
        None => oid_code(&stable.0),
    }
}

fn commit_link(commit_oid: &str, label_oid: &str) -> String {
    format!(
        "<a href=\"/commits/{}\">{}</a>",
        h(commit_oid),
        oid_code(label_oid)
    )
}

fn oid_code(label_oid: &str) -> String {
    let short = &label_oid[..label_oid.len().min(12)];
    format!("<code title=\"{}\">{}</code>", h(label_oid), h(short))
}

fn render_internal_link(reader: &TaskReader<'_>, input: &str) -> Result<Option<(String, usize)>> {
    if !input.starts_with("[[") {
        return Ok(None);
    }
    let Some(end) = input[2..].find("]]").map(|idx| idx + 2) else {
        return Ok(None);
    };
    let target = &input[2..end];
    let consumed = end + 2;
    let html = match task_link::parse(target) {
        Some(Target::Internal(id)) => task_id_link(reader.resolve_task(None, id)?, target),
        Some(Target::Namespaced { namespace, id }) => {
            task_id_link(reader.resolve_task(Some(namespace), id)?, target)
        }
        Some(Target::Foreign { .. }) => {
            format!("<span class=\"foreign-link\">{}</span>", h(target))
        }
        None => h(&input[..consumed]),
    };
    Ok(Some((html, consumed)))
}

fn task_id_link(stable: Option<StableId>, label: &str) -> String {
    match stable {
        Some(stable) => format!(
            "<a href=\"/tasks/{}\" class=\"task-link\">{}</a>",
            h(&stable.0),
            h(label)
        ),
        None => format!("<span class=\"missing-link\">{}</span>", h(label)),
    }
}

fn render_markdown_link(input: &str) -> Option<(String, usize)> {
    if !input.starts_with('[') || input.starts_with("[[") {
        return None;
    }
    let text_end = input.find("](")?;
    let url_start = text_end + 2;
    let url_end = input[url_start..].find(')')? + url_start;
    let text = &input[1..text_end];
    let url = &input[url_start..url_end];
    if Url::parse(url).is_err() {
        return None;
    }
    Some((
        format!(
            "<a href=\"{}\" rel=\"noreferrer\">{}</a>",
            h(url),
            render_inline_plain(text)
        ),
        url_end + 1,
    ))
}

fn render_raw_link(input: &str) -> Option<(String, usize)> {
    if !input.starts_with('<') {
        return None;
    }
    let end = input.find('>')?;
    let url = &input[1..end];
    if Url::parse(url).is_err() {
        return None;
    }
    Some((
        format!("<a href=\"{}\" rel=\"noreferrer\">{}</a>", h(url), h(url)),
        end + 1,
    ))
}

fn render_delimited(input: &str, delimiter: char, tag: &str) -> Option<(String, usize)> {
    if !input.starts_with(delimiter) {
        return None;
    }
    let content_start = delimiter.len_utf8();
    let end = input[content_start..].find(delimiter)? + content_start;
    if end == content_start {
        return None;
    }
    let content = render_inline_plain(&input[content_start..end]);
    Some((
        format!("<{tag}>{content}</{tag}>"),
        end + delimiter.len_utf8(),
    ))
}

fn render_inline_plain(input: &str) -> String {
    h(input)
}

fn task_title_link(stable: &StableId, title: Option<&str>) -> String {
    task_anchor(stable, h(title.unwrap_or(MISSING_TASK_TITLE)))
}

fn binding_links(bindings: &[(String, Id)]) -> String {
    if bindings.is_empty() {
        return "<em>unbound</em>".to_string();
    }
    bindings
        .iter()
        .map(|(ns, id)| format!("<a href=\"/namespaces/{0}\">{0}-{1}</a>", h(ns), id.0))
        .collect::<Vec<_>>()
        .join(", ")
}

fn include_current(names: &mut Vec<String>, current: &str) {
    if !names.iter().any(|name| name == current) {
        names.push(current.to_string());
    }
    let set: BTreeSet<String> = names.drain(..).collect();
    names.extend(set);
}

fn page_from_target(target: &str) -> usize {
    let Some(query) = target.split_once('?').map(|(_, query)| query) else {
        return 1;
    };
    form_urlencoded::parse(query.as_bytes())
        .find(|(key, _)| key == "page")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .filter(|page| *page > 0)
        .unwrap_or(1)
}

fn pagination_nav(base_href: &str, page: &Page) -> String {
    if page.pages.0 <= 1 {
        return String::new();
    }
    let prev = if page.number.0 > 1 {
        format!(
            "<a href=\"{}?page={}\">Previous</a>",
            h(base_href),
            page.number.0 - 1
        )
    } else {
        "<span>Previous</span>".to_string()
    };
    let next = if page.number.0 < page.pages.0 {
        format!(
            "<a href=\"{}?page={}\">Next</a>",
            h(base_href),
            page.number.0 + 1
        )
    } else {
        "<span>Next</span>".to_string()
    };
    format!(
        "<nav class=\"pagination\" aria-label=\"Pagination\"><ul>\
         <li>{prev}</li><li>Page {} of {} ({} entries)</li><li>{next}</li>\
         </ul></nav>",
        page.number.0, page.pages.0, page.total.0
    )
}

fn page(ws: &Workspace, title: &str, body: &str) -> Result<String> {
    let active_queue = ws.queue()?;
    let active_namespace = ws.namespace()?;
    Ok(format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <meta name=\"color-scheme\" content=\"light dark\">\
         <link rel=\"stylesheet\" href=\"{}\">\
         <title>{}</title>{}</head><body>\
         <nav class=\"container-fluid site-nav\"><ul><li><strong>tsk</strong></li>\
         <li><a href=\"/queues\">Queues</a></li><li><a href=\"/namespaces\">Namespaces</a></li>\
         <li><a href=\"/properties\">Properties</a></li></ul>\
         <ul class=\"active-context\"><li>queue: <a href=\"/queues/{}\">{}</a></li>\
         <li>namespace: <a href=\"/namespaces/{}\">{}</a></li></ul></nav>\
         <main class=\"container\">{}</main></body></html>",
        PICO_CSS_URL,
        h(title),
        STYLE,
        h(&active_queue),
        h(&active_queue),
        h(&active_namespace),
        h(&active_namespace),
        body
    ))
}

const PICO_CSS_URL: &str = "https://cdn.jsdelivr.net/npm/@picocss/pico@2/css/pico.min.css";

const STYLE: &str = "<style>\
*{box-sizing:border-box}\
body{overflow-x:hidden}\
main.container{padding-inline:clamp(.75rem,4vw,1rem)}\
.site-nav{border-bottom:var(--pico-border-width) solid var(--pico-muted-border-color);gap:.5rem;overflow-x:auto}\
.site-nav ul{flex-wrap:wrap;gap:.25rem .75rem;min-width:0}\
.site-nav li{min-width:0}\
.active-context{justify-content:flex-end}\
h1,h2,p,li,td,th{overflow-wrap:anywhere}\
td,th{vertical-align:top}\
table{display:block;max-width:100%;overflow-x:auto;white-space:nowrap}\
.task-content{overflow-wrap:anywhere}\
.task-content-plain{white-space:pre-wrap}\
.task-content-markdown pre{padding:1rem;overflow:auto}\
.task-content-markdown table{white-space:normal}\
.meta{color:var(--pico-muted-color)}\
.commit-diff{display:grid;gap:1rem;margin-bottom:2rem}\
.diff-file{border:var(--pico-border-width) solid var(--pico-muted-border-color);border-radius:var(--pico-border-radius);overflow:hidden}\
.diff-file>header{display:flex;justify-content:space-between;gap:1rem;padding:.65rem .85rem;background:var(--pico-card-sectioning-background-color)}\
.diff-stat{white-space:nowrap}.diff-stat ins{color:#2f9e44}.diff-stat del{color:#e03131}\
.diff-scroll{overflow-x:auto}.diff-scroll table{display:table;width:100%;margin:0;border:0;white-space:pre}\
.diff-scroll td{border:0;padding:0 .55rem;line-height:1.5;font-family:var(--pico-font-family-monospace);font-size:.875rem}\
.diff-line-no{width:1%;min-width:3.5rem;text-align:right;user-select:none;color:var(--pico-muted-color);border-right:1px solid var(--pico-muted-border-color)!important}\
.diff-code{width:100%}.diff-code code,.diff-hunk code{padding:0;background:transparent;color:inherit}\
.diff-add td{background:#dafbe1;color:#1f2328}.diff-add .diff-code{color:#116329}\
.diff-del td{background:#ffebe9;color:#1f2328}.diff-del .diff-code{color:#82071e}\
.diff-note td{color:var(--pico-muted-color)}\
.diff-hunk td{background:#ddf4ff;color:#0550ae}\
.diff-hunk td{padding:.35rem .55rem}.diff-binary{margin:0;padding:.85rem}\
.pagination ul{align-items:center;gap:.5rem;flex-wrap:wrap}\
.pagination li{margin:0}\
@media (prefers-color-scheme:dark){\
.diff-add td{background:#12261b;color:#f0f6fc}.diff-add .diff-code{color:#7ee787}\
.diff-del td{background:#2d1718;color:#f0f6fc}.diff-del .diff-code{color:#ffa198}\
.diff-hunk td{background:#121d2f;color:#79c0ff}\
}\
@media (max-width:700px){\
.site-nav{display:block;padding-block:.5rem}\
.site-nav ul{justify-content:flex-start;margin:0}\
.site-nav ul+ul{margin-top:.25rem}\
.active-context{font-size:.875rem}\
main.container{padding-block:1rem}\
h1{font-size:1.6rem}\
h2{font-size:1.25rem}\
.pagination ul{justify-content:space-between}\
}\
</style>";

fn h(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn encode_path_byte(byte: u8) -> String {
    match byte {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
            (byte as char).to_string()
        }
        _ => format!("%{byte:02X}"),
    }
}

fn property_path_segment(key: &str) -> String {
    key.bytes().map(encode_path_byte).collect()
}

fn split_two(bytes: &[u8]) -> Option<(&u8, &u8, &[u8])> {
    let (first, rest) = bytes.split_first()?;
    let (second, after) = rest.split_first()?;
    Some((first, second, after))
}

fn step_decoded_byte(rest: &mut &[u8]) -> Option<u8> {
    let (&first, tail) = rest.split_first()?;
    if first == b'%'
        && let Some((&hi, &lo, after)) = split_two(tail)
        && let (Some(high), Some(low)) = (hex_value(hi), hex_value(lo))
    {
        *rest = after;
        return Some(high << 4 | low);
    }
    *rest = tail;
    Some(first)
}

fn decode_path_segment(segment: &str) -> String {
    let mut rest = segment.as_bytes();
    let out: Vec<u8> = std::iter::from_fn(|| step_decoded_byte(&mut rest)).collect();
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn body_len(body: &str, method: HttpMethod) -> usize {
    match method {
        HttpMethod::Head => 0,
        HttpMethod::Get => body.len(),
    }
}

fn write_http(stream: &mut TcpStream, headers: &str, body: &str, method: HttpMethod) -> Result<()> {
    stream.write_all(headers.as_bytes())?;
    if matches!(method, HttpMethod::Get) {
        stream.write_all(body.as_bytes())?;
    }
    Ok(())
}

fn write_redirect(stream: &mut TcpStream, location: &str, method: HttpMethod) -> Result<()> {
    let body = format!("redirecting to {location}\n");
    let headers = format!(
        "HTTP/1.1 302 Found\r\nLocation: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        location,
        body_len(&body, method)
    );
    write_http(stream, &headers, &body, method)
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &str,
    method: HttpMethod,
) -> Result<()> {
    let headers = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body_len(body, method)
    );
    write_http(stream, &headers, body, method)
}

#[cfg(test)]
mod tests {
    use crate::page::PAGE_SIZE;
    use crate::{namespace, object};
    use git2::Repository;
    mod commits;
    mod namespaces;
    mod properties;
    mod queues;
    mod tasks;

    use super::*;

    fn route_html(ws: &Workspace, path: &str) -> String {
        let Rendered::Html(html) = render_path(ws, path).unwrap() else {
            panic!("expected HTML for {path}");
        };
        html
    }

    fn run_git_init(p: &std::path::Path) {
        let repo = Repository::init(p).expect("git init");
        let mut config = repo.config().expect("git config");
        for (key, value) in [("user.name", "Test"), ("user.email", "t@e")] {
            config.set_str(key, value).expect("set git config");
        }
    }

    fn fresh_workspace() -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        run_git_init(dir.path());
        Workspace::init(dir.path().to_path_buf()).unwrap();
        let ws = Workspace::from_path(dir.path().to_path_buf(), Access::Write).unwrap();
        (dir, ws)
    }
}
