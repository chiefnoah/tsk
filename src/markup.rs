//! Recognize task markup in source order. The caller owns output and its bookmarks.

use crate::task_link::{self, Target};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Style {
    Highlight,
    Italic,
    Bold,
    Underline,
    Strike,
    Code,
}

pub(crate) enum Span<'a> {
    Literal,
    Bracket(usize, &'a str, Target<'a>),
    Markdown { label: usize, url: usize },
    RawUrl(usize, &'a str),
    Styled(usize, Style, &'a str),
}

#[derive(Clone, Copy)]
enum Kind {
    Bracket,
    Label,
    Url,
    Raw,
    Styled(Style),
}

#[derive(Clone, Copy)]
struct Open {
    kind: Kind,
    source: usize,
    mark: usize,
}

pub(crate) struct Scanner {
    last: char,
    stack: Vec<Open>,
}

impl Scanner {
    pub fn new() -> Self {
        Self {
            last: '\0',
            stack: Vec::new(),
        }
    }

    pub fn step<'a>(&mut self, s: &'a str, at: usize, c: char, mark: usize) -> Option<Span<'a>> {
        use Kind::*;
        use Style::*;
        let top = self.stack.last().copied();
        let opens = boundary(self.last);
        let closes = boundary(c) && top.is_some_and(|f| f.source + 1 != at);
        let mut span = Span::Literal;
        let start = match (self.last, c, top.map(|f| f.kind)) {
            ('[', '[', _) => Some(Bracket),
            (']', ']', Some(Bracket)) => {
                let f = self.stack.pop()?;
                let label = s.get(f.source + 1..at - 1)?;
                if let Some(target) = task_link::parse(label) {
                    span = Span::Bracket(f.mark, label, target);
                }
                None
            }
            (_, '[', _) if opens => Some(Label),
            (']', '(', Some(Label)) => Some(Url),
            (')', _, Some(Url)) if boundary(c) => {
                let url = self.stack.pop()?.mark;
                let Some(Open {
                    kind: Label,
                    mark: label,
                    ..
                }) = self.stack.pop()
                else {
                    return Some(Span::Literal);
                };
                span = Span::Markdown { label, url };
                None
            }
            ('>', _, Some(Raw)) if closes => {
                let f = self.stack.pop()?;
                span = Span::RawUrl(f.mark, s.get(f.source + 1..at - 1)?);
                None
            }
            (_, '<', _) if opens => Some(Raw),
            // Adjacent delimiters can both open and close. Preserve their grammar precedence.
            ('=', _, Some(Styled(Highlight))) if closes => None,
            (_, '=', _) if opens => Some(Styled(Highlight)),
            (_, '*', _) if opens => Some(Styled(Italic)),
            ('*', _, Some(Styled(Italic))) if closes => None,
            (_, '!', _) if opens => Some(Styled(Bold)),
            ('!', _, Some(Styled(Bold))) if closes => None,
            (_, '_', _) if opens => Some(Styled(Underline)),
            ('_', _, Some(Styled(Underline))) if closes => None,
            (_, '~', _) if opens => Some(Styled(Strike)),
            ('~', _, Some(Styled(Strike))) if closes => None,
            ('`', _, Some(Styled(Code))) if closes => None,
            (_, '`', _) if opens => Some(Styled(Code)),
            _ => {
                self.advance(c);
                return Some(span);
            }
        };
        if let Some(kind) = start {
            self.stack.push(Open {
                kind,
                source: at,
                mark,
            });
        } else if let Some(Open {
            kind: Styled(style),
            source,
            mark,
        }) = top
        {
            // Inline code historically keeps its opener until the end of the line.
            if style != Code {
                self.stack.pop();
            }
            span = Span::Styled(mark, style, s.get(source + 1..at - 1)?);
        }
        self.advance(c);
        Some(span)
    }

    fn advance(&mut self, c: char) {
        if matches!(c, '\n' | '\r') {
            self.stack.clear();
        }
        self.last = c;
    }
}

fn boundary(c: char) -> bool {
    c.is_whitespace() || c.is_ascii_punctuation()
}

/// Visit source targets in closure order. A rejected input invalidates all its targets.
pub(crate) fn visit_targets<'a>(
    source: &'a str,
    mut visit: impl FnMut(Target<'a>),
    check_legacy_offsets: impl FnOnce() -> bool,
) -> bool {
    let mut scanner = Scanner::new();
    let mut last_edit = None;
    let mut check_offsets = false;
    for (at, c) in source.char_indices() {
        let Some(span) = scanner.step(source, at, c, at) else {
            return false;
        };
        match span {
            Span::Literal => continue,
            Span::Bracket(_, _, target) => visit(target),
            // Nested replacements can erase Markdown delimiters. For example,
            // the rendered label in [[tsk-1]](url) ends inside a superscript without ANSI.
            Span::Markdown { label, .. } => {
                check_offsets |= !c.is_ascii() || last_edit.is_some_and(|pos| pos >= label);
            }
            Span::Styled(..) | Span::RawUrl(..) => check_offsets |= !c.is_ascii(),
        }
        last_edit = Some(at);
    }
    !check_offsets || check_legacy_offsets()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_targets_need_no_render() {
        let mut names = Vec::new();
        let source = "[[bad [[ns/tsk-2]] `[[jira-3]]` [label](https://example.org) [[tsk-4]]";
        assert!(visit_targets(
            source,
            |t| names.push(t),
            || panic!("unexpected render")
        ));
        assert_eq!(names.len(), 3);
    }

    #[test]
    fn overlap_consults_legacy_policy() {
        // Recognition is the same in either mode; only acceptance can differ.
        let source = "before [[tsk-1]](https://example.org) after";
        for accepted in [false, true] {
            let mut names = Vec::new();
            assert_eq!(
                visit_targets(source, |t| names.push(t), || accepted),
                accepted
            );
            assert_eq!(names, [Target::Internal(crate::id::Id(1))]);
        }
    }
}
