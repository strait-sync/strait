// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A replica's path and fields: `derive_path` by the pinned rule (FJ-16), a rename by the
//! repository's id (FJ-17), and its description, topics and default branch, a topic
//! Forgejo refuses degraded (FJ-19); part of FJ-A3.

use strait_sdk::protocol::{DerivePath, DerivedPath};

use super::*;

fn widgets() -> ReplicaKey {
    ReplicaKey {
        key: "17".into(),
        path: RepositoryPath {
            owner: "replicas".into(),
            name: "widgets".into(),
        },
    }
}

/// An update of the replica's fields that `mask` names.
fn update(fields: ReplicaRepository, mask: &[&str]) -> WriteItem {
    WriteItem {
        action: Action::Update,
        replica: Some(widgets()),
        copy: None,
        parent: None,
        object: ReplicaObject::Repository(fields),
        mask: mask.iter().map(|field| field.to_string()).collect(),
    }
}

fn named(name: &str) -> ReplicaRepository {
    ReplicaRepository {
        path: None,
        namespace: None,
        name: name.into(),
        visibility: Visibility::Private,
        archived: None,
        object_format: None,
        default_branch: None,
        features_off: None,
        description: None,
        topics: Vec::new(),
    }
}

fn requests(replay: &Replay) -> Vec<(String, String)> {
    replay
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| {
            (
                request.method().to_string(),
                request.uri().path().to_string(),
            )
        })
        .collect()
}

fn not_found() -> Response<Bytes> {
    respond(
        StatusCode::NOT_FOUND,
        serde_json::json!({ "message": "repository does not exist" }),
    )
}

#[tokio::test]
async fn derive_path_maps_reserved_suffixes_and_refused_characters_by_the_pinned_rule() {
    let replay = Replay::new([]);
    let forgejo = forgejo(&replay);
    let derive = async |name: &str| forgejo.derive_path(DerivePath { name: name.into() }).await;
    let derived = |name: &str| Ok(DerivedPath { name: name.into() });
    // A name Forgejo takes is kept, a leading dot included.
    assert_eq!(derive("widgets").await, derived("widgets"));
    assert_eq!(derive(".github").await, derived(".github"));
    // Reserved suffixes, compared without case: their dot becomes a dash.
    assert_eq!(derive("docs.wiki").await, derived("docs-wiki"));
    assert_eq!(derive("feed.rss").await, derived("feed-rss"));
    assert_eq!(derive("feed.atom").await, derived("feed-atom"));
    assert_eq!(derive("x.git").await, derived("x-git"));
    assert_eq!(derive("Tools.GIT").await, derived("Tools-GIT"));
    // A run of characters Forgejo refuses becomes one dash.
    assert_eq!(derive("café  au lait").await, derived("caf-au-lait"));
    // Over 100 characters, it is cut to 100, and stays clear of a reserved suffix.
    let long = format!("{}.git", "a".repeat(120));
    assert_eq!(derive(&long).await, derived(&"a".repeat(100)));
    let cut = format!("{}.git{}", "a".repeat(96), "b".repeat(10));
    assert_eq!(
        derive(&cut).await,
        derived(&format!("{}-git", "a".repeat(96)))
    );
    // A name with nothing left to keep has no path.
    for name in ["-", "..", "."] {
        assert!(
            matches!(derive(name).await, Err(Outcome::Validation { .. })),
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_rename_finds_the_replica_by_its_id_and_keeps_it() {
    let replay = Replay::new([
        respond(StatusCode::OK, repository_json(17, "replicas", "widgets")),
        not_found(),
        respond(StatusCode::OK, repository_json(17, "replicas", "sprockets")),
    ]);
    let written = forgejo(&replay)
        .write(vec![update(named("sprockets"), &["name"])])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.key.key, "17", "the same repository");
    assert_eq!(written.key.path.name, "sprockets");
    assert_eq!(
        requests(&replay),
        [
            ("GET".into(), "/api/v1/repositories/17".into()),
            ("GET".into(), "/api/v1/repos/replicas/sprockets".into()),
            ("PATCH".into(), "/api/v1/repos/replicas/widgets".into()),
        ]
    );
    let option: EditRepoOption = serde_json::from_slice(replay.request(2).body()).unwrap();
    assert_eq!(option.name.as_deref(), Some("sprockets"));
    assert_eq!(option.private, None, "a field the mask doesn't name");
}

#[tokio::test]
async fn a_replayed_rename_finds_the_replica_renamed_already() {
    let replay = Replay::new([respond(
        StatusCode::OK,
        repository_json(17, "replicas", "sprockets"),
    )]);
    let written = forgejo(&replay)
        .write(vec![update(named("sprockets"), &["name"])])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.key.path.name, "sprockets");
    assert_eq!(requests(&replay).len(), 1);
}

#[tokio::test]
async fn a_rename_onto_a_name_only_a_redirect_holds_takes_it_over() {
    let replay = Replay::new([
        respond(StatusCode::OK, repository_json(17, "replicas", "widgets")),
        // `sprockets` was renamed to `gears`, and its old path redirects there.
        respond(StatusCode::OK, repository_json(18, "replicas", "gears")),
        respond(StatusCode::OK, repository_json(17, "replicas", "sprockets")),
    ]);
    let written = forgejo(&replay)
        .write(vec![update(named("sprockets"), &["name"])])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.key.path.name, "sprockets");
    assert_eq!(requests(&replay)[2].0, "PATCH");
}

#[tokio::test]
async fn a_rename_onto_another_repositorys_path_is_path_taken_and_a_gone_replica_not_found() {
    let replay = Replay::new([
        respond(StatusCode::OK, repository_json(17, "replicas", "widgets")),
        respond(StatusCode::OK, repository_json(18, "replicas", "sprockets")),
        not_found(),
    ]);
    let results = forgejo(&replay)
        .write(vec![
            update(named("sprockets"), &["name"]),
            update(named("sprockets"), &["name"]),
        ])
        .await;
    assert_eq!(results, [Err(Outcome::PathTaken), Err(Outcome::NotFound)]);
    assert!(requests(&replay).iter().all(|(method, _)| method == "GET"));
}

#[tokio::test]
async fn description_and_default_branch_are_edited_and_the_topics_replaced() {
    let mut stored = repository_json(17, "replicas", "widgets");
    stored["description"] = "Widgets, synced.".into();
    stored["default_branch"] = "trunk".into();
    let replay = Replay::new([
        located(),
        respond(StatusCode::OK, stored),
        Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(Bytes::new())
            .unwrap(),
    ]);
    let fields = ReplicaRepository {
        description: Some("Widgets, synced.".into()),
        default_branch: Some("trunk".into()),
        topics: vec![
            "rust".into(),
            "Sync".into(),
            "a-topic-longer-than-forgejo-takes-at-all".into(),
            "-dash-first".into(),
            "dotted.name".into(),
            "rust".into(),
        ],
        ..named("widgets")
    };
    let written = forgejo(&replay)
        .write(vec![update(
            fields,
            &["description", "topics", "default_branch"],
        )])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.key, widgets());
    assert_eq!(written.degraded, ["topics"]);

    let option: EditRepoOption = serde_json::from_slice(replay.request(1).body()).unwrap();
    assert_eq!(option.description.as_deref(), Some("Widgets, synced."));
    assert_eq!(option.default_branch.as_deref(), Some("trunk"));
    assert_eq!(option.name, None);
    let request = replay.request(2);
    assert_eq!(
        (request.method().as_str(), request.uri().path()),
        ("PUT", "/api/v1/repos/replicas/widgets/topics")
    );
    let topics: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
    assert_eq!(
        topics,
        serde_json::json!({ "topics": ["rust", "sync", "dotted.name"] })
    );
}

#[tokio::test]
async fn a_default_branch_forgejo_ignores_is_degraded() {
    // Forgejo keeps the old default without a word when the replica lacks the branch.
    let mut stored = repository_json(17, "replicas", "widgets");
    stored["default_branch"] = "main".into();
    let replay = Replay::new([located(), respond(StatusCode::OK, stored)]);
    let fields = ReplicaRepository {
        default_branch: Some("trunk".into()),
        ..named("widgets")
    };
    let written = forgejo(&replay)
        .write(vec![update(fields, &["default_branch"])])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.degraded, ["default_branch"]);
}

#[tokio::test]
async fn a_cleared_description_is_sent_empty_and_topics_held_exactly_arent_degraded() {
    let replay = Replay::new([
        located(),
        respond(StatusCode::OK, repository_json(17, "replicas", "widgets")),
        Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(Bytes::new())
            .unwrap(),
    ]);
    let fields = ReplicaRepository {
        topics: vec!["rust".into()],
        ..named("widgets")
    };
    let written = forgejo(&replay)
        .write(vec![update(fields, &["description", "topics"])])
        .await
        .remove(0)
        .unwrap();
    assert!(written.degraded.is_empty());
    let option: EditRepoOption = serde_json::from_slice(replay.request(1).body()).unwrap();
    assert_eq!(option.description.as_deref(), Some(""));
    assert_eq!(option.default_branch, None, "a field the mask doesn't name");
}

#[tokio::test]
async fn topics_forgejo_refuses_after_the_edit_landed_name_the_topics() {
    let replay = Replay::new([
        located(),
        respond(StatusCode::OK, repository_json(17, "replicas", "widgets")),
        respond(
            StatusCode::UNPROCESSABLE_ENTITY,
            serde_json::json!({ "message": "invalid topics" }),
        ),
    ]);
    let fields = ReplicaRepository {
        description: Some("Widgets, synced.".into()),
        topics: vec!["rust".into()],
        ..named("widgets")
    };
    let results = forgejo(&replay)
        .write(vec![update(fields, &["description", "topics"])])
        .await;
    assert_eq!(
        results,
        [Err(Outcome::Validation {
            field: Some("topics".into())
        })]
    );
}

#[tokio::test]
async fn the_replica_reads_with_its_description_and_topics() {
    let mut stored = repository_json(17, "replicas", "widgets");
    stored["description"] = "Widgets, synced.".into();
    stored["topics"] = serde_json::json!(["rust", "sync"]);
    let replay = Replay::new([respond(StatusCode::OK, stored)]);
    let read = forgejo(&replay)
        .read_copy(strait_sdk::protocol::ReadCopy {
            kind: strait_sdk::model::ObjectKind::Repository,
            replica: widgets(),
            copy: None,
            parent: None,
        })
        .await
        .unwrap();
    let ReplicaObject::Repository(read) = read else {
        panic!("{read:?}")
    };
    assert_eq!(read.description.as_deref(), Some("Widgets, synced."));
    assert_eq!(read.topics, ["rust", "sync"]);
}

#[tokio::test]
async fn a_write_inside_an_archived_repository_is_refused() {
    let replay = Replay::new([respond(
        StatusCode::LOCKED,
        serde_json::json!({ "message": "repo is archived" }),
    )]);
    let results = forgejo(&replay)
        .write(vec![update(
            ReplicaRepository {
                topics: vec!["rust".into()],
                ..named("widgets")
            },
            &["topics"],
        )])
        .await;
    assert!(
        matches!(results[0], Err(Outcome::Refused { .. })),
        "{results:?}"
    );
}

/// The deletion `strait replica delete` asks for (CLI-22).
fn delete() -> WriteItem {
    WriteItem {
        action: Action::Delete,
        mask: Vec::new(),
        ..update(named("widgets"), &[])
    }
}

fn no_content() -> Response<Bytes> {
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .body(Bytes::new())
        .unwrap()
}

#[tokio::test]
async fn a_replica_is_deleted_by_its_id_at_its_path_now() {
    let replay = Replay::new([
        respond(StatusCode::OK, repository_json(17, "replicas", "gears")),
        no_content(),
    ]);
    let written = forgejo(&replay)
        .write(vec![delete()])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.key.key, "17");
    assert_eq!(written.key.path.name, "gears", "where it was deleted");
    assert_eq!(
        requests(&replay),
        [
            ("GET".into(), "/api/v1/repositories/17".into()),
            ("DELETE".into(), "/api/v1/repos/replicas/gears".into()),
        ]
    );
}

#[tokio::test]
async fn a_delete_forgejo_refuses_is_refused_and_a_gone_replica_not_found() {
    let replay = Replay::new([
        located(),
        respond(
            StatusCode::FORBIDDEN,
            serde_json::json!({ "message": "only owners can delete" }),
        ),
        not_found(),
    ]);
    let results = forgejo(&replay).write(vec![delete(), delete()]).await;
    assert!(
        matches!(results[0], Err(Outcome::Refused { .. })),
        "{results:?}"
    );
    assert_eq!(results[1], Err(Outcome::NotFound));
    assert_eq!(
        requests(&replay)
            .iter()
            .filter(|(method, _)| method == "DELETE")
            .count(),
        1,
        "nothing is deleted at a path the replica isn't at"
    );
}

/// ENG-67, FJ-17: a replica someone renamed on Forgejo has its settings written at its path
/// now, which the key written carries, whatever holds the path the sync state recorded.
#[tokio::test]
async fn settings_are_written_where_the_replicas_id_is() {
    let replay = Replay::new([
        respond(StatusCode::OK, repository_json(17, "replicas", "gears")),
        respond(StatusCode::OK, repository_json(17, "replicas", "gears")),
    ]);
    let written = forgejo(&replay)
        .write(vec![settings("replicas", "widgets")])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.key.key, "17");
    assert_eq!(written.key.path.name, "gears", "where they were written");
    assert_eq!(
        requests(&replay),
        [
            ("GET".into(), "/api/v1/repositories/17".into()),
            ("PATCH".into(), "/api/v1/repos/replicas/gears".into()),
        ]
    );
}

/// ENG-67: a replica its id no longer finds is `not_found`, and nothing is written to the
/// repository at the path it was recorded at.
#[tokio::test]
async fn settings_of_a_gone_replica_are_not_found_and_written_nowhere() {
    let replay = Replay::new([not_found()]);
    let results = forgejo(&replay)
        .write(vec![settings("replicas", "widgets")])
        .await;
    assert_eq!(results, [Err(Outcome::NotFound)]);
    assert_eq!(
        requests(&replay),
        [("GET".into(), "/api/v1/repositories/17".into())]
    );
}

/// An answer for another repository, which took the replica's path between the lookup and
/// the write, is never reported as the replica's settings written.
#[tokio::test]
async fn settings_answered_for_another_repository_are_not_found() {
    let replay = Replay::new([
        located(),
        respond(StatusCode::OK, repository_json(18, "replicas", "widgets")),
    ]);
    let results = forgejo(&replay)
        .write(vec![settings("replicas", "widgets")])
        .await;
    assert_eq!(results, [Err(Outcome::NotFound)]);
}
