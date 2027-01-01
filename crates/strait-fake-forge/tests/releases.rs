// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Releases and their assets through the example connector, in process: detected by their
//! count and newest update, listed whole with their assets, an asset's bytes downloaded from
//! another origin than the forge's, and written by their copies' ids.

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::Request;
use jiff::Timestamp;
use strait_fake_forge::{API, FakeForge, Forge};
use strait_sdk::model::{AssetKind, ObjectKind, Origin, Release, Snapshot};
use strait_sdk::protocol::{
    Action, BlobSource, BlobUpload, CapabilityReason, CopyKey, KindFields, Known, List, Namespace,
    NamespaceKind, Outcome, ReadCopy, ReplicaAsset, ReplicaKey, ReplicaObject, ReplicaRelease,
    RepositoryPath, TextLimit, TextUnit, WriteItem, Written,
};
use strait_sdk::testing::{start, start_here};
use strait_sdk::transport::send;
use strait_sdk::{Connector, ConnectorContext};

const ADA_TOKEN: &str = "fake-SENTINEL-ada-token";

struct World {
    dir: tempfile::TempDir,
    forge: Forge,
    time: Arc<Mutex<Timestamp>>,
}

impl World {
    /// A forge with the organization `acme`, the user `ada` and acme's `widgets`, which holds
    /// the tag `v1.0`.
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let time = Arc::new(Mutex::new(Timestamp::UNIX_EPOCH));
        let clock = time.clone();
        let forge = Forge::new(dir.path(), move || *clock.lock().unwrap());
        forge.organization("acme");
        forge.user("ada", ADA_TOKEN);
        forge.repository("acme", "widgets");
        let world = World { dir, forge, time };
        world.tag("v1.0");
        world
    }

    /// Tags a commit of its own on `widgets`, straight in its bare repository.
    fn tag(&self, name: &str) {
        let script = format!(
            "git update-ref refs/tags/{name} \
             $(git commit-tree -m one $(git hash-object -t tree -w --stdin </dev/null))"
        );
        let who = ["AUTHOR", "COMMITTER"].into_iter().flat_map(|who| {
            [
                (format!("GIT_{who}_NAME"), "ada"),
                (format!("GIT_{who}_EMAIL"), "ada@example.org"),
            ]
        });
        let tagged = std::process::Command::new("sh")
            .args(["-c", &script])
            .current_dir(self.dir.path().join("acme/widgets.git"))
            .envs(who)
            .status()
            .unwrap();
        assert!(tagged.success());
    }

    fn set_time(&self, to: &str) {
        *self.time.lock().unwrap() = to.parse().unwrap();
    }

    fn context(&self) -> ConnectorContext {
        ConnectorContext {
            instance: "fake".into(),
            url: self.forge.url().clone(),
            credential: "test".into(),
            credential_kind: "token".into(),
            engine: Default::default(),
            transport: self.forge.transport(ADA_TOKEN),
        }
    }

    fn connector(&self) -> Arc<dyn Connector> {
        start(FakeForge::new, self.context())
    }

    fn replica(&self) -> ReplicaKey {
        ReplicaKey {
            key: self.forge.get("acme", "widgets").unwrap().id.to_string(),
            path: path(),
        }
    }

    async fn list(&self) -> Vec<Release> {
        let listed = self
            .connector()
            .list(List {
                kind: ObjectKind::Release,
                repository: Origin {
                    instance: "fake".into(),
                    kind: ObjectKind::Repository,
                    key: self.replica().key,
                },
                path: path(),
                cursor: None,
                issues: Vec::new(),
            })
            .await
            .unwrap();
        assert_eq!(listed.incomplete, []);
        listed
            .snapshots
            .into_iter()
            .map(|snapshot| match snapshot {
                Snapshot::Release(release) => release,
                other => panic!("a release, not {other:?}"),
            })
            .collect()
    }

    async fn write(
        &self,
        connector: &Arc<dyn Connector>,
        item: WriteItem,
    ) -> Result<Written, Outcome> {
        connector.write(vec![item]).await.remove(0)
    }

    fn item(&self, action: Action, object: ReplicaObject, fields: &[&str]) -> WriteItem {
        WriteItem {
            action,
            replica: Some(self.replica()),
            copy: None,
            parent: None,
            mask: mask(fields),
            object,
        }
    }

    /// Writes the release `v1.0`, and returns its copy.
    async fn written_release(&self, connector: &Arc<dyn Connector>) -> CopyKey {
        let object = ReplicaObject::Release(release());
        let item = self.item(Action::Create, object, &["name", "body", "prerelease"]);
        self.write(connector, item).await.unwrap().copy.unwrap()
    }

    fn upload(&self, parent: &CopyKey, asset: ReplicaAsset, content: &[u8]) -> BlobUpload {
        BlobUpload {
            replica: self.replica(),
            parent: Some(parent.clone()),
            object: ReplicaObject::Asset(asset),
            mask: mask(&["name"]),
            blob: self.forge.hold_blob(content),
            resume: None,
        }
    }
}

fn path() -> RepositoryPath {
    RepositoryPath {
        owner: "acme".into(),
        name: "widgets".into(),
    }
}

fn acme() -> Namespace {
    Namespace {
        kind: NamespaceKind::Organization,
        login: "acme".into(),
    }
}

fn mask(fields: &[&str]) -> Vec<String> {
    fields.iter().map(|field| field.to_string()).collect()
}

fn release() -> ReplicaRelease {
    ReplicaRelease {
        tag: "v1.0".into(),
        name: "One".into(),
        body: "Notes".into(),
        prerelease: true,
        latest: None,
        published_at: None,
    }
}

fn asset(name: &str) -> ReplicaAsset {
    ReplicaAsset {
        name: name.into(),
        label: None,
        url: None,
    }
}

fn refused(field: &str) -> Outcome {
    Outcome::Validation {
        field: Some(field.into()),
    }
}

#[tokio::test]
async fn a_release_is_listed_with_its_assets_and_the_latest_is_said() {
    let world = World::new();
    world.set_time("2026-01-01T00:00:00Z");
    let old = world.forge.create_release("acme", "widgets", "ada", "v1.0");
    let asset = world
        .forge
        .add_asset("acme", "widgets", old, "app.tar.gz", b"bytes");
    world.forge.edit_release("acme", "widgets", old, |release| {
        release.body = Some("Notes".into());
        release.assets[0].label = Some("Linux build".into());
    });
    world.set_time("2026-01-02T00:00:00Z");
    let next = world.forge.create_release("acme", "widgets", "ada", "v2.0");
    let edit = |release: &mut strait_fake_forge::api::Release| release.prerelease = true;
    world.forge.edit_release("acme", "widgets", next, edit);

    let releases = world.list().await;
    assert_eq!(releases.len(), 2);
    let [next, old] = [&releases[0], &releases[1]];
    assert_eq!((next.tag.as_str(), next.latest), ("refs/tags/v2.0", false));
    assert_eq!((old.tag.as_str(), old.latest), ("refs/tags/v1.0", true));
    assert_eq!(old.author.login, "ada");
    assert_eq!(
        old.published_at,
        Some("2026-01-01T00:00:00Z".parse().unwrap())
    );
    let [held] = &old.assets[..] else {
        panic!("one asset, not {:?}", old.assets);
    };
    assert_eq!(held.origin.key, asset.to_string());
    assert_eq!((held.kind, held.size), (AssetKind::File, Some(5)));
    assert_eq!(held.label.as_deref(), Some("Linux build"));
    assert!(
        held.digest
            .as_deref()
            .is_some_and(|digest| digest.len() == 64)
    );
}

#[tokio::test]
async fn a_draft_is_dated_nothing_and_shown_to_an_account_with_push_alone() {
    let world = World::new();
    let id = world.forge.create_release("acme", "widgets", "ada", "v1.0");
    let edit = |release: &mut strait_fake_forge::api::Release| release.draft = true;
    world.forge.edit_release("acme", "widgets", id, edit);
    let releases = world.list().await;
    let draft = &releases[0];
    assert!(draft.draft && !draft.latest);
    assert_eq!(draft.published_at, None);

    world.forge.set_permissions("acme", "widgets", false, false);
    assert_eq!(world.list().await, []);
}

#[tokio::test]
async fn a_release_or_an_asset_changed_flags_its_repository() {
    let world = World::new();
    let connector = world.connector();
    let flagged = async |cursor| {
        let detected = connector.detect(&acme(), cursor, &Known::default()).await;
        let detected = detected.unwrap();
        let mut kinds = detected.changed.iter().map(|changed| changed.kind);
        (
            kinds.any(|kind| kind == ObjectKind::Release),
            detected.cursor,
        )
    };
    world.set_time("2026-01-01T00:00:00Z");
    let (none, cursor) = flagged(None).await;
    assert!(!none);
    let id = world.forge.create_release("acme", "widgets", "ada", "v1.0");
    world.set_time("2026-01-02T00:00:00Z");
    let (created, cursor) = flagged(Some(&cursor)).await;
    assert!(created);
    let (unchanged, cursor) = flagged(Some(&cursor)).await;
    assert!(!unchanged);
    world.set_time("2026-01-03T00:00:00Z");
    world.forge.add_asset("acme", "widgets", id, "a", b"a");
    let (added, _) = flagged(Some(&cursor)).await;
    assert!(added);
}

#[tokio::test]
async fn an_asset_is_downloaded_from_another_origin_which_refuses_the_forges_credential() {
    let world = World::new();
    let connector = world.connector();
    let id = world.forge.create_release("acme", "widgets", "ada", "v1.0");
    let asset = world.forge.add_asset("acme", "widgets", id, "a", b"bytes");
    let source = BlobSource {
        origin: Origin {
            instance: "fake".into(),
            kind: ObjectKind::Asset,
            key: asset.to_string(),
        },
        path: path(),
        embedded_in: None,
    };
    let download = connector.blob_source(source).await.unwrap();
    assert_eq!(download.bucket, API.0);
    let get = async |url: &str, credential: Option<&str>| {
        let mut request = Request::get(url).body(Bytes::new()).unwrap();
        request.extensions_mut().insert(API);
        if let Some(credential) = credential {
            let headers = request.headers_mut();
            headers.insert("authorization", credential.parse().unwrap());
        }
        let transport = world.forge.transport(ADA_TOKEN);
        send(&transport, request).await.unwrap()
    };
    let redirect = get(&download.url, None).await;
    assert_eq!(redirect.status(), 302);
    let signed = redirect.headers()["location"].to_str().unwrap();
    assert!(signed.starts_with(world.forge.storage_url().as_str()));
    assert_ne!(world.forge.storage_url().host(), world.forge.url().host());
    assert_eq!(get(signed, None).await.body(), &b"bytes"[..]);
    assert_eq!(get(signed, Some("Bearer leaked")).await.status(), 400);
}

/// As GitLab refuses one, and by the limit an issue's title has (#138).
#[tokio::test]
async fn a_release_title_past_the_forges_limit_is_refused_or_kept_cut() {
    let world = World::new();
    world.forge.set_title_limit(Some(TextLimit {
        max: 4.try_into().unwrap(),
        unit: TextUnit::CodePoints,
    }));
    let connector = world.connector();
    let titled = |action, name: &str| {
        let object = ReplicaObject::Release(ReplicaRelease {
            name: name.into(),
            ..release()
        });
        world.item(action, object, &["name"])
    };
    let past = world.write(
        &connector,
        titled(Action::Create, "\u{1f600}\u{1f600}\u{1f600}\u{1f600}!"),
    );
    assert_eq!(past.await, Err(refused("name")));
    assert_eq!(world.forge.releases("acme", "widgets"), []);

    let whole = "\u{1f600}\u{1f600}\u{1f600}\u{1f600}";
    let written = world.write(&connector, titled(Action::Create, whole));
    let copy = written.await.unwrap().copy;
    let edit = WriteItem {
        copy,
        ..titled(Action::Update, "Fiver")
    };
    assert!(matches!(
        world.write(&connector, edit.clone()).await,
        Err(Outcome::Validation { .. })
    ));
    let held = || world.forge.releases("acme", "widgets").remove(0).name;
    assert_eq!(held().as_deref(), Some(whole));

    // As Forgejo keeps one: cut, which only the read back tells.
    world.forge.cut_titles();
    let written = world.write(&connector, edit).await.unwrap();
    assert_eq!(written.degraded, ["name"]);
    assert_eq!(held().as_deref(), Some("Fiv…"));
}

#[tokio::test]
async fn a_release_is_created_on_a_tag_the_replica_holds_edited_read_and_deleted() {
    let world = World::new();
    let connector = world.connector();
    let create = |tag: &str| {
        let release = ReplicaRelease {
            tag: tag.into(),
            published_at: Some(Timestamp::UNIX_EPOCH),
            ..release()
        };
        let object = ReplicaObject::Release(release);
        world.item(Action::Create, object, &["name", "body", "prerelease"])
    };
    assert_eq!(
        world.write(&connector, create("v9.9")).await,
        Err(refused("tag"))
    );
    world.set_time("2026-01-01T00:00:00Z");
    let written = world.write(&connector, create("v1.0")).await.unwrap();
    assert_eq!(written.degraded, Vec::<String>::new());
    let copy = written.copy.unwrap();
    let held = &world.forge.releases("acme", "widgets")[0];
    assert_eq!(held.name.as_deref(), Some("One"));
    assert!(held.prerelease && !held.draft && !held.latest);
    // A date the mask doesn't name isn't sent.
    assert_eq!(
        held.published_at,
        Some("2026-01-01T00:00:00Z".parse().unwrap())
    );

    let object = ReplicaObject::Release(ReplicaRelease {
        body: "Edited".into(),
        prerelease: false,
        ..release()
    });
    let mut edit = world.item(Action::Update, object.clone(), &["body", "prerelease"]);
    edit.copy = Some(copy.clone());
    world.write(&connector, edit).await.unwrap();
    let read = connector
        .read_copy(ReadCopy {
            replica: world.replica(),
            kind: ObjectKind::Release,
            copy: Some(copy.clone()),
            parent: None,
        })
        .await
        .unwrap();
    let ReplicaObject::Release(read) = read else {
        panic!("a release, not {read:?}");
    };
    assert_eq!((read.name.as_str(), read.body.as_str()), ("One", "Edited"));
    assert_eq!(read.latest, Some(true));

    let mut delete = world.item(Action::Delete, object, &[]);
    delete.copy = Some(copy);
    world.write(&connector, delete.clone()).await.unwrap();
    assert_eq!(world.forge.releases("acme", "widgets"), []);
    assert_eq!(
        world.write(&connector, delete).await,
        Err(Outcome::NotFound)
    );
}

#[tokio::test]
async fn an_asset_is_uploaded_to_its_release_renamed_read_and_deleted() {
    let world = World::new();
    let connector = world.connector();
    let parent = world.written_release(&connector).await;
    let upload = world.upload(&parent, asset("app.tar.gz"), b"bytes");
    let written = connector.blob_upload(upload).await.unwrap();
    let copy = written.copy.unwrap();
    let held = || world.forge.releases("acme", "widgets")[0].assets.clone();
    assert_eq!(held()[0].name, "app.tar.gz");
    let content = world.forge.asset_content(held()[0].id).unwrap();
    assert_eq!(&content[..], b"bytes");

    let object = ReplicaObject::Asset(asset("renamed.tar.gz"));
    let mut edit = world.item(Action::Update, object.clone(), &["name"]);
    edit.copy = Some(copy.clone());
    edit.parent = Some(parent.clone());
    let edited = world.write(&connector, edit).await.unwrap();
    assert_ne!(edited.fingerprint, written.fingerprint);
    let read = ReadCopy {
        replica: world.replica(),
        kind: ObjectKind::Asset,
        copy: Some(copy.clone()),
        parent: Some(parent.clone()),
    };
    assert_eq!(connector.read_copy(read.clone()).await, Ok(object.clone()));

    let mut delete = world.item(Action::Delete, object, &[]);
    delete.copy = Some(copy);
    delete.parent = Some(parent);
    world.write(&connector, delete).await.unwrap();
    assert_eq!(held(), []);
    assert_eq!(connector.read_copy(read).await, Err(Outcome::NotFound));
}

#[tokio::test]
async fn an_asset_too_big_of_a_refused_type_or_under_a_taken_name_is_refused_for_it() {
    let world = World::new();
    let connector = world.connector();
    let parent = world.written_release(&connector).await;
    world.forge.set_asset_size_limit(Some(4));
    world.forge.refuse_asset_types(&[".exe"]);
    let probe = connector.probe(&acme()).await.unwrap();
    assert_eq!(probe.asset_size_limit.map(u64::from), Some(4));
    world.forge.hide_asset_size_limit(true);
    let probe = connector.probe(&acme()).await.unwrap();
    assert_eq!(probe.asset_size_limit, None);
    let upload = async |name: &str, content: &[u8]| {
        let upload = world.upload(&parent, asset(name), content);
        connector.blob_upload(upload).await.map(|_| ())
    };
    assert_eq!(upload("big", b"12345").await, Err(refused("size")));
    assert_eq!(upload("a.exe", b"1").await, Err(refused("content_type")));
    assert_eq!(upload("a", b"1234").await, Ok(()));
    assert_eq!(upload("a", b"1").await, Err(refused("name")));
}

#[tokio::test]
async fn each_variant_says_what_it_renders_and_what_it_cant_date() {
    let world = World::new();
    let kind_fields = |kind, field: &str| KindFields {
        kind,
        fields: mask(&[field]),
    };
    let probe = world.connector().probe(&acme()).await.unwrap();
    let dated = kind_fields(ObjectKind::Release, "published_at");
    assert!(probe.degraded.contains(&dated));
    assert_eq!(probe.rendered, [kind_fields(ObjectKind::Asset, "label")]);

    let numbering = start_here(FakeForge::numbering, world.context());
    let probe = numbering.probe(&acme()).await.unwrap();
    assert!(!probe.degraded.contains(&dated));
    let rendered = kind_fields(ObjectKind::Release, "prerelease");
    assert_eq!(probe.rendered, [rendered]);
}

#[tokio::test]
async fn a_forge_that_takes_links_alone_says_so_and_links_an_asset_to_its_source() {
    let world = World::new();
    let connector = start_here(FakeForge::numbering, world.context());
    world.forge.set_asset_links_only(true);
    let probe = connector.probe(&acme()).await.unwrap();
    let lowered = probe
        .lower
        .iter()
        .find(|lower| lower.capability == "asset.bytes")
        .map(|lower| lower.reason);
    assert_eq!(lowered, Some(CapabilityReason::Version));

    let parent = world.written_release(&connector).await;
    let upload = world.upload(&parent, asset("a"), b"1");
    assert_eq!(
        connector.blob_upload(upload).await,
        Err(Outcome::Validation { field: None })
    );
    let target = "https://source.example/acme/widgets/releases/download/v1.0/a";
    let link = ReplicaAsset {
        label: Some("Build".into()),
        url: Some(target.into()),
        ..asset("a")
    };
    let object = ReplicaObject::Asset(link);
    let mut item = world.item(Action::Create, object, &["name", "label", "url"]);
    item.parent = Some(parent);
    let written = world.write(&connector, item).await.unwrap();
    assert_eq!(written.degraded, Vec::<String>::new());
    let held = &world.forge.releases("acme", "widgets")[0].assets[0];
    assert_eq!(held.url.as_deref(), Some(target));
    assert_eq!(held.label.as_deref(), Some("Build"));
}
