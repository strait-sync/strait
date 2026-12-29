// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What the forge can't host, and what it says about it: the object formats it creates,
//! the largest push it takes, and the size it reports of a source repository (GIT-25 to
//! GIT-27).

use std::path::Path;
use std::sync::Arc;

use strait_fake_forge::{FakeForge, Forge};
use strait_sdk::model::{ObjectFormat, Visibility};
use strait_sdk::protocol::{
    Action, Known, Namespace, NamespaceKind, Outcome, ReplicaObject, ReplicaRepository, WriteItem,
};
use strait_sdk::testing::start;
use strait_sdk::{Connector, ConnectorContext};

const BOT_TOKEN: &str = "fake-SENTINEL-bot-token";

fn acme() -> Namespace {
    Namespace {
        kind: NamespaceKind::Organization,
        login: "acme".into(),
    }
}

fn connector(forge: &Forge) -> Arc<dyn Connector> {
    start(
        FakeForge::new,
        ConnectorContext {
            instance: "fake".into(),
            url: forge.url().clone(),
            credential: "test".into(),
            credential_kind: "token".into(),
            engine: Default::default(),
            transport: forge.transport(BOT_TOKEN),
        },
    )
}

/// A forge with the organization `acme` and Strait's account `strait-bot`.
fn forge(root: &Path) -> Forge {
    let forge = Forge::new(root, || jiff::Timestamp::UNIX_EPOCH);
    forge.organization("acme");
    forge.user("strait-bot", BOT_TOKEN);
    forge
}

fn create(name: &str, format: ObjectFormat) -> WriteItem {
    WriteItem {
        action: Action::Create,
        replica: None,
        copy: None,
        parent: None,
        object: ReplicaObject::Repository(ReplicaRepository {
            path: None,
            namespace: Some(acme()),
            name: name.into(),
            visibility: Visibility::Private,
            archived: None,
            object_format: Some(format),
            default_branch: Some("main".into()),
            features_off: None,
            description: None,
            topics: Vec::new(),
        }),
        mask: Vec::new(),
    }
}

#[tokio::test]
async fn the_probe_reports_the_object_formats_and_the_push_limit() {
    let dir = tempfile::tempdir().unwrap();
    let forge = forge(dir.path());
    let probe = connector(&forge).probe(&acme()).await.unwrap();
    assert_eq!(
        probe.object_formats,
        [ObjectFormat::Sha1, ObjectFormat::Sha256]
    );
    assert_eq!(probe.push_size_limit, None);

    forge.set_sha1_only(true);
    forge.set_push_size_limit(Some(1 << 20));
    let probe = connector(&forge).probe(&acme()).await.unwrap();
    assert_eq!(probe.object_formats, [ObjectFormat::Sha1]);
    assert_eq!(
        probe.push_size_limit.map(|limit| limit.get()),
        Some(1 << 20)
    );
    // A limit its probe leaves out, as GitHub's.
    forge.hide_push_size_limit(true);
    let probe = connector(&forge).probe(&acme()).await.unwrap();
    assert_eq!(probe.push_size_limit, None);
}

/// GIT-25: a forge that creates SHA-1 repositories only refuses a SHA-256 one, as GitLab
/// without its feature flag does.
#[tokio::test]
async fn a_forge_without_sha256_refuses_a_sha256_replica() {
    let dir = tempfile::tempdir().unwrap();
    let forge = forge(dir.path());
    forge.set_sha1_only(true);
    let results = connector(&forge)
        .write(vec![
            create("new", ObjectFormat::Sha256),
            create("old", ObjectFormat::Sha1),
        ])
        .await;
    assert!(
        matches!(results[0], Err(Outcome::Validation { .. })),
        "{:?}",
        results[0]
    );
    assert!(results[1].is_ok(), "{:?}", results[1]);
    assert!(forge.get("acme", "new").is_none());
}

/// FJ-42: a create past the namespace's repository limit is `namespace_full`, as
/// Codeberg's past 100, and goes through once the namespace has room.
#[tokio::test]
async fn a_create_past_the_namespaces_limit_is_namespace_full() {
    let dir = tempfile::tempdir().unwrap();
    let forge = forge(dir.path());
    forge.set_namespace_repository_limit(Some(1));
    let results = connector(&forge)
        .write(vec![
            create("first", ObjectFormat::Sha1),
            create("second", ObjectFormat::Sha1),
        ])
        .await;
    assert!(results[0].is_ok(), "{:?}", results[0]);
    assert_eq!(results[1], Err(Outcome::NamespaceFull));
    assert!(forge.get("acme", "second").is_none());

    forge.set_namespace_repository_limit(Some(2));
    let results = connector(&forge)
        .write(vec![create("second", ObjectFormat::Sha1)])
        .await;
    assert!(results[0].is_ok(), "{:?}", results[0]);
}

/// GIT-26: the sweep reports the size the forge says a repository is, as GitHub's `size`,
/// and a repository in SHA-256 as such.
#[tokio::test]
async fn detect_reports_each_repositorys_size_and_object_format() {
    let dir = tempfile::tempdir().unwrap();
    let forge = forge(dir.path());
    forge.repository("acme", "widgets");
    forge.repository_in("acme", "hashed", ObjectFormat::Sha256);
    forge.set_size("acme", "widgets", Some(123_456));
    let detection = connector(&forge)
        .detect(&acme(), None, &Known::default())
        .await
        .unwrap();
    let swept: Vec<_> = detection
        .repositories
        .iter()
        .map(|swept| {
            (
                swept.repository.name.as_str(),
                swept.size,
                swept.repository.object_format,
            )
        })
        .collect();
    assert_eq!(
        swept,
        [
            ("hashed", None, ObjectFormat::Sha256),
            ("widgets", Some(123_456), ObjectFormat::Sha1),
        ]
    );
}

fn sh(dir: &Path, script: &str) -> std::process::Output {
    std::process::Command::new("sh")
        .arg("-ec")
        .arg(script)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .output()
        .unwrap()
}

/// GIT-27: a push bigger than the forge's push limit is refused with Git's own
/// `pack exceeds maximum allowed size`, as GitLab refuses it, and moves nothing, the
/// repository's last push included; a smaller one lands.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_over_the_push_limit_is_refused_for_its_size() {
    let dir = tempfile::tempdir().unwrap();
    let forge = Forge::serve(dir.path().join("forge"), || jiff::Timestamp::UNIX_EPOCH).await;
    forge.organization("acme");
    forge.user("strait-bot", BOT_TOKEN);
    forge.repository("acme", "widgets");
    forge.set_push_size_limit(Some(100_000));
    let mut remote = forge.url().join("git/acme/widgets.git").unwrap();
    remote.set_username("x").unwrap();
    remote.set_password(Some(BOT_TOKEN)).unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let setup = sh(
        &work,
        "git init -q -b main . && echo small > small && git add small && git commit -qm small
         git branch small
         head -c 300000 /dev/urandom > big && git add big && git commit -qm big",
    );
    assert!(setup.status.success(), "{setup:?}");
    let before = forge.get("acme", "widgets").unwrap().pushed_at;

    let refused = sh(&work, &format!("git push --porcelain {remote} main"));
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("pack exceeds maximum allowed size"),
        "{stderr}"
    );
    assert!(
        String::from_utf8_lossy(&refused.stdout).contains("[remote rejected]"),
        "{refused:?}"
    );
    assert_eq!(
        forge.get("acme", "widgets").unwrap().pushed_at,
        before,
        "a refused push isn't a push"
    );

    let landed = sh(&work, &format!("git push --porcelain {remote} small:main"));
    assert!(landed.status.success(), "{landed:?}");
    assert_eq!(
        forge.get("acme", "widgets").unwrap().pushed_at,
        Some(jiff::Timestamp::UNIX_EPOCH)
    );
}
