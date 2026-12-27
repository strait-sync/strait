// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GL-A8 (part): each filter of `find` builds its listing, and what it answers had its marker
//! read in Strait's header, never where a search says it is; a listing that fails or that
//! can't be read whole is an outcome, never a shorter answer.

use jiff::Timestamp;
use strait_sdk::marker;
use strait_sdk::model::{MilestoneState, ObjectKind, Origin};
use strait_sdk::protocol::{
    Account, Candidate, CandidatesFound, CopyKey, Find, FindFilter, ReplicaLabel, ReplicaMilestone,
    ReportReason, ReportedReplica,
};

use super::*;

const GROUP: &str = "GET /groups/acme%2Freplicas";
const PROJECT: &str = "GET /projects/17";
const PROJECTS: &str = "GET /groups/9/projects?include_subgroups=false&with_shared=false\
    &order_by=created_at&sort=desc&page=1&per_page=100";
const SINCE: &str = "2026-03-01T03:00:00Z";
const BEFORE: &str = "2026-03-01T02:59:59.999Z";
const AFTER: &str = "2026-03-01T03:00:00.001Z";
/// A copy's date with Owner: its source's, long before it was made.
const SOURCES: &str = "2019-05-06T07:08:09.000Z";
/// `SINCE` in a query.
const SINCE_SENT: &str = "2026-03-01T03%3A00%3A00Z";

fn since() -> Timestamp {
    SINCE.parse().unwrap()
}

fn created_since() -> FindFilter {
    FindFilter::CreatedBySelfSince { since: since() }
}

fn origin(kind: ObjectKind, key: &str) -> Origin {
    Origin {
        instance: "github".into(),
        kind,
        key: key.into(),
    }
}

/// A body as Strait renders it: its header block, whose second line is the marker, then text.
fn body(kind: ObjectKind, key: &str) -> String {
    let marker = marker::comment(&origin(kind, key));
    format!(
        "{}\n{marker}\nocto wrote:\n\nIt breaks.",
        marker::HEADER_OPENING
    )
}

/// A body whose marker isn't in Strait's header: someone quoted one.
fn quoting(kind: ObjectKind, key: &str) -> String {
    format!("Look at this:\n{}", body(kind, key))
}

/// Strait's account now, and the one it was before.
pub(super) fn accounts() -> Vec<Account> {
    [(7, "strait"), (6, "strait-old")]
        .map(|(id, login)| Account {
            id,
            login: login.into(),
        })
        .to_vec()
}

fn arguments(kind: ObjectKind, filter: FindFilter, replica: Option<ReplicaKey>) -> Find {
    Find {
        accounts: accounts(),
        filter,
        kind,
        namespace: Namespace {
            kind: NamespaceKind::Organization,
            login: "acme/replicas".into(),
        },
        replica,
    }
}

async fn find(
    replay: &Replay,
    kind: ObjectKind,
    filter: FindFilter,
    replica: Option<ReplicaKey>,
) -> Result<CandidatesFound, Outcome> {
    let found = gitlab(replay).find(arguments(kind, filter, replica)).await;
    for request in replay.sent() {
        spec::check_sent(&request);
    }
    found
}

/// A page of a listing, and the number of the next as GitLab says it: empty on the last.
fn page(held: Value, next: &str) -> Response<Bytes> {
    let mut page = respond(200, held);
    page.headers_mut()
        .insert("x-next-page", next.parse().unwrap());
    page
}

fn last(held: Value) -> Response<Bytes> {
    page(held, "")
}

fn copy(key: &str, number: Option<u64>) -> Option<CopyKey> {
    Some(CopyKey {
        key: key.into(),
        number,
    })
}

fn candidate(copy: Option<CopyKey>, origin: Origin) -> Candidate {
    Candidate {
        copy,
        object: None,
        origin: Some(origin),
        replica: widgets(),
    }
}

fn found(candidates: Vec<Candidate>) -> Result<CandidatesFound, Outcome> {
    Ok(CandidatesFound {
        candidates,
        reported: Vec::new(),
    })
}

fn issue(id: u64, iid: u64, author: u64, description: &str) -> Value {
    json!({
        "id": id,
        "iid": iid,
        "project_id": 17,
        "title": "It breaks",
        "description": description,
        "state": "opened",
        "author": { "id": author, "username": "someone" },
        "created_at": SOURCES,
        "updated_at": AFTER,
    })
}

/// A note on the issue 5 of the replica.
fn note(id: u64, author: u64, body: &str) -> Value {
    json!({
        "id": id,
        "type": null,
        "body": body,
        "author": { "id": author, "username": "someone" },
        "created_at": SOURCES,
        "updated_at": AFTER,
        "system": false,
        "noteable_id": 311,
        "noteable_type": "Issue",
        "noteable_iid": 5,
        "project_id": 17,
    })
}

fn with(mut object: Value, changes: Value) -> Value {
    for (field, value) in changes.as_object().unwrap() {
        object[field] = value.clone();
    }
    object
}

fn commented(id: u64, created_at: &str, note: Value) -> Value {
    json!({
        "id": id,
        "project_id": 17,
        "action_name": "commented on",
        "target_type": "Note",
        "created_at": created_at,
        "note": note,
    })
}

fn issues_sent(under: &str, archived: &str, by: &str) -> String {
    format!(
        "GET /{under}/issues?scope=all&state=all&order_by=created_at&sort=asc{archived}&{by}\
         &page=1&per_page=100"
    )
}

/// GL-43: one listing of the group per account, by when an issue was updated: Strait gives a
/// copy its source's date, long before the pending row (GL-21), and its create would be done
/// again if GitLab were asked for those created since.
#[tokio::test]
async fn issues_created_since_are_found_whatever_date_they_were_given() {
    let ours = json!([
        issue(301, 5, 7, &body(ObjectKind::Issue, "41")),
        // Native, or its header was taken out.
        issue(302, 6, 7, "Written by hand"),
        issue(303, 7, 7, &quoting(ObjectKind::Issue, "42")),
        // What GitLab answers is checked, whatever was asked for.
        issue(304, 8, 8, &body(ObjectKind::Issue, "43")),
        with(issue(305, 9, 7, ""), json!({ "description": null })),
    ]);
    let old = json!([issue(290, 4, 6, &body(ObjectKind::Issue, "40"))]);
    let replay = Replay::new([group(), last(ours), last(old), project(json!({}))]);
    let result = find(&replay, ObjectKind::Issue, created_since(), None).await;

    let by = |author: u64| format!("author_id={author}&updated_after={SINCE_SENT}");
    let archived = "&non_archived=false";
    assert_eq!(
        replay.sent(),
        [
            GROUP,
            &issues_sent("groups/9", archived, &by(7)),
            &issues_sent("groups/9", archived, &by(6)),
            PROJECT,
        ]
    );
    let expected = vec![
        candidate(copy("301", Some(5)), origin(ObjectKind::Issue, "41")),
        candidate(copy("290", Some(4)), origin(ObjectKind::Issue, "40")),
    ];
    assert_eq!(result, found(expected));
}

/// The one replica asked for is listed alone, and isn't looked up.
#[tokio::test]
async fn a_replica_asked_for_is_listed_alone() {
    let held = json!([issue(301, 5, 7, &body(ObjectKind::Issue, "41"))]);
    let replay = Replay::new([last(held), last(json!([]))]);
    let result = find(&replay, ObjectKind::Issue, created_since(), Some(widgets())).await;
    let by = |author: u64| format!("author_id={author}&updated_after={SINCE_SENT}");
    assert_eq!(
        replay.sent(),
        [7, 6].map(|author| issues_sent("projects/17", "", &by(author)))
    );
    let expected = candidate(copy("301", Some(5)), origin(ObjectKind::Issue, "41"));
    assert_eq!(result, found(vec![expected]));
}

/// A group's listings hold its subgroups' objects, which are no replica's of this one, and
/// those of a project GitLab is about to delete.
#[tokio::test]
async fn what_is_in_no_replica_of_the_group_is_left_out() {
    let elsewhere = project_json(17, "acme/replicas/legacy", "widgets");
    let deleted = widgets_json(json!({ "marked_for_deletion_on": "2026-03-01" }));
    for place in [respond(200, elsewhere), respond(200, deleted), not_found()] {
        let held = json!([
            issue(301, 5, 7, &body(ObjectKind::Issue, "41")),
            issue(302, 6, 7, &body(ObjectKind::Issue, "42")),
        ]);
        let replay = Replay::new([group(), last(held), last(json!([])), place]);
        let result = find(&replay, ObjectKind::Issue, created_since(), None).await;
        assert_eq!(result, found(Vec::new()));
        assert_eq!(replay.sent().len(), 4, "one look for both");
    }
}

/// A listing is read to the page GitLab names no other after, or, where it says nothing, to one
/// that holds nothing new; one that fails on the way is no shorter listing.
#[tokio::test]
async fn a_listing_is_read_whole_or_not_at_all() {
    let one = |id: u64| json!([issue(id, id, 7, &body(ObjectKind::Issue, &id.to_string()))]);
    let keys = |result: Result<CandidatesFound, Outcome>| {
        let candidates = result.unwrap().candidates.into_iter();
        let keys = candidates.map(|one| one.copy.unwrap().key);
        keys.collect::<Vec<_>>()
    };
    let limited = || respond(429, json!({ "message": "Retry later" }));

    // The second page holds nothing the account sees, and the third does.
    let replay = Replay::new([
        page(one(1), "2"),
        page(json!([]), "3"),
        page(one(3), ""),
        last(json!([])),
    ]);
    let result = find(&replay, ObjectKind::Issue, created_since(), Some(widgets())).await;
    assert_eq!(keys(result), ["1", "3"]);

    let unsaid = |held: Value| respond(200, held);
    let replay = Replay::new([
        unsaid(one(1)),
        unsaid(one(2)),
        unsaid(one(2)),
        unsaid(json!([])),
    ]);
    let result = find(&replay, ObjectKind::Issue, created_since(), Some(widgets())).await;
    assert_eq!(keys(result), ["1", "2"]);
    assert_eq!(replay.sent().len(), 4);

    let replay = Replay::new([page(one(1), "2"), limited()]);
    let result = find(&replay, ObjectKind::Issue, created_since(), Some(widgets())).await;
    assert_eq!(result, Err(Outcome::RateLimited { retry_after: None }));
}

/// The listing of the replica's issues a note may have been made on since: GitLab updates one
/// for its notes once a minute at most.
fn commented_on_sent() -> String {
    issues_sent("projects/17", "", "updated_after=2026-03-01T02%3A58%3A00Z")
}

/// A page of every note of an issue.
fn notes_sent(issue: u64, page: u64) -> String {
    format!(
        "GET /projects/17/issues/{issue}/notes?activity_filter=only_comments\
         &order_by=created_at&sort=asc&page={page}&per_page=100"
    )
}

/// A note as Owner makes one: both its dates are its source's.
fn backdated(id: u64, author: u64, body: &str) -> Value {
    with(note(id, author, body), json!({ "updated_at": SOURCES }))
}

/// GL-43, ENG-A19: right after a crash, a comment may have landed whose event GitLab hasn't
/// written yet: in one replica, no event is asked for. Neither of the comment's dates says when
/// it was made (GL-26), so every note of an issue is read, and the author tells whose it is:
/// Strait's account now, or the one it was before.
#[tokio::test]
async fn a_comment_of_a_replica_is_found_with_no_event_of_it() {
    let text = |key: &str| body(ObjectKind::Comment, key);
    let held = json!([
        issue(301, 5, 7, &body(ObjectKind::Issue, "41")),
        issue(302, 6, 8, "Native"),
    ]);
    let first = page(
        json!([
            backdated(60, 8, "By hand"),
            backdated(71, 7, &text("801")),
            // Someone else's, with Strait's marker in it; one with no author left.
            backdated(72, 8, &text("802")),
            with(backdated(73, 7, &text("803")), json!({ "author": null })),
            with(backdated(74, 7, &text("804")), json!({ "system": true })),
            backdated(75, 7, &quoting(ObjectKind::Comment, "805")),
        ]),
        "2",
    );
    let second = last(json!([backdated(76, 6, &text("806"))]));
    let other = with(backdated(77, 7, &text("807")), json!({ "noteable_iid": 6 }));
    let replay = Replay::new([last(held), first, second, last(json!([other]))]);
    let result = find(
        &replay,
        ObjectKind::Comment,
        created_since(),
        Some(widgets()),
    )
    .await;
    let sent = [
        commented_on_sent(),
        notes_sent(5, 1),
        notes_sent(5, 2),
        notes_sent(6, 1),
    ];
    assert_eq!(replay.sent(), sent);
    let expected = vec![
        candidate(copy("71", Some(5)), origin(ObjectKind::Comment, "801")),
        candidate(copy("76", Some(5)), origin(ObjectKind::Comment, "806")),
        candidate(copy("77", Some(6)), origin(ObjectKind::Comment, "807")),
    ];
    assert_eq!(result, found(expected));
}

/// GL-43: a note made within a minute of its issue's last update leaves that date as it was,
/// before the pending row: the issue is looked through all the same.
#[tokio::test]
async fn an_issue_updated_just_before_its_comment_is_looked_through() {
    let native = issue(301, 5, 8, "Native");
    let held = with(native, json!({ "updated_at": "2026-03-01T02:59:00.500Z" }));
    let made = backdated(71, 7, &body(ObjectKind::Comment, "801"));
    let replay = Replay::new([last(json!([held])), last(json!([made]))]);
    let result = find(
        &replay,
        ObjectKind::Comment,
        created_since(),
        Some(widgets()),
    )
    .await;
    assert_eq!(replay.sent(), [commented_on_sent(), notes_sent(5, 1)]);
    let expected = candidate(copy("71", Some(5)), origin(ObjectKind::Comment, "801"));
    assert_eq!(result, found(vec![expected]));
}

/// An issue deleted since took its comments with it, while a replica out of sight, or a listing
/// that fails, says nothing of what landed (GL-41).
#[tokio::test]
async fn the_notes_of_an_issue_are_read_or_known_to_be_gone() {
    let held = || {
        last(json!([
            issue(301, 5, 7, "Native"),
            issue(302, 6, 7, "Native")
        ]))
    };
    let made = with(
        backdated(71, 7, &body(ObjectKind::Comment, "801")),
        json!({ "noteable_iid": 6 }),
    );
    let expected = candidate(copy("71", Some(6)), origin(ObjectKind::Comment, "801"));
    let limited = || respond(429, json!({ "message": "Retry later" }));
    for (answers, expected) in [
        (
            vec![not_found(), project(json!({})), last(json!([made]))],
            found(vec![expected]),
        ),
        (vec![not_found(), not_found()], Err(Outcome::NoAccess)),
        (
            vec![not_found(), limited()],
            Err(Outcome::RateLimited { retry_after: None }),
        ),
        (
            vec![limited()],
            Err(Outcome::RateLimited { retry_after: None }),
        ),
    ] {
        let replay = Replay::new([vec![held()], answers].concat());
        let result = find(
            &replay,
            ObjectKind::Comment,
            created_since(),
            Some(widgets()),
        )
        .await;
        assert_eq!(result, expected);
    }
}

/// GL-43, GL-26: in the whole group, a comment by the event of it, whose date is its own: the
/// note's may be its source's. GitLab cuts the days of `after` in its own time zone, hence two of them. A page of
/// events may be short, or empty, with others after it: GitLab takes those the account can't see
/// out of it.
#[tokio::test]
async fn comments_created_since_are_found_by_their_events() {
    let text = |key: &str| body(ObjectKind::Comment, key);
    let ours = page(
        json!([
            commented(905, AFTER, note(71, 7, &text("801"))),
            // Not on an issue; of GitLab's own; deleted since.
            commented(
                904,
                AFTER,
                with(
                    note(70, 7, &text("802")),
                    json!({ "noteable_type": "MergeRequest" })
                ),
            ),
            commented(
                903,
                AFTER,
                with(note(69, 7, &text("803")), json!({ "system": true }))
            ),
            commented(902, AFTER, Value::Null),
            // On an epic or a personal snippet, which no project holds.
            commented(
                906,
                AFTER,
                with(
                    note(65, 7, &text("806")),
                    json!({ "noteable_type": "Epic", "project_id": null })
                ),
            ),
            commented(901, AFTER, note(68, 7, "By hand")),
        ]),
        "2",
    );
    let hidden = page(json!([]), "3");
    // The day before the row's holds older ones, where the listing ends.
    let older = page(
        json!([
            commented(900, AFTER, note(67, 7, &text("804"))),
            commented(899, BEFORE, note(66, 7, &text("805"))),
        ]),
        "4",
    );
    // An account that is gone has no events.
    let replay = Replay::new([ours, hidden, older, not_found(), project(json!({}))]);
    let result = find(&replay, ObjectKind::Comment, created_since(), None).await;

    let events = |account: u64, page: u64| {
        format!(
            "GET /users/{account}/events?action=commented&after=2026-02-27&sort=desc\
             &page={page}&per_page=100"
        )
    };
    let sent = [
        events(7, 1),
        events(7, 2),
        events(7, 3),
        events(6, 1),
        PROJECT.into(),
    ];
    assert_eq!(replay.sent(), sent);
    let expected = vec![
        candidate(copy("71", Some(5)), origin(ObjectKind::Comment, "801")),
        candidate(copy("67", Some(5)), origin(ObjectKind::Comment, "804")),
    ];
    assert_eq!(result, found(expected));
}

/// GitLab's count of a listing of events stops at 10,000, and so does what it says of the next
/// page: the listing goes on to an empty one.
#[tokio::test]
async fn events_past_gitlabs_count_are_read_too() {
    let text = |id: u64| body(ObjectKind::Comment, &id.to_string());
    let one = |id: u64| json!([commented(id, AFTER, note(id, 7, &text(id)))]);
    let mut pages: Vec<_> = (1..=100).map(|id| page(one(id), "2")).collect();
    pages.push(last(one(101)));
    pages.push(last(one(102)));
    pages.push(last(json!([])));
    pages.push(last(json!([])));
    pages.push(project(json!({})));
    let replay = Replay::new(pages);
    let result = find(&replay, ObjectKind::Comment, created_since(), None).await;
    assert_eq!(result.unwrap().candidates.len(), 102);
}

/// GL-43: the search only narrows, and each candidate is fetched (ADR 0006): one that quotes
/// the marker, or that no longer holds it, isn't answered. Anyone may have written it.
#[tokio::test]
async fn an_issue_is_found_by_its_marker() {
    let sought = origin(ObjectKind::Issue, "41");
    let filter = || FindFilter::OriginMarker {
        origin: sought.clone(),
    };
    let held = json!([
        issue(301, 5, 7, &body(ObjectKind::Issue, "41")),
        issue(302, 6, 8, &quoting(ObjectKind::Issue, "41")),
        // Another key, which the search takes for the same.
        issue(303, 7, 7, &body(ObjectKind::Issue, "410")),
    ]);
    let fetched = |description: String| {
        let issue = issue(301, 5, 7, &description);
        let labels = json!({ "labels": [], "milestone": null, "discussion_locked": null });
        respond(200, json!([with(issue, labels)]))
    };
    let fetch = "GET /projects/17/issues?iids%5B%5D=5&with_labels_details=true";
    let text = "%22strait+origin+m5uxi2dvmi+issue+gqyq%22";
    let searched = format!("search={text}&in=description");

    let replay = Replay::new([
        group(),
        last(held.clone()),
        project(json!({})),
        fetched(body(ObjectKind::Issue, "41")),
    ]);
    let result = find(&replay, ObjectKind::Issue, filter(), None).await;
    let search = issues_sent("groups/9", "&non_archived=false", &searched);
    assert_eq!(replay.sent(), [GROUP, &search, PROJECT, fetch]);
    let expected = candidate(copy("301", Some(5)), sought.clone());
    assert_eq!(result, found(vec![expected]));

    let edited = fetched("Edited since".into());
    let deleted = respond(200, json!([]));
    for fetched in [edited, deleted] {
        let replay = Replay::new([last(held.clone()), fetched]);
        let result = find(&replay, ObjectKind::Issue, filter(), Some(widgets())).await;
        let search = issues_sent("projects/17", "", &searched);
        assert_eq!(replay.sent(), [search.as_str(), fetch]);
        assert_eq!(result, found(Vec::new()));
    }
}

/// GL-43: a group's own search of comments takes Premium: each project of it is searched.
#[tokio::test]
async fn a_comment_is_found_by_its_marker_in_each_project() {
    let sought = origin(ObjectKind::Comment, "801");
    let filter = FindFilter::OriginMarker {
        origin: sought.clone(),
    };
    let text = body(ObjectKind::Comment, "801");
    let projects = json!([
        with(
            project_json(18, "acme/replicas", "gadgets"),
            json!({ "created_at": AFTER })
        ),
        with(widgets_json(json!({})), json!({ "created_at": BEFORE })),
    ]);
    let on_a_merge_request = with(
        note(72, 7, &text),
        json!({ "noteable_type": "MergeRequest" }),
    );
    let held = json!([
        note(71, 7, &text),
        note(73, 8, &quoting(ObjectKind::Comment, "801")),
        on_a_merge_request,
    ]);
    let replay = Replay::new([
        group(),
        last(projects),
        last(json!([])),
        last(held),
        project(json!({})),
        respond(200, note(71, 7, &text)),
    ]);
    let result = find(&replay, ObjectKind::Comment, filter, None).await;
    let search = |project: u64| {
        format!(
            "GET /projects/{project}/search?scope=notes\
             &search=%22strait+origin+m5uxi2dvmi+comment+haydc%22&page=1&per_page=100"
        )
    };
    let sent = [
        GROUP.into(),
        PROJECTS.into(),
        search(18),
        search(17),
        PROJECT.into(),
        "GET /projects/17/issues/5/notes/71".into(),
    ];
    assert_eq!(replay.sent(), sent);
    let expected = candidate(copy("71", Some(5)), sought);
    assert_eq!(result, found(vec![expected]));
}

/// GL-43: what changed since, whoever changed it: a copy is refreshed whether Strait or a
/// person wrote it last.
#[tokio::test]
async fn issues_with_activity_since_are_every_authors() {
    let held = json!([
        issue(301, 5, 7, &body(ObjectKind::Issue, "41")),
        issue(302, 6, 8, &body(ObjectKind::Issue, "42")),
        issue(303, 7, 8, "Native"),
    ]);
    let replay = Replay::new([last(held)]);
    let filter = FindFilter::ActivitySince { since: since() };
    let result = find(&replay, ObjectKind::Issue, filter, Some(widgets())).await;
    let by = format!("updated_after={SINCE_SENT}");
    assert_eq!(replay.sent(), [issues_sent("projects/17", "", &by)]);
    let expected = vec![
        candidate(copy("301", Some(5)), origin(ObjectKind::Issue, "41")),
        candidate(copy("302", Some(6)), origin(ObjectKind::Issue, "42")),
    ];
    assert_eq!(result, found(expected));
}

/// GL-43: the notes of each issue updated since. GitLab updates an issue for its notes once a
/// minute at most, so the issues are those of a little before.
#[tokio::test]
async fn comments_with_activity_since_are_read_under_their_issues() {
    let held = json!([
        issue(301, 5, 7, &body(ObjectKind::Issue, "41")),
        issue(302, 6, 8, "Native"),
        with(issue(303, 1, 8, "Native"), json!({ "project_id": 18 })),
    ]);
    let notes = page(
        json!([
            note(71, 7, &body(ObjectKind::Comment, "801")),
            with(
                note(72, 7, &body(ObjectKind::Comment, "802")),
                json!({ "system": true })
            ),
            with(
                note(70, 7, &body(ObjectKind::Comment, "803")),
                json!({ "updated_at": BEFORE }),
            ),
        ]),
        "2",
    );
    // The second issue was deleted meanwhile, and the third is a subgroup's.
    let elsewhere = project_json(18, "acme/replicas/legacy", "widgets");
    let replay = Replay::new([
        group(),
        last(held),
        project(json!({})),
        notes,
        not_found(),
        respond(200, elsewhere),
    ]);
    let filter = FindFilter::ActivitySince { since: since() };
    let result = find(&replay, ObjectKind::Comment, filter, None).await;
    let by = "updated_after=2026-03-01T02%3A58%3A00Z";
    let notes = |issue: u64| {
        format!(
            "GET /projects/17/issues/{issue}/notes?activity_filter=only_comments\
             &order_by=updated_at&sort=desc&page=1&per_page=100"
        )
    };
    let sent = [
        GROUP.into(),
        issues_sent("groups/9", "&non_archived=false", by),
        PROJECT.into(),
        notes(5),
        notes(6),
        "GET /projects/18".into(),
    ];
    assert_eq!(replay.sent(), sent);
    let expected = candidate(copy("71", Some(5)), origin(ObjectKind::Comment, "801"));
    assert_eq!(result, found(vec![expected]));
}

fn release(tag: &str, author: u64, created_at: &str, key: &str) -> Value {
    json!({
        "name": tag,
        "tag_name": tag,
        "description": body(ObjectKind::Release, key),
        "created_at": created_at,
        "released_at": SOURCES,
        "author": { "id": author, "username": "someone" },
        "tag_path": format!("/acme/replicas/widgets/-/tags/{}", tag.replace('/', "%2F")),
    })
}

/// GL-43: a group's releases, by their record's date: `released_at` is the source's. GitLab
/// orders them by that one, so the listing is read whole; each names its project by its path.
#[tokio::test]
async fn releases_created_since_are_found_by_author_and_marker() {
    let elsewhere = json!({ "tag_path": "/acme/replicas/legacy/widgets/-/tags/v7" });
    let held = page(
        json!([
            release("v1.0", 7, AFTER, "91"),
            release("v0.9", 7, BEFORE, "90"),
            release("nightly/2", 6, AFTER, "92"),
            // Someone else's, with a marker of Strait's in it; one with no author left.
            release("v2.0", 8, AFTER, "93"),
            with(release("v3.0", 7, AFTER, "94"), json!({ "author": null })),
            with(
                release("v4.0", 7, AFTER, "95"),
                json!({ "description": "By hand" })
            ),
            with(release("v7", 7, AFTER, "96"), elsewhere),
        ]),
        "",
    );
    let replay = Replay::new([group(), held, project(json!({}))]);
    let result = find(&replay, ObjectKind::Release, created_since(), None).await;
    let listing = "GET /groups/9/releases?page=1&per_page=100";
    let project = "GET /projects/acme%2Freplicas%2Fwidgets";
    assert_eq!(replay.sent(), [GROUP, listing, project]);
    let expected = vec![
        candidate(copy("17/v1.0", None), origin(ObjectKind::Release, "91")),
        candidate(
            copy("17/nightly/2", None),
            origin(ObjectKind::Release, "92"),
        ),
    ];
    assert_eq!(result, found(expected));

    // One replica's come by that date, the newest first, down to the older ones.
    let held = page(
        json!([
            release("v1.0", 7, AFTER, "91"),
            release("v0.9", 7, BEFORE, "90"),
        ]),
        "2",
    );
    let replay = Replay::new([held]);
    let result = find(
        &replay,
        ObjectKind::Release,
        created_since(),
        Some(widgets()),
    )
    .await;
    let listing = "GET /projects/17/releases?order_by=created_at&sort=desc&page=1&per_page=100";
    assert_eq!(replay.sent(), [listing]);
    let expected = candidate(copy("17/v1.0", None), origin(ObjectKind::Release, "91"));
    assert_eq!(result, found(vec![expected]));
}

/// A release of Strait's whose project GitLab doesn't name can't be answered, nor left out
/// without a word: the release would be created again.
#[tokio::test]
async fn a_release_of_no_known_project_leaves_the_listing_incomplete() {
    let nameless = |author, at| {
        let release = release("v1.0", author, at, "91");
        with(release, json!({ "tag_path": null }))
    };
    // Another project's of the same tag, which someone else made, isn't taken for it.
    let held = json!([nameless(8, BEFORE), nameless(7, AFTER)]);
    let replay = Replay::new([group(), last(held)]);
    let result = find(&replay, ObjectKind::Release, created_since(), None).await;
    assert!(
        matches!(result, Err(Outcome::Incomplete { .. })),
        "{result:?}"
    );
}

/// Under a relative root, which GitLab's paths hold.
#[tokio::test]
async fn a_release_is_placed_under_an_instance_s_own_path() {
    let tag_path = json!({ "tag_path": "/gitlab/acme/replicas/widgets/-/tags/v1.0" });
    let held = json!([with(release("v1.0", 7, AFTER, "91"), tag_path)]);
    let replay = Replay::new([group(), last(held), project(json!({}))]);
    let gitlab = gitlab_at("https://forge.example/gitlab/", &replay);
    let find = gitlab.find(arguments(ObjectKind::Release, created_since(), None));
    assert_eq!(find.await.unwrap().candidates.len(), 1);
    let asked = "GET /gitlab/api/v4/projects/acme%2Freplicas%2Fwidgets";
    assert_eq!(replay.sent()[2], asked);
}

fn label(id: u64, name: &str, own: bool) -> Value {
    json!({
        "id": id,
        "name": name,
        "color": "#C5DEF5",
        "description": null,
        "is_project_label": own,
    })
}

fn milestone(id: u64, created_at: &str) -> Value {
    json!({
        "id": id,
        "iid": 3,
        "project_id": 17,
        "title": "v1.0",
        "description": null,
        "state": "closed",
        "due_date": null,
        "created_at": created_at,
    })
}

fn labels_sent(project: u64) -> String {
    format!("GET /projects/{project}/labels?include_ancestor_groups=false&page=1&per_page=100")
}

fn milestones_sent(project: u64) -> String {
    format!("GET /projects/{project}/milestones?page=1&per_page=100")
}

/// GL-43: a label has no author, no marker and no date: every one of the project's own is
/// answered with its fields as a read answers them (GL-36), and none of its groups'.
#[tokio::test]
async fn labels_are_answered_with_their_fields() {
    let held = json!([
        label(12, "priority:\u{200B}:high", true),
        label(13, "bug", false),
    ]);
    let expected = Candidate {
        copy: copy("12", None),
        object: Some(ReplicaObject::Label(ReplicaLabel {
            name: "priority::high".into(),
            color: "#c5def5".into(),
            description: String::new(),
        })),
        origin: None,
        replica: widgets(),
    };
    let replay = Replay::new([last(held.clone())]);
    let result = find(&replay, ObjectKind::Label, created_since(), Some(widgets())).await;
    assert_eq!(replay.sent(), [labels_sent(17)]);
    assert_eq!(result, found(vec![expected.clone()]));

    // One listing per project of the group, one gone meanwhile and one being deleted aside.
    let at = json!({ "created_at": BEFORE });
    let deleted = json!({ "created_at": BEFORE, "marked_for_deletion_on": "2026-03-01" });
    let projects = json!([
        with(project_json(18, "acme/replicas", "gadgets"), at.clone()),
        with(project_json(19, "acme/replicas", "gone"), deleted),
        with(widgets_json(json!({})), at),
    ]);
    let replay = Replay::new([
        group(),
        last(projects),
        not_found(),
        not_found(),
        last(held),
    ]);
    let result = find(&replay, ObjectKind::Label, created_since(), None).await;
    let sent = [
        GROUP.into(),
        PROJECTS.into(),
        labels_sent(18),
        "GET /projects/18".into(),
        labels_sent(17),
    ];
    assert_eq!(replay.sent(), sent);
    assert_eq!(result, found(vec![expected]));
}

/// GL-43: a milestone says when it was created, in a field no one can set.
#[tokio::test]
async fn milestones_created_since_are_answered_with_their_fields() {
    let held = json!([milestone(12, SINCE), milestone(11, BEFORE)]);
    let replay = Replay::new([last(held)]);
    let replica = Some(widgets());
    let result = find(&replay, ObjectKind::Milestone, created_since(), replica).await;
    assert_eq!(replay.sent(), [milestones_sent(17)]);
    let expected = Candidate {
        copy: copy("12", None),
        object: Some(ReplicaObject::Milestone(ReplicaMilestone {
            title: "v1.0".into(),
            description: String::new(),
            state: MilestoneState::Closed,
            due: None,
        })),
        origin: None,
        replica: widgets(),
    };
    assert_eq!(result, found(vec![expected]));
}

/// GitLab refuses to list the milestones of a project with neither issues nor merge requests,
/// as a replica whose source has no issues is: it holds none.
#[tokio::test]
async fn a_project_with_no_tracker_holds_no_milestone() {
    let forbidden = || respond(403, json!({ "message": "403 Forbidden" }));
    let off = |issues: &str| {
        project(json!({
            "issues_access_level": issues,
            "merge_requests_access_level": "disabled",
        }))
    };
    for (issues, expected) in [
        ("disabled", found(Vec::new())),
        ("enabled", Err(Outcome::refused("a permission"))),
    ] {
        let replay = Replay::new([forbidden(), off(issues)]);
        let replica = Some(widgets());
        let result = find(&replay, ObjectKind::Milestone, created_since(), replica).await;
        assert_eq!(result, expected);
        assert_eq!(replay.sent(), [milestones_sent(17).as_str(), PROJECT]);
    }
}

fn marker_of(project: u64) -> String {
    format!("GET /projects/{project}/repository/commits/refs%2Fstrait%2Freplica?stats=false")
}

fn commit(message: &str) -> Response<Bytes> {
    respond(200, json!({ "id": "4b825dc6", "message": message }))
}

fn created(id: u64, path: &str, creator: Value, created_at: &str) -> Value {
    let project = project_json(id, "acme/replicas", path);
    with(
        project,
        json!({ "creator_id": creator, "created_at": created_at }),
    )
}

/// GL-43, ENG-86: a replica is a project Strait's account created that holds the marker. One
/// with either alone is reported, and one with neither is a person's. A project whose create
/// landed right before a crash has an empty repository, and no marker.
#[tokio::test]
async fn projects_created_since_are_replicas_by_creator_and_marker() {
    let repository = |key: &str| origin(ObjectKind::Repository, key);
    let marker = |key: &str| commit(&format!("{}\n", marker::encode(&repository(key))));
    let projects = page(
        json!([
            created(17, "widgets", json!(7), AFTER),
            created(18, "empty", json!(6), AFTER),
            created(19, "pushed", json!(8), AFTER),
            created(20, "native", Value::Null, AFTER),
            created(21, "forged", json!(7), AFTER),
            created(16, "older", json!(7), BEFORE),
        ]),
        "2",
    );
    let issues_marker = marker::encode(&origin(ObjectKind::Issue, "4"));
    let replay = Replay::new([
        group(),
        projects,
        marker("4242"),
        not_found(),
        marker("4243"),
        not_found(),
        commit(&issues_marker),
    ]);
    let result = find(&replay, ObjectKind::Repository, created_since(), None).await;
    let mut sent = vec![GROUP.to_string(), PROJECTS.to_string()];
    sent.extend([17, 18, 19, 20, 21].map(marker_of));
    assert_eq!(replay.sent(), sent);

    let at = |id: u64, path: &str| ReplicaKey {
        key: id.to_string(),
        path: RepositoryPath {
            owner: "acme/replicas".into(),
            name: path.into(),
        },
    };
    let reported = |id: u64, path: &str, reason, origin| ReportedReplica {
        replica: at(id, path),
        reason,
        origin,
    };
    let expected = CandidatesFound {
        candidates: vec![candidate(None, repository("4242"))],
        reported: vec![
            reported(18, "empty", ReportReason::Unmarked, None),
            reported(
                19,
                "pushed",
                ReportReason::Unattributed,
                Some(repository("4243")),
            ),
            reported(21, "forged", ReportReason::Unmarked, None),
        ],
    };
    assert_eq!(result, Ok(expected));
}

/// GL-43: the project at a path, whenever it was created. GitLab answers a renamed project at
/// the path it left, which nothing is at.
#[tokio::test]
async fn a_replica_is_found_at_its_path() {
    let get = "GET /projects/acme%2Freplicas%2Fwidgets";
    let filter = || FindFilter::Path {
        name: "widgets".into(),
    };
    let mark = marker::encode(&origin(ObjectKind::Repository, "4242"));
    let ours = respond(200, created(17, "widgets", json!(7), BEFORE));
    let replay = Replay::new([ours, commit(&mark)]);
    let result = find(&replay, ObjectKind::Repository, filter(), None).await;
    assert_eq!(replay.sent(), [get.to_string(), marker_of(17)]);
    let expected = candidate(None, origin(ObjectKind::Repository, "4242"));
    assert_eq!(result, found(vec![expected]));

    let renamed = respond(200, created(17, "gadgets", json!(7), BEFORE));
    let deleted = json!({ "marked_for_deletion_on": "2026-03-01" });
    let deleted = respond(200, with(created(17, "widgets", json!(7), BEFORE), deleted));
    for answer in [renamed, deleted] {
        let replay = Replay::new([answer]);
        let result = find(&replay, ObjectKind::Repository, filter(), None).await;
        assert_eq!(result, found(Vec::new()));
        assert_eq!(replay.sent(), [get]);
    }
    let replay = Replay::new([not_found(), group()]);
    let result = find(&replay, ObjectKind::Repository, filter(), None).await;
    assert_eq!(result, found(Vec::new()));
    assert_eq!(replay.sent(), [get, GROUP]);
}

/// GL-41: a `404` of the group's or of the replica's is `no_access`, never an empty answer. One
/// of a listing, while its replica answers, isn't the replica's.
#[tokio::test]
async fn what_is_out_of_sight_is_no_access() {
    let path = FindFilter::Path {
        name: "widgets".into(),
    };
    for (kind, filter, answers) in [
        (ObjectKind::Issue, created_since(), vec![not_found()]),
        (ObjectKind::Repository, created_since(), vec![not_found()]),
        (ObjectKind::Repository, path, vec![not_found(), not_found()]),
        // Known from before, and gone.
        (
            ObjectKind::Release,
            created_since(),
            vec![group(), not_found()],
        ),
    ] {
        let result = find(&Replay::new(answers), kind, filter, None).await;
        assert_eq!(result, Err(Outcome::NoAccess), "{kind}");
    }
    for kind in [ObjectKind::Issue, ObjectKind::Release, ObjectKind::Label] {
        let replay = Replay::new([not_found(), not_found()]);
        let result = find(&replay, kind, created_since(), Some(widgets())).await;
        assert_eq!(result, Err(Outcome::NoAccess), "{kind}");

        let replay = Replay::new([not_found(), project(json!({}))]);
        let result = find(&replay, kind, created_since(), Some(widgets())).await;
        assert!(matches!(result, Err(Outcome::Refused { .. })), "{result:?}");
    }
}

/// The set of filters is closed, and each is for some kinds alone.
#[tokio::test]
async fn a_filter_a_kind_has_no_listing_for_is_refused() {
    let marked = FindFilter::OriginMarker {
        origin: origin(ObjectKind::Release, "91"),
    };
    let path = FindFilter::Path {
        name: "widgets".into(),
    };
    for (kind, filter) in [
        (ObjectKind::Release, marked),
        (ObjectKind::Issue, path),
        (
            ObjectKind::Label,
            FindFilter::ActivitySince { since: since() },
        ),
        (ObjectKind::Asset, created_since()),
    ] {
        let replay = Replay::default();
        let result = find(&replay, kind, filter, None).await;
        assert!(matches!(result, Err(Outcome::Refused { .. })), "{result:?}");
        assert!(replay.sent().is_empty());
    }
    // A person's projects are no replicas of GitLab's (ADR 0017).
    let mut personal = arguments(ObjectKind::Issue, created_since(), None);
    personal.namespace.kind = NamespaceKind::User;
    let result = gitlab(&Replay::default()).find(personal).await;
    assert!(matches!(result, Err(Outcome::Refused { .. })), "{result:?}");
}
