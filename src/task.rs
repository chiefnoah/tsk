use url::Url;

use crate::id::Id;
use crate::markup::{OutputMark, Scanner, SourcePos, Span, Style};
use crate::task_link::Target;
use colored::Colorize;

#[derive(Debug, Eq, PartialEq, Clone)]
pub(crate) enum ParsedLink {
    Internal(Id),
    Foreign {
        prefix: String,
        id: u32,
    },
    /// `[[<namespace>/tsk-N]]` — a task in a sibling namespace of the same repo.
    Namespaced {
        namespace: String,
        id: Id,
    },
    External(Url),
}

pub(crate) struct ParsedTask {
    pub(crate) content: String,
    pub(crate) links: Vec<ParsedLink>,
}

const SUPERSCRIPTS: [char; 10] = ['⁰', '¹', '²', '³', '⁴', '⁵', '⁶', '⁷', '⁸', '⁹'];

struct Parser {
    scanner: Scanner,
    out: String,
    links: Vec<ParsedLink>,
}

fn to_parsed_link(target: Target<'_>) -> ParsedLink {
    match target {
        Target::Internal(id) => ParsedLink::Internal(id),
        Target::Namespaced { namespace, id } => ParsedLink::Namespaced {
            namespace: namespace.to_owned(),
            id,
        },
        Target::Foreign { prefix, id } => ParsedLink::Foreign {
            prefix: prefix.to_owned(),
            id,
        },
    }
}

impl Parser {
    fn apply_span(&mut self, span: Span<'_>, end: usize) -> Option<()> {
        match span {
            Span::Literal => (),
            Span::Bracket(start, label, target) => self.push_bracket(start, label, target),
            Span::Markdown { label, url } => self.push_markdown(label, url, end)?,
            Span::RawUrl(start, text) => self.push_raw_url(start, text, end),
            Span::Styled(start, style, text) => self.push_style(start, style, text, end),
        }
        Some(())
    }

    fn push_bracket(&mut self, start: usize, label: &str, target: Target<'_>) {
        let number = super_num(self.links.len() + 1);
        let styled = match target {
            Target::Internal(_) => format!("{}{}", label.purple(), number.purple()),
            _ => format!("{}{}", label.cyan(), number.cyan()),
        };
        self.out.replace_range(start - 1.., &styled);
        self.links.push(to_parsed_link(target));
    }

    fn push_markdown(&mut self, label: usize, url: usize, end: usize) -> Option<()> {
        // Legacy Markdown uses the rendered label and URL, including nested styles.
        let styled = format!(
            "{}{}",
            self.out.get(label + 1..url - 1)?.blue(),
            super_num(self.links.len() + 1).purple()
        );
        if let Ok(target) = Url::parse(self.out.get(url + 1..end - 1)?) {
            self.links.push(ParsedLink::External(target));
            self.out.replace_range(label..end, &styled);
        }
        Some(())
    }

    fn push_raw_url(&mut self, start: usize, text: &str, end: usize) {
        if let Ok(url) = Url::parse(text) {
            let styled = format!(
                "{}{}",
                text.blue(),
                super_num(self.links.len() + 1).purple()
            );
            self.links.push(ParsedLink::External(url));
            self.out.replace_range(start..end, &styled);
        }
    }

    fn push_style(&mut self, start: usize, style: Style, text: &str, end: usize) {
        let styled = match style {
            Style::Highlight => text.reversed(),
            Style::Italic => text.italic(),
            Style::Bold => text.bold(),
            Style::Underline => text.underline(),
            Style::Strike => text.strikethrough(),
            Style::Code => text.green(),
        };
        self.out.replace_range(start..end, &styled.to_string());
    }
}

pub(crate) fn parse(s: &str) -> Option<ParsedTask> {
    let mut parser = Parser {
        scanner: Scanner::new(),
        out: String::with_capacity(s.len()),
        links: Vec::new(),
    };
    for (at, c) in s.char_indices() {
        parser.out.push(c);
        let end = parser.out.len() - 1;
        let span = parser.scanner.step(s, SourcePos(at), c, OutputMark(end))?;
        parser.apply_span(span, end)?;
    }
    Some(ParsedTask {
        content: parser.out,
        links: parser.links,
    })
}

/// Converts a unsigned integer into a superscripted string
pub(crate) fn super_num(num: usize) -> String {
    num.to_string()
        .bytes()
        .map(|b| SUPERSCRIPTS[(b - b'0') as usize])
        .collect()
}
