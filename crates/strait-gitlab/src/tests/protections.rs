// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GL-15 (part of GL-A3): a replica's settings, and the protection that follows its default
//! branch.

use super::*;

fn settings() -> ReplicaSettings {
    ReplicaSettings {
        features_off: true,
        signpost: Some("https://github.com/acme/widgets".into()),
        forking_off: Some(true),
        protected_branch: Some("main".into()),
        issue_tracker: Some("https://github.com/acme/widgets/issues".into()),
        lfs_off: None,
    }
}

fn write(settings: ReplicaSettings) -> WriteItem {
    WriteItem {
        action: Action::Update,
        replica: Some(widgets()),
        copy: None,
        parent: None,
        object: ReplicaObject::ReplicaSettings(settings),
        mask: Vec::new(),
    }
}

/// A branch's protection, as GitLab answers one.
fn protection(status: u16, branch: &str, allow_force_push: bool) -> Response<Bytes> {
    let maintainers = json!([{ "id": 1, "access_level": 40 }]);
    respond(
        status,
        json!({
            "id": 1,
            "name": branch,
            "push_access_levels": maintainers,
            "merge_access_levels": maintainers,
            "allow_force_push": allow_force_push,
        }),
    )
}

fn pairs(form: &[(&str, &str)]) -> Vec<(String, String)> {
    form.iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

#[tokio::test]
async fn settings_turn_features_and_forking_off_then_protect_then_signpost() {
    let replay = Replay::new([
        project(json!({})),
        not_found(),
        protection(201, "main", true),
        respond(200, json!({ "slug": "custom-issue-tracker" })),
    ]);
    let written = write_one(&replay, write(settings())).await.unwrap();
    assert_eq!(written.key, widgets());
    assert!(written.degraded.is_empty());

    assert_eq!(
        replay.sent(),
        [
            "PUT /projects/17",
            "GET /projects/17/protected_branches/main",
            "POST /projects/17/protected_branches",
            "PUT /projects/17/integrations/custom-issue-tracker",
        ]
    );
    let features = replay.body(0);
    assert_eq!(features["forking_access_level"], "disabled");
    assert_eq!(features["builds_access_level"], "disabled");
    assert_eq!(features["packages_enabled"], false);
    assert_eq!(features.get("lfs_enabled"), None);
    assert_eq!(features.get("visibility"), None, "nothing else is touched");
    assert_eq!(
        replay.form(2),
        pairs(&[
            ("name", "main"),
            ("push_access_level", "40"),
            ("merge_access_level", "40"),
            ("allow_force_push", "true"),
        ])
    );
    assert_eq!(
        replay.body(3),
        json!({
            "project_url": "https://github.com/acme/widgets/issues",
            "issues_url": "https://github.com/acme/widgets/issues/:id",
            "new_issue_url": "https://github.com/acme/widgets/issues/new",
            "push_events": false,
        })
    );
}

/// A protection that is there keeps who may push: it is only opened to force pushes.
#[tokio::test]
async fn a_branch_protected_already_is_opened_to_force_pushes_once() {
    let protect = ReplicaSettings {
        features_off: false,
        signpost: None,
        forking_off: None,
        protected_branch: Some("release/1.x".into()),
        issue_tracker: None,
        lfs_off: None,
    };
    let replay = Replay::new([
        project(json!({})),
        protection(200, "release/1.x", false),
        protection(200, "release/1.x", true),
    ]);
    write_one(&replay, write(protect.clone())).await.unwrap();
    assert_eq!(
        replay.sent(),
        [
            "GET /projects/17",
            "GET /projects/17/protected_branches/release%2F1.x",
            "PATCH /projects/17/protected_branches/release%2F1.x",
        ]
    );
    assert_eq!(replay.body(2), json!({ "allow_force_push": true }));

    let replay = Replay::new([project(json!({})), protection(200, "release/1.x", true)]);
    write_one(&replay, write(protect)).await.unwrap();
    assert_eq!(replay.sent().len(), 2, "nothing left to do");
}

/// GitLab has no website field: with no issue tracker to link, a replica has no signpost.
#[tokio::test]
async fn a_signpost_with_no_issue_tracker_is_degraded() {
    let replay = Replay::new([project(json!({ "lfs_enabled": false }))]);
    let written = write_one(
        &replay,
        write(ReplicaSettings {
            features_off: false,
            forking_off: None,
            protected_branch: None,
            issue_tracker: None,
            lfs_off: Some(true),
            ..settings()
        }),
    )
    .await
    .unwrap();
    assert_eq!(written.degraded, ["signpost"]);
    assert_eq!(replay.body(0), json!({ "lfs_enabled": false }));
}

fn default_branch(branch: &str) -> WriteItem {
    update(
        ReplicaRepository {
            default_branch: Some(branch.into()),
            ..fields("widgets")
        },
        &["default_branch"],
    )
}

/// GL-15: the protection moves with the default branch, the old branch released before the
/// default changes, so that a write replayed from any point ends the same.
#[tokio::test]
async fn the_protection_moves_to_a_new_default_branch() {
    let replay = Replay::new([
        project(json!({})),
        protection(200, "main", true),
        not_found(),
        protection(201, "trunk", true),
        no_content(),
        project(json!({ "default_branch": "trunk" })),
    ]);
    let written = write_one(&replay, default_branch("trunk")).await.unwrap();
    assert!(written.degraded.is_empty());
    assert_eq!(
        replay.sent(),
        [
            "GET /projects/17",
            "GET /projects/17/protected_branches/main",
            "GET /projects/17/protected_branches/trunk",
            "POST /projects/17/protected_branches",
            "DELETE /projects/17/protected_branches/main",
            "PUT /projects/17",
        ]
    );
    assert_eq!(replay.form(5), pairs(&[("default_branch", "trunk")]));
}

/// A protection closed to force pushes is GitLab's own or a person's: where Strait is told
/// to leave branch protection alone, a new default branch changes none (ENG-67).
#[tokio::test]
async fn a_protection_strait_never_opened_stays_where_it_is() {
    let replay = Replay::new([
        project(json!({})),
        protection(200, "main", false),
        project(json!({ "default_branch": "trunk" })),
    ]);
    write_one(&replay, default_branch("trunk")).await.unwrap();
    assert_eq!(
        replay.sent(),
        [
            "GET /projects/17",
            "GET /projects/17/protected_branches/main",
            "PUT /projects/17",
        ]
    );
}

#[tokio::test]
async fn a_default_branch_unprotected_or_set_already_moves_nothing() {
    let replay = Replay::new([
        project(json!({})),
        not_found(),
        project(json!({ "default_branch": "trunk" })),
    ]);
    write_one(&replay, default_branch("trunk")).await.unwrap();
    assert_eq!(replay.sent().len(), 3, "{:?}", replay.sent());

    let replay = Replay::new([project(json!({}))]);
    write_one(&replay, default_branch("main")).await.unwrap();
    assert_eq!(replay.sent(), ["GET /projects/17"]);
}

/// GitLab's answer to a default branch it doesn't know.
fn unknown_branch() -> Response<Bytes> {
    respond(
        400,
        json!({ "message": { "base": ["Could not change HEAD: branch 'trunk' does not exist"] } }),
    )
}

fn branch() -> Response<Bytes> {
    respond(200, json!({ "name": "trunk" }))
}

#[tokio::test]
async fn a_default_branch_the_replica_lacks_is_degraded() {
    let replay = Replay::new([
        project(json!({})),
        not_found(),
        unknown_branch(),
        not_found(),
    ]);
    let written = write_one(&replay, default_branch("trunk")).await.unwrap();
    assert_eq!(written.degraded, ["default_branch"]);
    assert_eq!(
        replay.sent().last().unwrap(),
        "GET /projects/17/repository/branches/trunk"
    );
}

/// GitLab lists a branch just pushed only once a job of its own ran, and until then refuses
/// it as the default: it is asked again, for as long as such a job takes.
#[tokio::test(start_paused = true)]
async fn a_default_branch_gitlab_hasnt_listed_yet_is_asked_for_again() {
    let replay = Replay::new([
        project(json!({})),
        not_found(),
        unknown_branch(),
        branch(),
        unknown_branch(),
        branch(),
        project(json!({ "default_branch": "trunk" })),
    ]);
    let written = write_one(&replay, default_branch("trunk")).await.unwrap();
    assert!(written.degraded.is_empty());
    assert_eq!(replay.sent().len(), 7, "{:?}", replay.sent());
}

/// One GitLab still doesn't list then isn't a value it can't hold: the write fails, and
/// comes again next cycle.
#[tokio::test(start_paused = true)]
async fn a_default_branch_gitlab_never_lists_fails_the_write() {
    let refusals = (0..4).flat_map(|_| [unknown_branch(), branch()]);
    let replay = Replay::new(
        [project(json!({})), not_found()]
            .into_iter()
            .chain(refusals),
    );
    let outcome = write_one(&replay, default_branch("trunk"))
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::from(Unreadable::Status { status: 400 }));
    assert_eq!(replay.sent().len(), 10, "{:?}", replay.sent());
}

/// A refusal of anything else is the branch's own: it is degraded, and not asked again.
#[tokio::test]
async fn a_default_branch_refused_for_another_reason_is_degraded() {
    let replay = Replay::new([
        project(json!({})),
        not_found(),
        respond(
            400,
            json!({ "message": { "default_branch": ["is invalid"] } }),
        ),
    ]);
    let written = write_one(&replay, default_branch("trunk")).await.unwrap();
    assert_eq!(written.degraded, ["default_branch"]);
}
