// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GL-A3: replicas created, renamed, narrowed, archived and deleted, and the paths they
//! take.

use strait_sdk::protocol::RevisionKind;

use super::*;

fn create(name: &str, visibility: Visibility, features_off: Option<bool>) -> WriteItem {
    WriteItem {
        action: Action::Create,
        replica: None,
        copy: None,
        parent: None,
        object: ReplicaObject::Repository(ReplicaRepository {
            namespace: Some(Namespace {
                kind: NamespaceKind::Organization,
                login: "acme/replicas".into(),
            }),
            visibility,
            object_format: Some(ObjectFormat::Sha1),
            default_branch: Some("trunk".into()),
            features_off,
            ..fields(name)
        }),
        mask: Vec::new(),
    }
}

/// GitLab's answer to a create.
fn created(changes: Value) -> Response<Bytes> {
    respond(201, widgets_json(changes))
}

fn taken() -> Response<Bytes> {
    respond(
        400,
        json!({ "message": {
            "project_namespace.name": ["has already been taken"],
            "name": ["has already been taken"],
            "path": ["has already been taken"],
        } }),
    )
}

#[tokio::test]
async fn a_replica_is_one_create_private_empty_and_with_every_feature_off() {
    let replay = Replay::new([group(), created(json!({}))]);
    let connector = gitlab(&replay);
    let results = connector
        .write(vec![create("widgets", Visibility::Private, Some(true))])
        .await;
    let written = results[0].as_ref().unwrap();
    assert_eq!(written.key, widgets());
    assert!(written.dropped.is_empty() && written.degraded.is_empty());

    assert_eq!(
        replay.sent(),
        ["GET /groups/acme%2Freplicas", "POST /projects"]
    );
    // GL-14: nothing that would put a commit in it, and every feature off in the create
    // itself, packages by both their switches.
    assert_eq!(
        replay.body(1),
        json!({
            "name": "widgets",
            "path": "widgets",
            "namespace_id": 9,
            "visibility": "private",
            "repository_object_format": "sha1",
            "default_branch": "trunk",
            "builds_access_level": "disabled",
            "pages_access_level": "disabled",
            "package_registry_access_level": "disabled",
            "packages_enabled": false,
            "container_registry_access_level": "disabled",
            "wiki_access_level": "disabled",
            "merge_requests_access_level": "disabled",
        })
    );
}

/// The group is looked up once: its id is what a create takes.
#[tokio::test]
async fn features_stay_on_unless_asked_and_the_groups_id_is_asked_for_once() {
    let replay = Replay::new([
        group(),
        created(json!({})),
        created(json!({ "id": 18, "path": "gadgets", "name": "gadgets" })),
    ]);
    let results = gitlab(&replay)
        .write(vec![
            create("widgets", Visibility::Private, None),
            create("gadgets", Visibility::Private, None),
        ])
        .await;
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    assert_eq!(
        replay.sent(),
        [
            "GET /groups/acme%2Freplicas",
            "POST /projects",
            "POST /projects"
        ]
    );
    assert_eq!(replay.body(1).get("builds_access_level"), None);
}

/// GL-42, ADR 0017: GitLab names no limit in what it answers a create past one. One that fails
/// with a `500` is `namespace_full` where the instance answers the read after it, and
/// `unavailable` where it doesn't.
#[tokio::test]
async fn a_create_that_fails_alone_is_namespace_full() {
    let failed = || respond(500, json!({ "message": "500 Internal Server Error" }));
    let account = respond(200, json!({ "id": 3, "username": "strait" }));
    for (read, expected) in [
        (Some(account), Outcome::NamespaceFull),
        (Some(failed()), Outcome::Unavailable),
        (None, Outcome::Unavailable),
    ] {
        let replay = Replay::new([group(), failed()].into_iter().chain(read));
        let item = create("widgets", Visibility::Private, None);
        assert_eq!(write_one(&replay, item).await, Err(expected));
        assert_eq!(replay.sent()[1..], ["POST /projects", "GET /user"]);
    }
}

#[tokio::test]
async fn a_group_that_is_gone_or_a_user_takes_no_replica() {
    let replay = Replay::new([not_found()]);
    assert_eq!(
        write_one(&replay, create("widgets", Visibility::Private, None)).await,
        Err(Outcome::NotFound)
    );
    let mut personal = create("widgets", Visibility::Private, None);
    if let ReplicaObject::Repository(repository) = &mut personal.object {
        repository.namespace = Some(Namespace {
            kind: NamespaceKind::User,
            login: "someone".into(),
        });
    }
    let replay = Replay::new([]);
    assert!(matches!(
        write_one(&replay, personal).await,
        Err(Outcome::Refused { .. })
    ));
    assert!(replay.sent().is_empty());
}

/// GL-14: GitLab creates a SHA-1 repository, without a word, where its SHA-256 flag is off.
/// That project is deleted, and the create is refused for its format.
#[tokio::test]
async fn a_project_of_another_object_format_is_no_replica() {
    let replay = Replay::new([group(), created(json!({})), respond(202, json!({}))]);
    let mut item = create("widgets", Visibility::Private, Some(true));
    if let ReplicaObject::Repository(repository) = &mut item.object {
        repository.object_format = Some(ObjectFormat::Sha256);
    }
    assert_eq!(
        write_one(&replay, item).await,
        Err(Outcome::Validation {
            field: Some("object_format".into())
        })
    );
    assert_eq!(replay.body(1)["repository_object_format"], "sha256");
    assert_eq!(replay.sent()[2], "DELETE /projects/17");
}

/// A group's own visibility caps its projects': GitLab lowers a create's without a word.
#[tokio::test]
async fn a_visibility_the_group_lowers_is_reported_dropped() {
    let replay = Replay::new([group(), created(json!({ "visibility": "private" }))]);
    let written = write_one(&replay, create("widgets", Visibility::Public, None))
        .await
        .unwrap();
    assert_eq!(replay.body(1)["visibility"], "public");
    assert_eq!(written.dropped, ["visibility"]);
}

/// GL-19.
#[tokio::test]
async fn a_path_another_project_holds_is_path_taken() {
    let replay = Replay::new([group(), taken()]);
    assert_eq!(
        write_one(&replay, create("widgets", Visibility::Private, None)).await,
        Err(Outcome::PathTaken)
    );
    let replay = Replay::new([taken()]);
    assert_eq!(
        write_one(&replay, update(fields("widgets"), &["name"])).await,
        Err(Outcome::PathTaken)
    );
    // A path GitLab doesn't take isn't a taken one.
    let replay = Replay::new([
        group(),
        respond(
            400,
            json!({ "message": { "path": ["is a reserved name"] } }),
        ),
    ]);
    assert_eq!(
        write_one(&replay, create("blob", Visibility::Private, None)).await,
        Err(Outcome::Validation {
            field: Some("name".into())
        })
    );
}

/// GL-17: the project is renamed by its id, which it keeps, and the items after it in the
/// batch are written at its new path.
#[tokio::test]
async fn a_rename_changes_the_path_and_the_name_and_keeps_the_id() {
    let renamed = json!({ "path": "gizmos", "name": "gizmos" });
    let replay = Replay::new([project(renamed.clone()), project(renamed)]);
    let results = gitlab(&replay)
        .write(vec![
            update(fields("gizmos"), &["name"]),
            update(fields("gizmos"), &["description"]),
        ])
        .await;
    for written in &results {
        let key = &written.as_ref().unwrap().key;
        assert_eq!((key.key.as_str(), key.path.name.as_str()), ("17", "gizmos"));
        assert_eq!(key.path.owner, "acme/replicas");
    }
    assert_eq!(replay.sent()[0], "PUT /projects/17");
    assert_eq!(
        replay.form(0),
        [
            ("name".to_string(), "gizmos".to_string()),
            ("path".to_string(), "gizmos".to_string()),
        ]
    );
}

/// GL-16: what the engine writes to narrow an archived replica is unarchive, change,
/// archive; the same comes of one item that asks for the first two, or the last two.
#[tokio::test]
async fn an_archived_replica_is_unarchived_narrowed_and_archived_again() {
    let archived = |archived, visibility| {
        update(
            ReplicaRepository {
                archived,
                visibility,
                ..fields("widgets")
            },
            match archived {
                Some(_) => &["archived"],
                None => &["visibility"],
            },
        )
    };
    let replay = Replay::new([
        respond(201, widgets_json(json!({ "visibility": "public" }))),
        project(json!({})),
        respond(201, widgets_json(json!({ "archived": true }))),
    ]);
    let results = gitlab(&replay)
        .write(vec![
            archived(Some(false), Visibility::Public),
            archived(None, Visibility::Private),
            archived(Some(true), Visibility::Private),
        ])
        .await;
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    let steps = [
        "POST /projects/17/unarchive",
        "PUT /projects/17",
        "POST /projects/17/archive",
    ];
    assert_eq!(replay.sent(), steps);
    assert_eq!(
        replay.form(1),
        [("visibility".to_string(), "private".to_string())]
    );

    for (archived, sent) in [(false, &steps[..2]), (true, &steps[1..])] {
        let replay = Replay::new([project(json!({ "archived": archived })), project(json!({}))]);
        let both = ReplicaRepository {
            archived: Some(archived),
            ..fields("widgets")
        };
        write_one(&replay, update(both, &["archived", "visibility"]))
            .await
            .unwrap();
        assert_eq!(replay.sent(), sent);
    }
}

/// GitLab refuses to archive a project twice, so a replayed archiving reads it.
#[tokio::test]
async fn a_replayed_archiving_lands() {
    let archive = || {
        update(
            ReplicaRepository {
                archived: Some(true),
                ..fields("widgets")
            },
            &["archived"],
        )
    };
    let refused = || respond(400, json!({ "message": "Project is already archived." }));
    let replay = Replay::new([refused(), project(json!({ "archived": true }))]);
    assert_eq!(write_one(&replay, archive()).await.unwrap().key, widgets());
    let replay = Replay::new([refused(), project(json!({ "archived": false }))]);
    assert_eq!(
        write_one(&replay, archive()).await,
        Err(Outcome::Validation {
            field: Some("archived".into())
        })
    );
}

/// GL-16, GL-20, GL-42: what takes Owner is refused naming it.
#[tokio::test]
async fn without_owner_a_visibility_change_archiving_and_a_deletion_are_refused() {
    let forbidden = || respond(403, json!({ "message": "403 Forbidden" }));
    let owner = Err(Outcome::refused("the Owner role"));
    let archived = |archived| ReplicaRepository {
        archived: Some(archived),
        ..fields("widgets")
    };
    for item in [
        update(fields("widgets"), &["visibility"]),
        update(archived(true), &["archived"]),
        update(archived(false), &["archived"]),
    ] {
        let replay = Replay::new([forbidden()]);
        assert_eq!(write_one(&replay, item).await, owner);
    }
    let replay = Replay::new([project(json!({})), forbidden()]);
    assert_eq!(write_one(&replay, delete()).await, owner);
    assert_eq!(replay.sent(), ["GET /projects/17", "DELETE /projects/17"]);
}

fn delete() -> WriteItem {
    WriteItem {
        action: Action::Delete,
        ..update(fields("widgets"), &[])
    }
}

/// GL-19, GL-20: a project GitLab holds only for its grace before deleting it is gone.
#[tokio::test]
async fn a_deletion_answers_where_the_replica_was_and_one_pending_is_gone() {
    let moved = json!({ "path": "gizmos" });
    let replay = Replay::new([project(moved), respond(202, json!({}))]);
    let written = write_one(&replay, delete()).await.unwrap();
    assert_eq!(written.key.path.name, "gizmos");

    let pending = || {
        project(json!({
            "path": "widgets-deletion_scheduled-17",
            "marked_for_deletion_on": "2026-01-02",
        }))
    };
    let replay = Replay::new([pending()]);
    assert_eq!(write_one(&replay, delete()).await, Err(Outcome::NotFound));
    assert_eq!(replay.sent(), ["GET /projects/17"]);

    let replay = Replay::new([pending()]);
    let read = gitlab(&replay)
        .read_copy(ReadCopy {
            kind: strait_sdk::model::ObjectKind::Repository,
            replica: widgets(),
            copy: None,
            parent: None,
        })
        .await;
    assert_eq!(read, Err(Outcome::NotFound));
}

/// A widening GitLab doesn't allow leaves the replica tighter, which is fail-closed; a
/// narrowing it refuses is never taken as landed.
#[tokio::test]
async fn a_widening_its_group_refuses_is_dropped_and_a_narrowing_is_not() {
    let refused = || {
        respond(
            400,
            json!({ "message": {
                "visibility_level": ["public is not allowed in a private group."]
            } }),
        )
    };
    let to = |visibility| {
        update(
            ReplicaRepository {
                visibility,
                ..fields("widgets")
            },
            &["visibility"],
        )
    };
    let replay = Replay::new([refused(), project(json!({}))]);
    let written = write_one(&replay, to(Visibility::Public)).await.unwrap();
    assert_eq!(written.dropped, ["visibility"]);
    let replay = Replay::new([refused()]);
    assert_eq!(
        write_one(&replay, to(Visibility::Private)).await,
        Err(Outcome::Validation {
            field: Some("visibility".into())
        })
    );
}

#[tokio::test]
async fn a_description_and_topics_are_one_edit_and_no_topics_clear_them() {
    let replay = Replay::new([project(json!({})), project(json!({}))]);
    let long = "é".repeat(2001);
    let described = ReplicaRepository {
        description: Some(long),
        topics: vec!["sync".into(), " ".into(), "Sync".into()],
        ..fields("widgets")
    };
    let results = gitlab(&replay)
        .write(vec![
            update(described, &["description", "topics"]),
            update(fields("widgets"), &["topics"]),
        ])
        .await;
    assert_eq!(
        results[0].as_ref().unwrap().degraded,
        ["description", "topics"]
    );
    assert_eq!(
        replay.body(0),
        json!({ "description": "é".repeat(2000), "topics": ["sync"] })
    );
    assert_eq!(replay.body(1), json!({ "topics": [] }));
    assert!(results[1].as_ref().unwrap().degraded.is_empty());
}

/// The replica as it is read before a write.
#[tokio::test]
async fn a_replica_reads_as_gitlab_stores_it() {
    let replay = Replay::new([project(json!({
        "visibility": "internal",
        "archived": true,
        "description": "Widgets",
        "topics": ["sync"],
    }))]);
    let read = gitlab(&replay)
        .read_copy(ReadCopy {
            kind: strait_sdk::model::ObjectKind::Repository,
            replica: widgets(),
            copy: None,
            parent: None,
        })
        .await
        .unwrap();
    assert_eq!(
        read,
        ReplicaObject::Repository(ReplicaRepository {
            visibility: Visibility::Internal,
            archived: Some(true),
            object_format: Some(ObjectFormat::Sha1),
            default_branch: Some("main".into()),
            description: Some("Widgets".into()),
            topics: vec!["sync".into()],
            path: Some(widgets().path),
            ..fields("widgets")
        })
    );

    // Found by its id, it says where it is: someone renamed it since its path was recorded.
    let replay = Replay::new([project(json!({ "path": "gears" }))]);
    let read = gitlab(&replay)
        .read_copy(ReadCopy {
            kind: strait_sdk::model::ObjectKind::Repository,
            replica: widgets(),
            copy: None,
            parent: None,
        })
        .await
        .unwrap();
    let ReplicaObject::Repository(read) = read else {
        panic!("{read:?}");
    };
    let path = read.path.unwrap();
    assert_eq!(
        (path.owner, path.name),
        (widgets().path.owner, "gears".to_string())
    );
}

/// GL-18, by the pinned rule.
#[tokio::test]
async fn a_name_gitlab_refuses_derives_a_path() {
    let connector = gitlab(&Replay::new([]));
    let derived = async |name: &str| {
        connector
            .derive_path(DerivePath { name: name.into() })
            .await
            .map(|derived| derived.name)
    };
    let cases = [
        // Taken as it is.
        ("widgets", "widgets"),
        ("Widgets.js_v2-beta", "Widgets.js_v2-beta"),
        ("blobs", "blobs"),
        // A run at either end goes.
        (".github", "github"),
        ("_site-", "site"),
        // A run becomes one, its first.
        ("a..b", "a.b"),
        ("a-_.b", "a-b"),
        ("a__b--c", "a_b-c"),
        ("a é b", "a-b"),
        // The endings of a Git path and a feed.
        ("dotfiles.git", "dotfiles-git"),
        ("news.Atom", "news-Atom"),
        // Reserved words, whatever their case.
        ("blob", "blob-repo"),
        ("tree", "tree-repo"),
        ("raw", "raw-repo"),
        ("refs", "refs-repo"),
        ("New", "New-repo"),
        (".wikis.", "wikis-repo"),
    ];
    for (name, path) in cases {
        assert_eq!(derived(name).await.as_deref(), Ok(path), "{name}");
        assert_eq!(
            derived(path).await.as_deref(),
            Ok(path),
            "{path} is one already"
        );
    }
    let long = format!("{}.{}", "a".repeat(254), "b".repeat(20));
    assert_eq!(derived(&long).await, Ok("a".repeat(254)));
    for name in ["", "...", "-", "é"] {
        assert_eq!(
            derived(name).await,
            Err(Outcome::Validation {
                field: Some("name".into())
            }),
            "{name:?}"
        );
    }
}

/// `strait replica delete` shows the page of the replica it is about to delete (CLI-21). No
/// page is a source's: this connector has none.
#[tokio::test]
async fn a_replicas_page_is_its_projects() {
    let gitlab = gitlab(&Replay::new([]));
    let page = async |owner: &str, name: &str| {
        let repository = ObjectPath::Repository {
            owner: owner.into(),
            name: name.into(),
        };
        gitlab.url_of(&repository).await
    };
    assert_eq!(
        page("acme/replicas", "wid gets").await.unwrap().as_str(),
        "https://gitlab.example/acme/replicas/wid%20gets"
    );
}

/// ENG-43: what a URL to a copied object is rewritten to. An account or a team has no page
/// here: a mention never links a destination account.
#[tokio::test]
async fn each_object_a_replica_holds_has_its_page() {
    let connector = gitlab(&Replay::new([]));
    let repository = || RepositoryPath {
        owner: "acme/replicas".into(),
        name: "widgets".into(),
    };
    let blob = |path: &str, revision, first_line, last_line| ObjectPath::Blob {
        repository: repository(),
        path: path.into(),
        revision: Some(revision),
        first_line,
        last_line,
    };
    let sha = "a5c3785ed8d6a35868bc169f07e40e889087fd2e";
    let cases = [
        (
            ObjectPath::Issue {
                repository: repository(),
                number: 4,
            },
            "issues/4",
        ),
        (
            ObjectPath::Comment {
                repository: repository(),
                number: 4,
                key: "88".into(),
            },
            "issues/4#note_88",
        ),
        (
            ObjectPath::Release {
                repository: repository(),
                tag: "release/1.1 #2".into(),
            },
            "releases/release%2F1.1%20%232",
        ),
        (
            ObjectPath::Commit {
                repository: repository(),
                sha: sha.into(),
            },
            "commit/a5c3785ed8d6a35868bc169f07e40e889087fd2e",
        ),
        (
            blob("feature/x/a b.rs", RevisionKind::Branch, Some(3), Some(5)),
            "blob/feature/x/a%20b.rs?ref_type=heads#L3-5",
        ),
        (
            blob("v1/a.rs", RevisionKind::Tag, Some(3), None),
            "blob/v1/a.rs?ref_type=tags#L3",
        ),
        (
            blob("a5c3785/a.rs", RevisionKind::Commit, None, None),
            "blob/a5c3785/a.rs",
        ),
        (
            ObjectPath::Tree {
                repository: repository(),
                path: "main/src".into(),
                revision: Some(RevisionKind::Branch),
            },
            "tree/main/src?ref_type=heads",
        ),
    ];
    for (object, page) in cases {
        let url = connector.url_of(&object).await.unwrap();
        assert_eq!(
            url.as_str(),
            format!("https://gitlab.example/acme/replicas/widgets/-/{page}")
        );
    }
    for object in [
        ObjectPath::Asset {
            repository: repository(),
            tag: "v1".into(),
            name: "a.zip".into(),
        },
        ObjectPath::Account {
            login: "octocat".into(),
        },
        ObjectPath::Team {
            organization: "octo".into(),
            team: "core".into(),
        },
    ] {
        assert!(connector.url_of(&object).await.is_err());
    }
}
