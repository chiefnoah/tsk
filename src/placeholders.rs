//! Parse dependency requests in source order. Keep literal text for the parent rewrite.

const OPEN: &str = "[>";
const CLOSE: &str = "<]";

pub(crate) struct Plan<'a> {
    /// Each normalized child title follows a literal slice of the original text.
    pub(crate) children: Vec<(&'a str, String)>,
    pub(crate) tail: &'a str,
}

impl<'a> Plan<'a> {
    pub(crate) fn parse(content: &'a str) -> Option<Self> {
        let mut children = Vec::new();
        let mut literal = 0;
        let mut cursor = 0;
        while let Some(offset) = content[cursor..].find(OPEN) {
            let start = cursor + offset;
            let after_open = start + OPEN.len();
            let end = match content[after_open..].find(CLOSE) {
                Some(offset) => after_open + offset,
                None => break,
            };
            cursor = end + CLOSE.len();
            let title = &content[after_open..end];
            if title.trim().is_empty() {
                continue;
            }

            // Empty placeholders stay in the literal slice before the next child.
            let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
            children.push((&content[literal..start], title));
            literal = cursor;
        }

        (!children.is_empty()).then_some(Self {
            children,
            tail: &content[literal..],
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn preserves_literals_and_order() {
        let plan = super::Plan::parse("é[> \t<][>京\n 都<][>京 都<]x[>a[>b<]z<][>open").unwrap();
        assert_eq!(
            plan.children,
            [
                ("é[> \t<]", "京 都".into()),
                ("", "京 都".into()),
                ("x", "a[>b".into())
            ]
        );
        assert_eq!(plan.tail, "z<][>open");
        assert!(super::Plan::parse("[>\u{2003}<] and [>unfinished").is_none());
    }
}
