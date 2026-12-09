//! Parse dependency requests in source order. Keep literal text for the parent rewrite.

const OPEN: &str = "[>";
const CLOSE: &str = "<]";

pub(crate) struct Plan<'a> {
    /// Each normalized child title follows a literal slice of the original text.
    pub(crate) children: Vec<(&'a str, String)>,
    pub(crate) tail: &'a str,
}

struct ParseState<'a> {
    children: Vec<(&'a str, String)>,
    literal: usize,
    cursor: usize,
}

impl<'a> ParseState<'a> {
    fn step(&mut self, content: &'a str) -> bool {
        let Some(offset) = content[self.cursor..].find(OPEN) else {
            return false;
        };
        let start = self.cursor + offset;
        let after_open = start + OPEN.len();
        let Some(end_offset) = content[after_open..].find(CLOSE) else {
            return false;
        };
        let end = after_open + end_offset;
        self.cursor = end + CLOSE.len();
        let title = &content[after_open..end];
        if title.trim().is_empty() {
            return true;
        }
        // Empty placeholders stay in the literal slice before the next child.
        let normalized = title.split_whitespace().collect::<Vec<_>>().join(" ");
        self.children
            .push((&content[self.literal..start], normalized));
        self.literal = self.cursor;
        true
    }
}

impl<'a> Plan<'a> {
    pub(crate) fn parse(content: &'a str) -> Option<Self> {
        let mut state = ParseState {
            children: Vec::new(),
            literal: 0,
            cursor: 0,
        };
        while state.step(content) {}

        (!state.children.is_empty()).then_some(Self {
            children: state.children,
            tail: &content[state.literal..],
        })
    }
}
