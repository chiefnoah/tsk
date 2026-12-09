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
pub(crate) struct SourcePos(pub(crate) usize);

#[derive(Clone, Copy)]
pub(crate) struct OutputMark(pub(crate) usize);

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Bracket,
    Label,
    Url,
    Raw,
    Styled(Style),
}

#[derive(Clone, Copy)]
enum Precedence {
    CloseFirst,
    OpenFirst,
}

const STYLE_RULES: &[(char, Style, Precedence)] = &[
    ('=', Style::Highlight, Precedence::CloseFirst),
    ('*', Style::Italic, Precedence::OpenFirst),
    ('!', Style::Bold, Precedence::OpenFirst),
    ('_', Style::Underline, Precedence::OpenFirst),
    ('~', Style::Strike, Precedence::OpenFirst),
    ('`', Style::Code, Precedence::CloseFirst),
];

enum Action<'a> {
    Open(Kind),
    Emit(Span<'a>),
    CloseStyle,
    None,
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

fn match_style_rule(
    (delim, style, prec): (char, Style, Precedence),
    last: char,
    c: char,
    top: Option<Kind>,
    opens: bool,
    closes: bool,
) -> Option<Action<'static>> {
    let open = (opens && c == delim).then_some(Action::Open(Kind::Styled(style)));
    let close =
        (closes && last == delim && top == Some(Kind::Styled(style))).then_some(Action::CloseStyle);
    match prec {
        Precedence::CloseFirst => close.or(open),
        Precedence::OpenFirst => open.or(close),
    }
}

fn match_style(
    last: char,
    c: char,
    top: Option<Kind>,
    opens: bool,
    closes: bool,
) -> Action<'static> {
    for &rule in STYLE_RULES {
        if let Some(action) = match_style_rule(rule, last, c, top, opens, closes) {
            return action;
        }
    }
    Action::None
}

impl Scanner {
    pub fn new() -> Self {
        Self {
            last: '\0',
            stack: Vec::new(),
        }
    }

    pub fn step<'a>(
        &mut self,
        s: &'a str,
        at: SourcePos,
        c: char,
        mark: OutputMark,
    ) -> Option<Span<'a>> {
        let top = self.stack.last().copied();
        let top_kind = top.map(|f| f.kind);
        let opens = boundary(self.last);
        let closes = boundary(c) && top.is_some_and(|f| f.source + 1 != at.0);
        let action = match self.step_link(s, at.0, c, top_kind, opens, closes)? {
            Action::None => match_style(self.last, c, top_kind, opens, closes),
            other => other,
        };
        let span = self.apply_action(action, s, at.0, mark.0, top)?;
        self.advance(c);
        Some(span)
    }

    fn step_link<'a>(
        &mut self,
        s: &'a str,
        at: usize,
        c: char,
        top: Option<Kind>,
        opens: bool,
        closes: bool,
    ) -> Option<Action<'a>> {
        match (self.last, c, top) {
            ('[', '[', _) => Some(Action::Open(Kind::Bracket)),
            (']', ']', Some(Kind::Bracket)) => self.close_bracket(s, at),
            (_, '[', _) if opens => Some(Action::Open(Kind::Label)),
            (']', '(', Some(Kind::Label)) => Some(Action::Open(Kind::Url)),
            _ => self.step_link_tail(s, at, c, top, opens, closes),
        }
    }

    fn step_link_tail<'a>(
        &mut self,
        s: &'a str,
        at: usize,
        c: char,
        top: Option<Kind>,
        opens: bool,
        closes: bool,
    ) -> Option<Action<'a>> {
        match (self.last, c, top) {
            (')', _, Some(Kind::Url)) if boundary(c) => self.close_markdown(),
            ('>', _, Some(Kind::Raw)) if closes => self.close_raw_url(s, at),
            (_, '<', _) if opens => Some(Action::Open(Kind::Raw)),
            _ => Some(Action::None),
        }
    }

    fn close_bracket<'a>(&mut self, s: &'a str, at: usize) -> Option<Action<'a>> {
        let f = self.stack.pop()?;
        let label = s.get(f.source + 1..at - 1)?;
        let span = match task_link::parse(label) {
            Some(target) => Span::Bracket(f.mark, label, target),
            None => Span::Literal,
        };
        Some(Action::Emit(span))
    }

    fn close_markdown(&mut self) -> Option<Action<'static>> {
        let url = self.stack.pop()?.mark;
        let Some(Open {
            kind: Kind::Label,
            mark: label,
            ..
        }) = self.stack.pop()
        else {
            return Some(Action::Emit(Span::Literal));
        };
        Some(Action::Emit(Span::Markdown { label, url }))
    }

    fn close_raw_url<'a>(&mut self, s: &'a str, at: usize) -> Option<Action<'a>> {
        let f = self.stack.pop()?;
        Some(Action::Emit(Span::RawUrl(
            f.mark,
            s.get(f.source + 1..at - 1)?,
        )))
    }

    fn apply_action<'a>(
        &mut self,
        action: Action<'a>,
        s: &'a str,
        at: usize,
        mark: usize,
        top: Option<Open>,
    ) -> Option<Span<'a>> {
        match action {
            Action::Open(kind) => {
                self.stack.push(Open {
                    kind,
                    source: at,
                    mark,
                });
                Some(Span::Literal)
            }
            Action::Emit(span) => Some(span),
            Action::CloseStyle => self.close_style(s, at, top),
            Action::None => Some(Span::Literal),
        }
    }

    fn close_style<'a>(&mut self, s: &'a str, at: usize, top: Option<Open>) -> Option<Span<'a>> {
        let Some(Open {
            kind: Kind::Styled(style),
            source,
            mark,
        }) = top
        else {
            return Some(Span::Literal);
        };
        // Inline code historically keeps its opener until the end of the line.
        if style != Style::Code {
            self.stack.pop();
        }
        Some(Span::Styled(mark, style, s.get(source + 1..at - 1)?))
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

struct TargetWalk<F> {
    scanner: Scanner,
    last_edit: Option<usize>,
    check_offsets: bool,
    visit: F,
}

impl<'a, F: FnMut(Target<'a>)> TargetWalk<F> {
    fn step(&mut self, source: &'a str, at: usize, c: char) -> Option<()> {
        let span = self
            .scanner
            .step(source, SourcePos(at), c, OutputMark(at))?;
        match span {
            Span::Literal => return Some(()),
            Span::Bracket(_, _, target) => (self.visit)(target),
            // Nested replacements can erase Markdown delimiters. For example,
            // the rendered label in [[tsk-1]](url) ends inside a superscript without ANSI.
            Span::Markdown { label, .. } => {
                self.check_offsets |= !c.is_ascii() || self.last_edit.is_some_and(|p| p >= label);
            }
            Span::Styled(..) | Span::RawUrl(..) => {
                self.check_offsets |= !c.is_ascii();
            }
        }
        self.last_edit = Some(at);
        Some(())
    }

    fn run(&mut self, source: &'a str) -> bool {
        for (at, c) in source.char_indices() {
            if self.step(source, at, c).is_none() {
                return false;
            }
        }
        true
    }
}

/// Visit source targets in closure order. A rejected input invalidates all its targets.
pub(crate) fn visit_targets<'a>(
    source: &'a str,
    visit: impl FnMut(Target<'a>),
    check_legacy_offsets: impl FnOnce() -> bool,
) -> bool {
    let mut walk = TargetWalk {
        scanner: Scanner::new(),
        last_edit: None,
        check_offsets: false,
        visit,
    };
    if !walk.run(source) {
        return false;
    }
    !walk.check_offsets || check_legacy_offsets()
}
