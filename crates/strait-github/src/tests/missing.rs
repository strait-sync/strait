// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What becomes of an issue its repository no longer lists (GH-22), against recorded
//! responses: a `301` to an issue and to a discussion, and a `404` or a `410` with the
//! repository readable and unreadable; part of GH-A7.

use strait_sdk::model::Origin;
use strait_sdk::protocol::{Read, ReadObject, Successor};
use strait_sdk::transport::Redirected;

use super::*;

const MOVED: &str = include_str!("../../tests/fixtures/issue-moved.json");
const TO_DISCUSSION: &str = include_str!("../../tests/fixtures/issue-moved-to-discussion.json");
const SUCCESSOR: &str = include_str!("../../tests/fixtures/issue-7-in-gadgets.json");
const MISSING: &str = include_str!("../../tests/fixtures/issue-not-found.json");
const DELETED: &str = include_str!("../../tests/fixtures/issue-deleted.json");
const DISABLED: &str = include_str!("../../tests/fixtures/issues-disabled.json");
const ISSUE_3: &str = include_str!("../../tests/fixtures/issue-3.json");
const WIDGETS: &str = include_str!("../../tests/fixtures/repository-widgets.json");
const GADGETS: &str = include_str!("../../tests/fixtures/repository-gadgets.json");
const NO_REPOSITORY: &str = include_str!("../../tests/fixtures/repository-not-found.json");

/// Where the successor is, on the API.
const THERE: &str = "https://api.github.com/repos/acme/gadgets/issues/7";
/// Where the discussion is, which only the site has a page for.
const DISCUSSION: &str = "https://github.com/acme/widgets/discussions/12";

/// The read the engine asks for: the issue 900008, last known as `acme/widgets#8`.
fn read() -> Read {
    let origin = |kind, key: &str| Origin {
        instance: "gh".into(),
        kind,
        key: key.into(),
    };
    Read {
        comments: None,
        origin: origin(ObjectKind::Issue, "900008"),
        repository: Some(origin(ObjectKind::Repository, "4242")),
        path: RepositoryPath {
            owner: "acme".into(),
            name: "widgets".into(),
        },
        number: Some(8),
        parent: None,
    }
}

fn answer(status: StatusCode, body: &str) -> Response<Bytes> {
    let mut response = ok(body);
    *response.status_mut() = status;
    response
}

/// GitHub's redirect to `location`, as the transport hands it over when it doesn't follow it.
fn redirect(body: &str, location: &str) -> Response<Bytes> {
    let mut response = answer(StatusCode::MOVED_PERMANENTLY, body);
    let location = location.parse().unwrap();
    response
        .headers_mut()
        .insert(http::header::LOCATION, location);
    response
}

/// `response`, which answered from `url` once the transport followed a redirect there.
fn followed(mut response: Response<Bytes>, url: &str) -> Response<Bytes> {
    let to = Redirected(Url::parse(url).unwrap());
    response.extensions_mut().insert(to);
    response
}

/// What the read answers to these responses, and the URLs it asked for.
async fn read_with(
    responses: impl IntoIterator<Item = Response<Bytes>>,
) -> (Result<ReadObject, Outcome>, Vec<String>) {
    let replay = Replay::new(responses);
    let read = connector(&replay, "https://github.com").read(read()).await;
    let asked = replay.requests().into_iter().map(|(_, uri, _, _)| uri);
    (read, asked.collect())
}

fn moved_to_gadgets() -> Outcome {
    Outcome::Moved {
        successor: Box::new(Successor {
            key: "900010".into(),
            repository: "4343".into(),
            path: RepositoryPath {
                owner: "acme".into(),
                name: "gadgets".into(),
            },
            number: 7,
        }),
    }
}

#[tokio::test]
async fn a_redirect_to_an_issue_is_a_transfer_naming_its_successor() {
    let (read, asked) = read_with([followed(ok(SUCCESSOR), THERE), ok(GADGETS)]).await;
    assert_eq!(read, Err(moved_to_gadgets()));
    assert_eq!(
        asked,
        [
            "https://api.github.com/repos/acme/widgets/issues/8",
            "https://api.github.com/repos/acme/gadgets",
        ]
    );

    // The same, from a transport that leaves the redirect to the connector.
    let (read, asked) = read_with([redirect(MOVED, THERE), ok(SUCCESSOR), ok(GADGETS)]).await;
    assert_eq!(read, Err(moved_to_gadgets()));
    assert_eq!(asked[1], THERE);
}

/// A repository may be named as the site names its discussions' pages.
#[tokio::test]
async fn a_transfer_to_a_repository_named_discussions_is_no_deletion() {
    let named = |body: &str| body.replace("gadgets", "discussions");
    let there = named(THERE);
    let answers = [followed(ok(&named(SUCCESSOR)), &there), ok(&named(GADGETS))];
    let (read, _) = read_with(answers).await;
    let Err(Outcome::Moved { successor }) = read else {
        panic!("{read:?}")
    };
    assert_eq!(
        (&*successor.path.name, successor.number),
        ("discussions", 7)
    );
}

#[tokio::test]
async fn a_redirect_to_a_discussion_is_a_deletion() {
    let page = |status| answer(status, "<!DOCTYPE html>");
    for response in [
        redirect(TO_DISCUSSION, DISCUSSION),
        followed(page(StatusCode::OK), DISCUSSION),
        // The site shows a private repository's to nobody without a session.
        followed(page(StatusCode::NOT_FOUND), DISCUSSION),
    ] {
        let (read, asked) = read_with([response]).await;
        assert_eq!(read, Err(Outcome::Deleted));
        assert_eq!(asked.len(), 1, "discussions aren't synced: {asked:?}");
    }
}

#[tokio::test]
async fn a_missing_issue_is_not_found_once_its_repository_reads() {
    for gone in [
        answer(StatusCode::NOT_FOUND, MISSING),
        answer(StatusCode::GONE, DELETED),
        // Transferred where the credential can't read: no successor to name.
        followed(answer(StatusCode::NOT_FOUND, MISSING), THERE),
        // Another issue at its number.
        ok(&ISSUE_3.replace("\"number\": 3", "\"number\": 8")),
    ] {
        let (read, asked) = read_with([gone, ok(WIDGETS)]).await;
        assert_eq!(read, Err(Outcome::NotFound));
        assert_eq!(asked[1], "https://api.github.com/repos/acme/widgets");
    }
}

#[tokio::test]
async fn a_missing_issue_whose_repository_cannot_be_read_is_no_access() {
    let missing = || answer(StatusCode::NOT_FOUND, MISSING);
    for repository in [
        answer(StatusCode::NOT_FOUND, NO_REPOSITORY),
        answer(StatusCode::FORBIDDEN, FORBIDDEN),
        // Another repository took its name.
        ok(GADGETS),
    ] {
        let (read, _) = read_with([missing(), repository]).await;
        assert_eq!(read, Err(Outcome::NoAccess), "never a deletion");
    }
}

/// GitHub answers `410` for every issue of a repository whose issues are turned off, which
/// still holds them.
#[tokio::test]
async fn an_issue_of_a_repository_with_issues_disabled_is_no_access() {
    let widgets = WIDGETS.replace("\"has_issues\": true", "\"has_issues\": false");
    assert_ne!(widgets, WIDGETS);
    let gone = answer(StatusCode::GONE, DISABLED);
    let (read, _) = read_with([gone, ok(&widgets)]).await;
    assert_eq!(read, Err(Outcome::NoAccess), "never a deletion");
}

#[tokio::test]
async fn an_answer_that_confirms_nothing_stays_what_it_is() {
    let missing = || answer(StatusCode::NOT_FOUND, MISSING);
    let mut limited = answer(StatusCode::TOO_MANY_REQUESTS, "{}");
    limited
        .headers_mut()
        .insert(http::header::RETRY_AFTER, "60".parse().unwrap());
    let (read, _) = read_with([missing(), limited]).await;
    let wait = Some(60);
    assert_eq!(read, Err(Outcome::RateLimited { retry_after: wait }));

    // The successor's repository doesn't read: where it is isn't known, and it isn't gone.
    let successor = followed(ok(SUCCESSOR), THERE);
    let repository = answer(StatusCode::NOT_FOUND, NO_REPOSITORY);
    let (read, _) = read_with([successor, repository]).await;
    assert!(matches!(read, Err(Outcome::Incomplete { .. })), "{read:?}");
}

/// A repository renamed since the sweep answers its issues through a redirect too.
#[tokio::test]
async fn the_issue_itself_behind_a_redirect_is_read() {
    let issue = include_str!("../../tests/fixtures/issue-8.json");
    let there = "https://api.github.com/repositories/4242/issues/8";
    let relations = super::relations::no_relations(&[900008]);
    let (read, _) = read_with([followed(ok(issue), there), relations]).await;
    assert_eq!(read.unwrap().relations.unwrap().issue.key, "900008");
}
