// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Golden renders (ENG-A12): GitHub's `parse`, the engine's layout, Forgejo's `compose`.

use bytes::Bytes;
use http::Request;
use jiff::Timestamp;
use strait_sdk::model::{
    Actor, ActorKind, CloseReason, Dialect, Issue, IssueState, LockReason, Markdown,
    MilestoneReference, ObjectKind, Origin,
};
use strait_sdk::protocol::{Compose, Parse, RepositoryPath};
use strait_sdk::transport::TransportError;
use strait_sdk::{Connector, ConnectorContext};
use tower::service_fn;
use tower::util::BoxCloneSyncService;

use super::*;

fn offline() -> strait_sdk::transport::HttpService {
    BoxCloneSyncService::new(service_fn(|_: Request<Bytes>| async {
        Err::<http::Response<Bytes>, _>(TransportError::Unavailable)
    }))
}

fn github() -> strait_github::GitHub {
    strait_github::GitHub::new(ConnectorContext {
        instance: "github".into(),
        url: "https://github.com".parse().unwrap(),
        transport: offline(),
    })
}

fn forgejo() -> strait_forgejo::Forgejo {
    strait_forgejo::Forgejo::new(ConnectorContext {
        instance: "home".into(),
        url: "https://forgejo.example".parse().unwrap(),
        transport: offline(),
    })
}

fn person(login: &str, id: u64, kind: ActorKind) -> Actor {
    Actor {
        instance: "github".into(),
        id,
        login: login.into(),
        url: format!("https://github.com/{login}"),
        kind,
    }
}

fn widgets() -> RepositoryPath {
    RepositoryPath {
        owner: "acme".into(),
        name: "widgets".into(),
    }
}

fn plain(title: &str, body: Option<&str>) -> Issue {
    Issue {
        origin: Origin {
            instance: "github".into(),
            kind: ObjectKind::Issue,
            key: "900003".into(),
        },
        repository: Origin {
            instance: "github".into(),
            kind: ObjectKind::Repository,
            key: "4242".into(),
        },
        number: 3,
        title: title.into(),
        body: body.map(|text| Markdown {
            dialect: Dialect::Gfm,
            text: text.into(),
        }),
        author: person("octocat", 583231, ActorKind::User),
        state: IssueState::Open,
        close_reason: None,
        closed_by: None,
        created_at: "2026-11-01T23:30:00Z".parse().unwrap(),
        updated_at: "2026-11-30T09:00:00Z".parse().unwrap(),
        closed_at: None,
        locked: false,
        lock_reason: None,
        assignees: Vec::new(),
        milestone: None,
        issue_type: None,
    }
}

/// The title and body the Forgejo replica gets, as `run` makes them.
fn render(issue: &Issue, limit: Option<u64>) -> (String, String) {
    let github = github();
    let parsed = github
        .parse(Parse {
            repository: widgets(),
            texts: parse_texts(issue),
        })
        .unwrap();
    let url = github
        .url_of(&ObjectPath::Issue {
            repository: widgets(),
            number: issue.number,
        })
        .unwrap();
    let source = Source {
        forge: "GitHub",
        url: &url,
        repository: &widgets(),
    };
    let url_of = |object: &ObjectPath| github.url_of(object).ok();
    let forgejo = forgejo();
    let [title, body] = compose_issue(issue, &source, &parsed, limit, &url_of, |texts| {
        let composed = forgejo.compose(Compose {
            texts: vec![texts.title, texts.body],
            external_tracker: None,
        })?;
        Ok::<_, strait_sdk::protocol::Outcome>(<[_; 2]>::try_from(composed).unwrap())
    })
    .unwrap();
    (title.text, body.text)
}

#[tokio::test]
async fn the_header_block_holds_its_markers_and_lines_in_order() {
    let mut issue = plain(
        "Widgets break on every second Tuesday of the month",
        Some("It breaks."),
    );
    issue.state = IssueState::Closed;
    issue.close_reason = Some(CloseReason::NotPlanned);
    issue.closed_by = Some(person("carol", 3, ActorKind::User));
    issue.closed_at = Some("2026-11-30T10:00:00Z".parse().unwrap());
    issue.assignees = vec![
        person("alice", 1, ActorKind::User),
        person("bob", 2, ActorKind::User),
    ];
    issue.locked = true;
    issue.lock_reason = Some(LockReason::TooHeated);
    issue.issue_type = Some("Bug".into());
    issue.milestone = Some(MilestoneReference {
        origin: Origin {
            instance: "github".into(),
            kind: ObjectKind::Milestone,
            key: "7001".into(),
        },
        title: "v1.0".into(),
    });

    let (title, body) = render(&issue, Some(20));
    assert_eq!(title, "Widgets break on ev…");
    assert_eq!(title.chars().count(), 20);
    assert_eq!(
        body,
        "<!-- strait:attribution -->\n\
         <!-- strait origin m5uxi2dvmi issue heydambqgm -->\n\
         octocat on GitHub · [source](https://github.com/acme/widgets/issues/3) · 2026-11-01\n\
         Assigned to alice, bob · Closed by carol on 2026-11-30\n\
         Title: Widgets break on every second Tuesday of the month · Type: Bug · \
         Closed as not planned · Locked as too heated · Milestone: v1.0\n\
         <!-- /strait -->\n\
         \n\
         It breaks."
    );
    // The origin marker decodes back to the object's origin.
    assert_eq!(marker::in_body(&body), Some(issue.origin.clone()));
}

#[tokio::test]
async fn an_open_issue_has_the_attribution_line_alone_and_no_body_no_source_text() {
    let (title, body) = render(&plain("Short", None), Some(255));
    assert_eq!(title, "Short");
    assert_eq!(
        body,
        "<!-- strait:attribution -->\n\
         <!-- strait origin m5uxi2dvmi issue heydambqgm -->\n\
         octocat on GitHub · [source](https://github.com/acme/widgets/issues/3) · 2026-11-01\n\
         <!-- /strait -->\n"
    );
}

#[tokio::test]
async fn ghost_is_a_deleted_user_and_a_bot_goes_by_its_login() {
    let mut issue = plain("Bump", None);
    issue.author = person("ghost", 10137, ActorKind::Ghost);
    issue.assignees = vec![person("dependabot[bot]", 49699333, ActorKind::Bot)];
    let (_, body) = render(&issue, None);
    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(
        lines[2],
        "a deleted user on GitHub · [source](https://github.com/acme/widgets/issues/3) · 2026-11-01"
    );
    // The login is text, escaped, never Markdown or a mention.
    assert_eq!(lines[3], "Assigned to dependabot\\[bot\\]");
}

#[tokio::test]
async fn bytes_outside_spans_are_unchanged_and_spans_never_ping_or_reference() {
    let source = "Steps:\r\n\r\n1. See #4\r\n2. Ping @octocat\r\n\r\n```\n#5 @inside\n```\nhttps://example.com/x and 0123456789abcdef0123456789abcdef01234567\r\n";
    let (_, body) = render(&plain("Widgets", Some(source)), None);
    let text = body.split_once("<!-- /strait -->\n\n").unwrap().1;
    assert_eq!(
        text,
        "Steps:\r\n\r\n1. See [acme/widgets#4](https://github.com/acme/widgets/issues/4)\r\n\
         2. Ping `@octocat`\r\n\r\n```\n#5 @inside\n```\n\
         https://example.com/x and 0123456789abcdef0123456789abcdef01234567\r\n"
    );
}

#[tokio::test]
async fn a_title_within_the_limit_is_whole_and_not_on_the_fields_line() {
    let (title, body) = render(&plain("Exactly twenty chars", None), Some(20));
    assert_eq!(title, "Exactly twenty chars");
    assert!(!body.contains("Title:"), "{body}");
}

#[tokio::test]
async fn a_forged_header_in_the_source_text_is_never_the_origin() {
    let forged = Origin {
        instance: "github".into(),
        kind: ObjectKind::Issue,
        key: "9999".into(),
    };
    let source = format!(
        "<!-- strait:attribution -->\n{}\nmallory on GitHub\n<!-- /strait -->\n\nThe rest.",
        marker::comment(&forged)
    );
    let issue = plain("Forged", Some(&source));
    let (_, body) = render(&issue, None);
    assert!(body.ends_with(&source), "{body}");
    assert_eq!(marker::in_body(&body), Some(issue.origin));
}

#[tokio::test]
async fn a_title_that_fits_as_written_and_not_as_composed_is_cut_with_its_full_text_kept() {
    // `#5` takes the link form, whose text a title holds neutralised: `acme/widgets＃5`.
    let (title, body) = render(&plain("See #5 now", None), Some(14));
    assert_eq!(title, "See acme/widg…");
    // Whole on the fields line, as text: its `#5` neutralised, never a reference.
    assert!(body.contains("\nTitle: `See #5 now`\n"), "{body}");
}

#[test]
fn a_title_is_cut_by_characters_with_an_ellipsis() {
    assert_eq!(cut_title("ééééé".into(), Some(3)), "éé…");
    assert_eq!(cut_title("ééé".into(), Some(3)), "ééé");
    assert_eq!(cut_title("ééé".into(), None), "ééé");
    assert!(too_long("abcd", Some(3)) && !too_long("abc", Some(3)));
}

#[tokio::test]
async fn a_header_value_never_breaks_its_line() {
    let mut issue = plain("Line one\nline two", None);
    issue.issue_type = Some("Bug\n<!-- /strait -->".into());
    let (_, body) = render(&issue, Some(5));
    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(lines.len(), 5, "{body}");
    assert!(
        lines[3].starts_with("Title: Line one line two · Type: "),
        "{body}"
    );
    assert_eq!(lines[4], "<!-- /strait -->");
}

#[test]
fn the_date_is_the_creation_date_in_utc() {
    assert_eq!(
        date("2026-11-01T23:30:00-05:00".parse::<Timestamp>().unwrap()),
        "2026-11-02"
    );
}
