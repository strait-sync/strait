// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! FJ-38, FJ-A9, FJ-A11 (part): what `find` lists for each filter, and what it returns of it:
//! candidates whose marker it checked exactly, and apart, the repositories nothing proves are
//! replicas.

use std::collections::BTreeMap;

use strait_sdk::marker;
use strait_sdk::model::{MilestoneState, ObjectKind, Origin};
use strait_sdk::protocol::{
    Candidate, CandidatesFound, CopyKey, Find, FindFilter, ReplicaLabel, ReplicaMilestone,
    ReportReason, ReportedReplica,
};

use super::*;

const SHA: &str = "a5c3785ed8d6a35868bc169f07e40e889087fd2e";
/// When everything found was asked for since.
const SINCE: &str = "2026-12-01T09:00:00.7Z";
/// The same second, in the offset the instance dates in.
const THEN: &str = "2026-12-01T10:00:00+01:00";
const BEFORE: &str = "2026-12-01T09:59:59+01:00";

fn since() -> FindFilter {
    FindFilter::CreatedBySelfSince {
        since: SINCE.parse().unwrap(),
    }
}

fn activity() -> FindFilter {
    FindFilter::ActivitySince {
        since: SINCE.parse().unwrap(),
    }
}

fn account(id: u64, login: &str) -> Account {
    Account {
        id,
        login: login.into(),
    }
}

/// A find in the organization `replicas`, by the account `strait-bot`, 3.
fn asking(kind: ObjectKind, filter: FindFilter) -> Find {
    Find {
        kind,
        namespace: Namespace {
            kind: NamespaceKind::Organization,
            login: "replicas".into(),
        },
        replica: None,
        accounts: vec![account(3, "strait-bot")],
        filter,
    }
}

fn replica(id: u64, name: &str) -> ReplicaKey {
    ReplicaKey {
        key: id.to_string(),
        path: RepositoryPath {
            owner: "replicas".into(),
            name: name.into(),
        },
    }
}

fn origin(kind: ObjectKind, key: &str) -> Origin {
    Origin {
        instance: "github".into(),
        kind,
        key: key.into(),
    }
}

/// A copy's body, its marker where the header block holds it.
fn marked(origin: &Origin) -> String {
    let marker = marker::comment(origin);
    format!(
        "{}\n{marker}\n> **ada** wrote\n\nHello",
        marker::HEADER_OPENING
    )
}

async fn find(replay: &Replay, arguments: Find) -> Result<CandidatesFound, Outcome> {
    forgejo(replay).find(arguments).await
}

fn ok(body: serde_json::Value) -> Response<Bytes> {
    respond(StatusCode::OK, body)
}

fn empty() -> Response<Bytes> {
    ok(serde_json::json!([]))
}

/// A page, then the one after the last.
fn listed(objects: &[serde_json::Value]) -> [Response<Bytes>; 2] {
    [ok(serde_json::Value::from(objects.to_vec())), empty()]
}

fn repository(id: i64, name: &str, created_at: &str) -> serde_json::Value {
    let mut repository = repository_json(id, "replicas", name);
    repository["created_at"] = created_at.into();
    repository
}

/// What `refs/strait/replica` answers: Forgejo lists every ref that starts so.
fn refs(names: &[&str]) -> Response<Bytes> {
    let refs = names.iter().map(|name| {
        serde_json::json!({
            "ref": name,
            "url": format!("https://forgejo.example/api/v1/repos/replicas/widgets/git/{name}"),
            "object": { "type": "commit", "sha": SHA, "url": "" },
        })
    });
    ok(refs.collect())
}

fn commit(message: &str) -> Response<Bytes> {
    ok(serde_json::json!({
        "sha": SHA,
        "url": "",
        "html_url": "",
        "created": THEN,
        "commit": { "message": message, "url": "" },
        "author": null,
        "parents": [],
        "files": null,
        "stats": null,
    }))
}

/// The commit that marks a repository, its message as `git commit` leaves it.
fn marking(origin: &Origin) -> [Response<Bytes>; 2] {
    let message = format!("{}\n", marker::encode(origin));
    [refs(&[marker::REPLICA_REF]), commit(&message)]
}

fn entry(id: i64, op_type: &str, account: i64) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "user_id": account,
        "op_type": op_type,
        "act_user_id": account,
        "act_user": user_json(account, "strait-bot"),
        "repo_id": 17,
        "repo": repository(17, "widgets", THEN),
        "comment_id": 0,
        "comment": null,
        "ref_name": "",
        "is_private": true,
        "content": "",
        "created": THEN,
    })
}

/// A comment as every listing answers one.
fn comment(id: i64, author: i64, body: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "user": user_json(author, "strait-bot"),
        "body": body,
        "issue_url": "https://forgejo.example/replicas/widgets/issues/4",
        "pull_request_url": "",
        "created_at": THEN,
        "updated_at": THEN,
        "assets": [],
    })
}

/// The feed's entry of a comment, whose own text is cut there and whole in the comment.
fn commented(id: i64, comment: serde_json::Value) -> serde_json::Value {
    let mut entry = entry(id, "comment_issue", 3);
    entry["content"] = "4|<!-- strait:attr…".into();
    entry["comment_id"] = comment["id"].clone();
    entry["comment"] = comment;
    entry
}

fn issue(id: i64, author: i64, body: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "number": id - 896,
        "title": "A bug",
        "body": body,
        "user": user_json(author, "strait-bot"),
        "state": "open",
        "is_locked": true,
        "labels": [],
        "milestone": null,
        "pull_request": null,
        "created_at": THEN,
        "updated_at": THEN,
        "repository": {
            "id": 17,
            "name": "widgets",
            "owner": "replicas",
            "full_name": "replicas/widgets",
        },
    })
}

fn copy(id: u64, number: Option<u64>) -> CopyKey {
    CopyKey {
        key: id.to_string(),
        number,
    }
}

fn candidate(copy: CopyKey, origin: Origin) -> Candidate {
    Candidate {
        replica: replica(17, "widgets"),
        copy: Some(copy),
        origin: Some(origin),
        object: None,
    }
}

/// Each request's path under the API's root.
fn paths(replay: &Replay) -> Vec<String> {
    let requests = replay.requests.lock().unwrap();
    let path = |request: &Request<Bytes>| {
        assert_eq!(request.method(), "GET");
        let path = request.uri().path().strip_prefix("/api/v1").unwrap();
        path.to_string()
    };
    requests.iter().map(path).collect()
}

fn query(replay: &Replay, index: usize) -> BTreeMap<String, String> {
    let url = Url::parse(&replay.request(index).uri().to_string()).unwrap();
    url.query_pairs().into_owned().collect()
}

fn script<const N: usize>(parts: [&[Response<Bytes>]; N]) -> Replay {
    Replay::new(parts.concat())
}

/// A repository created since holds a marker and was created by Strait's account: a candidate.
/// Its feed is asked for the day it was created on, as the instance counts days.
#[tokio::test]
async fn a_replica_is_a_marked_repository_that_strait_created() {
    let theirs = origin(ObjectKind::Repository, "4242");
    let replay = script([
        &listed(&[
            repository(16, "gadgets", BEFORE),
            repository(17, "widgets", "2026-12-02T00:30:00+01:00"),
        ]),
        &marking(&theirs),
        &[ok(serde_json::json!([
            entry(71, "commit_repo", 3),
            entry(70, "create_repo", 3)
        ]))],
    ]);
    let found = find(&replay, asking(ObjectKind::Repository, since())).await;
    let expected = Candidate {
        replica: replica(17, "widgets"),
        copy: None,
        origin: Some(theirs),
        object: None,
    };
    assert_eq!(
        found,
        Ok(CandidatesFound {
            candidates: vec![expected],
            reported: Vec::new(),
        })
    );
    assert_eq!(
        paths(&replay),
        [
            "/orgs/replicas/repos".to_string(),
            "/orgs/replicas/repos".into(),
            "/repos/replicas/widgets/git/refs/strait/replica".into(),
            format!("/repos/replicas/widgets/git/commits/{SHA}"),
            "/repos/replicas/widgets/activities/feeds".into(),
        ]
    );
    let commit = query(&replay, 3);
    for costly in ["stat", "files", "verification"] {
        assert_eq!(commit[costly], "false");
    }
    assert_eq!(query(&replay, 4)["date"], "2026-12-02");
}

/// FJ-A9, FJ-A11 (part): a marker alone, or a creation by Strait's account alone, is for a
/// person to confirm, in a personal namespace as in an organization; neither is nobody's.
#[tokio::test]
async fn half_a_proof_is_reported_and_none_is_left_out() {
    for (kind, listing) in [
        (NamespaceKind::Organization, "/orgs/replicas/repos"),
        (NamespaceKind::User, "/users/replicas/repos"),
    ] {
        let theirs = origin(ObjectKind::Repository, "4242");
        let created_by = |account| [ok(serde_json::json!([entry(70, "create_repo", account)]))];
        let replay = script([
            &listed(&[
                repository(17, "marked", THEN),
                repository(18, "created", THEN),
                repository(19, "neither", THEN),
            ]),
            &marking(&theirs),
            &created_by(9),
            &[not_found(), ok(repository(18, "created", THEN))],
            &created_by(3),
            &[not_found(), ok(repository(19, "neither", THEN))],
            &created_by(9),
        ]);
        let mut arguments = asking(ObjectKind::Repository, since());
        arguments.namespace.kind = kind;
        let found = find(&replay, arguments).await.unwrap();
        assert_eq!(found.candidates, []);
        assert_eq!(
            found.reported,
            [
                ReportedReplica {
                    replica: replica(17, "marked"),
                    reason: ReportReason::Unattributed,
                    origin: Some(theirs),
                },
                ReportedReplica {
                    replica: replica(18, "created"),
                    reason: ReportReason::Unmarked,
                    origin: None,
                },
            ]
        );
        assert_eq!(paths(&replay)[0], listing);
    }
}

/// Another ref that starts the same, one on no commit, and a message that is no repository's
/// marker mark nothing; a forge that fails says nothing at all.
#[tokio::test]
async fn only_a_repository_s_marker_on_its_own_ref_marks_one() {
    let created = || [ok(serde_json::json!([entry(70, "create_repo", 3)]))];
    let at = || ok(repository(17, "widgets", THEN));
    let path = || {
        let name = "widgets".to_string();
        asking(ObjectKind::Repository, FindFilter::Path { name })
    };
    let blob = ok(serde_json::json!([{
        "ref": marker::REPLICA_REF,
        "object": { "type": "blob", "sha": SHA },
    }]));
    let issue = format!("{}\n", marker::encode(&origin(ObjectKind::Issue, "1")));
    for marker in [
        vec![refs(&["refs/strait/replica-2"])],
        vec![blob],
        vec![refs(&[marker::REPLICA_REF]), commit("Initial commit\n")],
        vec![refs(&[marker::REPLICA_REF]), commit(&issue)],
        // No such ref, as in a repository created moments ago; no such commit any more.
        vec![not_found(), at()],
        vec![refs(&[marker::REPLICA_REF]), not_found(), at()],
    ] {
        let replay = script([&[at()], &marker, &created()]);
        let found = find(&replay, path()).await.unwrap();
        assert_eq!(found.candidates, []);
        assert_eq!(found.reported[0].reason, ReportReason::Unmarked);
    }

    // The one ref, answered as an object of its own.
    let alone = ok(serde_json::json!({
        "ref": marker::REPLICA_REF,
        "object": { "type": "commit", "sha": SHA },
    }));
    let theirs = marker::encode(&origin(ObjectKind::Repository, "4242"));
    let replay = script([&[at(), alone, commit(&theirs)], &created()]);
    assert_eq!(find(&replay, path()).await.unwrap().candidates.len(), 1);

    let failed = || respond(StatusCode::INTERNAL_SERVER_ERROR, serde_json::json!({}));
    let replay = script([&[at(), failed()], &created()]);
    assert!(find(&replay, path()).await.is_err());
    let replay = script([&[at(), refs(&[marker::REPLICA_REF]), failed()], &created()]);
    assert!(find(&replay, path()).await.is_err());
    // Out of the token's reach meanwhile.
    let replay = Replay::new([at(), not_found(), not_found()]);
    assert_eq!(find(&replay, path()).await, Err(Outcome::NoAccess));
}

/// Forgejo writes its feed from a queue, so an entry may be of the day after. Whoever created
/// the repository, one entry is enough.
#[tokio::test]
async fn an_entry_of_the_day_after_says_who_created_a_repository() {
    let found_with = async |feed: Vec<Response<Bytes>>, accounts: Vec<Account>| {
        let marking = marking(&origin(ObjectKind::Repository, "4242"));
        let at = ok(repository(17, "widgets", "2026-12-31T23:59:59+01:00"));
        let replay = script([&[at], &marking, &feed]);
        let name = "widgets".to_string();
        let mut arguments = asking(ObjectKind::Repository, FindFilter::Path { name });
        arguments.accounts = accounts;
        let found = find(&replay, arguments).await.unwrap();
        let days: Vec<_> = (3..3 + feed.len())
            .map(|index| query(&replay, index)["date"].clone())
            .collect();
        (found.candidates.len(), found.reported.len(), days)
    };
    let created = || ok(serde_json::json!([entry(70, "create_repo", 3)]));
    let bot = || account(3, "strait-bot");
    let days = ["2026-12-31".to_string(), "2027-01-01".into()];
    let found = found_with(vec![empty(), created()], vec![bot()]).await;
    assert_eq!(found, (1, 0, days.to_vec()));
    // An instance that cleans its feed up says nothing.
    let found = found_with(vec![empty(), empty()], vec![bot()]).await;
    assert_eq!(found, (0, 1, days.to_vec()));
    // Created by an account Strait no longer writes as.
    let found = found_with(vec![created()], vec![account(8, "strait"), bot()]).await;
    assert_eq!(found, (1, 0, days[..1].to_vec()));
    let found = found_with(vec![created()], vec![account(8, "strait")]).await;
    assert_eq!(found, (0, 1, days[..1].to_vec()));
}

/// A renamed repository's old path leads to it: nothing is at that path.
#[tokio::test]
async fn a_path_finds_the_repository_that_is_there() {
    let path = || {
        let name = "widgets".to_string();
        asking(ObjectKind::Repository, FindFilter::Path { name })
    };
    for answer in [not_found(), ok(repository(17, "gadgets", THEN))] {
        let replay = Replay::new([answer]);
        let found = find(&replay, path()).await;
        assert_eq!(found, Ok(CandidatesFound::default()));
        assert_eq!(paths(&replay), ["/repos/replicas/widgets"]);
    }
    // Another than the one asked about.
    let replay = Replay::new([ok(repository(17, "widgets", THEN))]);
    let mut arguments = path();
    arguments.replica = Some(replica(18, "widgets"));
    let found = find(&replay, arguments).await;
    assert_eq!(found, Ok(CandidatesFound::default()));
}

#[tokio::test]
async fn an_issue_created_since_is_strait_s_by_its_author_and_its_marker() {
    let ours = origin(ObjectKind::Issue, "9001");
    let mut earlier = issue(902, 3, &marked(&ours));
    earlier["created_at"] = BEFORE.into();
    let mut pull = issue(903, 3, &marked(&ours));
    pull["pull_request"] = serde_json::json!({ "merged": false, "draft": false });
    let quoted = format!("See:\n{}", marked(&ours));
    let answers = || {
        listed(&[
            issue(900, 3, &marked(&ours)),
            issue(901, 9, &marked(&ours)),
            earlier.clone(),
            pull.clone(),
            issue(904, 3, &quoted),
        ])
    };
    let replay = Replay::new(answers());
    let found = find(&replay, asking(ObjectKind::Issue, since())).await;
    let expected = candidate(copy(900, Some(4)), ours.clone());
    assert_eq!(found.unwrap().candidates, [expected]);
    assert_eq!(paths(&replay), ["/repos/issues/search"; 2]);
    let asked = query(&replay, 0);
    for (name, value) in [
        ("owner", "replicas"),
        ("type", "issues"),
        ("state", "all"),
        ("sort", "oldest"),
        // Forgejo dates to the second, cut down: an issue of that very second is asked for.
        ("since", "2026-12-01T09:00:00Z"),
        ("created", "true"),
    ] {
        assert_eq!(asked[name], value, "{name}");
    }

    // `created` is the token's own account's alone: with two, whose each is tells.
    let replay = Replay::new(answers());
    let mut arguments = asking(ObjectKind::Issue, since());
    arguments.accounts.push(account(9, "strait"));
    let found = find(&replay, arguments).await.unwrap();
    assert_eq!(found.candidates.len(), 2);
    assert!(!query(&replay, 0).contains_key("created"));

    // Within another replica than theirs.
    let replay = Replay::new(answers());
    let mut arguments = asking(ObjectKind::Issue, since());
    arguments.replica = Some(replica(18, "gadgets"));
    let found = find(&replay, arguments).await;
    assert_eq!(found, Ok(CandidatesFound::default()));
}

/// The index only narrows them down, and is behind: each candidate is read on its own.
#[tokio::test]
async fn an_issue_found_by_its_marker_is_read_and_checked_again() {
    let theirs = origin(ObjectKind::Issue, "9001");
    let other = origin(ObjectKind::Issue, "9002");
    let replay = script([
        &listed(&[
            issue(900, 3, &marked(&theirs)),
            // By another account than Strait's: the filter doesn't ask whose it is.
            issue(901, 9, &marked(&theirs)),
            issue(902, 3, &marked(&other)),
            issue(903, 3, &format!("Quoting {}", marker::comment(&theirs))),
            issue(904, 3, &marked(&theirs)),
        ]),
        &[
            ok(issue(900, 3, &marked(&theirs))),
            ok(issue(901, 9, "Edited since")),
            not_found(),
            located(),
        ],
    ]);
    let filter = FindFilter::OriginMarker {
        origin: theirs.clone(),
    };
    let found = find(&replay, asking(ObjectKind::Issue, filter)).await;
    let expected = candidate(copy(900, Some(4)), theirs.clone());
    assert_eq!(found.unwrap().candidates, [expected]);
    let asked = query(&replay, 0);
    // One phrase, and not five words any of which may match.
    assert_eq!(asked["q"], format!("\"{}\"", marker::encode(&theirs)));
    assert_eq!(asked["owner"], "replicas");
    assert_eq!(asked["state"], "all");
    assert!(!asked.contains_key("since") && !asked.contains_key("created"));
    assert_eq!(
        paths(&replay)[2..],
        [
            "/repos/replicas/widgets/issues/4",
            "/repos/replicas/widgets/issues/5",
            "/repos/replicas/widgets/issues/8",
            "/repos/replicas/widgets",
        ]
    );
}

#[tokio::test]
async fn what_changed_since_is_anyone_s_that_carries_a_marker() {
    let theirs = origin(ObjectKind::Issue, "9001");
    let mut earlier = issue(900, 9, &marked(&theirs));
    earlier["created_at"] = BEFORE.into();
    let replay = Replay::new(listed(&[earlier, issue(901, 3, "By hand")]));
    let found = find(&replay, asking(ObjectKind::Issue, activity())).await;
    let expected = candidate(copy(900, Some(4)), theirs);
    assert_eq!(found.unwrap().candidates, [expected]);
    let asked = query(&replay, 0);
    assert_eq!(asked["since"], "2026-12-01T09:00:00Z");
    assert!(!asked.contains_key("created"));
}

/// The account's feed, newest first, no further than what is older than asked for.
#[tokio::test]
async fn a_comment_created_since_comes_from_its_author_s_feed() {
    let ours = origin(ObjectKind::Comment, "7001");
    let mut elsewhere = commented(64, comment(1304, 3, &marked(&ours)));
    elsewhere["repo"]["owner"]["login"] = "ada".into();
    let mut on_pull = commented(63, comment(1303, 3, &marked(&ours)));
    on_pull["op_type"] = "comment_pull".into();
    // Of whoever holds the login now.
    let mut another = commented(62, comment(1302, 3, &marked(&ours)));
    another["act_user_id"] = 9.into();
    let mut deleted = commented(61, comment(1301, 3, ""));
    deleted["comment"] = serde_json::Value::Null;
    // Written before, its entry late.
    let mut queued = comment(1297, 3, &marked(&ours));
    queued["created_at"] = BEFORE.into();
    let mut older = commented(59, comment(1299, 3, &marked(&ours)));
    older["created"] = BEFORE.into();
    let replay = Replay::new([
        ok(serde_json::json!([
            // An operation a later Forgejo adds.
            entry(65, "SENTINEL_operation", 3),
            elsewhere,
            on_pull,
            another,
            deleted
        ])),
        ok(serde_json::json!([
            commented(60, comment(1300, 3, &marked(&ours))),
            commented(58, comment(1298, 3, "By hand")),
            commented(57, queued),
            older
        ])),
    ]);
    let found = find(&replay, asking(ObjectKind::Comment, since())).await;
    let expected = candidate(copy(1300, None), ours);
    assert_eq!(found.unwrap().candidates, [expected]);
    assert_eq!(paths(&replay), ["/users/strait-bot/activities/feeds"; 2]);
    let asked = query(&replay, 1);
    assert_eq!(asked["only-performed-by"], "true");
    assert_eq!(asked["page"], "2");
}

/// An account Strait no longer writes as may be deleted, its feed with it. The credential's own
/// always has one.
#[tokio::test]
async fn a_deleted_account_has_no_feed() {
    let ours = origin(ObjectKind::Comment, "7001");
    let mut arguments = asking(ObjectKind::Comment, since());
    arguments.accounts.push(account(2, "strait-old"));
    let feed = listed(&[commented(60, comment(1300, 3, &marked(&ours)))]);
    let replay = script([&feed, &[not_found()]]);
    let found = find(&replay, arguments.clone()).await.unwrap();
    assert_eq!(found.candidates.len(), 1);
    assert_eq!(paths(&replay)[2], "/users/strait-old/activities/feeds");

    let replay = Replay::new([not_found()]);
    assert_eq!(find(&replay, arguments).await, Err(Outcome::NoAccess));
}

/// A replica's own listing says at once what the feed says once its queue is through, and of
/// every account.
#[tokio::test]
async fn a_replica_s_comments_created_since_come_from_its_own_listing() {
    let ours = origin(ObjectKind::Comment, "7001");
    let mut earlier = comment(1299, 3, &marked(&ours));
    earlier["created_at"] = BEFORE.into();
    let mut on_pull = comment(1302, 3, &marked(&ours));
    on_pull["pull_request_url"] = "https://forgejo.example/replicas/widgets/pulls/5".into();
    let replay = Replay::new(listed(&[
        earlier,
        comment(1300, 3, &marked(&ours)),
        comment(1301, 9, &marked(&ours)),
        on_pull,
        comment(1303, 3, "By hand"),
    ]));
    let mut arguments = asking(ObjectKind::Comment, since());
    arguments.replica = Some(replica(17, "widgets"));
    let found = find(&replay, arguments).await;
    let expected = candidate(copy(1300, None), ours);
    assert_eq!(found.unwrap().candidates, [expected]);
    assert_eq!(
        paths(&replay),
        ["/repos/replicas/widgets/issues/comments"; 2]
    );
    assert_eq!(query(&replay, 0)["since"], "2026-12-01T09:00:00Z");
}

/// One listing per repository of the namespace, but for those that have none to show.
#[tokio::test]
async fn the_comments_changed_since_are_listed_in_every_repository() {
    let theirs = origin(ObjectKind::Comment, "7001");
    let replay = script([
        &listed(&[
            repository(17, "widgets", BEFORE),
            repository(18, "no-issues", BEFORE),
        ]),
        &listed(&[comment(1300, 9, &marked(&theirs))]),
        &[not_found(), ok(repository(18, "no-issues", BEFORE))],
    ]);
    let found = find(&replay, asking(ObjectKind::Comment, activity())).await;
    let expected = candidate(copy(1300, None), theirs);
    assert_eq!(found.unwrap().candidates, [expected]);
    assert_eq!(query(&replay, 2)["since"], "2026-12-01T09:00:00Z");
    assert_eq!(
        paths(&replay)[4],
        "/repos/replicas/no-issues/issues/comments"
    );
}

/// A release's date is its tag's, long past, so it leaves none out.
#[tokio::test]
async fn a_release_is_strait_s_whatever_its_date() {
    let ours = origin(ObjectKind::Release, "v1.0");
    let release = |id: i64, author: i64, body: &str| {
        serde_json::json!({
            "id": id,
            "tag_name": format!("v{id}"),
            "name": "Widgets",
            "body": body,
            "draft": false,
            "prerelease": false,
            "created_at": "2019-01-01T00:00:00Z",
            "published_at": "2019-01-01T00:00:00Z",
            "author": user_json(author, "strait-bot"),
            "assets": [],
        })
    };
    let releases = || {
        listed(&[
            release(51, 3, &marked(&ours)),
            release(52, 9, &marked(&ours)),
            release(53, 3, "By hand"),
        ])
    };
    let expected = [candidate(copy(51, None), ours.clone())];
    let replay = script([&listed(&[repository(17, "widgets", BEFORE)]), &releases()]);
    let found = find(&replay, asking(ObjectKind::Release, since())).await;
    assert_eq!(found.unwrap().candidates, expected);
    assert_eq!(paths(&replay)[2], "/repos/replicas/widgets/releases");

    // One replica costs its own listing alone.
    let replay = Replay::new(releases());
    let mut arguments = asking(ObjectKind::Release, since());
    arguments.replica = Some(replica(17, "widgets"));
    let found = find(&replay, arguments).await;
    assert_eq!(found.unwrap().candidates, expected);
    assert_eq!(paths(&replay).len(), 2);
}

/// Neither has an author or a marker: each comes with its fields as a read gives them.
#[tokio::test]
async fn labels_and_milestones_come_with_their_fields() {
    let within = |kind| {
        let mut arguments = asking(kind, since());
        arguments.replica = Some(replica(17, "widgets"));
        // Whose they are is nothing Forgejo says.
        arguments.accounts = Vec::new();
        arguments
    };
    let of = |id, object| Candidate {
        replica: replica(17, "widgets"),
        copy: Some(copy(id, None)),
        origin: None,
        object: Some(object),
    };
    let label = serde_json::json!({
        "id": 11, "name": "area/ui", "color": "C5DEF5", "description": "", "url": "",
    });
    let replay = Replay::new(listed(&[label]));
    let found = find(&replay, within(ObjectKind::Label)).await.unwrap();
    let fields = ReplicaLabel {
        name: "area/ui".into(),
        color: "#c5def5".into(),
        description: String::new(),
    };
    assert_eq!(found.candidates, [of(11, ReplicaObject::Label(fields))]);
    assert_eq!(paths(&replay)[0], "/repos/replicas/widgets/labels");

    let milestone = |id: i64, created_at: &str| {
        serde_json::json!({
            "id": id,
            "title": "1.0",
            "description": "",
            "state": "closed",
            "created_at": created_at,
            "due_on": "9999-12-31T00:00:00Z",
        })
    };
    let replay = Replay::new(listed(&[milestone(20, BEFORE), milestone(21, THEN)]));
    let found = find(&replay, within(ObjectKind::Milestone)).await.unwrap();
    let fields = ReplicaMilestone {
        title: "1.0".into(),
        description: String::new(),
        state: MilestoneState::Closed,
        due: None,
    };
    assert_eq!(found.candidates, [of(21, ReplicaObject::Milestone(fields))]);
    assert_eq!(paths(&replay)[0], "/repos/replicas/widgets/milestones");
    assert_eq!(query(&replay, 0)["state"], "all");
}

/// Forgejo cuts a page of repositories to those the account may see: one with none of them
/// isn't the last while it names another.
#[tokio::test]
async fn a_page_of_repositories_out_of_sight_is_not_the_last() {
    let mut hidden = empty();
    let next = r#"<https://forgejo.example/api/v1/orgs/replicas/repos?limit=50&page=2>; rel="next",<https://forgejo.example/api/v1/orgs/replicas/repos?limit=50&page=2>; rel="last""#;
    hidden.headers_mut().insert("link", next.parse().unwrap());
    let replay = script([
        &[hidden],
        &listed(&[repository(17, "widgets", THEN)]),
        &[not_found(), ok(repository(17, "widgets", THEN))],
        &[ok(serde_json::json!([entry(70, "create_repo", 3)]))],
    ]);
    let found = find(&replay, asking(ObjectKind::Repository, since())).await;
    assert_eq!(found.unwrap().reported.len(), 1);
}

/// A listing cut off is never a shorter one: Strait would write again what it missed.
#[tokio::test]
async fn a_find_that_reads_less_than_everything_fails() {
    let failed = || respond(StatusCode::SERVICE_UNAVAILABLE, serde_json::json!({}));
    let page = |object| ok(serde_json::json!([object]));
    let widgets = || page(repository(17, "widgets", THEN));
    let ours = marked(&origin(ObjectKind::Issue, "9001"));
    for (kind, answers) in [
        (ObjectKind::Repository, vec![widgets(), failed()]),
        (
            ObjectKind::Issue,
            vec![page(issue(900, 3, &ours)), failed()],
        ),
        (
            ObjectKind::Comment,
            vec![page(commented(60, comment(1300, 3, &ours))), failed()],
        ),
        (ObjectKind::Release, vec![widgets(), empty(), failed()]),
        (ObjectKind::Label, vec![widgets(), empty(), failed()]),
        // The namespace out of the token's reach, then a repository of it.
        (ObjectKind::Milestone, vec![not_found()]),
        (
            ObjectKind::Milestone,
            vec![widgets(), empty(), not_found(), not_found()],
        ),
        // Its issues turned off between two pages, which is no last one.
        (
            ObjectKind::Label,
            vec![
                widgets(),
                empty(),
                page(serde_json::json!({ "id": 11, "name": "bug", "color": "c5def5" })),
                not_found(),
                located(),
            ],
        ),
    ] {
        let found = find(&Replay::new(answers), asking(kind, since())).await;
        assert!(found.is_err(), "{kind}: {found:?}");
        assert_ne!(found, Err(Outcome::NotFound), "{kind}");
    }
    // What Strait's accounts created, and none is named: nothing to tell it by.
    let mut arguments = asking(ObjectKind::Issue, since());
    arguments.accounts.clear();
    let found = find(&Replay::default(), arguments).await;
    assert!(
        matches!(found, Err(Outcome::ProtocolError { .. })),
        "{found:?}"
    );
}

#[tokio::test]
async fn a_filter_forgejo_has_no_listing_for_is_refused() {
    let marker = |kind| FindFilter::OriginMarker {
        origin: origin(kind, "1"),
    };
    let path = || FindFilter::Path {
        name: "widgets".into(),
    };
    for (kind, filter) in [
        // Forgejo's index answers issues, not comments.
        (ObjectKind::Comment, marker(ObjectKind::Comment)),
        (ObjectKind::Release, marker(ObjectKind::Release)),
        (ObjectKind::Repository, marker(ObjectKind::Repository)),
        (ObjectKind::Repository, activity()),
        (ObjectKind::Release, activity()),
        (ObjectKind::Label, activity()),
        (ObjectKind::Issue, path()),
        (ObjectKind::Asset, since()),
        (ObjectKind::Attachment, since()),
    ] {
        let replay = Replay::default();
        let found = find(&replay, asking(kind, filter)).await;
        assert!(matches!(found, Err(Outcome::Refused { .. })), "{found:?}");
        assert!(paths(&replay).is_empty());
    }
}
