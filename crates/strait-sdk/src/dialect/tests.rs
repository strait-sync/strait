// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

use super::*;

/// Each run's text, as the forge renders it.
fn texts(scan: &Scan) -> Vec<&str> {
    scan.runs.iter().map(Run::text).collect()
}

#[test]
fn a_body_s_runs_leave_out_code_links_and_raw_code() {
    let body = "Fix #1 in `#2`\n\n```\n#3\n```\n\n    #4\n\n[see #5](https://x.org) ![#6](i.png) \
                <code>#7</code> <pre>#8</pre> <a href=\"x\">#9</a> <span>#10</span> <!-- #11 -->";
    let scan = scan(body, TextKind::Body);
    let joined = texts(&scan).concat();
    for kept in ["#1", "#10"] {
        assert!(joined.contains(kept), "{kept} is linkable text: {joined:?}");
    }
    for skipped in ["#2", "#3", "#4", "#5", "#6", "#7", "#8", "#9", "#11"] {
        assert!(!joined.contains(skipped), "{skipped} isn't: {joined:?}");
    }
}

/// How the scanner takes the text node `#1` of a body, which no run holds.
fn other(body: &str) -> Autolinked {
    let scan = scan(body, TextKind::Body);
    assert!(!texts(&scan).concat().contains("#1"), "{body:?}");
    let found = scan.others.iter().find(|run| run.text().contains("#1"));
    found.map_or(Autolinked::No, Run::autolinked)
}

#[test]
fn a_forge_may_autolink_in_a_skipped_element_a_renderer_may_have_closed() {
    for body in [
        "a <code>\n\n#1",
        "> <pre>\n\n#1",
        "<div><pre></div>#1",
        "x <a href=\"x\"><a></a>#1",
        "[x </a>#1](https://x.org)",
        "| <pre> | #1 |\n| - | - |",
        "> <pre></blockquote>#1",
        "x <select><pre>#1",
        "x <textarea>#1</textarea>",
    ] {
        assert_eq!(other(body), Autolinked::Maybe, "{body:?}");
    }
    for body in [
        "x <code>#1</code>",
        "<pre><code>\n\n#1\n</code></pre>",
        "x <a href=\"x\"><b>#1</b></a>",
        "[x *#1*](https://x.org)",
        "[![#1](i.png)](https://x.org)",
        "<pre>\nx\n#1\n</pre>",
    ] {
        assert_eq!(other(body), Autolinked::No, "{body:?}");
    }
}

#[test]
fn the_code_of_a_body_is_what_every_renderer_takes_for_code() {
    let body = "a `b` c\n\n```\nd\n```\n\n<pre>\n/e\n</pre>\n\nx <code>f</code>\n";
    let scan = scan(body, TextKind::Body);
    let code = scan.code.iter().map(|range| body[range.clone()].trim_end());
    assert_eq!(code.collect::<Vec<_>>(), ["`b`", "```\nd\n```", "/e"]);
}

#[test]
fn text_between_raw_html_tags_is_a_run_in_html_context() {
    let body = "<details>\n<summary>Fix #1</summary>\n\nBody #2\n\n</details>\n";
    let scan = scan(body, TextKind::Body);
    let summary = scan.runs.iter().find(|run| run.text() == "Fix #1").unwrap();
    assert_eq!(summary.context(), Context::Html);
    let paragraph = scan
        .runs
        .iter()
        .find(|run| run.text() == "Body #2")
        .unwrap();
    assert_eq!(paragraph.context(), Context::Markdown);
}

#[test]
fn raw_html_holds_any_character() {
    let body = "<details><summary>D\u{e9}tails #1 \u{1f44d}</summary>\n<!-- \u{e9} -->\n</details>";
    assert_eq!(
        texts(&scan(body, TextKind::Body)),
        ["D\u{e9}tails #1 \u{1f44d}"]
    );
    assert!(is_closed(body));
}

#[test]
fn a_run_maps_rendered_offsets_back_to_the_source_escapes_and_entities_whole() {
    let body = "a \\#1 b &#35;2 c #3";
    let scan = scan(body, TextKind::Body);
    let run = &scan.runs[0];
    assert_eq!(run.text(), "a #1 b #2 c #3");
    let source = |needle: &str| {
        let at = run.text().find(needle).unwrap();
        &body[run.source(at..at + needle.len())]
    };
    assert_eq!(
        source("#1"),
        "\\#1",
        "the escape goes with the character it escapes"
    );
    assert_eq!(source("#2"), "&#35;2", "an entity maps whole");
    assert_eq!(source("#3"), "#3");
    assert_eq!(source("b"), "b");
}

#[test]
fn entities_in_raw_html_are_decoded_as_an_html_parser_does() {
    let cases = [
        ("caf&#233; &amp; x", "caf\u{e9} & x"),
        (
            "&#64;a &commat;b &#x40;c &#X40;d &#0064;e",
            "@a @b @c @d @e",
        ),
        // An HTML parser takes a number without its semicolon, and the oldest names.
        ("&#64f &#x40g &nbsp@h &eacute@i", "@f @g \u{a0}@h \u{e9}@i"),
        (
            "&commat@j &nosuch;@k &@l &#@m &#x@n & &;",
            "&commat@j &nosuch;@k &@l &#@m &#x@n & &;",
        ),
        (
            "&#0;@o &#xD800;@p &#99999999999;@q",
            "\u{fffd}@o \u{fffd}@p \u{fffd}@q",
        ),
        // Decoded once.
        ("&amp;commat;r", "&commat;r"),
    ];
    for (source, expected) in cases {
        let body = format!("<div>{source}</div>");
        assert_eq!(texts(&scan(&body, TextKind::Body)), [expected], "{source}");
    }

    let body = "<p>\u{e9} &commat;alice &num;1 #2</p>";
    let scan = scan(body, TextKind::Body);
    let run = &scan.runs[0];
    let source = |needle: &str| {
        let at = run.text().find(needle).unwrap();
        &body[run.source(at..at + needle.len())]
    };
    assert_eq!(source("@alice"), "&commat;alice", "an entity maps whole");
    assert_eq!(source("#1"), "&num;1");
    assert_eq!(source("#2"), "#2");
}

#[test]
fn soft_breaks_stay_in_one_run_and_a_title_is_one_run() {
    let scan = scan("one #1\ntwo #2", TextKind::Body);
    assert_eq!(texts(&scan), ["one #1\ntwo #2"]);

    let title = scan_title("Fix `#1` and <b>#2</b>");
    assert_eq!(texts(&title), ["Fix `#1` and <b>#2</b>"]);
    assert_eq!(title.runs[0].context(), Context::Title);
}

fn scan_title(text: &str) -> Scan {
    scan(text, TextKind::Title)
}

#[test]
fn an_autolink_s_url_is_reported_inside_its_brackets() {
    let body = "see <https://github.com/o/r/issues/1> and <me@example.com>";
    let scan = scan(body, TextKind::Body);
    let urls: Vec<_> = scan
        .autolinks
        .iter()
        .map(|range| &body[range.clone()])
        .collect();
    assert_eq!(urls, ["https://github.com/o/r/issues/1"]);
}

#[test]
fn a_text_is_closed_unless_something_is_left_open_at_its_end() {
    for closed in [
        "",
        "plain #1",
        "```\ncode\n```\n",
        "~~~~\ncode\n~~~~",
        "<!-- a comment -->\n",
        "<details><summary>x</summary>\n\nbody\n\n</details>\n",
        "<pre>\nx\n</pre>",
        "text `<details>` in code",
        "```\n</details>\n```",
        "<div>\nan HTML block ends at a blank line",
    ] {
        assert!(is_closed(closed), "{closed:?} is closed");
    }
    for open in [
        "```\nan unclosed fence",
        "~~~\ncode\n```",
        "````\ncode\n```\n",
        "<!-- an unclosed comment",
        "text\n\n<!--\nan unclosed comment\n",
        "<details>\n<summary>open</summary>\n\nbody",
        "<details><summary>x</summary>\n\n<details>\n\n</details>",
        "body\n\n</details>\n\nspam",
        "<pre>\nunclosed",
        "<script>\nunclosed",
    ] {
        assert!(!is_closed(open), "{open:?} isn't closed");
    }
}

#[test]
fn inline_code_takes_a_fence_longer_than_any_backtick_run_and_pads_a_backtick_at_an_end() {
    assert_eq!(inline_code("!3"), "`!3`");
    assert_eq!(inline_code("a`b"), "``a`b``");
    assert_eq!(inline_code("a``b`c"), "```a``b`c```");
    assert_eq!(inline_code("`x"), "`` `x ``");
    assert_eq!(inline_code("x`"), "`` x` ``");
    assert_eq!(
        inline_code(" x "),
        "`  x  `",
        "a space at both ends would be stripped"
    );
}

#[test]
fn html_code_escapes_its_content() {
    assert_eq!(html_code("[[a<b&c]]"), "<code>[[a&lt;b&amp;c]]</code>");
    assert_eq!(html_code("[[x|y]]"), "<code>[[x&#124;y]]</code>");
}

/// Where each link's destination starts, and what it reads as.
#[test]
fn a_link_s_destination_is_found_where_it_is_written() {
    let found = |text: &str| -> Vec<(String, String)> {
        let scan = scan(text, TextKind::Body);
        let destinations = scan.destinations.into_iter();
        destinations
            .map(|found| {
                let written = &text[found.start..];
                (written.chars().take(3).collect(), found.url)
            })
            .collect()
    };
    let one = |start: &str, url: &str| vec![(start.to_string(), url.to_string())];
    for (text, expected) in [
        ("[x](abc)", one("abc", "abc")),
        ("[x]( <abc> \"t\")", one("abc", "abc")),
        ("[](abc)", one("abc", "abc")),
        ("a [**b** `](c`](abc)", one("abc", "abc")),
        ("[a\\]](\nabc)", one("abc", "abc")),
        ("> [x](\n> abc)", one("abc", "abc")),
        ("[![i](img)](abc)", one("abc", "abc")),
        ("[x](&#64;a\\_b)", one("&#6", "@a_b")),
        // A definition is written once, whatever links take it.
        (
            "[r] [x][r]\n\n[r]: <abc> 't'\n[q]: d",
            [one("abc", "abc"), one("d", "d")].concat(),
        ),
        ("[a\\]:]\n\n[a\\]:]: abc", one("abc", "abc")),
        ("`[x](abc)` ![x](abc) <https://x.org> [x]", vec![]),
    ] {
        assert_eq!(found(text), expected, "{text:?}");
    }
}

#[test]
fn a_destination_is_found_whole_and_an_image_s_apart_from_a_link_s() {
    let written = |text: &str, found: Vec<LinkDestination>| -> Vec<String> {
        let found = found.into_iter();
        found
            .map(|found| text[found.start..found.end].to_string())
            .collect()
    };
    // Each text, with what its links' destinations and its images' are written as.
    for (text, links, images) in [
        ("![x](abc)", vec![], vec!["abc"]),
        ("[x](a(b)c \"t\") y", vec!["a(b)c"], vec![]),
        ("[x](<a b)c>)", vec!["a b)c"], vec![]),
        ("[x](a\\)b)", vec!["a\\)b"], vec![]),
        ("[x]() ![y]()", vec![""], vec![""]),
        // With no text, or with nothing but space in it.
        ("![](abc)", vec![], vec!["abc"]),
        ("[](abc) ![](<d> 't')", vec!["abc"], vec!["d"]),
        ("[![](img)](abc)", vec!["abc"], vec!["img"]),
        ("![ ](abc) [ ](d)", vec!["d"], vec!["abc"]),
        ("![x ](abc) [x ](d)", vec!["d"], vec!["abc"]),
        ("![\n](abc) ![x\n](d)", vec![], vec!["abc", "d"]),
        ("> ![\n> ](abc)", vec![], vec!["abc"]),
        ("![](abc)![](d)", vec![], vec!["abc", "d"]),
        // The `>` of a URL of its own isn't a quote's.
        ("[<https://x.org>](abc)", vec!["abc"], vec![]),
        ("[![i](img 't')](abc)", vec!["abc"], vec!["img"]),
        ("![a [b](c) d](\n<e>)", vec!["c"], vec!["e"]),
        ("> ![x](\n> abc)", vec![], vec!["abc"]),
        // A definition is one of either.
        ("![x][r]\n\n[r]: <abc> 't'", vec!["abc"], vec![]),
        ("`![x](abc)`\n\n    ![x](abc)", vec![], vec![]),
    ] {
        let scan = scan(text, TextKind::Body);
        assert_eq!(written(text, scan.destinations), links, "{text:?}");
        assert_eq!(written(text, scan.images), images, "{text:?}");
    }
}
