// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A vanished repository's read (GH-23), against recorded responses: a `301` to
//! `/repositories/<id>` in another namespace, and `404`s with the repository readable by
//! its id, and with it unreadable, its namespace readable or not; part of GH-A7.

use strait_sdk::model::{Origin, Snapshot};
use strait_sdk::protocol::Read;

use super::*;

const MOVED: &str = include_str!("../../tests/fixtures/repository-moved.json");
const MISSING: &str = include_str!("../../tests/fixtures/repository-not-found.json");
const ELSEWHERE: &str = include_str!("../../tests/fixtures/repository-4242-elsewhere.json");
const ACME: &str = include_str!("../../tests/fixtures/user-acme.json");

/// The read the engine asks for: widgets (4242), where the sweep last saw it.
fn read() -> Read {
    Read {
        comments: None,
        origin: Origin {
            instance: "github".into(),
            kind: ObjectKind::Repository,
            key: "4242".into(),
        },
        path: RepositoryPath {
            owner: "acme".into(),
            name: "widgets".into(),
        },
        number: None,
        parent: None,
        repository: None,
    }
}

/// An answer with `status` and a JSON body.
fn answer(status: StatusCode, body: &str) -> Response<Bytes> {
    Response::builder()
        .status(status)
        .header(http::header::DATE, DATE)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(Bytes::from(body.to_string()))
        .unwrap()
}

/// GitHub's redirect from a transferred repository's old path, as recorded.
fn moved() -> Response<Bytes> {
    let mut response = answer(StatusCode::MOVED_PERMANENTLY, MOVED);
    response.headers_mut().insert(
        http::header::LOCATION,
        "https://api.github.com/repositories/4242".parse().unwrap(),
    );
    response
}

fn missing() -> Response<Bytes> {
    answer(StatusCode::NOT_FOUND, MISSING)
}

/// The paths the connector asked for, in order.
fn asked(replay: &Replay) -> Vec<String> {
    replay
        .requests()
        .into_iter()
        .map(|(method, uri, bucket, _)| {
            assert_eq!((method.as_str(), bucket), ("GET", Some(REST)), "{uri}");
            uri
        })
        .collect()
}

async fn read_with(
    responses: impl IntoIterator<Item = Response<Bytes>>,
) -> (Result<Snapshot, Outcome>, Vec<String>) {
    let replay = Replay::new(responses);
    let read = connector(&replay, "https://github.com").read(read()).await;
    let read = read.map(|read| read.snapshot);
    (read, asked(&replay))
}

#[tokio::test]
async fn a_redirect_to_the_repositorys_id_in_another_namespace_is_a_transfer() {
    let (read, asked) = read_with([moved(), ok(ELSEWHERE)]).await;
    let Ok(Snapshot::Repository(repository)) = read else {
        panic!("{read:?}");
    };
    assert_eq!(repository.origin.key, "4242");
    assert_eq!(
        (repository.owner.as_str(), repository.name.as_str()),
        ("elsewhere", "widgets")
    );
    assert_eq!(repository.visibility, Visibility::Public);
    assert_eq!(repository.topics, ["rust", "sync"]);
    assert_eq!(repository.homepage, None, "an empty homepage is none");
    assert_eq!(
        asked,
        [
            "https://api.github.com/repos/acme/widgets",
            "https://api.github.com/repositories/4242",
        ]
    );
}

#[tokio::test]
async fn a_redirect_the_transport_followed_answers_the_repository_at_once() {
    let (read, asked) = read_with([ok(ELSEWHERE)]).await;
    let Ok(Snapshot::Repository(repository)) = read else {
        panic!("{read:?}");
    };
    assert_eq!(repository.owner, "elsewhere");
    assert_eq!(asked.len(), 1);
}

#[tokio::test]
async fn a_404_with_the_repository_readable_by_its_id_is_where_it_is_now() {
    let (read, asked) = read_with([missing(), ok(ELSEWHERE)]).await;
    assert!(matches!(read, Ok(Snapshot::Repository(_))), "{read:?}");
    assert_eq!(asked[1], "https://api.github.com/repositories/4242");
}

#[tokio::test]
async fn another_repository_at_the_old_path_is_looked_past_by_id() {
    let recreated = ELSEWHERE
        .replace("\"id\": 4242", "\"id\": 5353")
        .replace("elsewhere", "acme");
    let (read, asked) = read_with([ok(&recreated), missing(), ok(ACME)]).await;
    assert_eq!(
        read,
        Err(Outcome::NotFound),
        "4242 is gone, 5353 took its name"
    );
    assert_eq!(asked.len(), 3);
}

#[tokio::test]
async fn a_404_with_the_namespace_readable_is_a_deletion() {
    let (read, asked) = read_with([missing(), missing(), ok(ACME)]).await;
    assert_eq!(read, Err(Outcome::NotFound));
    assert_eq!(
        asked,
        [
            "https://api.github.com/repos/acme/widgets",
            "https://api.github.com/repositories/4242",
            "https://api.github.com/users/acme",
        ]
    );
}

#[tokio::test]
async fn a_404_with_the_namespace_unreadable_is_lost_access() {
    let (read, _) = read_with([missing(), missing(), missing()]).await;
    assert_eq!(read, Err(Outcome::NoAccess));
    let (read, _) = read_with([
        answer(StatusCode::FORBIDDEN, FORBIDDEN),
        missing(),
        answer(StatusCode::FORBIDDEN, FORBIDDEN),
    ])
    .await;
    assert_eq!(read, Err(Outcome::NoAccess));
}

#[tokio::test]
async fn a_403_by_id_is_lost_access_whatever_the_namespace_answers() {
    let (read, asked) = read_with([
        missing(),
        answer(StatusCode::FORBIDDEN, FORBIDDEN),
        ok(ACME),
    ])
    .await;
    assert_eq!(read, Err(Outcome::NoAccess), "never a deletion");
    assert_eq!(
        asked.len(),
        2,
        "no namespace check after an explicit refusal"
    );
}

#[tokio::test]
async fn a_redirect_whose_target_is_unreadable_is_a_deletion_or_lost_access() {
    let (read, _) = read_with([moved(), missing(), ok(ACME)]).await;
    assert_eq!(read, Err(Outcome::NotFound), "with no new location");
}

#[tokio::test]
async fn a_rate_limited_read_stays_rate_limited() {
    let mut limited = status(StatusCode::TOO_MANY_REQUESTS);
    limited
        .headers_mut()
        .insert(http::header::RETRY_AFTER, "60".parse().unwrap());
    let (read, asked) = read_with([limited]).await;
    assert_eq!(
        read,
        Err(Outcome::RateLimited {
            retry_after: Some(60)
        })
    );
    assert_eq!(asked.len(), 1, "nothing confirmed on a transient answer");
}
