// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The forge's Git LFS server, which `git-lfs` downloads from and uploads to (GIT-21): its
//! batch API and its objects, under each repository's Git URL; an instance without one, as
//! Forgejo's `LFS_START_SERVER` off, which its probe reports (GIT-24, FJ-10); and a
//! repository whose LFS replica settings turned off (ENG-67).

use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use strait_fake_forge::{FakeForge, Forge, GIT};
use strait_sdk::protocol::{
    Action, Namespace, NamespaceKind, ReplicaKey, ReplicaObject, ReplicaSettings, RepositoryPath,
    WriteItem,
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

/// A forge served on the loopback interface, with the organization `acme`, its empty
/// repository `widgets`, and Strait's account `strait-bot`.
async fn forge(root: &Path) -> Forge {
    let forge = Forge::serve(root.join("forge"), || jiff::Timestamp::UNIX_EPOCH).await;
    forge.organization("acme");
    forge.user("strait-bot", BOT_TOKEN);
    forge.repository("acme", "widgets");
    forge
}

/// Runs a shell script in `dir` with a clean Git configuration and Strait's token as the
/// header `git-lfs` sends to the batch API of `acme/widgets`, and returns whether it
/// succeeded, with its output.
fn sh(dir: &Path, forge: &Forge, token: Option<&str>, script: &str) -> (bool, String) {
    let batch = format!("{}/info/lfs/objects/batch", widgets_url(forge));
    let mut command = std::process::Command::new("sh");
    command
        .arg("-ec")
        .arg(script)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "Ada")
        .env("GIT_AUTHOR_EMAIL", "ada@example.com")
        .env("GIT_COMMITTER_NAME", "Ada")
        .env("GIT_COMMITTER_EMAIL", "ada@example.com")
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "credential.helper")
        .env("GIT_CONFIG_VALUE_0", "")
        .env("GIT_CONFIG_KEY_1", format!("http.{batch}.extraHeader"))
        .env(
            "GIT_CONFIG_VALUE_1",
            token.map_or(String::from("X-Nothing: none"), |token| {
                format!("Authorization: Bearer {token}")
            }),
        );
    let output = command.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text)
}

/// A bare repository at `root/cache.git` holding one commit whose `model.bin` is `pointer`,
/// and that commit's id.
fn cache_with(root: &Path, forge: &Forge, pointer: &str) -> String {
    std::fs::write(root.join("pointer"), pointer).unwrap();
    let (ok, output) = sh(
        root,
        forge,
        None,
        "git init -q -b main work
         cp pointer work/model.bin
         git -C work add model.bin && git -C work commit -qm model
         git init -q --bare cache.git
         git -C cache.git fetch -q ../work main:main
         git -C cache.git rev-parse main",
    );
    assert!(ok, "{output}");
    output.trim().to_string()
}

fn widgets_url(forge: &Forge) -> String {
    format!("{}git/acme/widgets.git", forge.url())
}

/// GIT-21: an object a test adds to a repository is listed by the batch API and downloaded
/// by `git lfs fetch` with the account's token; without one, the forge answers `401`.
#[tokio::test(flavor = "multi_thread")]
async fn git_lfs_downloads_an_object_the_forge_holds() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let forge = forge(root).await;
    let pointer = forge.lfs_object("acme", "widgets", b"a model's weights\n");
    let tip = cache_with(root, &forge, &pointer);
    let fetch = format!(
        "echo {tip} | git -C cache.git lfs fetch --all {} --stdin",
        widgets_url(&forge)
    );

    let (ok, _) = sh(root, &forge, None, &fetch);
    assert!(!ok, "fetched without a token");
    let (ok, output) = sh(root, &forge, Some(BOT_TOKEN), &fetch);
    assert!(ok, "{output}");
    let oids = forge.lfs_objects("acme", "widgets");
    let oid = oids.first().unwrap();
    let stored = root
        .join("cache.git/lfs/objects")
        .join(&oid[..2])
        .join(&oid[2..4])
        .join(oid);
    assert_eq!(std::fs::read(stored).unwrap(), b"a model's weights\n");
    let downloads = forge
        .requests()
        .iter()
        .filter(|request| request.path.ends_with(&format!("/info/lfs/objects/{oid}")))
        .count();
    assert_eq!(downloads, 1);
}

/// GIT-21: `git lfs push` uploads an object the forge lacks, and a second push of it sends
/// only the batch request, which answers that the forge holds it.
#[tokio::test(flavor = "multi_thread")]
async fn git_lfs_uploads_an_object_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let forge = forge(root).await;
    let content = b"a texture\n";
    // The object exists on another forge's repository, and in the cache.
    let source = Forge::new(root.join("other"), || jiff::Timestamp::UNIX_EPOCH);
    source.organization("acme");
    source.repository("acme", "widgets");
    let pointer = source.lfs_object("acme", "widgets", content);
    let oid = source.lfs_objects("acme", "widgets").pop_first().unwrap();
    cache_with(root, &forge, &pointer);
    let held = root
        .join("cache.git/lfs/objects")
        .join(&oid[..2])
        .join(&oid[2..4]);
    std::fs::create_dir_all(&held).unwrap();
    std::fs::write(held.join(&oid), content).unwrap();

    let push = format!(
        "echo {oid} | git -C cache.git -c lfs.locksverify=false lfs push --object-id {} --stdin",
        widgets_url(&forge)
    );
    let (ok, output) = sh(root, &forge, Some(BOT_TOKEN), &push);
    assert!(ok, "{output}");
    assert_eq!(forge.lfs_objects("acme", "widgets"), [oid.clone()].into());
    let (ok, output) = sh(root, &forge, Some(BOT_TOKEN), &push);
    assert!(ok, "{output}");
    let uploads = forge
        .requests()
        .iter()
        .filter(|request| request.method == http::Method::PUT)
        .count();
    assert_eq!(uploads, 1, "uploaded again");
}

/// The batch API by itself: a download of an object the forge lacks is that object's
/// `404`, an upload of one it holds asks for nothing, and an upload whose bytes aren't the
/// object's is refused.
#[tokio::test]
async fn the_batch_api_answers_per_object_and_an_upload_must_match_its_oid() {
    let dir = tempfile::tempdir().unwrap();
    let forge = Forge::new(dir.path(), || jiff::Timestamp::UNIX_EPOCH);
    forge.organization("acme");
    forge.user("strait-bot", BOT_TOKEN);
    forge.repository("acme", "widgets");
    forge.lfs_object("acme", "widgets", b"held\n");
    let held = forge.lfs_objects("acme", "widgets").pop_first().unwrap();
    let missing = "b".repeat(64);
    let base = format!("{}git/acme/widgets.git/info/lfs/objects", forge.url());
    let send = |method: &str, url: String, body: Vec<u8>| {
        let transport = forge.transport(BOT_TOKEN);
        let mut request = http::Request::builder()
            .method(method)
            .uri(url)
            .header("content-type", "application/vnd.git-lfs+json")
            .body(Bytes::from(body))
            .unwrap();
        request.extensions_mut().insert(GIT);
        async move {
            strait_sdk::transport::send(&transport, request)
                .await
                .unwrap()
        }
    };
    let batch = |operation: &str| {
        serde_json::to_vec(&serde_json::json!({
            "operation": operation,
            "transfers": ["basic"],
            "objects": [{ "oid": held, "size": 5 }, { "oid": missing, "size": 7 }],
        }))
        .unwrap()
    };

    let answer = send("POST", format!("{base}/batch"), batch("download")).await;
    assert_eq!(answer.status(), 200);
    let answer: serde_json::Value = serde_json::from_slice(answer.body()).unwrap();
    let objects = answer["objects"].as_array().unwrap();
    assert!(objects[0]["actions"]["download"]["href"].is_string());
    assert_eq!(objects[1]["error"]["code"], 404);

    let answer = send("POST", format!("{base}/batch"), batch("upload")).await;
    let answer: serde_json::Value = serde_json::from_slice(answer.body()).unwrap();
    let objects = answer["objects"].as_array().unwrap();
    assert!(
        objects[0].get("actions").is_none(),
        "held: nothing to upload"
    );
    assert!(objects[1]["actions"]["upload"]["href"].is_string());

    let upload = &objects[1]["actions"]["upload"];
    let authorization = upload["header"]["Authorization"].as_str().unwrap();
    assert!(authorization.starts_with("Basic "), "{authorization}");

    let wrong = send("PUT", format!("{base}/{missing}"), b"not it\n".to_vec()).await;
    assert_eq!(wrong.status(), 422);
    assert_eq!(forge.lfs_objects("acme", "widgets"), [held].into());
}

/// GIT-24, FJ-10: an instance runs its LFS server unless a test turns it off, as
/// `LFS_START_SERVER`; its probe reports which, and without one every LFS request is `404`.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_without_an_lfs_server_says_so_and_serves_none() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let forge = forge(root).await;
    let pointer = forge.lfs_object("acme", "widgets", b"weights\n");
    let tip = cache_with(root, &forge, &pointer);
    assert_eq!(
        connector(&forge).probe(&acme()).await.unwrap().lfs,
        Some(true)
    );

    forge.set_lfs_server(false);
    assert_eq!(
        connector(&forge).probe(&acme()).await.unwrap().lfs,
        Some(false)
    );
    let fetch = format!(
        "echo {tip} | git -C cache.git lfs fetch --all {} --stdin",
        widgets_url(&forge)
    );
    let (ok, _) = sh(root, &forge, Some(BOT_TOKEN), &fetch);
    assert!(!ok, "fetched from an instance without an LFS server");
}

/// ENG-67: replica settings with LFS off switch the repository's LFS off, and its LFS
/// requests are `404` from then on; settings without it leave LFS on.
#[tokio::test(flavor = "multi_thread")]
async fn replica_settings_turn_a_repositorys_lfs_off() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let forge = forge(root).await;
    let replica = forge.get("acme", "widgets").unwrap();
    let settings = |lfs_off| WriteItem {
        action: Action::Update,
        replica: Some(ReplicaKey {
            key: replica.id.to_string(),
            path: RepositoryPath {
                owner: "acme".into(),
                name: "widgets".into(),
            },
        }),
        copy: None,
        parent: None,
        object: ReplicaObject::ReplicaSettings(ReplicaSettings {
            features_off: true,
            signpost: None,
            forking_off: None,
            protected_branch: None,
            issue_tracker: None,
            lfs_off,
        }),
        mask: Vec::new(),
    };
    let written = connector(&forge).write(vec![settings(None)]).await;
    assert!(written[0].is_ok(), "{written:?}");
    assert!(!forge.get("acme", "widgets").unwrap().lfs_off);

    let written = connector(&forge).write(vec![settings(Some(true))]).await;
    assert!(written[0].is_ok(), "{written:?}");
    assert!(forge.get("acme", "widgets").unwrap().lfs_off);
    let pointer = forge.lfs_object("acme", "widgets", b"weights\n");
    let tip = cache_with(root, &forge, &pointer);
    let fetch = format!(
        "echo {tip} | git -C cache.git lfs fetch --all {} --stdin",
        widgets_url(&forge)
    );
    let (ok, _) = sh(root, &forge, Some(BOT_TOKEN), &fetch);
    assert!(!ok, "fetched from a repository whose LFS is off");
}
