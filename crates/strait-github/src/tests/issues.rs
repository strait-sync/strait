// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Issues: detection from the sweep (GH-13), delta reads (GH-18) and their snapshots
//! (GH-28 to GH-30, GH-36), against recorded responses.

use strait_sdk::model::{ObjectKind, Origin, Snapshot};
use strait_sdk::protocol::{Changed, KnownCount, List, Listed, ObjectPath, Read};

use super::*;

const ISSUES_1: &str = include_str!("../../tests/fixtures/issues-page-1.json");
const ISSUES_2: &str = include_str!("../../tests/fixtures/issues-page-2.json");
const ISSUE_3: &str = include_str!("../../tests/fixtures/issue-3.json");
const ISSUE_6: &str = include_str!("../../tests/fixtures/issue-6.json");
const ISSUE_7: &str = include_str!("../../tests/fixtures/issue-7.json");
const ISSUE_8: &str = include_str!("../../tests/fixtures/issue-8.json");
const GOLDEN: &str = include_str!("../../tests/fixtures/issues-snapshots.golden.json");

fn known(counts: &[(&str, u64)]) -> Known {
    Known {
        counts: counts
            .iter()
            .map(|(repository, count)| KnownCount {
                repository: repository.to_string(),
                kind: ObjectKind::Issue,
                count: *count,
            })
            .collect(),
    }
}

fn issues_changed(detection: &Detection) -> Vec<String> {
    detection
        .changed
        .iter()
        .map(|Changed { repository, kind }| {
            assert_eq!(*kind, ObjectKind::Issue);
            repository.clone()
        })
        .collect()
}

/// widgets (4242) holds 3 issues, its newest updated at 09:00; gadgets (4243) none.
async fn detect(page_1: &str, cursor: Option<&Cursor>, known: &Known) -> Detection {
    let replay = Replay::new([ok(page_1), ok(PAGE_2)]);
    connector(&replay, "https://github.com")
        .detect(&org("acme"), cursor, known)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_repository_is_flagged_by_its_newest_issue_and_its_count() {
    // The first sweep: widgets has issues the cursor has no mark for.
    let first = detect(PAGE_1, None, &known(&[])).await;
    assert_eq!(issues_changed(&first), ["4242"]);

    // Once the engine recorded the three, nothing changed.
    let quiet = detect(PAGE_1, Some(&first.cursor), &known(&[("4242", 3)])).await;
    assert_eq!(issues_changed(&quiet), Vec::<String>::new());

    // An issue edit moves the newest issue's stamp.
    let edited = PAGE_1.replace("2026-11-30T09:00:00Z", "2026-11-30T09:05:00Z");
    let detection = detect(&edited, Some(&quiet.cursor), &known(&[("4242", 3)])).await;
    assert_eq!(issues_changed(&detection), ["4242"]);
}

#[tokio::test]
async fn an_issue_deleted_while_another_is_created_is_a_shortfall_of_one() {
    let first = detect(PAGE_1, None, &known(&[])).await;
    let quiet = detect(PAGE_1, Some(&first.cursor), &known(&[("4242", 3)])).await;
    assert!(quiet.changed.is_empty());
    // One issue created and another deleted in one window: GitHub still counts three, and
    // the new issue moved the newest stamp.
    let swapped = PAGE_1.replace("2026-11-30T09:00:00Z", "2026-11-30T09:30:00Z");
    let detection = detect(&swapped, Some(&quiet.cursor), &known(&[("4242", 3)])).await;
    assert_eq!(issues_changed(&detection), ["4242"]);
    // The read found the new one, so the engine knows four where GitHub counts three: a
    // shortfall of one, which that complete read explained.
    let after = detect(&swapped, Some(&detection.cursor), &known(&[("4242", 4)])).await;
    assert!(after.changed.is_empty(), "{:?}", after.changed);
    // Against a cursor the engine never recorded, the newer issue flags it again.
    let unexplained = detect(&swapped, Some(&first.cursor), &known(&[("4242", 4)])).await;
    assert_eq!(issues_changed(&unexplained), ["4242"]);

    // A deletion alone, with no newer issue: the count alone flags it.
    let fewer = PAGE_1.replace("\"totalCount\": 3", "\"totalCount\": 2");
    let detection = detect(&fewer, Some(&quiet.cursor), &known(&[("4242", 3)])).await;
    assert_eq!(issues_changed(&detection), ["4242"]);

    // Once a complete read explained it, the engine recorded that cursor: the state still
    // holds the deleted issue, and the repository isn't flagged again.
    let after = detect(&fewer, Some(&detection.cursor), &known(&[("4242", 3)])).await;
    assert!(after.changed.is_empty(), "{:?}", after.changed);
    // A cursor the engine didn't record leaves it flagged.
    let again = detect(&fewer, Some(&quiet.cursor), &known(&[("4242", 3)])).await;
    assert_eq!(issues_changed(&again), ["4242"]);
    // And another deletion flags it once more.
    let fewer_still = PAGE_1.replace("\"totalCount\": 3", "\"totalCount\": 1");
    let detection = detect(
        &fewer_still,
        Some(&detection.cursor),
        &known(&[("4242", 3)]),
    )
    .await;
    assert_eq!(issues_changed(&detection), ["4242"]);
}

#[tokio::test]
async fn a_new_pull_request_flags_nothing() {
    // GitHub's GraphQL `issues` connection excludes pull requests: a new one moves neither
    // the newest issue's stamp nor the count.
    let first = detect(PAGE_1, None, &known(&[])).await;
    let detection = detect(PAGE_1, Some(&first.cursor), &known(&[("4242", 3)])).await;
    assert!(detection.changed.is_empty());
}

fn widgets() -> Origin {
    Origin {
        instance: "gh".into(),
        kind: ObjectKind::Repository,
        key: "4242".into(),
    }
}

fn list_arguments(cursor: Option<Cursor>) -> List {
    List {
        kind: ObjectKind::Issue,
        repository: widgets(),
        path: RepositoryPath {
            owner: "acme".into(),
            name: "widgets".into(),
        },
        cursor,
    }
}

fn with_link(body: &str, link: &str) -> Response<Bytes> {
    Response::builder()
        .header("link", link)
        .body(Bytes::from(body.to_string()))
        .unwrap()
}

/// Two pages, the second through a relative `Link`, then each closed issue's own GET.
fn recorded_listing() -> Replay {
    Replay::new([
        with_link(
            ISSUES_1,
            r#"</repositories/4242/issues?state=all&page=2>; rel="next""#,
        ),
        ok(ISSUES_2),
        ok(ISSUE_6),
        ok(ISSUE_7),
        ok(ISSUE_8),
    ])
}

#[tokio::test]
async fn a_full_read_drops_pull_requests_and_reads_who_closed_each_closed_issue() {
    let replay = recorded_listing();
    let github = connector(&replay, "https://github.com");
    let listed = github.list(list_arguments(None)).await.unwrap();

    let numbers: Vec<u64> = listed
        .snapshots
        .iter()
        .map(|Snapshot::Issue(issue)| issue.number)
        .collect();
    assert_eq!(numbers, [3, 6, 7, 8], "the pull request #5 is dropped");
    assert!(listed.incomplete.is_empty());

    let uris: Vec<String> = replay
        .requests()
        .into_iter()
        .map(|(method, uri, bucket, _)| {
            assert_eq!((method.as_str(), bucket), ("GET", Some(REST)));
            uri
        })
        .collect();
    assert_eq!(
        uris,
        [
            "https://api.github.com/repos/acme/widgets/issues?state=all&sort=updated&direction=asc&per_page=100",
            "https://api.github.com/repositories/4242/issues?state=all&page=2",
            "https://api.github.com/repos/acme/widgets/issues/6",
            "https://api.github.com/repos/acme/widgets/issues/7",
            "https://api.github.com/repos/acme/widgets/issues/8",
        ]
    );
}

/// Golden snapshots (GH-A11): origins on ids, never numbers; `ghost` and bot Actors; each
/// `stateReason`; `gfm` bodies, an empty or `null` body read as none.
#[tokio::test]
async fn delta_reads_map_to_golden_snapshots() {
    let replay = recorded_listing();
    let listed = connector(&replay, "https://github.com")
        .list(list_arguments(None))
        .await
        .unwrap();
    let actual = serde_json::to_string_pretty(&listed.snapshots).unwrap() + "\n";
    if actual != GOLDEN {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/issues-snapshots.golden.json"
        );
        if std::env::var_os("STRAIT_BLESS").is_some() {
            std::fs::write(path, &actual).unwrap();
        }
        panic!("the snapshots differ from {path}; STRAIT_BLESS=1 rewrites it:\n{actual}");
    }
}

#[tokio::test]
async fn the_next_delta_read_starts_at_the_newest_issue_it_read() {
    let replay = recorded_listing();
    let github = connector(&replay, "https://github.com");
    let first = github.list(list_arguments(None)).await.unwrap();

    let replay = Replay::new([ok("[]")]);
    let github = connector(&replay, "https://github.com");
    let next = github
        .list(list_arguments(Some(first.cursor.clone())))
        .await
        .unwrap();
    assert!(next.snapshots.is_empty());
    let (_, uri, _, _) = replay.requests().remove(0);
    // The newest issue read, #8, starts the next window: windows overlap with inclusive
    // bounds, so an issue updated in that second is read again rather than missed.
    assert!(uri.ends_with("&since=2026-11-30T12%3A00%3A00Z"), "{uri}");
    // Nothing new keeps the window where it was.
    assert_eq!(next.cursor, first.cursor);
    // The cursor holds positions only.
    assert!(!first.cursor.0.contains("widgets") && !first.cursor.0.contains("octocat"));
}

#[tokio::test]
async fn a_listing_cut_off_mid_pagination_is_incomplete_never_shorter() {
    let replay = Replay::new([
        with_link(
            ISSUES_1,
            r#"<https://api.github.com/repositories/4242/issues?page=2>; rel="next""#,
        ),
        status(StatusCode::NOT_FOUND),
    ]);
    let outcome = connector(&replay, "https://github.com")
        .list(list_arguments(None))
        .await
        .unwrap_err();
    assert_eq!(
        outcome,
        Outcome::Incomplete {
            reason: "the listing was cut off mid-pagination".into(),
            fields: vec!["issues".into()],
        }
    );

    // A transient answer stays transient, for the engine to back off.
    let replay = Replay::new([with_link(
        ISSUES_1,
        r#"<https://api.github.com/repositories/4242/issues?page=2>; rel="next""#,
    )]);
    let outcome = connector(&replay, "https://github.com")
        .list(list_arguments(None))
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::Unavailable);
}

#[tokio::test]
async fn an_issue_whose_closer_cant_be_read_is_incomplete_and_names_the_field() {
    let replay = Replay::new([ok(ISSUES_1), ok(&ISSUE_6.replace("900006", "123"))]);
    let listed: Listed = connector(&replay, "https://github.com")
        .list(list_arguments(None))
        .await
        .unwrap();
    let numbers: Vec<u64> = listed
        .snapshots
        .iter()
        .map(|Snapshot::Issue(issue)| issue.number)
        .collect();
    assert_eq!(numbers, [3]);
    assert_eq!(listed.incomplete.len(), 1);
    assert_eq!(listed.incomplete[0].origin.key, "900006");
    assert_eq!(listed.incomplete[0].fields, ["closed_by"]);
}

fn read_arguments(key: &str, number: u64) -> Read {
    Read {
        origin: Origin {
            instance: "gh".into(),
            kind: ObjectKind::Issue,
            key: key.into(),
        },
        repository: Some(widgets()),
        path: RepositoryPath {
            owner: "acme".into(),
            name: "widgets".into(),
        },
        number: Some(number),
    }
}

#[tokio::test]
async fn a_read_gets_one_issue_by_its_recorded_number() {
    let replay = Replay::new([ok(ISSUE_8)]);
    let github = connector(&replay, "https://github.com");
    let Snapshot::Issue(issue) = github.read(read_arguments("900008", 8)).await.unwrap();
    assert_eq!(
        issue.closed_by.unwrap().kind,
        strait_sdk::model::ActorKind::Ghost
    );
    let (_, uri, _, _) = replay.requests().remove(0);
    assert_eq!(uri, "https://api.github.com/repos/acme/widgets/issues/8");

    // Another issue at that number is not this one.
    let replay = Replay::new([ok(ISSUE_3)]);
    let outcome = connector(&replay, "https://github.com")
        .read(read_arguments("900008", 3))
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::NotFound);
}

#[tokio::test]
async fn url_of_an_issue_is_its_github_com_page() {
    let replay = Replay::new([]);
    let github = connector(&replay, "https://github.com");
    let url = github
        .url_of(&ObjectPath::Issue {
            repository: RepositoryPath {
                owner: "acme".into(),
                name: "widgets".into(),
            },
            number: 12,
        })
        .unwrap();
    assert_eq!(url.as_str(), "https://github.com/acme/widgets/issues/12");
}
