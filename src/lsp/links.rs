//! Link ranges and completion edits use LSP's UTF-16 columns, not UTF-8 byte offsets.

use super::search::{Query, Rank};
use crate::id::Id;
use crate::markup::{OutputMark, Scanner, SourcePos, Span};
use crate::{name, task_link::Target};
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionTextEdit, Position, Range, SemanticToken,
    SemanticTokens, TextEdit,
};

const OPEN: &str = "[[";
const CLOSE: &str = "]]";

fn lines(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = Some(text);
    std::iter::from_fn(move || {
        let line = rest.take()?;
        let Some(end) = line.find(['\r', '\n']) else {
            return Some(line);
        };
        let ending = if line[end..].starts_with("\r\n") {
            2
        } else {
            1
        };
        rest = Some(&line[end + ending..]);
        Some(&line[..end])
    })
}

pub(super) struct Link<'a> {
    pub(super) namespace: Option<&'a str>,
    pub(super) id: Id,
    pub(super) range: Range,
}

struct LineScanner {
    scanner: Scanner,
    column: usize,
}

impl LineScanner {
    fn new() -> Self {
        Self {
            scanner: Scanner::new(),
            column: 0,
        }
    }

    fn step<'a>(&mut self, line: &'a str, line_no: u32, byte: usize, c: char) -> Option<Link<'a>> {
        let span = self
            .scanner
            .step(line, SourcePos(byte), c, OutputMark(self.column));
        self.column += c.len_utf16();
        let Span::Bracket(mark, _, target) = span? else {
            return None;
        };
        let (namespace, id) = match target {
            Target::Internal(id) => (None, id),
            Target::Namespaced { namespace, id } => (Some(namespace), id),
            Target::Foreign { .. } => return None,
        };
        // The scanner marks the second opening bracket. Include both in the range.
        let start = Position::new(line_no, (mark - 1) as u32);
        let end = Position::new(line_no, self.column as u32);
        Some(Link {
            namespace,
            id,
            range: Range::new(start, end),
        })
    }
}

fn internal_links(line: &str, line_no: u32) -> impl Iterator<Item = Link<'_>> {
    let mut state = LineScanner::new();
    line.char_indices()
        .filter_map(move |(byte, c)| state.step(line, line_no, byte, c))
}

pub(super) fn link_at(text: &str, cursor: Position) -> Option<Link<'_>> {
    let line = lines(text).nth(cursor.line as usize)?;
    internal_links(line, cursor.line)
        .find(|link| (link.range.start..link.range.end).contains(&cursor))
}

pub(super) fn all(text: &str) -> impl Iterator<Item = Link<'_>> {
    lines(text)
        .enumerate()
        .flat_map(|(n, line)| internal_links(line, n as u32))
}

fn semantic_token(previous: &mut Position, link: Link<'_>) -> SemanticToken {
    let start = link.range.start;
    let delta_line = start.line - previous.line;
    let delta_start = if delta_line == 0 {
        start.character - previous.character
    } else {
        start.character
    };
    *previous = start;
    SemanticToken {
        delta_line,
        delta_start,
        length: link.range.end.character - start.character,
        token_type: 0, // First entry in the server's semantic-token legend.
        token_modifiers_bitset: 0,
    }
}

pub(super) fn tokens(text: &str) -> SemanticTokens {
    let data = all(text)
        .scan(Position::default(), |previous, link| {
            Some(semantic_token(previous, link))
        })
        .collect();
    SemanticTokens {
        result_id: None,
        data,
    }
}

pub(super) struct Context<'a> {
    pub(super) namespace: Option<&'a str>,
    query: Query,
    partial: &'a str,
    range: Range,
}

fn byte_at(line: &str, column: u32) -> Option<usize> {
    let mut remaining = column as usize;
    for (byte, c) in line.char_indices() {
        if remaining == 0 {
            return Some(byte);
        }
        remaining = remaining.checked_sub(c.len_utf16())?;
    }
    (remaining == 0).then_some(line.len())
}

fn split_target(partial: &str) -> Option<(Option<&str>, &str)> {
    if partial.contains(['[', ']']) {
        return None;
    }
    match partial.split_once('/') {
        Some((ns, query)) if name::is_valid(ns) && !query.contains('/') => Some((Some(ns), query)),
        Some(_) => None,
        None => Some((None, partial)),
    }
}

// Replace the whole target in a closed link. In an unfinished one, leave adjacent prose alone.
fn target_end(after: &str) -> usize {
    match after.find(['[', ']']) {
        Some(n) if after[n..].starts_with(CLOSE) => n + CLOSE.len(),
        _ => {
            let suffix = after
                .find(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '/')))
                .unwrap_or(after.len());
            suffix + usize::from(after[suffix..].starts_with(']'))
        }
    }
}

pub(super) fn context(text: &str, cursor: Position) -> Option<Context<'_>> {
    let line = lines(text).nth(cursor.line as usize)?;
    let byte = byte_at(line, cursor.character)?;
    let (before, after) = line.split_at(byte);
    let (prefix, partial) = before.rsplit_once(OPEN)?;
    let (namespace, query) = split_target(partial)?;
    let end = target_end(after);
    let start = (prefix.encode_utf16().count() + OPEN.len()) as u32;
    let range = Range::new(
        Position::new(cursor.line, start),
        Position::new(
            cursor.line,
            cursor.character + after[..end].encode_utf16().count() as u32,
        ),
    );
    Some(Context {
        namespace,
        query: Query::new(query),
        partial,
        range,
    })
}

impl Context<'_> {
    fn item(&self, id: Id, title: &str, body: &str) -> Option<(Rank, Id, CompletionItem)> {
        let (rank, excerpt) = self.query.find(&id.to_string(), title, body)?;
        let prefix = self
            .namespace
            .map(|ns| format!("{ns}/"))
            .unwrap_or_default();
        let label = format!("{prefix}{id}");
        // Clients also filter locally. A body query need not appear in the inserted ID.
        let filter_text = if label.starts_with(self.partial) {
            label.clone()
        } else {
            self.partial.to_owned()
        };
        Some((
            rank,
            id,
            CompletionItem {
                text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(
                    self.range,
                    format!("{label}{CLOSE}"),
                ))),
                label,
                kind: Some(CompletionItemKind::REFERENCE),
                detail: Some(
                    excerpt.map_or_else(|| title.to_owned(), |s| format!("{title} — {s}")),
                ),
                filter_text: Some(filter_text),
                ..CompletionItem::default()
            },
        ))
    }
}

#[derive(Default)]
pub(super) struct Matches(Vec<(Rank, Id, CompletionItem)>);

impl Matches {
    pub(super) fn push(&mut self, context: &Context<'_>, id: Id, title: &str, body: &str) {
        if let Some(item) = context.item(id, title, body) {
            self.0.push(item);
        }
    }

    pub(super) fn finish(mut self) -> Vec<CompletionItem> {
        // Keep numeric ID order within each rank, including the empty query.
        self.0.sort_by_key(|(rank, id, _)| (*rank, *id));
        let width = self.0.len().to_string().len();
        self.0
            .into_iter()
            .enumerate()
            .map(|(i, (_, _, item))| CompletionItem {
                sort_text: Some(format!("{i:0width$}")),
                ..item
            })
            .collect()
    }
}
