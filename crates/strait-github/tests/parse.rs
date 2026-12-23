// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! NEU-A1: GitHub's `parse` reports exactly the spans GitHub autolinks, at the right offsets,
//! and whether a text is closed.

use std::sync::Arc;

use bytes::Bytes;
use http::Request;
use strait_github::GitHub;
use strait_sdk::protocol::{Parse, Parsed, RepositoryPath, SourceText, Span, Target, TextKind};
use strait_sdk::transport::TransportError;
use strait_sdk::{Connector, ConnectorContext};
use tower::service_fn;
use tower::util::BoxCloneSyncService;
use url::Url;

fn connector() -> GitHub {
    // `parse` sends nothing: a transport that answers nothing proves it.
    let transport = BoxCloneSyncService::new(service_fn(|_: Request<Bytes>| async {
        Err::<http::Response<Bytes>, _>(TransportError::Unavailable)
    }));
    GitHub::new(ConnectorContext {
        instance: "github".into(),
        url: Url::parse("https://github.com").unwrap(),
        transport,
    })
}

fn repository(owner: &str, name: &str) -> RepositoryPath {
    RepositoryPath {
        owner: owner.into(),
        name: name.into(),
    }
}

fn here() -> RepositoryPath {
    repository("octo", "widgets")
}

fn number(owner: &str, name: &str, number: u64) -> Target {
    Target::Number {
        repository: repository(owner, name),
        number,
    }
}

fn commit(owner: &str, name: &str, sha: &str) -> Target {
    Target::Commit {
        repository: repository(owner, name),
        sha: sha.into(),
    }
}

fn url(url: &str) -> Target {
    Target::Url { url: url.into() }
}

fn mention(login: &str) -> Target {
    Target::Mention {
        login: login.into(),
    }
}

fn team(organization: &str, team: &str) -> Target {
    Target::Team {
        organization: organization.into(),
        team: team.into(),
    }
}

async fn parse(texts: &[(TextKind, &str)]) -> Vec<Parsed> {
    let connector = Arc::new(connector());
    connector
        .parse(Parse {
            repository: here(),
            texts: texts
                .iter()
                .map(|(kind, text)| SourceText {
                    kind: *kind,
                    text: text.to_string(),
                })
                .collect(),
        })
        .unwrap()
}

/// Each span as the source text it covers and its target.
fn covered<'a>(text: &'a str, spans: &[Span]) -> Vec<(&'a str, Target)> {
    let mut previous_end = 0;
    spans
        .iter()
        .map(|span| {
            let (start, end) = (span.start as usize, span.end as usize);
            assert!(
                previous_end <= start && start < end,
                "spans in order: {spans:?}"
            );
            previous_end = end;
            (&text[start..end], span.target.clone())
        })
        .collect()
}

const SHA: &str = "a5c3785ed8d6a35868bc169f07e40e889087fd2e";

#[tokio::test]
async fn every_form_github_autolinks_is_a_span_outside_code() {
    let body = format!(
        "Fixes #12, GH-13 and gh-14; see octo/gadgets#15 and (#16).\n\
         Commits {short} and octo/gadgets@{short} and alice@{short}, also {SHA}.\n\
         Mentions: @alice, @octo/core-team and \"@bob\".\n\
         Links: https://github.com/octo/widgets/issues/17 and www.example.com/a_(b).\n\
         Autolink <https://github.com/octo/widgets/pull/18>.\n\
         Escaped \\#19 and an entity &#35;20.\n\
         \n\
         <details>\n\
         <summary>Closes #21 by @carol</summary>\n\
         \n\
         Inside the collapse #22.\n\
         \n\
         </details>\n",
        short = &SHA[..7],
    );
    let parsed = &parse(&[(TextKind::Body, &body)]).await[0];
    assert!(parsed.closed);
    let short = &SHA[..7];
    let escaped_19 = "\\#19";
    assert_eq!(
        covered(&body, &parsed.spans),
        vec![
            ("#12", number("octo", "widgets", 12)),
            ("GH-13", number("octo", "widgets", 13)),
            ("gh-14", number("octo", "widgets", 14)),
            ("octo/gadgets#15", number("octo", "gadgets", 15)),
            ("#16", number("octo", "widgets", 16)),
            (short, commit("octo", "widgets", short)),
            (
                &*format!("octo/gadgets@{short}"),
                commit("octo", "gadgets", short)
            ),
            (
                &*format!("alice@{short}"),
                commit("alice", "widgets", short)
            ),
            (SHA, commit("octo", "widgets", SHA)),
            ("@alice", mention("alice")),
            ("@octo/core-team", team("octo", "core-team")),
            ("@bob", mention("bob")),
            (
                "https://github.com/octo/widgets/issues/17",
                url("https://github.com/octo/widgets/issues/17")
            ),
            ("www.example.com/a_(b)", url("http://www.example.com/a_(b)")),
            (
                "https://github.com/octo/widgets/pull/18",
                url("https://github.com/octo/widgets/pull/18")
            ),
            (escaped_19, number("octo", "widgets", 19)),
            ("&#35;20", number("octo", "widgets", 20)),
            ("#21", number("octo", "widgets", 21)),
            ("@carol", mention("carol")),
            ("#22", number("octo", "widgets", 22)),
        ]
    );
}

#[tokio::test]
async fn an_entity_in_raw_html_is_the_character_it_stands_for() {
    let body = "<p>caf&#233; &num;1 by &commat;alice and @b&#45;c</p>";
    let parsed = &parse(&[(TextKind::Body, body)]).await[0];
    assert_eq!(
        covered(body, &parsed.spans),
        vec![
            ("&num;1", number("octo", "widgets", 1)),
            ("&commat;alice", mention("alice")),
            ("@b&#45;c", mention("b-c")),
        ]
    );
}

#[tokio::test]
async fn nothing_inside_code_or_a_link_is_a_span() {
    let body = format!(
        "In code `#1 @alice {SHA}`, ``a ` #2``.\n\
         \n\
         ```\n\
         #3 @alice octo/gadgets#4 https://example.com\n\
         ```\n\
         \n\
         ~~~md\n\
         #5\n\
         ~~~\n\
         \n\
         \x20   #6 indented code\n\
         \n\
         <pre>\n\
         #7 @alice\n\
         </pre>\n\
         \n\
         Raw <code>#8 @alice</code> and <a href=\"https://x.org\">#9</a>.\n\
         A [link to #10 by @alice](https://x.org) and ![#11](i.png).\n\
         <!-- #12 @alice -->\n"
    );
    let parsed = &parse(&[(TextKind::Body, &body)]).await[0];
    assert_eq!(covered(&body, &parsed.spans), vec![]);
    assert!(parsed.closed);
}

#[tokio::test]
async fn look_alikes_github_doesn_t_link_are_not_spans() {
    let body = "issue#1 a/#2 x@alice me@example.com @alice@social.example \
                @bob_x #4a GH-5x deadbeef 1234567 a1b2c3 http://localhost/x ftp://x.org";
    let parsed = &parse(&[(TextKind::Body, body)]).await[0];
    assert_eq!(covered(body, &parsed.spans), vec![]);
}

#[tokio::test]
async fn a_title_is_plain_text_and_always_closed() {
    let title = "Fix #1 for @alice in `#2` <!-- x";
    let parsed = &parse(&[(TextKind::Title, title)]).await[0];
    assert!(parsed.closed);
    assert_eq!(
        covered(title, &parsed.spans),
        vec![
            ("#1", number("octo", "widgets", 1)),
            ("@alice", mention("alice")),
            ("#2", number("octo", "widgets", 2)),
        ]
    );
}

#[tokio::test]
async fn offsets_are_utf8_bytes() {
    let body = "Café — voir #7 😀 @élise @bob";
    let parsed = &parse(&[(TextKind::Body, body)]).await[0];
    assert_eq!(
        covered(body, &parsed.spans),
        vec![
            ("#7", number("octo", "widgets", 7)),
            ("@bob", mention("bob"))
        ]
    );
}

#[tokio::test]
async fn one_result_per_text_in_order() {
    let parsed = parse(&[(TextKind::Title, "Fix #1"), (TextKind::Body, "```\nopen")]).await;
    assert_eq!(parsed.len(), 2);
    assert!(parsed[0].closed);
    assert!(!parsed[1].closed);
}

#[tokio::test]
async fn a_body_ending_in_an_open_construct_isn_t_closed() {
    for (body, closed) in [
        ("Text #1\n\n```\nunclosed fence", false),
        ("Text #1\n\n<!-- unclosed comment", false),
        ("<details>\n<summary>Open</summary>\n\nbody #1", false),
        ("body\n\n</details>\n\nspam #1", false),
        (
            "<details>\n<summary>Shut</summary>\n\nbody\n\n</details>",
            true,
        ),
        ("```\n<details>\n```\n<!-- a -->", true),
    ] {
        let parsed = &parse(&[(TextKind::Body, body)]).await[0];
        assert_eq!(parsed.closed, closed, "{body:?}");
    }
}
