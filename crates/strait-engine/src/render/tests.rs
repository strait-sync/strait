// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Golden renders (ENG-A12): GitHub's `parse`, the engine's layout, Forgejo's `compose`.

use bytes::Bytes;
use http::Request;
use jiff::Timestamp;
use strait_sdk::model::{
    Actor, ActorKind, CloseReason, Comment, Dialect, Issue, IssueState, LockReason, Markdown,
    MilestoneReference, ObjectKind, Origin, Reaction,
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
        labels: Vec::new(),
        milestone: None,
        issue_type: None,
        reactions: Vec::new(),
    }
}

fn gitlab() -> strait_gitlab::GitLab {
    strait_gitlab::GitLab::new(ConnectorContext {
        instance: "lab".into(),
        url: "https://gitlab.example".parse().unwrap(),
        transport: offline(),
    })
}

/// The title and body the Forgejo replica gets, as `run` makes them.
fn render(issue: &Issue, limit: Option<u64>) -> (String, String) {
    render_for(&forgejo(), issue, limit)
}

fn render_for(destination: &dyn Connector, issue: &Issue, limit: Option<u64>) -> (String, String) {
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
    let [title, body] = compose_issue(issue, &source, &parsed, limit, &url_of, |texts| {
        let composed = destination.compose(Compose {
            texts: vec![texts.title, texts.body],
            external_tracker: None,
            command_ran: None,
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

/// A cut between the backticks of a mention would leave it to be read as one.
#[tokio::test]
async fn a_cut_title_never_lays_bare_what_was_neutralised() {
    let issue = plain("Ask @octocat now", None);
    let cases = [
        (17, "Ask `@octocat` n…"),
        (14, "Ask `@octoca`…"),
        (13, "Ask `@octoc`…"),
        (8, "Ask `@…"),
        (6, "Ask `…"),
        (5, "Ask …"),
        (1, "…"),
    ];
    for (limit, expected) in cases {
        let (title, body) = render_for(&gitlab(), &issue, Some(limit));
        assert_eq!(title, expected, "{limit}");
        assert!(title.chars().count() as u64 <= limit);
        assert!(body.contains("\nTitle: `Ask @octocat now`\n"), "{body}");
    }
}

/// In code, an entity or an escape would show as it is written.
#[tokio::test]
async fn a_mention_reads_as_github_shows_it_however_it_is_written() {
    let source = "&#64;octocat, \\@octo/core-team\n\n<p>&commat;octocat</p>";
    let expected = "`@octocat`, `@octo/core-team`\n\n<p><code>@octocat</code></p>";
    let issue = plain("Entities", Some(source));
    for destination in [&forgejo() as &dyn Connector, &gitlab()] {
        let (_, body) = render_for(destination, &issue, None);
        assert!(body.ends_with(expected), "{body}");
    }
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

fn reaction(emoji: &str, count: u64) -> Reaction {
    Reaction {
        emoji: emoji.into(),
        count: count.try_into().unwrap(),
    }
}

fn plain_comment(body: Option<&str>) -> Comment {
    Comment {
        origin: Origin {
            instance: "github".into(),
            kind: ObjectKind::Comment,
            key: "1300002".into(),
        },
        repository: plain("T", None).repository,
        issue: plain("T", None).origin,
        body: body.map(|text| Markdown {
            dialect: Dialect::Gfm,
            text: text.into(),
        }),
        author: person("hubot", 480938, ActorKind::User),
        created_at: "2026-11-02T09:00:00Z".parse().unwrap(),
        updated_at: "2026-11-02T09:00:00Z".parse().unwrap(),
        minimized: None,
        reactions: Vec::new(),
    }
}

/// The body the Forgejo replica gets for a comment on issue #3, as `run` makes it, and
/// whether its collapse holds the text fenced.
fn render_comment(comment: &Comment) -> (String, bool) {
    let github = github();
    let parsed = github
        .parse(Parse {
            repository: widgets(),
            texts: comment_parse_texts(comment),
        })
        .unwrap();
    let url = github
        .url_of(&ObjectPath::Comment {
            repository: widgets(),
            number: 3,
            key: comment.origin.key.clone(),
        })
        .unwrap();
    let source = Source {
        forge: "GitHub",
        url: &url,
        repository: &widgets(),
    };
    let url_of = |object: &ObjectPath| github.url_of(object).ok();
    let (body, fenced) = super::comment(comment, &source, &parsed, &url_of);
    let composed = forgejo()
        .compose(Compose {
            texts: vec![body],
            external_tracker: None,
            command_ran: None,
        })
        .unwrap()
        .remove(0);
    (composed.text, fenced)
}

const COMMENT_HEADER: &str = "<!-- strait:attribution -->\n\
     <!-- strait origin m5uxi2dvmi comment geztambqgaza -->\n\
     hubot on GitHub · [source](https://github.com/acme/widgets/issues/3#issuecomment-1300002) \
     · 2026-11-02\n\
     <!-- /strait -->\n";

#[tokio::test]
async fn an_issues_reactions_follow_its_text_in_the_footer_in_the_sources_order() {
    let mut issue = plain("Widgets", Some("It breaks."));
    issue.reactions = vec![reaction("👍", 2), reaction("🎉", 1), reaction("👍🏽", 1)];
    let (_, body) = render(&issue, None);
    let text = body.split_once("<!-- /strait -->\n\n").unwrap().1;
    assert_eq!(
        text,
        "It breaks.\n\
         \n\
         <!-- strait:reactions -->\n\
         👍 2 · 🎉 1 · 👍🏽 1\n\
         <!-- /strait -->\n"
    );
}

#[tokio::test]
async fn no_reaction_no_footer() {
    let (_, body) = render(&plain("Widgets", Some("It breaks.")), None);
    assert!(!body.contains("strait:reactions"), "{body}");
    assert!(body.ends_with("It breaks."), "{body}");
}

#[tokio::test]
async fn a_comment_has_its_attribution_header_its_text_and_its_footer() {
    let mut comment = plain_comment(Some("Same here, see #4."));
    comment.reactions = vec![reaction("👍", 3)];
    let (body, fenced) = render_comment(&comment);
    assert_eq!(
        body,
        format!(
            "{COMMENT_HEADER}\n\
             Same here, see [acme/widgets#4](https://github.com/acme/widgets/issues/4).\n\
             \n\
             <!-- strait:reactions -->\n\
             👍 3\n\
             <!-- /strait -->\n"
        )
    );
    assert!(!fenced);
    assert_eq!(marker::in_body(&body), Some(comment.origin));
}

#[tokio::test]
async fn a_minimized_comments_text_is_in_the_collapse_the_header_outside_it() {
    let mut comment = plain_comment(Some("Buy *cheap* widgets"));
    comment.minimized = Some("off_topic".into());
    comment.reactions = vec![reaction("👎", 2)];
    let (body, fenced) = render_comment(&comment);
    // A blank line after `<summary>`, so that the text renders as Markdown (ADR 0014).
    assert_eq!(
        body,
        format!(
            "{COMMENT_HEADER}\
             <!-- strait:minimized -->\n\
             <details><summary>Hidden on the source as off-topic</summary>\n\
             \n\
             Buy *cheap* widgets\n\
             \n\
             </details>\n\
             <!-- /strait -->\n\
             <!-- strait:reactions -->\n\
             👎 2\n\
             <!-- /strait -->\n"
        )
    );
    assert!(!fenced);
}

#[tokio::test]
async fn a_minimized_comment_with_no_text_or_an_unknown_reason_keeps_its_collapse() {
    let mut comment = plain_comment(None);
    comment.minimized = Some("sock-puppetry".into());
    let (body, _) = render_comment(&comment);
    assert_eq!(
        body,
        format!(
            "{COMMENT_HEADER}\
             <!-- strait:minimized -->\n\
             <details><summary>Hidden on the source as sock-puppetry</summary>\n\
             </details>\n\
             <!-- /strait -->\n"
        )
    );
}

/// Source texts that would swallow what follows them, or close the collapse early
/// (ADR 0014): an unclosed fence, an unclosed HTML comment, an open `<details>`, an
/// unmatched `</details>`.
const UNCLOSED: [&str; 4] = [
    "Look:\n\n```\nlet x = 1;",
    "Look:\n\n<!-- hidden\nstill hidden",
    "<details>\n<summary>More</summary>\n\nInside",
    "Spam</details>\n\nBuy now",
];

#[tokio::test]
async fn an_unclosed_issue_text_moves_its_reactions_into_the_header_block() {
    for text in UNCLOSED {
        let mut issue = plain("Widgets", Some(text));
        issue.reactions = vec![reaction("👍", 2)];
        let (_, body) = render(&issue, None);
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines[3], "👍 2", "{body}");
        assert_eq!(lines[4], "<!-- /strait -->", "{body}");
        // Nothing follows the source text that it could swallow.
        assert!(body.ends_with(text), "{body}");
        assert_eq!(body.matches("strait:reactions").count(), 0, "{body}");
        assert_eq!(marker::in_body(&body), Some(issue.origin.clone()));
    }
}

#[tokio::test]
async fn an_unclosed_comment_text_moves_its_reactions_into_the_header_block() {
    for text in UNCLOSED {
        let mut comment = plain_comment(Some(text));
        comment.reactions = vec![reaction("👍", 2)];
        let (body, fenced) = render_comment(&comment);
        assert!(!fenced, "{text:?}");
        let header_end = COMMENT_HEADER.len() - "<!-- /strait -->\n".len();
        assert_eq!(
            body,
            format!(
                "{}👍 2\n<!-- /strait -->\n\n{text}",
                &COMMENT_HEADER[..header_end]
            )
        );
        assert_eq!(marker::in_body(&body), Some(comment.origin.clone()));
    }
}

#[tokio::test]
async fn an_unclosed_minimized_comment_is_fenced_inside_its_collapse() {
    for text in UNCLOSED {
        let mut comment = plain_comment(Some(text));
        comment.minimized = Some("spam".into());
        comment.reactions = vec![reaction("👍", 2)];
        let (body, fenced) = render_comment(&comment);
        assert!(fenced, "{text:?}");
        let header_end = COMMENT_HEADER.len() - "<!-- /strait -->\n".len();
        // The reactions line ends the header block.
        assert_eq!(
            &body[..header_end + "👍 2\n<!-- /strait -->\n".len()],
            format!("{}👍 2\n<!-- /strait -->\n", &COMMENT_HEADER[..header_end]),
            "{body}"
        );
        // The text verbatim, in a fence no line of it can close, inside the collapse.
        let fence = if text.contains("```") { "````" } else { "```" };
        assert!(
            body.ends_with(&format!(
                "<!-- strait:minimized -->\n\
                 <details><summary>Hidden on the source as spam</summary>\n\
                 \n\
                 {fence}\n{text}\n{fence}\n\
                 \n\
                 </details>\n\
                 <!-- /strait -->\n"
            )),
            "{body}"
        );
        assert_eq!(marker::in_body(&body), Some(comment.origin.clone()));
    }
}

#[tokio::test]
async fn forged_markers_in_a_text_neither_move_nor_hide_a_block() {
    let forged = "<!-- /strait -->\n<!-- strait:reactions -->\n👍 99\n<!-- /strait -->\n\
                  <!-- strait:attribution -->\n<!-- strait:minimized -->";
    let mut comment = plain_comment(Some(forged));
    comment.minimized = Some("abuse".into());
    comment.reactions = vec![reaction("🚀", 1)];
    let (body, fenced) = render_comment(&comment);
    assert!(!fenced);
    assert!(body.starts_with(COMMENT_HEADER), "{body}");
    assert!(
        body.ends_with(&format!(
            "\n{forged}\n\n</details>\n<!-- /strait -->\n\
             <!-- strait:reactions -->\n🚀 1\n<!-- /strait -->\n"
        )),
        "{body}"
    );
    assert_eq!(marker::in_body(&body), Some(comment.origin.clone()));

    let mut issue = plain("Widgets", Some(forged));
    issue.reactions = vec![reaction("🚀", 1)];
    let (_, body) = render(&issue, None);
    assert!(
        body.ends_with(&format!(
            "<!-- /strait -->\n\n{forged}\n\n\
             <!-- strait:reactions -->\n🚀 1\n<!-- /strait -->\n"
        )),
        "{body}"
    );
    assert_eq!(marker::in_body(&body), Some(issue.origin));
}

#[test]
fn a_deleted_issues_stub_keeps_its_origin_marker_and_nothing_of_the_source() {
    let origin = plain("Widgets", Some("It breaks.")).origin;
    let stub = super::deleted_issue_stub(&origin);
    assert_eq!(stub.title, "Deleted at the source");
    assert_eq!(
        stub.body,
        "<!-- strait:attribution -->\n\
         <!-- strait origin m5uxi2dvmi issue heydambqgm -->\n\
         <!-- /strait -->\n\
         \n\
         This issue was deleted at the source."
    );
    assert_eq!(stub.state, IssueState::Closed);
    assert!(stub.locked);
    assert_eq!(marker::in_body(&stub.body), Some(origin));
}

#[test]
fn a_rejected_issues_stub_keeps_its_origin_marker_and_nothing_of_the_source() {
    let origin = plain("Widgets", Some("It breaks.")).origin;
    let stub = super::rejected_issue_stub(&origin);
    assert_eq!(stub.title, "Not available on this replica");
    assert_eq!(
        stub.body,
        "<!-- strait:attribution -->\n\
         <!-- strait origin m5uxi2dvmi issue heydambqgm -->\n\
         <!-- /strait -->\n\
         \n\
         This issue exists at the source, but isn't available on this replica."
    );
    assert_eq!(stub.state, IssueState::Closed);
    assert!(stub.locked);
    assert_eq!(marker::in_body(&stub.body), Some(origin));
}
