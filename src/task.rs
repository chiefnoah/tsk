use url::Url;

use crate::id::Id;
use crate::markup::{Scanner, Span, Style};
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

pub(crate) fn parse(s: &str) -> Option<ParsedTask> {
    let mut scanner = Scanner::new();
    let mut out = String::with_capacity(s.len());
    let mut links = Vec::new();
    for (at, c) in s.char_indices() {
        out.push(c);
        let end = out.len() - 1;
        match scanner.step(s, at, c, end)? {
            Span::Literal => (),
            Span::Bracket(start, label, target) => {
                let number = super_num(links.len() + 1);
                let styled = match target {
                    Target::Internal(_) => format!("{}{}", label.purple(), number.purple()),
                    _ => format!("{}{}", label.cyan(), number.cyan()),
                };
                out.replace_range(start - 1.., &styled);
                links.push(match target {
                    Target::Internal(id) => ParsedLink::Internal(id),
                    Target::Namespaced { namespace, id } => ParsedLink::Namespaced {
                        namespace: namespace.to_owned(),
                        id,
                    },
                    Target::Foreign { prefix, id } => ParsedLink::Foreign {
                        prefix: prefix.to_owned(),
                        id,
                    },
                });
            }
            Span::Markdown { label, url } => {
                // Legacy Markdown uses the rendered label and URL, including nested styles.
                let styled = format!(
                    "{}{}",
                    out.get(label + 1..url - 1)?.blue(),
                    super_num(links.len() + 1).purple()
                );
                if let Ok(target) = Url::parse(out.get(url + 1..end - 1)?) {
                    links.push(ParsedLink::External(target));
                    out.replace_range(label..end, &styled);
                }
            }
            Span::RawUrl(start, text) => {
                if let Ok(url) = Url::parse(text) {
                    let styled = format!("{}{}", text.blue(), super_num(links.len() + 1).purple());
                    links.push(ParsedLink::External(url));
                    out.replace_range(start..end, &styled);
                }
            }
            Span::Styled(start, style, text) => {
                let styled = match style {
                    Style::Highlight => text.reversed(),
                    Style::Italic => text.italic(),
                    Style::Bold => text.bold(),
                    Style::Underline => text.underline(),
                    Style::Strike => text.strikethrough(),
                    Style::Code => text.green(),
                };
                out.replace_range(start..end, &styled.to_string());
            }
        }
    }
    Some(ParsedTask {
        content: out,
        links,
    })
}

/// Converts a unsigned integer into a superscripted string
pub(crate) fn super_num(num: usize) -> String {
    let num_str = num.to_string();
    let mut out = String::with_capacity(num_str.len());
    for char in num_str.chars() {
        out.push(match char {
            '0' => '⁰',
            '1' => '¹',
            '2' => '²',
            '3' => '³',
            '4' => '⁴',
            '5' => '⁵',
            '6' => '⁶',
            '7' => '⁷',
            '8' => '⁸',
            '9' => '⁹',
            _ => unreachable!(),
        });
    }
    out
}

#[cfg(test)]
mod test {
    use super::*;

    fn setup() {
        colored::control::set_override(true);
    }

    #[test]
    fn test_highlight() {
        setup();
        let input = "hello =world=\n";
        let output = parse(input).expect("parse to work");
        assert_eq!("hello \u{1b}[7mworld\u{1b}[0m\n", output.content);
    }

    #[test]
    fn test_highlight_bad() {
        setup();
        let input = "hello =world\n";
        let output = parse(input).expect("parse to work");
        assert_eq!(input, output.content);
    }

    #[test]
    fn test_link() {
        setup();
        let input = "hello [world](https://ngp.computer)\n";
        let output = parse(input).expect("parse to work");
        assert_eq!(
            &[ParsedLink::External(
                Url::parse("https://ngp.computer").unwrap()
            )],
            output.links.as_slice()
        );
        assert_eq!(
            "hello \u{1b}[34mworld\u{1b}[0m\u{1b}[35m¹\u{1b}[0m\n",
            output.content
        );
    }

    #[test]
    fn test_link_no_terminal_link() {
        setup();
        let input = "hello [world](https://ngp.computer\n";
        let output = parse(input).expect("parse to work");
        assert!(output.links.is_empty());
        assert_eq!(input, output.content);
    }
    #[test]
    fn test_link_bad_no_start_link() {
        setup();
        let input = "hello [world]https://ngp.computer)\n";
        let output = parse(input).expect("parse to work");
        assert!(output.links.is_empty());
        assert_eq!(input, output.content);
    }
    #[test]
    fn test_link_bad_no_link() {
        setup();
        let input = "hello [world]\n";
        let output = parse(input).expect("parse to work");
        assert!(output.links.is_empty());
        assert_eq!(input, output.content);
    }

    #[test]
    fn test_internal_link_good() {
        setup();
        let input = "hello [[tsk-123]]\n";
        let output = parse(input).expect("parse to work");
        assert_eq!(&[ParsedLink::Internal(Id(123))], output.links.as_slice());
        assert_eq!(
            "hello \u{1b}[35mtsk-123\u{1b}[0m\u{1b}[35m¹\u{1b}[0m\n",
            output.content
        );
    }

    #[test]
    fn test_internal_link_bad() {
        setup();
        let input = "hello [[tsk-123";
        let output = parse(input).expect("parse to work");
        assert!(output.links.is_empty());
        assert_eq!(input, output.content);
    }

    #[test]
    fn bracket_target_boundaries() {
        setup();
        let cases = [
            (" TSK-+01 ", ParsedLink::Internal(Id(1))),
            ("tsk-0", ParsedLink::Internal(Id(0))),
            ("tsk-4294967295", ParsedLink::Internal(Id(u32::MAX))),
            (
                "équipe/tsk-2",
                ParsedLink::Namespaced {
                    namespace: "équipe".into(),
                    id: Id(2),
                },
            ),
            (
                "a_b-c/ TSK-3 ",
                ParsedLink::Namespaced {
                    namespace: "a_b-c".into(),
                    id: Id(3),
                },
            ),
            (
                "工单-+4",
                ParsedLink::Foreign {
                    prefix: "工单".into(),
                    id: 4,
                },
            ),
            (
                "jira-005",
                ParsedLink::Foreign {
                    prefix: "jira".into(),
                    id: 5,
                },
            ),
        ];
        for (target, expected) in cases {
            let output = parse(&format!("é[[{target}]]!")).unwrap();
            assert_eq!(output.links, vec![expected], "{target}");
            assert!(output.content.contains(target), "{target}");
            assert!(output.content.contains('¹'), "{target}");
        }

        for target in [
            "",
            "tsk-4294967296",
            "jira-4294967296",
            "jira-abc",
            "jira-1 ",
            "jira-team-1",
            "-1",
            "a b/tsk-1",
            "/tsk-1",
            "ns/jira-1",
            "ns/tsk-1/tsk-2",
            "tsk-1|label",
            "tsk-١",
            "<&\"label>",
            "e\u{301}/tsk-1",
        ] {
            let input = format!("see [[{target}]]\n");
            let output = parse(&input).unwrap();
            assert!(output.links.is_empty(), "{target}");
            assert_eq!(output.content, input, "{target}");
        }
    }

    #[test]
    fn bracket_link_references() {
        setup();
        let output =
            parse("[[tsk-1]][[invalid]] [[jira-2]] [[ns/tsk-3]] [[tsk-1]] [[tsk-4").unwrap();
        assert_eq!(
            output.links,
            vec![
                ParsedLink::Internal(Id(1)),
                ParsedLink::Foreign {
                    prefix: "jira".into(),
                    id: 2,
                },
                ParsedLink::Namespaced {
                    namespace: "ns".into(),
                    id: Id(3),
                },
                ParsedLink::Internal(Id(1)),
            ]
        );
        for reference in ['¹', '²', '³', '⁴'] {
            assert!(output.content.contains(reference));
        }
        assert!(output.content.contains("[[invalid]]"));
        assert!(output.content.ends_with("[[tsk-4"));

        // The terminal stack recognizes nested targets and treats backslashes as text.
        for input in ["[[bad [[jira-1]]", r"\[[jira-1]]"] {
            let output = parse(input).unwrap();
            assert_eq!(
                output.links,
                vec![ParsedLink::Foreign {
                    prefix: "jira".into(),
                    id: 1,
                }]
            );
        }
    }

    #[test]
    fn test_italics() {
        setup();
        let input = "hello *world*\n";
        let output = parse(input).expect("parse to work");
        assert_eq!("hello \u{1b}[3mworld\u{1b}[0m\n", output.content);
    }

    #[test]
    fn test_italics_bad() {
        setup();
        let input = "hello *world";
        let output = parse(input).expect("parse to work");
        assert_eq!(input, output.content);
    }

    #[test]
    fn test_bold() {
        setup();
        let input = "hello !world!\n";
        let output = parse(input).expect("parse to work");
        assert_eq!("hello \u{1b}[1mworld\u{1b}[0m\n", output.content);
    }

    #[test]
    fn test_bold_bad() {
        setup();
        let input = "hello !world\n";
        let output = parse(input).expect("parse to work");
        assert_eq!(input, output.content);
    }

    #[test]
    fn test_underline() {
        setup();
        let input = "hello _world_\n";
        let output = parse(input).expect("parse to work");
        assert_eq!("hello \u{1b}[4mworld\u{1b}[0m\n", output.content);
    }

    #[test]
    fn test_underline_bad() {
        setup();
        let input = "hello _world\n";
        let output = parse(input).expect("parse to work");
        assert_eq!(input, output.content);
    }

    #[test]
    fn test_strikethrough() {
        setup();
        let input = "hello ~world~\n";
        let output = parse(input).expect("parse to work");
        assert_eq!("hello \u{1b}[9mworld\u{1b}[0m\n", output.content);
    }

    #[test]
    fn test_strikethrough_bad() {
        setup();
        let input = "hello ~world\n";
        let output = parse(input).expect("parse to work");
        assert_eq!(input, output.content);
    }

    #[test]
    fn test_inlineblock() {
        setup();
        let input = "hello `world`\n";
        let output = parse(input).expect("parse to work");
        assert_eq!("hello \u{1b}[32mworld\u{1b}[0m\n", output.content);
    }

    #[test]
    fn test_inlineblock_bad() {
        setup();
        let input = "hello `world\n";
        let output = parse(input).expect("parse to work");
        assert_eq!(input, output.content);
    }

    #[test]
    fn test_multiple_styles() {
        setup();
        let input = "hello *italic* ~strikethrough~ !bold!\n";
        let output = parse(input).expect("parse to work");
        assert_eq!(
            "hello \u{1b}[3mitalic\u{1b}[0m \u{1b}[9mstrikethrough\u{1b}[0m \u{1b}[1mbold\u{1b}[0m\n",
            output.content
        );
    }

    #[test]
    fn test_foreign_link_jira() {
        setup();
        let input = "see [[jira-123]]\n";
        let output = parse(input).expect("parse to work");
        assert_eq!(
            &[ParsedLink::Foreign {
                prefix: "jira".to_string(),
                id: 123
            }],
            output.links.as_slice()
        );
    }

    #[test]
    fn test_foreign_link_gitlab() {
        setup();
        let input = "related to [[gl-456]]\n";
        let output = parse(input).expect("parse to work");
        assert_eq!(
            &[ParsedLink::Foreign {
                prefix: "gl".to_string(),
                id: 456
            }],
            output.links.as_slice()
        );
    }

    #[test]
    fn test_mixed_internal_and_foreign_links() {
        setup();
        let input = "see [[tsk-1]] and [[jira-99]]\n";
        let output = parse(input).expect("parse to work");
        assert_eq!(
            &[
                ParsedLink::Internal(Id(1)),
                ParsedLink::Foreign {
                    prefix: "jira".to_string(),
                    id: 99
                }
            ],
            output.links.as_slice()
        );
    }

    /// `[[jira-abc]]` looks like a foreign link but the id portion isn't
    /// numeric. The parser must not panic; the bracketed text is left as plain
    /// content and no link is registered.
    #[test]
    fn test_foreign_link_bad_no_number() {
        setup();
        let input = "see [[jira-abc]]\n";
        let output = parse(input).expect("parse to work");
        assert!(output.links.is_empty());
        assert_eq!(input, output.content);
    }

    /// `[[plain text]]` doesn't match any link form. Same as above: no panic,
    /// content preserved, no link registered.
    #[test]
    fn test_internal_link_unparseable_contents() {
        setup();
        let input = "see [[not a link]]\n";
        let output = parse(input).expect("parse to work");
        assert!(output.links.is_empty());
        assert_eq!(input, output.content);
    }

    /// `[[<namespace>/tsk-N]]` registers as a Namespaced link — used for
    /// cross-namespace references within a single git repo.
    #[test]
    fn test_namespaced_link() {
        setup();
        let input = "see [[ns/tsk-12]]\n";
        let output = parse(input).expect("parse to work");
        assert_eq!(
            &[ParsedLink::Namespaced {
                namespace: "ns".into(),
                id: Id(12)
            }],
            output.links.as_slice()
        );
    }

    /// A bracketed phrase whose namespace segment contains a non-ident
    /// character isn't a valid link; keep the text and don't register one.
    #[test]
    fn test_namespaced_link_invalid_namespace() {
        setup();
        let input = "see [[a b/tsk-12]]\n";
        let output = parse(input).expect("parse to work");
        assert!(output.links.is_empty(), "{:?}", output.links);
        assert_eq!(input, output.content);
    }
}
