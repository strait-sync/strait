// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `compose`, with the fallbacks where nothing is proven (NEU-9, NEU-10, NEU-14, NEU-18) and
//! with every technique proven (NEU-8). Each expected text was checked on GitLab
//! 19.6: it stores it as written, links nothing in it, mentions nobody and runs nothing. What
//! only its Enterprise Edition links is after GitLab's documentation.

use strait_sdk::protocol::{
    ByteRange, ComposeText, DeclaredTechnique, Fallback, Rendering, ResolvedSpan, Syntax,
    Technique, TechniqueReason, TextKind,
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

async fn compose(text: ComposeText) -> Composed {
    compose_with(text, vec![]).await
}

async fn compose_with(text: ComposeText, techniques: Vec<DeclaredTechnique>) -> Composed {
    let mut composed = gitlab(&Replay::default())
        .compose(Compose {
            texts: vec![text],
            external_tracker: None,
            command_ran: None,
            techniques,
        })
        .await
        .unwrap();
    composed.remove(0)
}

/// Every technique, proven in the scratch namespace.
fn all_proven() -> Vec<DeclaredTechnique> {
    let candidates = crate::techniques::candidates().into_iter();
    candidates
        .map(|candidate| DeclaredTechnique {
            syntax: candidate.syntax,
            place: candidate.place,
            technique: candidate.technique,
            reason: TechniqueReason::Scratch,
        })
        .collect()
}

/// A text composed for an instance on which every technique is proven.
async fn proven(kind: TextKind, text: &str) -> Composed {
    compose_with(marked(kind, text, vec![]), all_proven()).await
}

async fn body(text: &str) -> String {
    compose(marked(TextKind::Body, text, vec![])).await.text
}

async fn title(text: &str) -> String {
    compose(marked(TextKind::Title, text, vec![])).await.text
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

#[tokio::test]
async fn a_body_s_mentions_and_references_are_inline_code() {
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
        assert_eq!(body(source).await, expected, "{source:?}");
    }
}

#[tokio::test]
async fn a_line_that_starts_with_a_slash_is_inline_code() {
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
        assert_eq!(body(source).await, expected, "{source:?}");
    }
}

/// GitLab reads these lines as definitions, where a tag starts raw HTML that holds no code.
/// GitHub shows them as they are written.
#[tokio::test]
async fn a_line_that_would_start_a_definition_is_text() {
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
        assert_eq!(body(source).await, expected, "{source:?}");
    }
}

/// What GitLab takes for something else than GitHub does, so that a mention would leave the
/// code it is written in.
#[tokio::test]
async fn a_mention_stays_neutralised_where_gitlab_reads_markdown_its_own_way() {
    let cases = [
        // A backtick that closes nothing would pair with the fence.
        ("a ` b @c", "a \\` b `@c`"),
        ("[a ` b](x) @c", "[a \\` b](x) `@c`"),
        // Math holds text, in which no code is read.
        ("$a to @c (US$)", "\\$a to `@c` (US\\$)"),
        ("$a`b$ @c `d", "\\$a`b$ @c `d"),
        ("$a and `$HOME`", "\\$a and `$HOME`"),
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
        assert_eq!(body(source).await, expected, "{source:?}");
    }
}

#[tokio::test]
async fn a_body_is_composed_as_gitlab_stores_it() {
    assert_eq!(body("a\r\nb  \r\n\r\n \t").await, "a\nb");
    assert_eq!(title(" \ta  b ").await, "a  b");
    let unchanged = "  Une phrase, *gras*, &amp; et \\* `$HOME` ` seul.\n\n- [ ] a\n\n$x$";
    assert_eq!(
        body(unchanged).await,
        unchanged.replace("` seul", "\\` seul")
    );
}

#[tokio::test]
async fn a_title_s_mentions_and_references_are_between_single_backticks() {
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
        // A bracket form ends at one, and what follows it is read on its own.
        ("[epic:a`b]", "`[epic:a``b]"),
        ("[feature_flag:1]`@a, b]", "`[feature_flag:1]``@a`, b]"),
        ("[feature_flag:1]`@a`@b]", "`[feature_flag:1]``@a``@b`]"),
        ("<b>@alice</b> $#1$", "<b>`@alice`</b> $`#1`$"),
        ("/close | a", "/close | a"),
    ];
    for (source, expected) in cases {
        assert_eq!(title(source).await, expected, "{source:?}");
    }
}

#[tokio::test]
async fn resolved_spans_are_written_in_gitlab_s_dialect() {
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
    ))
    .await;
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
    ))
    .await;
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
#[tokio::test]
async fn a_mention_next_to_a_span_is_neutralised() {
    let composed = async |kind| {
        compose(marked(kind, "⟦#1⟧@d", vec![reference(None, 7)]))
            .await
            .text
    };
    assert_eq!(composed(TextKind::Body).await, "#7<code>@d</code>");
    assert_eq!(composed(TextKind::Title).await, "#7`@d`");
}

#[tokio::test]
async fn each_fallback_is_recorded_in_text_order() {
    let source = "!1 by @alice\n\n/close @bob\n\n#2";
    let composed = compose(marked(TextKind::Body, source, vec![])).await;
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

#[tokio::test]
async fn strait_s_block_lines_are_left_as_they_are() {
    let marker = "<!-- strait origin @a #1 -->";
    let source = format!("{marker}\n@alice\n");
    let mut text = marked(TextKind::Body, &source, vec![]);
    text.blocks = vec![ByteRange {
        start: 0,
        end: marker.len() as u64,
    }];
    assert_eq!(compose(text).await.text, format!("{marker}\n`@alice`"));
}

#[tokio::test]
async fn a_range_that_is_not_one_of_the_text_is_a_protocol_error() {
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
        let composed = gitlab(&Replay::default())
            .compose(Compose {
                texts: vec![text(ranges, block)],
                external_tracker: None,
                command_ran: None,
                techniques: vec![],
            })
            .await;
        assert!(matches!(composed, Err(Outcome::ProtocolError { .. })));
    }
}

/// Every syntax of NEU-5, where nothing is proven and where all is, with what each is recorded
/// as. A technique that isn't a backslash is the same on both.
#[tokio::test]
async fn each_syntax_gitlab_alone_links_carries_its_technique() {
    use Syntax::*;
    let sha = "1fe2d8bb8d363ebe23542a4e4f37fd11ab2cf919";
    let range = format!("7a022ba...{sha}");
    let commit = format!("acme/widgets@{sha}");
    let cases = [
        ("!1", "`!1`", "\\!1", Pull),
        ("GL-1", "`GL-1`", "`GL-1`", Number),
        ("xGL-1", "x`GL-1`", "x`GL-1`", Number),
        ("[issue:1]", "`[issue:1]`", "[issue\\:1]", Number),
        (
            "[issue:a/b/1]",
            "`[issue:a/b/1]`",
            "[issue\\:a/b/1]",
            Number,
        ),
        (
            "[work_item:1]",
            "`[work_item:1]`",
            "[work_item\\:1]",
            Number,
        ),
        ("$1", "`$1`", "\\$1", Snippet),
        ("US$1,234.50.", "US`$1,234.50`.", "US\\$1,234.50.", Snippet),
        ("~bug.", "`~bug`.", "\\~bug.", Label),
        ("~1", "`~1`", "\\~1", Label),
        ("~a::b: c", "`~a::b`: c", "\\~a::b: c", Label),
        (
            "~\"two words\"",
            "`~\"two words\"`",
            "\\~\"two words\"",
            Label,
        ),
        // GitLab takes one more quote for the name's first character, and drops it.
        ("~\"\"bug\"", "`~\"\"bug\"`", "\\~\"\"bug\"", Label),
        ("a/b~bug", "a/b`~bug`", "a/b\\~bug", Label),
        ("%1", "`%1`", "\\%1", Milestone),
        ("%v1.0)", "`%v1.0`)", "\\%v1.0)", Milestone),
        (
            "%\"big one\"",
            "`%\"big one\"`",
            "\\%\"big one\"",
            Milestone,
        ),
        ("&1", "`&1`", "\\&1", Epic),
        ("&amp;1", "`&1`", "\\&1", Epic),
        ("[epic:1]", "`[epic:1]`", "[epic\\:1]", Epic),
        (
            "*iteration:1",
            "`*iteration:1`",
            "*iteration\\:1",
            Iteration,
        ),
        (
            "*iteration:\"a b\"",
            "`*iteration:\"a b\"`",
            "*iteration\\:\"a b\"",
            Iteration,
        ),
        (
            "[cadence:\"a b\"]",
            "`[cadence:\"a b\"]`",
            "[cadence\\:\"a b\"]",
            Iteration,
        ),
        (
            "[vulnerability:1]",
            "`[vulnerability:1]`",
            "[vulnerability\\:1]",
            Vulnerability,
        ),
        (
            "[feature_flag:1]",
            "`[feature_flag:1]`",
            "[feature_flag\\:1]",
            FeatureFlag,
        ),
        ("^alert#1", "`^alert#1`", "\\^alert\\#1", Alert),
        ("[contact:a]", "`[contact:a]`", "[contact\\:a]", Contact),
        (
            "[wiki_page:home]",
            "`[wiki_page:home]`",
            "[wiki_page\\:home]",
            WikiLink,
        ),
        ("[[Page]]", "`[[Page]]`", "\\[[Page]]", WikiLink),
        ("[[a\nb]]", "`[[a b]]`", "\\[[a\nb]]", WikiLink),
        ("ns/project>", "`ns/project>`", "`ns/project>`", Project),
        ("ns/project&gt;", "`ns/project>`", "`ns/project>`", Project),
        ("project#1", "project`#1`", "project\\#1", Number),
        ("#1+", "`#1`+", "\\#1+", Number),
        (
            "@group/subgroup",
            "`@group/subgroup`",
            "\\@group/subgroup",
            Mention,
        ),
        ("@all", "`@all`", "\\@all", Mention),
        (
            &commit,
            &commit.replace('@', "`@"),
            &commit.replace('@', "`@"),
            CrossCommit,
        ),
        (&range, &range, &range, CommitRange),
    ];
    for (source, fallback, escaped, syntax) in cases {
        // The end of the two that hold a SHA.
        let close = |expected: &str| match syntax {
            CrossCommit => format!("{expected}`"),
            CommitRange => format!("`{expected}`"),
            _ => expected.to_string(),
        };
        let (fallback, escaped) = (close(fallback), close(escaped));
        let context = |text: &str| format!("Voil\u{e0} {text} \\* *x*");
        let composed = compose(marked(TextKind::Body, &context(source), vec![])).await;
        assert_eq!(composed.text, context(&fallback), "{source:?}");
        let code = Fallback {
            syntax,
            technique: Technique::InlineCode,
        };
        assert_eq!(composed.degraded, vec![code.clone()], "{source:?}");

        let composed = proven(TextKind::Body, &context(source)).await;
        assert_eq!(composed.text, context(&escaped), "{source:?}");
        let degraded = if escaped.contains('`') {
            vec![code]
        } else {
            vec![]
        };
        assert_eq!(composed.degraded, degraded, "{source:?}");
    }
}

/// What looks like one of those syntaxes and is none is left as it is.
#[tokio::test]
async fn what_gitlab_links_nowhere_is_left_as_it_is() {
    let same = "#1abc 50% off, 100 % sure, ~ 5, ~/x, ~..., a & b, AT&T, [issue: 1], [issues:1], \
                [a] [ b], a > b, b>c, x->y, *it*, ^2, GL-x, ABC-1, AB_C-12, 1.5...2.5, \
                deadbeef, a@b, me@example.org, [ ] x";
    assert_eq!(body(same).await, same);
    assert_eq!(title(same).await, same);
    assert_eq!(proven(TextKind::Body, same).await.text, same);
}

/// NEU-8: where Markdown isn't read, no backslash is, and a sigil in a quoted name links by
/// itself once the name's own is escaped.
#[tokio::test]
async fn a_backslash_is_written_where_it_works() {
    let cases = [
        (
            "<div>@a and #1</div>",
            "<div><code>@a</code> and <code>#1</code></div>",
        ),
        ("~\"#1 @a\"", "\\~\"\\#1 \\@a\""),
        ("%(#1)", "\\%(\\#1)"),
        ("%\"GL-1\"", "`%\"GL-1\"`"),
        ("#1@a", "\\#1\\@a"),
        ("\\@a &#64;b", "\\@a \\@b"),
        ("\\\\@a", "\\\\\\@a"),
        ("a\n/close @b", "a\n\\/close \\@b"),
        ("```\n/close\n```", "```\n/close\n```"),
        ("| a |\n| - |\n| #1 |", "| a |\n| - |\n| \\#1 |"),
    ];
    for (source, expected) in cases {
        assert_eq!(
            proven(TextKind::Body, source).await.text,
            expected,
            "{source:?}"
        );
    }
}

/// NEU-9: a title's inline code is its technique and its fallback, recorded as degraded until it
/// is proven.
#[tokio::test]
async fn a_title_s_inline_code_is_degraded_until_it_is_proven() {
    let source = "#1 by @all, a/b@0123456 and [wiki_page:a]\n";
    let expected = "`#1` by `@all`, a/b`@0123456` and `[wiki_page:a]`";
    let unproven = compose(marked(TextKind::Title, source, vec![])).await;
    assert_eq!(unproven.text, expected);
    assert_eq!(unproven.degraded.len(), 4);
    let proven = proven(TextKind::Title, source).await;
    assert_eq!(proven.text, expected);
    assert_eq!(proven.degraded, []);
}

/// NEU-11, NEU-17: each syntax is proven for itself, the quick action by the scratch namespace
/// alone. An occurrence of several takes a backslash where it is proven for them all.
#[tokio::test]
async fn a_syntax_that_isnt_proven_keeps_its_fallback() {
    let mut numbers = all_proven();
    numbers.retain(|declared| declared.syntax == Syntax::Number);
    let text = "#1 !2 #3@a\n/close #4\n\u{27e6}x\u{27e7} \u{27e6}y\u{27e7}";
    let renderings = vec![self::text("#5"), self::text("#6 @b")];
    let composed = compose_with(marked(TextKind::Body, text, renderings), numbers).await;
    assert_eq!(composed.text, "\\#1 `!2` `#3@a`\n`/close #4`\n\\#5 `#6 @b`");
    use Syntax::*;
    let found: Vec<_> = composed.degraded.iter().map(|found| found.syntax).collect();
    assert_eq!(found, [Pull, Number, Mention, QuickAction, Number, Mention]);

    let mut commands = all_proven();
    commands.retain(|declared| declared.syntax == QuickAction);
    let composed = compose_with(marked(TextKind::Body, "/close #1", vec![]), commands).await;
    assert_eq!(composed.text, "\\/close `#1`");
}

/// NEU-9: a title links no label, no milestone, no project and no wiki page in brackets.
#[tokio::test]
async fn a_title_s_references_are_those_gitlab_links_in_one() {
    let cases = [
        ("GL-1 $5 &1 ^alert#1", "`GL-1` `$5` `&1` `^alert#1`"),
        ("[issue:1] [wiki_page:a]", "`[issue:1]` `[wiki_page:a]`"),
        (
            "a/b@abcdef1 abcdef1...abcdef2",
            "a/b`@abcdef1` `abcdef1...abcdef2`",
        ),
        ("~bug %1 a/b> [[Page]]", "~bug %1 a/b> [[Page]]"),
    ];
    for (source, expected) in cases {
        assert_eq!(title(source).await, expected, "{source:?}");
    }
}

/// GL-45: a custom issue tracker makes `ABC-N` a reference.
#[tokio::test]
async fn an_external_tracker_s_references_are_neutralised_once_one_is_set() {
    let tracked = async |kind, text: &str, tracker| {
        let texts = vec![marked(kind, text, vec![])];
        let arguments = Compose {
            texts,
            external_tracker: tracker,
            command_ran: None,
            techniques: vec![],
        };
        let mut composed = gitlab(&Replay::default()).compose(arguments).await.unwrap();
        composed.remove(0)
    };
    let source = "ABC-1, AB_2-34 X-Y-5 abc-1 xABC-1 ABC-1x ABC- UTF-8 GL-1 &1ABC-1";
    let expected = "`ABC-1`, `AB_2-34` X-`Y-5` abc-1 xABC-1 ABC-1x ABC- `UTF-8` `GL-1` `&1ABC-1`";
    for kind in [TextKind::Body, TextKind::Title] {
        let composed = tracked(kind, source, Some(true)).await;
        assert_eq!(composed.text, expected);
        let found: Vec<_> = composed.degraded.iter().map(|found| found.syntax).collect();
        let external = Syntax::ExternalReference;
        assert_eq!(
            found,
            [
                external,
                external,
                external,
                external,
                Syntax::Number,
                Syntax::Epic,
                external
            ]
        );
        for none in [None, Some(false)] {
            let composed = tracked(kind, "ABC-1 GL-1", none).await;
            assert_eq!(composed.text, "ABC-1 `GL-1`");
        }
    }
}

/// `[[` starts a wiki link before GitLab reads any other: written in a link, or around
/// something else than text, one of its brackets is escaped, which reads the same anywhere.
#[tokio::test]
async fn a_double_bracket_that_code_would_break_is_escaped() {
    let cases = [
        ("see [[1]](https://x.org)", "see [\\[1\\]](https://x.org)"),
        ("[[a [b]]](x) ]]", "[\\[a [b]\\]](x) ]]"),
        ("[a [[b]] c](x)", "[a [[b]] c](x)"),
        ("\\\\[[**a**]]", "\\\\\\[[**a**]]"),
        ("[[**a**]]", "\\[[**a**]]"),
        (
            "[[a]]\n\n[a]: https://x.org",
            "\\[[a]]\n\n[a]: https://x.org",
        ),
        ("[[a] b", "[[a] b"),
        ("`[[a]]` x", "`[[a]]` x"),
        // Beside a comment, it does in raw HTML too.
        ("<!-- --> [[a]](x)", "<!-- --> <code>[[a]]</code>(x)"),
    ];
    for (source, expected) in cases {
        assert_eq!(body(source).await, expected, "{source:?}");
        assert_eq!(
            proven(TextKind::Body, source).await.text,
            expected,
            "{source:?}"
        );
    }
}

/// GitLab makes a reference, or a mention, of a link whose whole destination reads as one.
/// The same address with a `./` or a `?` before it is none.
#[tokio::test]
async fn a_link_s_destination_is_no_reference() {
    let cases = [
        ("[x](@alice)", "[x](./@alice)"),
        ("[x](<@alice> \"t\")", "[x](<./@alice> \"t\")"),
        ("[x](%40alice)", "[x](./%40alice)"),
        ("[x](&#64;alice)", "[x](./&#64;alice)"),
        ("[x](acme/widgets#1)", "[x](./acme/widgets#1)"),
        ("[x](~bug) [y](GL-1)", "[x](./~bug) [y](./GL-1)"),
        ("[x](#1)", "[x](?#1)"),
        ("[r]\n\n[r]: @alice", "[r]\n\n[r]: ./@alice"),
        ("[x](#top) [x](a/b.md)", "[x](#top) [x](a/b.md)"),
        ("[x](https://x.org/@a)", "[x](https://x.org/@a)"),
        ("[x](/@a) [x](./@a)", "[x](/@a) [x](./@a)"),
        (
            "[x](/a/b#1) [x](//x.org/b#1)",
            "[x](/./a/b#1) [x](//x.org/b#1)",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(body(source).await, expected, "{source:?}");
        assert_eq!(
            proven(TextKind::Body, source).await.text,
            expected,
            "{source:?}"
        );
    }
}

/// Written as code, what is neutralised ends a word before it, and starts one after it.
#[tokio::test]
async fn a_reference_next_to_a_neutralised_one_is_neutralised_too() {
    let cases = [
        ("~a::b1GL-1", "`~a::b1GL-1`"),
        ("#1GL-1", "`#1GL-1`"),
        ("^alert#1abcdef1...abcdef2", "`^alert#1abcdef1...abcdef2`"),
        ("&1abcdefa...abcdef2", "`&1abcdefa...abcdef2`"),
        ("x_abcdef1...abcdef2", "x_`abcdef1...abcdef2`"),
    ];
    for (source, expected) in cases {
        assert_eq!(body(source).await, expected, "{source:?}");
    }
}

/// A backslash before a letter is text, and escapes nothing of what is written there.
#[tokio::test]
async fn a_backslash_in_the_text_escapes_nothing_strait_writes() {
    let cases = [
        ("C:\\GL-1 \\\\GL-1", "C:\\\\`GL-1` \\\\`GL-1`"),
        ("<p>\\GL-1</p>", "<p>\\<code>GL-1</code></p>"),
        ("\\#1", "`#1`"),
    ];
    for (source, expected) in cases {
        assert_eq!(body(source).await, expected, "{source:?}");
    }
    let spans = vec![reference(None, 7), link("a/b#1")];
    let composed = compose(marked(TextKind::Body, "\\⟦o/r#1⟧ \\⟦a/b#1⟧", spans)).await;
    let target = "https://github.com/octo/gadgets/issues/15";
    assert_eq!(composed.text, format!("\\\\#7 \\\\[a/b#1]({target})"));
}

/// GitLab reads Markdown in raw `<code>`: a wiki link, or a link whose brackets the source
/// escaped, would be one there again.
#[tokio::test]
async fn raw_code_holds_no_markdown() {
    let cases = [
        ("[[a|b]]", "<code>&#91;&#91;a&#124;b&#93;&#93;</code>"),
        (
            "`x`~\"\\[x](@a) \\*b*\"",
            "`x`<code>&#126;&quot;&#91;x&#93;(@a) &#42;b&#42;&quot;</code>",
        ),
        ("<p>[issue:1]</p>", "<p><code>[issue:1]</code></p>"),
    ];
    for (source, expected) in cases {
        assert_eq!(body(source).await, expected, "{source:?}");
    }
}

/// What follows a span of Strait's own would join it: a `+` shows the title of the reference
/// before it, and dots between two commits make a range of them.
#[tokio::test]
async fn a_span_joins_nothing_of_the_text() {
    let commit = |sha: &str| Rendering::Commit {
        repository: None,
        sha: sha.into(),
    };
    for (kind, dots) in [(TextKind::Body, ".."), (TextKind::Title, "...")] {
        let text = format!(
            "\u{27e6}#1\u{27e7}+ \u{27e6}a\u{27e7}{dots}\u{27e6}b\u{27e7} \u{27e6}a\u{27e7}{dots}abcdef1."
        );
        let renderings = vec![
            reference(None, 7),
            commit("1111111a"),
            commit("2222222b"),
            commit("1111111a"),
        ];
        let composed = compose(marked(kind, &text, renderings)).await;
        // Next to a span, code in a body is raw.
        let expected = format!("#7`+` 1111111a`{dots}`2222222b 1111111a`{dots}abcdef1`.");
        let text = composed.text.replace("<code>", "`").replace("</code>", "`");
        assert_eq!(text, expected);
        let syntaxes: Vec<_> = composed.degraded.iter().map(|found| found.syntax).collect();
        let range = Syntax::CommitRange;
        assert_eq!(syntaxes, [Syntax::Number, range, range]);
    }
}

/// ENG-57: once a command ran in a text, none of its lines starts with `/`, whatever Strait
/// takes them for, and whatever is proven.
#[tokio::test]
async fn no_line_of_a_restored_text_starts_with_a_slash() {
    let restored = async |text: &str| {
        let mut composed = gitlab(&Replay::default())
            .compose(Compose {
                texts: vec![marked(TextKind::Body, text, vec![])],
                external_tracker: None,
                command_ran: Some(true),
                techniques: all_proven(),
            })
            .await
            .unwrap();
        composed.remove(0).text
    };
    let cases = [
        ("a\n/close @b", "a\n`/close @b`"),
        ("```\n/close\n/a\n```", "```\n /close\n /a\n```"),
        ("a `b\n/close c`", "a `b\n /close c`"),
        ("<pre>\n/close\n</pre>", "<pre>\n /close\n</pre>"),
        ("a @b", "a \\@b"),
    ];
    for (source, expected) in cases {
        assert_eq!(restored(source).await, expected, "{source:?}");
    }
}

/// ENG-43, GL-32: an attachment's URL is written alone where its source's was, a link's, an
/// image's or a definition's destination, and what is around it is left as it is.
#[tokio::test]
async fn an_attachment_s_url_is_written_at_its_destination() {
    let url = "https://gitlab.example/-/project/17/uploads/0123/a_shot.png";
    let written = |url: &str| {
        format!("![a *shot*]({url} \"t\") [![x](<{url}>)]({url})\n\n{url}\n\n[r]: {url}")
    };
    let renderings = vec![Rendering::Url { url: url.into() }; 5];
    let composed = compose(marked(TextKind::Body, &written("⟦u⟧"), renderings)).await;
    assert_eq!(composed.text, written(url));
}
