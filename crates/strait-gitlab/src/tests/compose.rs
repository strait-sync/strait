// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `compose` with the fallbacks only (NEU-9, NEU-10, NEU-14, NEU-18). Each expected text was
//! checked on GitLab 19.6: it stores it as written, links nothing in it, mentions nobody and
//! runs nothing.

use strait_sdk::protocol::{
    ByteRange, ComposeText, Fallback, Rendering, ResolvedSpan, Syntax, Technique, TextKind,
};

use super::*;

/// A text whose spans are marked `⟦…⟧`, each with its rendering.
fn marked(kind: TextKind, marked: &str, renderings: Vec<Rendering>) -> ComposeText {
    let (mut text, mut starts, mut ends) = (String::new(), Vec::new(), Vec::new());
    for c in marked.chars() {
        match c {
            '⟦' => starts.push(text.len() as u64),
            '⟧' => ends.push(text.len() as u64),
            c => text.push(c),
        }
    }
    assert_eq!((starts.len(), ends.len()), (renderings.len(), starts.len()));
    let ranges = starts.into_iter().zip(ends);
    ComposeText {
        kind,
        text,
        spans: ranges
            .zip(renderings)
            .map(|((start, end), rendering)| ResolvedSpan {
                start,
                end,
                rendering,
            })
            .collect(),
        blocks: Vec::new(),
    }
}

fn compose(text: ComposeText) -> Composed {
    let mut composed = gitlab(&Replay::default())
        .compose(Compose {
            texts: vec![text],
            external_tracker: None,
            command_ran: None,
        })
        .unwrap();
    composed.remove(0)
}

fn body(text: &str) -> String {
    compose(marked(TextKind::Body, text, vec![])).text
}

fn title(text: &str) -> String {
    compose(marked(TextKind::Title, text, vec![])).text
}

fn text(text: &str) -> Rendering {
    Rendering::Text { text: text.into() }
}

fn link(text: &str) -> Rendering {
    Rendering::Link {
        text: text.into(),
        url: "https://github.com/octo/gadgets/issues/15".into(),
    }
}

fn reference(path: Option<(&str, &str)>, number: u64) -> Rendering {
    let repository = path.map(|(owner, name)| RepositoryPath {
        owner: owner.into(),
        name: name.into(),
    });
    Rendering::Reference { repository, number }
}

#[test]
fn a_body_s_mentions_and_references_are_inline_code() {
    let cases = [
        ("by @alice, #1 and !2.", "by `@alice`, `#1` and `!2`."),
        ("@all, @group/sub/", "`@all`, `@group/sub`/"),
        ("me@example.com, a@b", "me@example.com, a@b"),
        ("\u{e9}@alice", "\u{e9}`@alice`"),
        ("widgets#1", "widgets`#1`"),
        ("# 1, #a, a ! b", "# 1, #a, a ! b"),
        ("#1@alice", "`#1@alice`"),
        ("&#64;alice \\@bob", "`@alice` `@bob`"),
        ("`@alice` and [see #1](x)", "`@alice` and [see #1](x)"),
        ("<div>@alice</div>", "<div><code>@alice</code></div>"),
        // GitLab decodes the entities of raw HTML before it looks for them.
        (
            "<p>caf&#233; &commat;alice &#64bob &nbsp@carol &num;1</p>",
            "<p>caf&#233; <code>@alice</code> <code>@bob</code> &nbsp<code>@carol</code> \
             <code>#1</code></p>",
        ),
        ("| a |\n| - |\n| @b |", "| a |\n| - |\n| `@b` |"),
        // A fence would join the backtick of the code before.
        ("`a`@bob", "`a`<code>@bob</code>"),
    ];
    for (source, expected) in cases {
        assert_eq!(body(source), expected, "{source:?}");
    }
}

#[test]
fn a_line_that_starts_with_a_slash_is_inline_code() {
    let cases = [
        ("a\n/close\nb", "a\n`/close`\nb"),
        ("/label ~a `b`  \nc", "`` /label ~a `b` ``  \nc"),
        ("/usr/bin @alice", "`/usr/bin @alice`"),
        ("a /close\n /close", "a /close\n /close"),
        ("```\n/close\n```", "```\n/close\n```"),
        ("a `b\n/close c`", "a `b\n/close c`"),
        // GitLab takes the `\r` out first, which makes a line of the command.
        ("a\r\n\r/close", "a\n`/close`"),
        // It runs a command inside a link, a tag and raw code.
        ("[a\n/close\nb](x)", "[a\n`/close`\nb](x)"),
        ("a <code>\n/close\n</code>", "a <code>\n`/close`\n</code>"),
        // The code that starts on the line stays code.
        ("/a `b\n@c` d", "`` /a `b @c` `` d"),
        ("/a | b", "<code>/a &#124; b</code>"),
        // The end of a tag begun on another line stays one, on a line that starts otherwise.
        ("<img\nsrc=\"x\"\n/>", "<img\nsrc=\"x\"\n />"),
        (
            "<img\nsrc=\"x\"\n/> @alice",
            "<img\nsrc=\"x\"\n /> `@alice`",
        ),
        ("```\n/>\n```", "```\n/>\n```"),
        ("<pre>\n/close\n</pre>", "<pre>\n/close\n</pre>"),
    ];
    for (source, expected) in cases {
        assert_eq!(body(source), expected, "{source:?}");
    }
}

/// GitLab reads these lines as definitions, where a tag starts raw HTML that holds no code.
/// GitHub shows them as they are written.
#[test]
fn a_line_that_would_start_a_definition_is_text() {
    let cases = [
        ("a\n\n: <h1>@alice", "a\n\n\\: <h1>`@alice`"),
        ("a\n~\tb", "a\n\\~\tb"),
        ("> a\n>\n>   : b", "> a\n>\n>   \\: b"),
        ("- a\n\n  : b", "- a\n\n  \\: b"),
        ("a\n\n\\: b", "a\n\n\\: b"),
        ("a : b\n:c\n~~d~~", "a : b\n:c\n~~d~~"),
        ("```\n: a\n```", "```\n: a\n```"),
        ("<pre>\n: a\n</pre>", "<pre>\n: a\n</pre>"),
    ];
    for (source, expected) in cases {
        assert_eq!(body(source), expected, "{source:?}");
    }
}

/// What GitLab takes for something else than GitHub does, so that a mention would leave the
/// code it is written in.
#[test]
fn a_mention_stays_neutralised_where_gitlab_reads_markdown_its_own_way() {
    let cases = [
        // A backtick that closes nothing would pair with the fence.
        ("a ` b @c", "a \\` b `@c`"),
        ("[a ` b](x) @c", "[a \\` b](x) `@c`"),
        // Math holds text, in which no code is read.
        ("$5 to @c (US$)", "\\$5 to `@c` (US\\$)"),
        ("$a`b$ @c `d", "\\$a`b$ @c `d"),
        ("$5 and `$HOME`", "\\$5 and `$HOME`"),
        ("$a$ and $b$", "$a$ and $b$"),
        ("$a$\n\n@c", "$a$\n\n`@c`"),
        // GitLab drops these tags, and reads no `<code>` between them.
        ("a <Style>@c</Style>", "a &lt;Style>`@c`&lt;/Style>"),
        ("`<style>` <title-x>", "`<style>` <title-x>"),
        // A link and raw code that GitLab closes before the mention.
        ("> <pre>\n\n@c", "> <pre>\n\n`@c`"),
        ("[a </a>@c](x)", "[a </a>`@c`](x)"),
    ];
    for (source, expected) in cases {
        assert_eq!(body(source), expected, "{source:?}");
    }
}

#[test]
fn a_body_is_composed_as_gitlab_stores_it() {
    assert_eq!(body("a\r\nb  \r\n\r\n \t"), "a\nb");
    assert_eq!(title(" \ta  b "), "a  b");
    let unchanged = "  Une phrase, *gras*, &amp; et \\* `$HOME` ` seul.\n\n- [ ] a\n\n$x$";
    assert_eq!(body(unchanged), unchanged.replace("` seul", "\\` seul"));
}

#[test]
fn a_title_s_mentions_and_references_are_between_single_backticks() {
    let cases = [
        ("by @alice, #1 and !2", "by `@alice`, `#1` and `!2`"),
        ("`@alice` ``@bob``", "`@alice` ```@bob```"),
        // A backslash escapes a backtick, and only opens nothing.
        ("\\@alice", "`\\@alice`"),
        ("a\\`@alice`", "a\\``@alice``"),
        ("`a\\`@alice", "`a\\``@alice`"),
        // One backtick more makes code of what follows a lone one.
        ("a ` b @c, #1 d", "a ` b @c, #1` d"),
        ("@c ` d", "`@c` ` d"),
        ("<b>@alice</b> $#1$", "<b>`@alice`</b> $`#1`$"),
        ("/close | a", "/close | a"),
    ];
    for (source, expected) in cases {
        assert_eq!(title(source), expected, "{source:?}");
    }
}

#[test]
fn resolved_spans_are_written_in_gitlab_s_dialect() {
    let commit = Rendering::Commit {
        repository: Some(RepositoryPath {
            owner: "acme/replicas".into(),
            name: "gadgets".into(),
        }),
        sha: "abc1234".into(),
    };
    let url = || Rendering::Url {
        url: "https://x.org/@a".into(),
    };
    let composed = compose(marked(
        TextKind::Body,
        "⟦#1⟧ ⟦#2⟧ ⟦a@b⟧ ⟦#3⟧ !⟦#3⟧ ⟦@d⟧ ⟦e_f⟧ ⟦u⟧\n\n<div>⟦u⟧ ⟦#3⟧</div>",
        vec![
            reference(None, 7),
            reference(Some(("acme/replicas", "gadgets")), 8),
            commit,
            link("octo/gadgets#15"),
            link("octo/gadgets#15"),
            text("@d"),
            text("e_f"),
            url(),
            url(),
            link("octo/gadgets#15"),
        ],
    ));
    let target = "https://github.com/octo/gadgets/issues/15";
    let raw = format!("<a href=\"{target}\">octo/gadgets#15</a>");
    assert_eq!(
        composed.text,
        format!(
            "#7 acme/replicas/gadgets#8 acme/replicas/gadgets@abc1234 [octo/gadgets#15]({target}) \
             !{raw} `@d` e\\_f https://x.org/@a\n\n\
             <div><a href=\"https://x.org/@a\">https://x.org/@a</a> {raw}</div>"
        )
    );
    let title = compose(marked(
        TextKind::Title,
        "Fix ⟦#1⟧, ⟦#3⟧ by ⟦@d⟧",
        vec![reference(None, 7), link("octo/gadgets#15"), text("@d")],
    ));
    assert_eq!(title.text, "Fix #7, `octo/gadgets#15` by `@d`");
    let code = |syntax| Fallback {
        syntax,
        technique: Technique::InlineCode,
    };
    assert_eq!(composed.degraded, [code(Syntax::Mention)]);
    assert_eq!(
        title.degraded,
        [code(Syntax::Number), code(Syntax::Mention)]
    );
}

/// A span written as a link leaves a mention right after it in a text node of its own.
#[test]
fn a_mention_next_to_a_span_is_neutralised() {
    let composed = |kind| compose(marked(kind, "⟦#1⟧@d", vec![reference(None, 7)])).text;
    assert_eq!(composed(TextKind::Body), "#7<code>@d</code>");
    assert_eq!(composed(TextKind::Title), "#7`@d`");
}

#[test]
fn each_fallback_is_recorded_in_text_order() {
    let source = "!1 by @alice\n\n/close @bob\n\n#2";
    let composed = compose(marked(TextKind::Body, source, vec![]));
    assert_eq!(
        composed
            .degraded
            .iter()
            .map(|f| f.syntax)
            .collect::<Vec<_>>(),
        [
            Syntax::Pull,
            Syntax::Mention,
            Syntax::QuickAction,
            Syntax::Number
        ]
    );
}

#[test]
fn strait_s_block_lines_are_left_as_they_are() {
    let marker = "<!-- strait origin @a #1 -->";
    let source = format!("{marker}\n@alice\n");
    let mut text = marked(TextKind::Body, &source, vec![]);
    text.blocks = vec![ByteRange {
        start: 0,
        end: marker.len() as u64,
    }];
    assert_eq!(compose(text).text, format!("{marker}\n`@alice`"));
}

#[test]
fn a_range_that_is_not_one_of_the_text_is_a_protocol_error() {
    let text = |ranges: &[(u64, u64)], block: Option<(u64, u64)>| ComposeText {
        kind: TextKind::Body,
        text: "\u{e9}a @b".into(),
        spans: ranges
            .iter()
            .map(|(start, end)| ResolvedSpan {
                start: *start,
                end: *end,
                rendering: reference(None, 1),
            })
            .collect(),
        blocks: block
            .map(|(start, end)| ByteRange { start, end })
            .into_iter()
            .collect(),
    };
    for (ranges, block) in [
        (&[(1, 2)][..], None),
        (&[(2, 9)], None),
        (&[(3, 2)], None),
        (&[(2, 4), (3, 5)], None),
        (&[(0, 2)], Some((0, 3))),
    ] {
        let composed = gitlab(&Replay::default()).compose(Compose {
            texts: vec![text(ranges, block)],
            external_tracker: None,
            command_ran: None,
        });
        assert!(matches!(composed, Err(Outcome::ProtocolError { .. })));
    }
}
