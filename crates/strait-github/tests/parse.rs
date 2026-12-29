// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! NEU-A1: GitHub's `parse` reports exactly the spans GitHub autolinks, at the right offsets,
//! and whether a text is closed.

use std::sync::Arc;

use bytes::Bytes;
use http::Request;
use strait_github::GitHub;
use strait_sdk::protocol::{
    ObjectPath, Parse, Parsed, RepositoryPath, SourceText, Span, Target, TextKind,
};
use strait_sdk::testing::start;
use strait_sdk::transport::TransportError;
use strait_sdk::{Connector, ConnectorContext};
use tower::service_fn;
use tower::util::BoxCloneSyncService;
use url::Url;

fn connector() -> Arc<dyn Connector> {
    // `parse` sends nothing: a transport that answers nothing proves it.
    let transport = BoxCloneSyncService::new(service_fn(|_: Request<Bytes>| async {
        Err::<http::Response<Bytes>, _>(TransportError::Unavailable)
    }));
    start(
        GitHub::new,
        ConnectorContext {
            instance: "github".into(),
            url: Url::parse("https://github.com").unwrap(),
            credential: "test".into(),
            credential_kind: "github-pat".into(),
            engine: Default::default(),
            transport,
        },
    )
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

/// A URL that is no page of an object a replica can hold.
fn url(url: &str) -> Target {
    Target::Url {
        url: url.into(),
        object: None,
    }
}

fn page(url: &str, object: ObjectPath) -> Target {
    Target::Url {
        url: url.into(),
        object: Some(object),
    }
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
        .await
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
                page(
                    "https://github.com/octo/widgets/issues/17",
                    ObjectPath::Issue {
                        repository: here(),
                        number: 17
                    }
                )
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

/// ENG-43 rewrites the URLs of what a replica holds: the engine needs to know which they are.
#[tokio::test]
async fn a_url_names_the_object_it_is_the_page_of() {
    let gadgets = || repository("octo", "gadgets");
    let issue = || ObjectPath::Issue {
        repository: gadgets(),
        number: 7,
    };
    let commit = |sha: &str| ObjectPath::Commit {
        repository: gadgets(),
        sha: sha.into(),
    };
    let blob = |path: &str, first_line, last_line| ObjectPath::Blob {
        repository: gadgets(),
        path: path.into(),
        revision: None,
        first_line,
        last_line,
    };
    let tree = |path: &str| ObjectPath::Tree {
        repository: gadgets(),
        path: path.into(),
        revision: None,
    };
    let cases = [
        ("issues/7", issue()),
        ("issues/7/", issue()),
        ("issues/7?from=mail#top", issue()),
        (
            "issues/7#issuecomment-1300001",
            ObjectPath::Comment {
                repository: gadgets(),
                number: 7,
                key: "1300001".into(),
            },
        ),
        ("commit/a5c3785", commit("a5c3785")),
        (&format!("commit/{SHA}#diff-1"), commit(SHA)),
        ("blob/main/src/lib.rs", blob("main/src/lib.rs", None, None)),
        (
            "blob/main/a.md?plain=1#L3",
            blob("main/a.md", Some(3), None),
        ),
        (
            "blob/main/a%20b.rs#L3-L5",
            blob("main/a b.rs", Some(3), Some(5)),
        ),
        ("blob/v1/a.rs#L3C1-L5C9", blob("v1/a.rs", Some(3), Some(5))),
        ("tree/feature/x/src", tree("feature/x/src")),
        ("tree/main", tree("main")),
    ];
    for (path, object) in cases {
        for scheme in ["https://github.com", "http://www.github.com"] {
            let text = format!("{scheme}/octo/gadgets/{path}");
            let parsed = &parse(&[(TextKind::Body, &text)]).await[0];
            assert_eq!(
                covered(&text, &parsed.spans),
                [(text.as_str(), page(&text, object.clone()))]
            );
        }
    }
}

/// The schema's `uri` is RFC 3986's, which has no brackets in a path; a page can have them.
#[tokio::test]
async fn a_url_is_answered_as_a_uri() {
    let text = "https://github.com/octo/widgets/blob/main/pages/[slug].tsx#L1";
    let parsed = &parse(&[(TextKind::Body, text)]).await[0];
    let [span] = &parsed.spans[..] else {
        panic!("one span: {parsed:?}");
    };
    assert_eq!((span.start, span.end), (0, text.len() as u64));
    let Target::Url { url, object } = &span.target else {
        panic!("a URL: {span:?}");
    };
    assert_eq!(
        url,
        "https://github.com/octo/widgets/blob/main/pages/%5Bslug%5D.tsx#L1"
    );
    assert!(object.is_some());
}

#[tokio::test]
async fn any_other_url_names_no_object() {
    let urls = [
        "https://github.com/octo/gadgets",
        "https://github.com/octo/gadgets/pull/7",
        "https://github.com/octo/gadgets/pull/7/commits/a5c3785",
        "https://github.com/octo/gadgets/issues",
        "https://github.com/octo/gadgets/issues/new",
        "https://github.com/octo/gadgets/commit/zzz",
        "https://github.com/octo/gadgets/blob/main",
        "https://github.com/octo/gadgets/compare/a...b",
        "https://gist.github.com/octo/gadgets/issues/7",
        "https://github.example/octo/gadgets/issues/7",
        "https://github.com:8443/octo/gadgets/issues/7",
    ];
    for text in urls {
        let parsed = &parse(&[(TextKind::Body, text)]).await[0];
        assert_eq!(covered(text, &parsed.spans), [(text, url(text))]);
    }
}

const UUID: &str = "1f0c8a1e-6f0b-4c53-9d7e-1a2b3c4d5e6f";

fn attachment(key: &str, url: &str) -> Target {
    Target::Attachment {
        key: key.into(),
        url: url.into(),
    }
}

/// GH-28, SCOPE-20: an attachment is a span wherever Markdown names its URL, the URL alone:
/// an image, a link, a definition or a URL of its own. Its key is its uuid.
#[tokio::test]
async fn an_attachment_is_a_span_wherever_markdown_names_it() {
    let asset = format!("https://github.com/user-attachments/assets/{UUID}");
    let body = format!(
        "![Screenshot #1]({asset} \"before\") and [![x](<{asset}>)]({asset}).\n\n\
         ![]({asset})\n\n\
         {asset}\n\n\
         <{asset}> then [here][shot].\n\n\
         [shot]: {asset}\n\n\
         `![x]({asset})`\n"
    );
    let parsed = &parse(&[(TextKind::Body, &body)]).await[0];
    let span = (asset.as_str(), attachment(UUID, &asset));
    assert_eq!(covered(&body, &parsed.spans), vec![span; 7]);

    // GitHub shows no link in a title, and an attachment there would replace nothing.
    let title = &parse(&[(TextKind::Title, &asset)]).await[0];
    assert_eq!(covered(&asset, &title.spans), [(&*asset, url(&asset))]);
}

/// ADR 0007, ENG-41: raw HTML's attributes are never rewritten, so what they name is no span.
#[tokio::test]
async fn an_attachment_in_a_raw_html_attribute_is_no_span() {
    let asset = format!("https://github.com/user-attachments/assets/{UUID}");
    let body = format!("<img width=\"40\" src=\"{asset}\" />\n\ntext <img src=\"{asset}\">");
    let parsed = &parse(&[(TextKind::Body, &body)]).await[0];
    assert_eq!(covered(&body, &parsed.spans), []);
}

/// GH-28: a file, and the forms older than `user-attachments`, are named by their path.
#[tokio::test]
async fn an_older_form_of_attachment_is_named_by_its_path() {
    let cases = [
        (
            "https://github.com/user-attachments/files/123/a%20log.txt",
            "/user-attachments/files/123/a%20log.txt",
        ),
        (
            "https://www.github.com/octo/widgets/files/123/log.txt",
            "/octo/widgets/files/123/log.txt",
        ),
        (
            &format!("https://github.com/octo/widgets/assets/45/{UUID}"),
            &format!("/octo/widgets/assets/45/{UUID}"),
        ),
        (
            &format!("https://user-images.githubusercontent.com/45/67-{UUID}.png"),
            &format!("/45/67-{UUID}.png"),
        ),
    ];
    for (file, key) in cases {
        let body = format!("[it]({file})");
        let parsed = &parse(&[(TextKind::Body, &body)]).await[0];
        assert_eq!(
            covered(&body, &parsed.spans),
            [(file, attachment(key, file))]
        );
    }
    for other in [
        "https://github.com/user-attachments/assets/not-a-uuid",
        "https://github.com/user-attachments/files/abc/log.txt",
        "https://github.com/user-attachments",
        "https://github.com/octo/widgets/files/123",
        "https://github.example/user-attachments/files/123/log.txt",
        "https://user-images.githubusercontent.com/45",
        "ftp://github.com/user-attachments/files/123/log.txt",
    ] {
        let body = format!("[it]({other})");
        let parsed = &parse(&[(TextKind::Body, &body)]).await[0];
        assert_eq!(covered(&body, &parsed.spans), [], "{other}");
    }
}

/// GH-A13: the page of each kind, for link forms, mentions and the attribution line.
#[tokio::test]
async fn url_of_is_the_github_com_page_of_each_kind() {
    let github = connector();
    let blob = |first_line, last_line| ObjectPath::Blob {
        repository: here(),
        path: "feature/x/a b.rs".into(),
        revision: None,
        first_line,
        last_line,
    };
    let cases = [
        (
            ObjectPath::Commit {
                repository: here(),
                sha: SHA.into(),
            },
            "octo/widgets/commit/a5c3785ed8d6a35868bc169f07e40e889087fd2e",
        ),
        (blob(None, None), "octo/widgets/blob/feature/x/a%20b.rs"),
        (
            blob(Some(3), None),
            "octo/widgets/blob/feature/x/a%20b.rs#L3",
        ),
        (
            blob(Some(3), Some(5)),
            "octo/widgets/blob/feature/x/a%20b.rs#L3-L5",
        ),
        (
            ObjectPath::Tree {
                repository: here(),
                path: "main/src".into(),
                revision: None,
            },
            "octo/widgets/tree/main/src",
        ),
        (
            ObjectPath::Account {
                login: "octocat".into(),
            },
            "octocat",
        ),
        (
            ObjectPath::Team {
                organization: "octo".into(),
                team: "core-team".into(),
            },
            "orgs/octo/teams/core-team",
        ),
    ];
    for (object, page) in cases {
        let url = github.url_of(&object).await.unwrap();
        assert_eq!(url.as_str(), format!("https://github.com/{page}"));
    }
}
