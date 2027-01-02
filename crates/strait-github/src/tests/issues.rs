// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Issues: detection from the sweep (GH-13), delta reads (GH-18) and their snapshots
//! (GH-28 to GH-30, GH-36), against recorded responses.

use strait_sdk::model::{ObjectKind, Origin, Snapshot};
use strait_sdk::protocol::{Changed, CursorNow, KnownCount, List, Listed, ObjectPath, Read};

use super::relations::no_relations;
use super::*;

const ISSUES_1: &str = include_str!("../../tests/fixtures/issues-page-1.json");
const ISSUES_2: &str = include_str!("../../tests/fixtures/issues-page-2.json");
const ISSUE_6: &str = include_str!("../../tests/fixtures/issue-6.json");
const ISSUE_7: &str = include_str!("../../tests/fixtures/issue-7.json");
const ISSUE_8: &str = include_str!("../../tests/fixtures/issue-8.json");
const COMMENTS_3: &str = include_str!("../../tests/fixtures/issue-3-comments.json");
const COMMENTS_7: &str = include_str!("../../tests/fixtures/issue-7-comments.json");
const COMMENT_1300001: &str = include_str!("../../tests/fixtures/comment-1300001.json");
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
        collections_due: None,
        relations_due: None,
    }
}

/// The repositories whose issues a detection flagged; labels and milestones, which these
/// tests don't change, are flagged once, on the first sweep.
fn issues_changed(detection: &Detection) -> Vec<String> {
    detection
        .changed
        .iter()
        .filter(|Changed { kind, .. }| *kind == ObjectKind::Issue)
        .map(|Changed { repository, .. }| repository.clone())
        .collect()
}

/// widgets (4242) holds 3 issues, its newest updated at 09:00; gadgets (4243) none.
async fn detect(page_1: &str, cursor: Option<&Cursor>, known: &Known) -> Detection {
    let replay = Replay::new([ok(page_1), ok(PAGE_2), collections()]);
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

/// ADR 0008: what the engine finds a shortfall by, once it read what changed. gadgets has its
/// issues turned off: it counts none, though it still holds any it had.
#[tokio::test]
async fn a_sweep_reports_how_many_issues_each_repository_holds() {
    let detection = detect(PAGE_1, None, &known(&[])).await;
    let repositories = detection.repositories.into_iter();
    let counts: Vec<_> = repositories.map(|swept| swept.issue_count).collect();
    assert_eq!(counts, [Some(3), None]);
}

/// A release before deletions were confirmed kept the count that explained one: the issues it
/// left behind are found now.
#[tokio::test]
async fn a_count_an_earlier_release_explained_flags_its_repository_again() {
    let fewer = PAGE_1.replace("\"totalCount\": 3", "\"totalCount\": 2");
    let first = detect(&fewer, None, &known(&[])).await;
    let quiet = detect(&fewer, Some(&first.cursor), &known(&[("4242", 3)])).await;
    assert!(quiet.changed.is_empty(), "{:?}", quiet.changed);

    let mut before: serde_json::Value = serde_json::from_str(&first.cursor.0).unwrap();
    let marks = before["repositories"]["4242"].as_object_mut().unwrap();
    let count = marks.remove("issues_counted").unwrap();
    marks.insert("issue_count".into(), count);
    let before = Cursor(before.to_string());
    let flagged = detect(&fewer, Some(&before), &known(&[("4242", 3)])).await;
    assert_eq!(issues_changed(&flagged), ["4242"]);
    let whole = detect(&fewer, Some(&before), &known(&[("4242", 2)])).await;
    assert!(whole.changed.is_empty(), "{:?}", whole.changed);
}

/// GH-A10: an issue updated in the second a sweep started, after the sweep read it, is
/// flagged again by the next sweep, whose mark it doesn't pass.
#[tokio::test]
async fn an_issue_updated_in_the_second_a_sweep_started_is_flagged_again() {
    let at_nine = |date| {
        Replay::new([
            dated(PAGE_1, date),
            dated(PAGE_2, date),
            dated(
                &collections_of(&[(4242, &["2024-03-04T05:06:08Z"]), (4343, &[])]),
                date,
            ),
        ])
    };
    let sweep = |replay: Replay, cursor: Option<Cursor>| async move {
        connector(&replay, "https://github.com")
            .detect(&org("acme"), cursor.as_ref(), &known(&[("4242", 3)]))
            .await
            .unwrap()
    };
    // The sweep starts at 09:00:00 by the server's clock, and reads the newest issue at
    // 09:00:00: an edit later in that second keeps that stamp.
    let first = sweep(at_nine("Mon, 30 Nov 2026 09:00:00 GMT"), None).await;
    let next = sweep(at_nine("Mon, 30 Nov 2026 09:05:00 GMT"), Some(first.cursor)).await;
    assert_eq!(issues_changed(&next), ["4242"]);
    // The sweep after that started later than the stamp: nothing is flagged.
    let after = sweep(at_nine("Mon, 30 Nov 2026 09:10:00 GMT"), Some(next.cursor)).await;
    assert!(after.changed.is_empty(), "{:?}", after.changed);
}

#[tokio::test]
async fn a_sweep_answered_without_the_servers_time_is_unreadable() {
    let undated = |body: &str| Response::new(Bytes::from(body.to_string()));
    let replay = Replay::new([undated(PAGE_1), undated(PAGE_2)]);
    let outcome = connector(&replay, "https://github.com")
        .detect(&org("acme"), None, &known(&[]))
        .await
        .unwrap_err();
    assert_eq!(
        outcome,
        Outcome::from(Unreadable::MissingField {
            field: "Date".into()
        })
    );
}

#[tokio::test]
async fn a_new_pull_request_flags_nothing() {
    // GitHub's GraphQL `issues` connection excludes pull requests: a new one moves neither
    // the newest issue's stamp nor the count.
    let first = detect(PAGE_1, None, &known(&[])).await;
    let detection = detect(PAGE_1, Some(&first.cursor), &known(&[("4242", 3)])).await;
    assert!(detection.changed.is_empty(), "{:?}", detection.changed);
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
        issues: Vec::new(),
    }
}

fn with_link(body: &str, link: &str) -> Response<Bytes> {
    Response::builder()
        .header(http::header::DATE, DATE)
        .header("link", link)
        .body(Bytes::from(body.to_string()))
        .unwrap()
}

/// Two pages, the second through a relative `Link`, then, issue by issue, each closed
/// issue's own GET and the comments of each issue that has any.
fn recorded_listing() -> Replay {
    recorded_listing_of(ISSUES_1, ISSUES_2)
}

/// The recorded listing, its two pages answered with these bodies.
fn recorded_listing_of(page_1: &str, page_2: &str) -> Replay {
    Replay::new([
        with_link(
            page_1,
            r#"</repositories/4242/issues?state=all&page=2>; rel="next""#,
        ),
        ok(page_2),
        no_relations(&[900003, 900006, 900007, 900008]),
        ok(COMMENTS_3),
        ok(ISSUE_6),
        ok(ISSUE_7),
        ok(COMMENTS_7),
        ok(ISSUE_8),
    ])
}

fn issue_numbers(listed: &Listed) -> Vec<u64> {
    listed
        .snapshots
        .iter()
        .filter_map(|snapshot| match snapshot {
            Snapshot::Issue(issue) => Some(issue.number),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_full_read_drops_pull_requests_and_reads_who_closed_each_closed_issue() {
    let replay = recorded_listing();
    let github = connector(&replay, "https://github.com");
    let listed = github.list(list_arguments(None)).await.unwrap();

    assert_eq!(
        issue_numbers(&listed),
        [3, 6, 7, 8],
        "the pull request #5 is dropped"
    );
    assert!(listed.incomplete.is_empty());

    let uris: Vec<String> = replay
        .requests()
        .into_iter()
        .filter(|(_, _, bucket, _)| *bucket != Some(GRAPHQL))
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
            "https://api.github.com/repos/acme/widgets/issues/3/comments?per_page=100",
            "https://api.github.com/repos/acme/widgets/issues/6",
            "https://api.github.com/repos/acme/widgets/issues/7",
            "https://api.github.com/repos/acme/widgets/issues/7/comments?per_page=100",
            "https://api.github.com/repos/acme/widgets/issues/8",
        ]
    );
}

/// GH-A6: each changed issue's comments are read once, in one paginated call, and an issue
/// with none takes no call; each comment follows its issue's snapshot's read.
#[tokio::test]
async fn each_changed_issues_comments_are_read_once() {
    let replay = recorded_listing();
    let listed = connector(&replay, "https://github.com")
        .list(list_arguments(None))
        .await
        .unwrap();
    let comments: Vec<(String, String)> = listed
        .snapshots
        .iter()
        .filter_map(|snapshot| match snapshot {
            Snapshot::Comment(comment) => {
                Some((comment.issue.key.clone(), comment.origin.key.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        comments,
        [
            ("900003".to_string(), "1300001".to_string()),
            ("900003".to_string(), "1300002".to_string()),
            ("900007".to_string(), "1300003".to_string()),
            ("900007".to_string(), "1300004".to_string()),
        ]
    );
    let comment_reads = replay
        .requests()
        .iter()
        .filter(|(_, uri, _, _)| uri.contains("/comments"))
        .count();
    assert_eq!(comment_reads, 2);
}

/// An issue whose comments were cut off mid-pagination isn't propagated: it is incomplete,
/// naming its comments, and the issues around it are read (GH-36).
#[tokio::test]
async fn an_issue_whose_comments_were_cut_off_is_incomplete_and_names_them() {
    let replay = Replay::new([
        ok(ISSUES_1),
        no_relations(&[900003, 900006]),
        with_link(
            COMMENTS_3,
            r#"<https://api.github.com/repositories/4242/issues/3/comments?page=2>; rel="next""#,
        ),
        status(StatusCode::NOT_FOUND),
        ok(ISSUE_6),
    ]);
    let listed = connector(&replay, "https://github.com")
        .list(list_arguments(None))
        .await
        .unwrap();
    assert_eq!(issue_numbers(&listed), [6]);
    assert!(
        listed
            .snapshots
            .iter()
            .all(|snapshot| matches!(snapshot, Snapshot::Issue(_)))
    );
    assert_eq!(listed.incomplete.len(), 1);
    assert_eq!(listed.incomplete[0].origin.key, "900003");
    assert_eq!(listed.incomplete[0].fields, ["comments"]);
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

/// GH-A10: the next window starts at the server's time when the listing's first page was
/// answered, never the local clock nor the newest issue read, so an issue updated after its
/// page was served, even in that second, is read again.
#[tokio::test]
async fn the_next_delta_read_starts_when_the_server_answered_the_first_page() {
    let replay = Replay::new([
        Response::builder()
            .header(http::header::DATE, "Tue, 01 Dec 2026 07:59:58 GMT")
            .header(
                "link",
                r#"</repositories/4242/issues?state=all&page=2>; rel="next""#,
            )
            .body(Bytes::from(ISSUES_1))
            .unwrap(),
        ok(ISSUES_2),
        no_relations(&[900003, 900006, 900007, 900008]),
        ok(COMMENTS_3),
        ok(ISSUE_6),
        ok(ISSUE_7),
        ok(COMMENTS_7),
        ok(ISSUE_8),
    ]);
    let github = connector(&replay, "https://github.com");
    let first = github.list(list_arguments(None)).await.unwrap();

    let replay = Replay::new([dated("[]", "Tue, 01 Dec 2026 09:00:00 GMT")]);
    let github = connector(&replay, "https://github.com");
    let next = github
        .list(list_arguments(Some(first.cursor.clone())))
        .await
        .unwrap();
    assert!(next.snapshots.is_empty());
    let (_, uri, _, _) = replay.requests().remove(0);
    // Windows overlap with inclusive bounds: GitHub's `since` is `updated_at >=`.
    assert!(uri.ends_with("&since=2026-12-01T07%3A59%3A58Z"), "{uri}");
    // Even with nothing new, the window moves to when the server answered.
    let replay = Replay::new([ok("[]")]);
    connector(&replay, "https://github.com")
        .list(list_arguments(Some(next.cursor.clone())))
        .await
        .unwrap();
    let (_, uri, _, _) = replay.requests().remove(0);
    assert!(uri.ends_with("&since=2026-12-01T09%3A00%3A00Z"), "{uri}");
    // The cursor holds positions only.
    assert!(!first.cursor.0.contains("widgets") && !first.cursor.0.contains("octocat"));
}

#[tokio::test]
async fn a_listing_answered_without_the_servers_time_is_unreadable() {
    let replay = Replay::new([Response::new(Bytes::from("[]"))]);
    let outcome = connector(&replay, "https://github.com")
        .list(list_arguments(None))
        .await
        .unwrap_err();
    assert_eq!(
        outcome,
        Outcome::from(Unreadable::MissingField {
            field: "Date".into()
        })
    );
}

/// GH-27, GH-A10: `cursor_now` asks the server its time, in a call that spends nothing of
/// the rate limit, and the next delta read starts there.
#[tokio::test]
async fn cursor_now_is_a_window_starting_at_the_servers_time() {
    let replay = Replay::new([dated(
        r#"{"resources":{},"rate":{}}"#,
        "Tue, 01 Dec 2026 06:30:00 GMT",
    )]);
    let cursor = connector(&replay, "https://github.com")
        .cursor_now(CursorNow {
            kind: ObjectKind::Issue,
            repository: widgets(),
            path: list_arguments(None).path,
        })
        .await
        .unwrap();
    let (method, uri, bucket, _) = replay.requests().remove(0);
    assert_eq!(
        (method.as_str(), uri.as_str(), bucket),
        ("GET", "https://api.github.com/rate_limit", Some(REST))
    );
    assert!(!cursor.0.contains("widgets") && !cursor.0.contains("acme"));

    let replay = Replay::new([ok("[]")]);
    connector(&replay, "https://github.com")
        .list(list_arguments(Some(cursor)))
        .await
        .unwrap();
    let (_, uri, _, _) = replay.requests().remove(0);
    assert!(uri.ends_with("&since=2026-12-01T06%3A30%3A00Z"), "{uri}");

    // A kind it keeps no window for is refused.
    let replay = Replay::new([]);
    let outcome = connector(&replay, "https://github.com")
        .cursor_now(CursorNow {
            kind: ObjectKind::Milestone,
            repository: widgets(),
            path: list_arguments(None).path,
        })
        .await
        .unwrap_err();
    assert!(matches!(outcome, Outcome::Refused { .. }), "{outcome:?}");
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
    let replay = Replay::new([
        ok(ISSUES_1),
        no_relations(&[900003, 900006]),
        ok(COMMENTS_3),
        ok(&ISSUE_6.replace("900006", "123")),
    ]);
    let listed: Listed = connector(&replay, "https://github.com")
        .list(list_arguments(None))
        .await
        .unwrap();
    assert_eq!(issue_numbers(&listed), [3]);
    assert_eq!(listed.incomplete.len(), 1);
    assert_eq!(listed.incomplete[0].origin.key, "900006");
    assert_eq!(listed.incomplete[0].fields, ["closed_by"]);
}

/// A count or rollup an answer leaves out is never read as none: the issue is incomplete and
/// names it (GH-36).
#[tokio::test]
async fn an_issue_without_its_comment_count_or_reactions_is_incomplete_and_names_them() {
    let mut page: serde_json::Value = serde_json::from_str(ISSUES_1).unwrap();
    let issue = page.as_array_mut().unwrap().first_mut().unwrap();
    assert_eq!(issue["number"], 3);
    let issue = issue.as_object_mut().unwrap();
    issue.remove("comments");
    issue.remove("reactions");
    let replay = Replay::new([
        ok(&page.to_string()),
        no_relations(&[900003, 900006]),
        ok(ISSUE_6),
    ]);
    let listed: Listed = connector(&replay, "https://github.com")
        .list(list_arguments(None))
        .await
        .unwrap();
    assert_eq!(issue_numbers(&listed), [6]);
    assert_eq!(listed.incomplete.len(), 1);
    assert_eq!(listed.incomplete[0].origin.key, "900003");
    assert_eq!(listed.incomplete[0].fields, ["comments", "reactions"]);
}

fn read_arguments(key: &str, number: u64) -> Read {
    Read {
        comments: None,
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
        parent: None,
    }
}

#[tokio::test]
async fn a_read_gets_one_issue_by_its_recorded_number() {
    let replay = Replay::new([ok(ISSUE_8), no_relations(&[900008])]);
    let github = connector(&replay, "https://github.com");
    let read = github.read(read_arguments("900008", 8)).await.unwrap();
    // Its relations are read with it (GH-19).
    assert_eq!(read.relations.unwrap().issue.key, "900008");
    let Snapshot::Issue(issue) = read.snapshot else {
        panic!("an issue read answers an issue");
    };
    assert_eq!(
        issue.closed_by.unwrap().kind,
        strait_sdk::model::ActorKind::Ghost
    );
    let (_, uri, _, _) = replay.requests().remove(0);
    assert_eq!(uri, "https://api.github.com/repos/acme/widgets/issues/8");
}

/// Issue #3 as its own GET answers it, which a listing's item is enough of.
fn issue_3() -> String {
    let page: serde_json::Value = serde_json::from_str(ISSUES_1).unwrap();
    assert_eq!(page[0]["number"], 3);
    page[0].to_string()
}

fn with_comments(read: Read) -> Read {
    Read {
        comments: Some(true),
        ..read
    }
}

/// GH-18: what a listing reads of the issue, in the same calls.
#[tokio::test]
async fn a_read_gets_an_issue_with_its_comments_where_they_are_asked_for() {
    let replay = Replay::new([ok(&issue_3()), no_relations(&[900003]), ok(COMMENTS_3)]);
    let read = connector(&replay, "https://github.com")
        .read(with_comments(read_arguments("900003", 3)))
        .await
        .unwrap();
    let keys: Vec<_> = read.comments.iter().map(|read| &*read.origin.key).collect();
    assert_eq!(keys, ["1300001", "1300002"]);
    assert!(read.comments.iter().all(|read| read.issue.key == "900003"));
    assert_eq!(read.incomplete, []);
    let (_, uri, bucket, _) = replay.requests().remove(2);
    assert_eq!(
        (uri.as_str(), bucket),
        (
            "https://api.github.com/repos/acme/widgets/issues/3/comments?per_page=100",
            Some(REST)
        )
    );

    // One with none takes no call.
    let replay = Replay::new([ok(ISSUE_8), no_relations(&[900008])]);
    let read = connector(&replay, "https://github.com")
        .read(with_comments(read_arguments("900008", 8)))
        .await
        .unwrap();
    assert_eq!(read.comments, []);
}

/// GH-36: a comment read in part is named, and the issue is read all the same; an issue whose
/// comments weren't all listed isn't.
#[tokio::test]
async fn a_read_never_gets_fewer_comments_than_an_issue_has_without_saying_so() {
    let mut comments: serde_json::Value = serde_json::from_str(COMMENTS_3).unwrap();
    comments[1].as_object_mut().unwrap().remove("user");
    let read = async |last: Vec<Response<Bytes>>| {
        let first = [ok(&issue_3()), no_relations(&[900003])];
        let replay = Replay::new(first.into_iter().chain(last));
        let github = connector(&replay, "https://github.com");
        github
            .read(with_comments(read_arguments("900003", 3)))
            .await
    };
    let partly = read(vec![ok(&comments.to_string())]).await.unwrap();
    assert_eq!(partly.comments.len(), 1);
    assert_eq!(partly.incomplete.len(), 1);
    assert_eq!(partly.incomplete[0].origin.key, "1300002");
    assert_eq!(partly.incomplete[0].fields, ["author"]);

    let next = r#"<https://api.github.com/repositories/4242/issues/3/comments?page=2>; rel="next""#;
    let gone = || status(StatusCode::NOT_FOUND);
    for cut_off in [vec![with_link(COMMENTS_3, next), gone()], vec![gone()]] {
        let outcome = read(cut_off).await.unwrap_err();
        assert!(
            matches!(&outcome, Outcome::Incomplete { fields, .. } if *fields == ["comments"]),
            "{outcome:?}"
        );
    }
    // A transient answer stays transient, for the engine to back off.
    let outcome = read(vec![with_link(COMMENTS_3, next)]).await.unwrap_err();
    assert_eq!(outcome, Outcome::Unavailable);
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
        .await
        .unwrap();
    assert_eq!(url.as_str(), "https://github.com/acme/widgets/issues/12");
}

#[tokio::test]
async fn url_of_a_comment_is_its_anchor_on_its_issues_page() {
    let replay = Replay::new([]);
    let url = connector(&replay, "https://github.com")
        .url_of(&ObjectPath::Comment {
            repository: list_arguments(None).path,
            number: 3,
            key: "1300001".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        url.as_str(),
        "https://github.com/acme/widgets/issues/3#issuecomment-1300001"
    );
}

fn comment_read(key: &str, number: u64) -> Read {
    Read {
        origin: Origin {
            instance: "gh".into(),
            kind: ObjectKind::Comment,
            key: key.into(),
        },
        parent: Some(Origin {
            instance: "gh".into(),
            kind: ObjectKind::Issue,
            key: "900003".into(),
        }),
        ..read_arguments(key, number)
    }
}

#[tokio::test]
async fn a_read_gets_one_comment_on_its_recorded_issue() {
    let replay = Replay::new([ok(COMMENT_1300001)]);
    let Snapshot::Comment(comment) = connector(&replay, "https://github.com")
        .read(comment_read("1300001", 3))
        .await
        .unwrap()
        .snapshot
    else {
        panic!("a comment read answers a comment");
    };
    assert_eq!(comment.issue.key, "900003");
    assert_eq!(comment.repository, widgets());
    assert_eq!(comment.reactions.len(), 2);
    let (_, uri, _, _) = replay.requests().remove(0);
    assert_eq!(
        uri,
        "https://api.github.com/repos/acme/widgets/issues/comments/1300001"
    );

    // On another issue than the state records: not this one.
    let replay = Replay::new([ok(COMMENT_1300001)]);
    let outcome = connector(&replay, "https://github.com")
        .read(comment_read("1300001", 4))
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::NotFound);
}

/// GH-A6 (part), GH-20: the labels an issue read finds are reported in the same pass,
/// whole, each once however many issues carry it, after the issues; each issue carries its
/// labels by origin.
#[tokio::test]
async fn an_issue_read_reports_the_labels_it_carries() {
    let bug = r#"{ "id": 208045946, "node_id": "LA_1", "url": "https://api.github.com/repos/acme/widgets/labels/bug", "name": "bug", "color": "D73A4A", "default": true, "description": "Something isn't working" }"#;
    let ui = r#"{ "id": 208045947, "node_id": "LA_2", "url": "https://api.github.com/repos/acme/widgets/labels/area/ui", "name": "area/ui", "color": "c5def5", "default": false, "description": null }"#;
    let page_1 = ISSUES_1.replacen(r#""labels": [],"#, &format!(r#""labels": [{bug}],"#), 1);
    let page_2 = ISSUES_2.replacen(
        r#""labels": [],"#,
        &format!(r#""labels": [{ui}, {bug}],"#),
        1,
    );
    let replay = recorded_listing_of(&page_1, &page_2);
    let listed = connector(&replay, "https://github.com")
        .list(list_arguments(None))
        .await
        .unwrap();
    assert!(listed.incomplete.is_empty(), "{:?}", listed.incomplete);

    let carried: Vec<(u64, Vec<String>)> = listed
        .snapshots
        .iter()
        .filter_map(|snapshot| match snapshot {
            Snapshot::Issue(issue) => Some((
                issue.number,
                issue.labels.iter().map(|label| label.key.clone()).collect(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        carried,
        [
            (3, vec!["208045946".to_string()]),
            (6, vec![]),
            (7, vec!["208045947".to_string(), "208045946".to_string()]),
            (8, vec![]),
        ]
    );
    // Each label once, after every issue and comment, its colour normalised.
    let labels: Vec<_> = listed
        .snapshots
        .iter()
        .skip_while(|snapshot| !matches!(snapshot, Snapshot::Label(_)))
        .map(|snapshot| match snapshot {
            Snapshot::Label(label) => (
                label.origin.key.as_str(),
                label.name.as_str(),
                label.color.as_str(),
                label.description.as_deref(),
            ),
            other => panic!("a {other:?} after the labels"),
        })
        .collect();
    assert_eq!(
        labels,
        [
            (
                "208045946",
                "bug",
                "#d73a4a",
                Some("Something isn't working")
            ),
            ("208045947", "area/ui", "#c5def5", None),
        ]
    );
    // Nothing more was asked than the issues' own listing and their relations.
    assert_eq!(replay.requests().len(), 8);
}

/// GH-36: an issue answered without its labels is incomplete, never read as carrying none.
#[tokio::test]
async fn an_issue_without_its_labels_is_incomplete() {
    // Issue #8, the last one read, answered without its labels.
    let at = ISSUES_2.rfind("\"labels\": [],").unwrap();
    let page_2 = format!(
        "{}{}",
        &ISSUES_2[..at],
        &ISSUES_2[at + "\"labels\": [],".len()..]
    );
    let replay = recorded_listing_of(ISSUES_1, &page_2);
    let listed = connector(&replay, "https://github.com")
        .list(list_arguments(None))
        .await
        .unwrap();
    assert_eq!(issue_numbers(&listed), [3, 6, 7]);
    assert_eq!(listed.incomplete[0].fields, ["labels"]);
}

/// ENG-73: GitHub answers `404` for a deleted comment and for a repository the credential can't
/// read alike, and only the first is a deletion.
#[tokio::test]
async fn a_missing_comment_is_not_found_only_while_its_repository_reads() {
    let missing = || {
        let mut response = ok(include_str!("../../tests/fixtures/issue-not-found.json"));
        *response.status_mut() = StatusCode::NOT_FOUND;
        response
    };
    let widgets = || ok(include_str!("../../tests/fixtures/repository-widgets.json"));
    for (repository, expected) in [
        (widgets(), Outcome::NotFound),
        (missing(), Outcome::NoAccess),
    ] {
        let replay = Replay::new([missing(), repository]);
        let read = connector(&replay, "https://github.com")
            .read(comment_read("1300001", 3))
            .await;
        assert_eq!(read.unwrap_err(), expected);
        let (_, uri, _, _) = replay.requests().remove(1);
        assert_eq!(uri, "https://api.github.com/repos/acme/widgets");
    }
}
