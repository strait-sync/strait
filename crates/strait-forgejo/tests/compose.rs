// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Forgejo's `compose`, with the fallbacks only and with every technique proven: NEU-A2
//! (Forgejo half), NEU-A3, NEU-A4 (Forgejo titles and inline-code fences) and NEU-A7.
//!
//! A corpus marks each span the engine resolved between `⟦` and `⟧`; the test lists their
//! renderings in order. Set `STRAIT_BLESS=1` to rewrite a golden file, then review its diff.

use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use http::Request;
use strait_forgejo::Forgejo;
use strait_sdk::protocol::{
    ByteRange, Compose, ComposeText, Composed, DeclaredTechnique, Fallback, Outcome, Rendering,
    RepositoryPath, ResolvedSpan, Syntax, Technique, TechniqueReason, TextKind,
};
use strait_sdk::testing::start;
use strait_sdk::transport::TransportError;
use strait_sdk::{Connector, ConnectorContext};
use tower::service_fn;
use tower::util::BoxCloneSyncService;
use url::Url;

fn connector() -> Arc<dyn Connector> {
    // `compose` sends nothing: a transport that answers nothing proves it.
    let transport = BoxCloneSyncService::new(service_fn(|_: Request<Bytes>| async {
        Err::<http::Response<Bytes>, _>(TransportError::Unavailable)
    }));
    start(
        Forgejo::new,
        ConnectorContext {
            instance: "codeberg".into(),
            url: Url::parse("https://forgejo.example").unwrap(),
            credential: "test".into(),
            credential_kind: "token".into(),
            engine: Default::default(),
            transport,
        },
    )
}

/// A text with its spans marked `⟦…⟧`: the text without the marks, and each span's range.
fn unmark(marked: &str) -> (String, Vec<(usize, usize)>) {
    let mut text = String::new();
    let mut spans = Vec::new();
    let mut open = None;
    for c in marked.chars() {
        match c {
            '⟦' => open = Some(text.len()),
            '⟧' => spans.push((
                open.take().expect("a span opens before it closes"),
                text.len(),
            )),
            c => text.push(c),
        }
    }
    (text, spans)
}

fn resolved(spans: Vec<(usize, usize)>, renderings: Vec<Rendering>) -> Vec<ResolvedSpan> {
    assert_eq!(
        spans.len(),
        renderings.len(),
        "one rendering per marked span"
    );
    spans
        .into_iter()
        .zip(renderings)
        .map(|((start, end), rendering)| ResolvedSpan {
            start: start as u64,
            end: end as u64,
            rendering,
        })
        .collect()
}

const HEADER: &str = "<!-- strait:attribution -->\n\
                      <!-- strait origin m5uxi2dvmi issue gqzdimq -->\n\
                      octocat on GitHub · [source](https://github.com/octo/widgets/issues/1) · 2024-03-01\n\
                      <!-- /strait -->\n\n";
const FOOTER: &str = "\n\n<!-- strait:reactions -->\n👍 3 · 🎉 1\n<!-- /strait -->\n";

/// A replica body as the engine builds it: the header block, the source text and the
/// reactions footer, with the block marker lines given by position (ENG-45, ENG-51).
fn body(marked_source: &str, renderings: Vec<Rendering>) -> ComposeText {
    let (source, spans) = unmark(marked_source);
    let mut text = String::from(HEADER);
    let offset = text.len();
    text.push_str(&source);
    let footer = text.len();
    text.push_str(FOOTER);
    let line = |start: usize, content: &str| {
        let start = start + content.find('<').unwrap_or(0);
        ByteRange {
            start: start as u64,
            end: (start + content.trim().len()) as u64,
        }
    };
    let mut blocks = Vec::new();
    let mut at = 0;
    for content in HEADER.split_inclusive('\n') {
        if content.starts_with("<!--") {
            blocks.push(line(at, content));
        }
        at += content.len();
    }
    let mut at = footer;
    for content in FOOTER.split_inclusive('\n') {
        if content.starts_with("<!--") {
            blocks.push(line(at, content));
        }
        at += content.len();
    }
    let spans = resolved(
        spans
            .into_iter()
            .map(|(s, e)| (s + offset, e + offset))
            .collect(),
        renderings,
    );
    ComposeText {
        kind: TextKind::Body,
        text,
        spans,
        blocks,
    }
}

fn title(marked: &str, renderings: Vec<Rendering>) -> ComposeText {
    let (text, spans) = unmark(marked);
    ComposeText {
        kind: TextKind::Title,
        text,
        spans: resolved(spans, renderings),
        blocks: vec![],
    }
}

async fn compose(texts: Vec<ComposeText>, external_tracker: bool) -> Vec<Composed> {
    compose_with(texts, external_tracker, vec![]).await
}

async fn compose_with(
    texts: Vec<ComposeText>,
    external_tracker: bool,
    techniques: Vec<DeclaredTechnique>,
) -> Vec<Composed> {
    connector()
        .compose(Compose {
            texts,
            external_tracker: Some(external_tracker),
            command_ran: None,
            techniques,
        })
        .await
        .unwrap()
}

/// `technique` in `place` for each of `syntaxes`, proven in the scratch namespace.
fn proven<const SYNTAXES: usize>(
    place: TextKind,
    technique: Technique,
    syntaxes: [Syntax; SYNTAXES],
) -> Vec<DeclaredTechnique> {
    let declared = syntaxes.map(|syntax| DeclaredTechnique {
        syntax,
        place,
        technique,
        reason: TechniqueReason::Scratch,
    });
    declared.to_vec()
}

/// The forms that start with their sigil, whose technique in a body is the comment (NEU-11).
const SIGILS: [Syntax; 5] = [
    Syntax::Number,
    Syntax::Pull,
    Syntax::Mention,
    Syntax::FederatedMention,
    Syntax::FederatedPull,
];

fn comments() -> Vec<DeclaredTechnique> {
    proven(TextKind::Body, Technique::EmptyComment, SIGILS)
}

fn repository(owner: &str, name: &str) -> RepositoryPath {
    RepositoryPath {
        owner: owner.into(),
        name: name.into(),
    }
}

fn link(text: &str, url: &str) -> Rendering {
    Rendering::Link {
        text: text.into(),
        url: url.into(),
    }
}

fn reference(number: u64) -> Rendering {
    Rendering::Reference {
        repository: None,
        number,
    }
}

fn text(text: &str) -> Rendering {
    Rendering::Text { text: text.into() }
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/compose")
        .join(name)
}

fn golden(name: &str, actual: &str) {
    let path = fixture(name);
    if std::env::var_os("STRAIT_BLESS").is_some() {
        std::fs::write(&path, actual).unwrap();
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("{name} is missing: run with STRAIT_BLESS=1 and review it"));
    assert!(
        expected == actual,
        "{name} differs from the golden file:\n--- expected\n{expected}\n--- actual\n{actual}"
    );
}

fn fallback(syntax: Syntax, technique: Technique) -> Fallback {
    Fallback { syntax, technique }
}

#[tokio::test]
async fn an_entity_in_raw_html_is_neutralised_as_the_character_it_stands_for() {
    let source = "<p>caf&#233; &commat;alice_b &#64bob_c !&#49;</p>";
    let composed = &compose(vec![body(source, vec![])], false).await[0];
    let expected = "<p>caf&#233; <code>@alice_b</code> <code>@bob_c</code> <code>!1</code></p>";
    assert!(composed.text.contains(expected), "{}", composed.text);
}

/// The corpus, its spans resolved.
fn corpus() -> ComposeText {
    let corpus = std::fs::read_to_string(fixture("corpus.md")).unwrap();
    body(
        &corpus,
        vec![
            reference(7),
            link(
                "octo/gadgets#15",
                "https://github.com/octo/gadgets/issues/15",
            ),
            link("@alice", "https://github.com/alice"),
            text("octo/widgets#9"),
            Rendering::Url {
                url: "https://forgejo.example/octo/widgets/issues/7".into(),
            },
            Rendering::Commit {
                repository: None,
                sha: "abc1234".into(),
            },
            Rendering::Commit {
                repository: Some(repository("octo", "gadgets")),
                sha: "abc1234".into(),
            },
            reference(8),
            link(
                "octo/gadgets#16",
                "https://github.com/octo/gadgets/issues/16",
            ),
        ],
    )
}

#[tokio::test]
async fn a_body_composes_to_its_golden_output() {
    let text = corpus();
    let blocks: Vec<String> = text
        .blocks
        .iter()
        .map(|block| text.text[block.start as usize..block.end as usize].to_string())
        .collect();
    let composed = &compose(vec![text.clone()], true).await[0];
    golden("corpus.golden.md", &composed.text);

    // Strait's block lines are untouched, and no technique yields a marker.
    for block in &blocks {
        assert!(composed.text.contains(block.as_str()), "{block:?} is kept");
    }
    assert_eq!(
        composed.text.matches("<!-- strait:").count(),
        text.text.matches("<!-- strait:").count()
    );

    // Every occurrence carries its technique, here the inline-code fallback, degraded.
    use Syntax::*;
    let code = |syntax| fallback(syntax, Technique::InlineCode);
    assert_eq!(
        composed.degraded,
        vec![
            code(CrossNumber),
            code(Pull),
            code(CrossPull),
            code(WikiLink),
            code(FederatedMention),
            code(FederatedPull),
            code(ExternalReference),
            code(Number),
            code(CrossNumber),
            code(CrossCommit),
            code(Mention),
            code(Pull),
            code(Number),
            code(Pull),
            code(Pull),
            code(Pull),
            code(Pull),
            code(Pull),
            code(Pull),
            code(Pull),
            code(WikiLink),
            code(Pull),
            code(WikiLink),
        ]
    );
}

/// NEU-A2 where the comment is proven: each form that starts with its sigil takes it, and the
/// others stay inline code, degraded (NEU-12).
#[tokio::test]
async fn a_body_composes_with_the_proven_techniques_to_its_golden_output() {
    let text = corpus();
    let composed = &compose_with(vec![text.clone()], true, comments()).await[0];
    golden("corpus.proven.golden.md", &composed.text);
    assert_eq!(
        composed.text.matches("<!-- strait:").count(),
        text.text.matches("<!-- strait:").count()
    );
    use Syntax::*;
    let code = |syntax| fallback(syntax, Technique::InlineCode);
    assert_eq!(
        composed.degraded,
        [
            CrossNumber,
            CrossPull,
            WikiLink,
            ExternalReference,
            CrossNumber,
            CrossCommit,
            WikiLink,
            WikiLink
        ]
        .map(code)
    );
}

/// NEU-A3: the comment shows nothing and is all that is added, so that its removal gives the
/// source text back exactly, in every context a sigil may stand in.
#[tokio::test]
async fn removing_the_comments_gives_the_source_text_back() {
    let source = "#1 and !2, @erin_x, @dana@social.example and !team@forge.example.\n\
                  \n\
                  *#3* (!4) \"@bob_c\" \\#5 &#33;6 &commat;alice_b, on `#7` alone.\n\
                  \n\
                  - [ ] #8\n\
                  > @finn_y: #9\n\
                  \n\
                  | a | b |\n\
                  | --- | --- |\n\
                  | #10 | !11 |\n\
                  \n\
                  <details>\n<summary>#12 and &#64;gina_z</summary>\n<p>!13</p>\n</details>";
    let written = body(source, vec![]);
    let composed = &compose_with(vec![written.clone()], false, comments()).await[0];
    assert!(composed.degraded.is_empty(), "{:?}", composed.degraded);
    for technique in [
        "#<!-- -->1 and !<!-- -->2, @<!-- -->erin_x, ",
        // A mail address is left where the host's own `@` isn't parted too.
        "@<!-- -->dana@<!-- -->social.example and !<!-- -->team@<!-- -->forge.example.",
        "\\#<!-- -->5 &#33;<!-- -->6 &commat;<!-- -->alice_b, on `#7` alone.",
        "- [ ] #<!-- -->8\n> @<!-- -->finn_y: #<!-- -->9\n",
        "| #<!-- -->10 | !<!-- -->11 |",
        "<summary>#<!-- -->12 and &#64;<!-- -->gina_z</summary>\n<p>!<!-- -->13</p>",
    ] {
        assert!(composed.text.contains(technique), "{}", composed.text);
    }
    assert_eq!(composed.text.replace("<!-- -->", ""), written.text);
}

/// The comment parts a sigil from a name Forgejo would then read by itself.
#[tokio::test]
async fn a_mention_that_holds_an_external_reference_keeps_the_fallback() {
    let texts = |marked, renderings| vec![body(marked, renderings)];
    let composed = compose_with(texts("Ask @ABC-1", vec![]), true, comments())
        .await
        .remove(0);
    assert!(composed.text.contains("Ask `@ABC-1`"), "{}", composed.text);
    let composed = compose_with(texts("Ask ⟦@x⟧", vec![text("@ABC-1")]), true, comments()).await;
    assert!(composed[0].text.contains("Ask `@ABC-1`"));
    let composed = compose_with(texts("Ask @ABC-1", vec![]), false, comments())
        .await
        .remove(0);
    assert!(composed.text.contains("Ask @<!-- -->ABC-1"));
}

/// Each sigil is proven for itself (NEU-11).
#[tokio::test]
async fn a_sigil_that_isnt_proven_keeps_the_fallback() {
    let hash = proven(TextKind::Body, Technique::EmptyComment, [Syntax::Number]);
    let composed = &compose_with(vec![body("#1 !2 @erin_x", vec![])], false, hash).await[0];
    assert!(composed.text.contains("#<!-- -->1 `!2` `@erin_x`"));
    let code = |syntax| fallback(syntax, Technique::InlineCode);
    assert_eq!(composed.degraded, [Syntax::Pull, Syntax::Mention].map(code));

    // Nor does a technique the engine names with no proof of it.
    let unproven = comments().into_iter().map(|declared| DeclaredTechnique {
        reason: TechniqueReason::UnprovenVersion,
        ..declared
    });
    let composed = &compose_with(vec![body("#1", vec![])], false, unproven.collect()).await[0];
    assert!(composed.text.contains("`#1`"));
}

/// NEU-4: the login of the attribution header is a text the engine gives, as a deleted issue's
/// reference is.
#[tokio::test]
async fn a_text_the_engine_gives_takes_the_comment_where_all_of_it_does() {
    let texts = vec![
        text("@ada_b"),
        text("octo/gadgets#15"),
        text("see [#4] of @ada_b"),
        text("#4 of octo/gadgets#15"),
    ];
    let composed = &compose_with(
        vec![body("⟦a⟧ ⟦b⟧ ⟦c⟧ ⟦d⟧\n\n<p>⟦e⟧</p>", {
            let mut texts = texts;
            texts.push(text("@ada & <#4>"));
            texts
        })],
        false,
        comments(),
    )
    .await[0];
    assert!(
        composed.text.contains(
            "@<!-- -->ada\\_b `octo/gadgets#15` see \\[#<!-- -->4\\] of @<!-- -->ada\\_b \
             `#4 of octo/gadgets#15`\n\n<p>@<!-- -->ada &amp; &lt;#<!-- -->4&gt;</p>"
        ),
        "{}",
        composed.text
    );
}

/// NEU-13: inline code where the kit, or the scratch namespace, proved it for titles.
#[tokio::test]
async fn a_title_takes_inline_code_where_it_is_proven() {
    use Syntax::*;
    let techniques = proven(
        TextKind::Title,
        Technique::InlineCode,
        [Number, Pull, CrossNumber, CrossPull, WikiLink, Mention],
    );
    let compose = async |marked, renderings| {
        let texts = vec![title(marked, renderings)];
        compose_with(texts, true, techniques.clone())
            .await
            .remove(0)
    };
    let composed = compose(
        "Fix ⟦#1⟧, (#4), octo/gadgets!5, [[Page]], @erin and ⟦octo/widgets#9⟧",
        vec![reference(7), text("octo/widgets#9")],
    )
    .await;
    assert_eq!(
        composed.text,
        "Fix #7, (`#4`), `octo/gadgets!5`, `[[Page]]`, `@erin` and `octo/widgets#9`"
    );
    assert!(composed.degraded.is_empty());

    // A syntax with no proof of its own keeps its fallback.
    let wide = |syntax| fallback(syntax, Technique::FullwidthSigil);
    let composed = compose("ABC-1 and #4", vec![]).await;
    assert_eq!(composed.text, "ABC－1 and `#4`");
    assert_eq!(composed.degraded, [wide(ExternalReference)]);

    // Forgejo reads a reference between spaces before it reads the code around it, and another
    // backtick would pair with one of the title's own.
    let composed = compose("Why `see #4 now` and #5", vec![]).await;
    assert_eq!(composed.text, "Why `see ＃4 now` and ＃5");
    assert_eq!(composed.degraded, [wide(Number), wide(Number)]);

    // Nor does code hide what a wiki link holds between spaces.
    let composed = compose("On [[Page #4 notes]] and [[Page 4]]", vec![]).await;
    assert_eq!(composed.text, "On ［[Page ＃4 notes]] and `[[Page 4]]`");
    assert_eq!(composed.degraded, [wide(WikiLink), wide(Number)]);
}

#[tokio::test]
async fn text_outside_spans_and_neutralised_syntax_is_unchanged_byte_for_byte() {
    let source = "Une phrase — avec é, *gras*, &amp; et \\* un échappement. Rien à neutraliser.";
    let composed = &compose(vec![body(source, vec![])], false).await[0];
    assert!(composed.text.contains(source));
    assert!(composed.degraded.is_empty());
}

#[tokio::test]
async fn an_external_tracker_s_references_are_neutralised_only_when_one_is_configured() {
    let without = &compose(vec![body("See JIRA-42.", vec![])], false).await[0];
    assert!(without.text.contains("See JIRA-42."));
    let with = &compose(vec![body("See JIRA-42.", vec![])], true).await[0];
    assert!(with.text.contains("See `JIRA-42`."));
}

#[tokio::test]
async fn unproven_syntax_takes_the_inline_code_fallback_and_is_degraded() {
    // NEU-A7: no technique is proven on this instance, so each takes inline code.
    let composed = &compose(
        vec![body("[[Page]] JIRA-42 octo/gadgets!4 !3", vec![])],
        true,
    )
    .await[0];
    assert!(
        composed
            .text
            .contains("`[[Page]]` `JIRA-42` `octo/gadgets!4` `!3`")
    );
    use Syntax::*;
    assert_eq!(
        composed.degraded,
        [WikiLink, ExternalReference, CrossPull, Pull]
            .map(|syntax| fallback(syntax, Technique::InlineCode))
    );
}

#[tokio::test]
async fn a_title_s_references_and_mentions_take_fullwidth_sigils() {
    // NEU-A4: Forgejo's title fallback on an unproven version. `#6` is no reference to
    // Forgejo after a backtick, and no span: it stays.
    let composed = &compose(
        vec![title(
            "Fix ⟦#1⟧, ⟦octo/gadgets#15⟧ by ⟦@alice⟧, ⟦octo/widgets#9⟧, !3, #4, octo/gadgets!5, `#6` and @erin",
            vec![
                reference(7),
                link(
                    "octo/gadgets#15",
                    "https://github.com/octo/gadgets/issues/15",
                ),
                link("@alice", "https://github.com/alice"),
                text("octo/widgets#9"),
            ],
        )],
        false,
    ).await[0];
    assert_eq!(
        composed.text,
        "Fix #7, octo/gadgets＃15 by ＠alice, octo/widgets＃9, ！3, ＃4, octo/gadgets！5, `#6` and ＠erin"
    );
    use Syntax::*;
    assert_eq!(
        composed.degraded,
        [
            CrossNumber,
            Mention,
            CrossNumber,
            Pull,
            Number,
            CrossPull,
            Mention
        ]
        .map(|syntax| fallback(syntax, Technique::FullwidthSigil))
    );
}

#[tokio::test]
async fn a_span_with_backticks_takes_a_longer_fence_and_padding() {
    let composed = &compose(
        vec![body(
            "A ⟦x⟧ and ⟦y⟧.",
            vec![text("`octo/widgets#9"), text("octo/widgets#9``a`")],
        )],
        false,
    )
    .await[0];
    assert!(
        composed
            .text
            .contains("A `` `octo/widgets#9 `` and ``` octo/widgets#9``a` ```."),
        "{}",
        composed.text
    );
}

#[tokio::test]
async fn one_result_per_text_in_order() {
    let composed = compose(
        vec![title("Fix ⟦#1⟧", vec![reference(2)]), body("!3", vec![])],
        false,
    )
    .await;
    assert_eq!(composed.len(), 2);
    assert_eq!(composed[0].text, "Fix #2");
    assert!(composed[1].text.contains("`!3`"));
}

#[tokio::test]
async fn spans_out_of_order_or_inside_a_block_are_refused() {
    let mut overlapping = body("⟦#1⟧ ⟦#2⟧", vec![reference(1), reference(2)]);
    overlapping.spans.reverse();
    let mut in_block = body("text", vec![]);
    in_block.spans = vec![ResolvedSpan {
        start: 0,
        end: 4,
        rendering: reference(1),
    }];
    let mut off_boundary = body("é", vec![]);
    let at = HEADER.len() as u64 + 1;
    off_boundary.spans = vec![ResolvedSpan {
        start: at,
        end: at + 1,
        rendering: reference(1),
    }];
    for text in [overlapping, in_block, off_boundary] {
        let result = connector()
            .compose(Compose {
                texts: vec![text],
                external_tracker: None,
                command_ran: None,
                techniques: vec![],
            })
            .await;
        assert!(
            matches!(result, Err(Outcome::ProtocolError { .. })),
            "{result:?}"
        );
    }
}

#[tokio::test]
async fn a_link_after_a_bang_is_no_image() {
    let composed = &compose(
        vec![body(
            "Look !⟦#12⟧",
            vec![link(
                "octo/gadgets#15",
                "https://github.com/octo/gadgets/issues/15",
            )],
        )],
        false,
    )
    .await[0];
    assert!(
        composed.text.contains(
            "Look !<a href=\"https://github.com/octo/gadgets/issues/15\">octo/gadgets#15</a>"
        ),
        "{}",
        composed.text
    );
}

#[tokio::test]
async fn inline_code_next_to_a_backtick_doesn_t_merge_with_it() {
    let composed = &compose(vec![body("`a`!3 and !4`b`", vec![])], false).await[0];
    assert!(
        composed
            .text
            .contains("`a`<code>!3</code> and <code>!4</code>`b`"),
        "{}",
        composed.text
    );
}

#[tokio::test]
async fn a_pipe_in_a_table_cell_stays_out_of_the_cell_split() {
    let source = "| a | b |\n| - | - |\n| [[x\\|y]] | c |";
    let composed = &compose(vec![body(source, vec![])], false).await[0];
    assert!(
        composed.text.contains("| <code>[[x&#124;y]]</code> | c |"),
        "{}",
        composed.text
    );
}

#[tokio::test]
async fn a_text_span_records_each_syntax_it_holds() {
    let composed = &compose(
        vec![body("⟦x⟧", vec![text("octo/widgets#9 and !3")])],
        false,
    )
    .await[0];
    use Syntax::*;
    assert_eq!(
        composed.degraded,
        [CrossNumber, Pull].map(|syntax| fallback(syntax, Technique::InlineCode))
    );
}

/// ENG-43, FJ-30: an attachment's URL is written alone where its source's was, a link's, an
/// image's or a definition's destination, and what is around it is left as it is.
#[tokio::test]
async fn an_attachment_s_url_is_written_at_its_destination() {
    let url = "https://forgejo.example/attachments/0b8e6a94-8c0f-4b3f-a0b3-0f6e2e0c9a11";
    let written = |url: &str| {
        format!("![a *shot*]({url} \"t\") [![x](<{url}>)]({url})\n\n{url}\n\n[r]: {url}")
    };
    let renderings = vec![Rendering::Url { url: url.into() }; 5];
    let composed = &compose(vec![body(&written("⟦u⟧"), renderings)], false).await[0];
    assert!(composed.text.contains(&written(url)), "{}", composed.text);
}
