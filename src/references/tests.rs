use super::linked_refs;

#[test]
fn stored_ref_normalization() {
    // Stored references collapse numeric aliases but preserve namespace spelling.
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "work",
            "[[tsk-1]] [[TSK-+001]] [[work/tsk-01]] [[work-1]]",
            &["[[work-1]]"],
        ),
        (
            "work",
            "[[Work/tsk-2]] [[WORK-2]] [[tsk/tsk-2]] [[tsk-2]]",
            &["[[WORK-2]]", "[[Work-2]]", "[[tsk-2]]", "[[work-2]]"],
        ),
        (
            "work",
            "[[a-b/tsk-3]] [[a_b-+004]] [[équipe/tsk-5]]",
            &["[[a-b-3]]", "[[a_b-4]]", "[[équipe-5]]"],
        ),
        (
            "work",
            "[[ ns/tsk-1]] [[ns /tsk-2]] [[ns/ TSK-+003 ]]",
            &["[[ns-3]]"],
        ),
        (
            "work",
            "[[ jira-1]] [[jira-2 ]] [[jira-003]] [[ tsk-004 ]]",
            &["[[jira-3]]", "[[work-4]]"],
        ),
        (
            "other",
            "[[tsk-0]] [[jira-4294967295]] [[ns/tsk-4294967295]]",
            &["[[jira-4294967295]]", "[[ns-4294967295]]", "[[other-0]]"],
        ),
    ];

    for &(namespace, content, expected) in cases {
        let expected = expected.iter().map(|value| (*value).to_string()).collect();
        assert_eq!(linked_refs(namespace, content), expected, "{content:?}");
    }
}

#[test]
fn malformed_refs_do_not_hide_peers() {
    // Invalid targets contribute no stored reference and do not abort the scan.
    for target in [
        "",
        "1",
        "tsk--1",
        "tsk-4294967296",
        "jira-4294967296",
        "ns/tsk-4294967296",
        "jira-team-1",
        "ns/jira-1",
        "ns/tsk-1/tsk-2",
        "tsk-1|label",
        "tsk-١",
        "e\u{301}/tsk-1",
    ] {
        let content = format!("[[tsk-7]][[{target}]][[ns/tsk-8]] [[tsk-9");
        let expected = ["[[ns-8]]".to_string(), "[[work-7]]".to_string()].into();
        assert_eq!(linked_refs("work", &content), expected, "{target:?}");
    }
}

#[test]
fn nested_ref_contexts() {
    // The terminal parser recognizes targets even inside literal-looking text.
    let cases: &[(&str, &[&str])] = &[
        ("[[bad [[ns/tsk-2]]", &["[[ns-2]]"]),
        ("[[ns/tsk-1 [[jira-2]]]]", &["[[jira-2]]"]),
        ("[[[tsk-3]]]", &["[[work-3]]"]),
        (r"\[[tsk-4]]", &["[[work-4]]"]),
        ("`[[tsk-5]]`", &["[[work-5]]"]),
        ("é[[tsk-6]]suffix", &["[[work-6]]"]),
        ("[[bad [[invalid]]]] [[tsk-7]]", &["[[work-7]]"]),
        ("<https://example.test> [[tsk-8]]", &["[[work-8]]"]),
        ("[label](https://example.test) [[tsk-9]]", &["[[work-9]]"]),
    ];

    for &(content, expected) in cases {
        let expected = expected.iter().map(|value| (*value).to_string()).collect();
        assert_eq!(linked_refs("work", content), expected, "{content:?}");
    }
}
