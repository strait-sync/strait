// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A replica's visibility and archived flag (FJ-9, FJ-18), and an instance with
//! `FORCE_PRIVATE` that keeps it private (part of FJ-A3).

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

/// An update of the replica's fields `mask` names, to `visibility` and `archived`.
fn update(visibility: Visibility, archived: Option<bool>, mask: &[&str]) -> WriteItem {
    WriteItem {
        action: Action::Update,
        replica: Some(widgets()),
        copy: None,
        parent: None,
        object: ReplicaObject::Repository(ReplicaRepository {
            path: None,
            namespace: None,
            name: "widgets".into(),
            visibility,
            archived,
            object_format: None,
            default_branch: None,
            features_off: None,
            description: None,
            topics: Vec::new(),
        }),
        mask: mask.iter().map(|field| field.to_string()).collect(),
    }
}

/// The replica as Forgejo answers an edit: public or private.
fn answered(private: bool) -> Response<Bytes> {
    let mut json = repository_json(17, "replicas", "widgets");
    json["private"] = private.into();
    respond(StatusCode::OK, json)
}

/// Forgejo's answer to a widening on an instance with `FORCE_PRIVATE`.
fn force_private() -> Response<Bytes> {
    respond(
        StatusCode::UNPROCESSABLE_ENTITY,
        serde_json::json!({
            "message": "cannot change private repository to public",
            "url": "https://forgejo.example/api/swagger",
        }),
    )
}

/// The `index`th edit sent, each after the replica's lookup by its id.
fn edit_option(replay: &Replay, index: usize) -> EditRepoOption {
    assert_eq!(
        replay.request(2 * index).uri(),
        "https://forgejo.example/api/v1/repositories/17"
    );
    let request = replay.request(2 * index + 1);
    assert_eq!(request.method(), "PATCH");
    assert_eq!(
        request.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets"
    );
    serde_json::from_slice(request.body()).unwrap()
}

#[tokio::test]
async fn an_update_sets_the_visibility_or_the_archived_flag_its_mask_names_and_nothing_else() {
    let replay = Replay::new([
        located(),
        answered(true),
        located(),
        answered(true),
        located(),
        answered(false),
    ]);
    let results = forgejo(&replay)
        .write(vec![
            update(Visibility::Private, None, &["visibility"]),
            update(Visibility::Public, Some(true), &["archived"]),
            update(Visibility::Public, Some(false), &["visibility", "archived"]),
        ])
        .await;
    for result in &results {
        let written = result.as_ref().unwrap();
        assert_eq!(written.key, widgets());
        assert!(written.dropped.is_empty());
    }

    let narrowing = edit_option(&replay, 0);
    assert_eq!(narrowing.private, Some(true));
    assert_eq!(narrowing.archived, None);
    assert_eq!(narrowing.website, None);
    assert_eq!(narrowing.has_wiki, None);

    let archiving = edit_option(&replay, 1);
    assert_eq!(archiving.private, None, "a field the mask doesn't name");
    assert_eq!(archiving.archived, Some(true));

    let both = edit_option(&replay, 2);
    assert_eq!(both.private, Some(false));
    assert_eq!(both.archived, Some(false));
}

#[tokio::test]
async fn a_widening_force_private_refuses_leaves_the_replica_private_and_drops_its_visibility() {
    let replay = Replay::new([located(), force_private()]);
    let results = forgejo(&replay)
        .write(vec![update(Visibility::Public, None, &["visibility"])])
        .await;
    let written = results.into_iter().next().unwrap().unwrap();
    assert_eq!(written.key, widgets());
    assert_eq!(written.dropped, ["visibility"]);
    assert_eq!(edit_option(&replay, 0).private, Some(false));
}

#[tokio::test]
async fn a_widening_read_back_as_private_drops_its_visibility() {
    let replay = Replay::new([located(), answered(true)]);
    let written = forgejo(&replay)
        .write(vec![update(Visibility::Public, None, &["visibility"])])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.dropped, ["visibility"]);
}

#[tokio::test]
async fn a_narrowing_read_back_as_public_drops_its_visibility() {
    // Fail-closed: a replica still public after a narrowing is never taken as narrowed.
    let replay = Replay::new([located(), answered(false), located(), answered(true)]);
    let results = forgejo(&replay)
        .write(vec![
            update(Visibility::Private, None, &["visibility"]),
            update(Visibility::Private, None, &["visibility"]),
        ])
        .await;
    let dropped: Vec<_> = results
        .into_iter()
        .map(|written| written.unwrap().dropped)
        .collect();
    assert_eq!(dropped, [vec!["visibility".to_string()], Vec::new()]);
}

#[tokio::test]
async fn another_422_is_never_taken_for_force_private() {
    // A narrowing, and an update that also archives: neither is a widening alone.
    let replay = Replay::new([located(), force_private(), located(), force_private()]);
    let results = forgejo(&replay)
        .write(vec![
            update(Visibility::Private, None, &["visibility"]),
            update(Visibility::Public, Some(true), &["visibility", "archived"]),
        ])
        .await;
    assert_eq!(
        results,
        [
            Err(Outcome::Validation { field: None }),
            Err(Outcome::Validation { field: None }),
        ]
    );
}

#[tokio::test]
async fn a_public_create_is_created_public_and_one_read_back_as_private_drops_its_visibility() {
    let mut public = create("replicas", "widgets");
    if let ReplicaObject::Repository(repository) = &mut public.object {
        repository.visibility = Visibility::Public;
    }
    // Created public, as a Codeberg-like destination with a public final visibility asks.
    let mut json = repository_json(17, "replicas", "widgets");
    json["private"] = false.into();
    let replay = Replay::new([respond(StatusCode::CREATED, json)]);
    let written = forgejo(&replay)
        .write(vec![public.clone()])
        .await
        .remove(0)
        .unwrap();
    assert!(written.dropped.is_empty());
    let option: CreateRepoOption = serde_json::from_slice(replay.request(0).body()).unwrap();
    assert_eq!(option.private, Some(false));

    // `FORCE_PRIVATE` creates it private without a word.
    let replay = Replay::new([respond(
        StatusCode::CREATED,
        repository_json(17, "replicas", "widgets"),
    )]);
    let written = forgejo(&replay)
        .write(vec![public])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.dropped, ["visibility"]);
    assert_eq!(written.key.key, "17");

    // A private create read back as private dropped nothing.
    let replay = Replay::new([respond(
        StatusCode::CREATED,
        repository_json(17, "replicas", "widgets"),
    )]);
    let written = forgejo(&replay)
        .write(vec![create("replicas", "widgets")])
        .await
        .remove(0)
        .unwrap();
    assert!(written.dropped.is_empty());
}

#[tokio::test]
async fn an_answer_that_doesnt_state_the_visibility_is_unreadable_never_taken_as_landed() {
    let mut silent = repository_json(17, "replicas", "widgets");
    silent.as_object_mut().unwrap().remove("private");
    let replay = Replay::new([
        located(),
        respond(StatusCode::OK, silent.clone()),
        respond(StatusCode::CREATED, silent.clone()),
        // An update the mask keeps off the visibility needs none.
        located(),
        respond(StatusCode::OK, silent),
    ]);
    let results = forgejo(&replay)
        .write(vec![
            update(Visibility::Private, None, &["visibility"]),
            create("replicas", "widgets"),
            update(Visibility::Private, Some(true), &["archived"]),
        ])
        .await;
    let unreadable = Err(Outcome::from(Unreadable::MissingField {
        field: "private".into(),
    }));
    assert_eq!(results[0], unreadable);
    assert_eq!(results[1], unreadable);
    assert!(
        results[2]
            .as_ref()
            .is_ok_and(|written| written.dropped.is_empty())
    );
}

#[tokio::test]
async fn an_edit_another_repository_answers_is_not_found() {
    // Another repository took the replica's path between the lookup and the edit.
    let mut other = repository_json(18, "replicas", "widgets");
    other["private"] = true.into();
    let replay = Replay::new([located(), respond(StatusCode::OK, other)]);
    let results = forgejo(&replay)
        .write(vec![update(Visibility::Private, None, &["visibility"])])
        .await;
    assert_eq!(results, [Err(Outcome::NotFound)]);
}

#[tokio::test]
async fn an_edit_is_sent_where_the_replicas_id_finds_it() {
    // Renamed meanwhile: the old path now redirects, or holds another repository.
    let mut moved = repository_json(17, "replicas", "sprockets");
    moved["private"] = true.into();
    let replay = Replay::new([
        respond(StatusCode::OK, moved.clone()),
        respond(StatusCode::OK, moved),
    ]);
    let written = forgejo(&replay)
        .write(vec![update(Visibility::Private, None, &["visibility"])])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.key.path.name, "sprockets");
    assert_eq!(
        replay.request(1).uri(),
        "https://forgejo.example/api/v1/repos/replicas/sprockets"
    );
}
