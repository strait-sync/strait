// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! `find` through the example connector, in process: what Strait's account wrote since a time,
//! what carries a marker, and the repositories nothing proves are replicas; and the uploads
//! that landed though their answer never came (ENG-83, ENG-85, PROTO-26).

use std::sync::{Arc, Mutex};

use jiff::{SignedDuration, Timestamp};
use strait_fake_forge::{FakeForge, Forge};
use strait_sdk::marker;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{
    Account, Action, BlobUpload, CandidatesFound, CopyKey, Find, FindFilter, Namespace,
    NamespaceKind, Outcome, PendingUpload, ReplicaAsset, ReplicaAttachment, ReplicaComment,
    ReplicaIssue, ReplicaKey, ReplicaLabel, ReplicaObject, ReplicaRepository, ReportReason,
    RepositoryPath, WriteItem, Written,
};
use strait_sdk::testing::start;
use strait_sdk::{Connector, ConnectorContext};

const BOT_TOKEN: &str = "fake-SENTINEL-bot-token";
const ADA_TOKEN: &str = "fake-SENTINEL-ada-token";

struct World {
    dir: tempfile::TempDir,
    forge: Forge,
    clock: Arc<Mutex<Timestamp>>,
}

impl World {
    /// The organization `replicas`, which `strait-bot` owns and `ada` too, and its `widgets`,
    /// which the bot created an hour ago.
    async fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(Mutex::new("2026-12-01T09:00:00Z".parse().unwrap()));
        let time = clock.clone();
        let forge = Forge::new(dir.path(), move || *time.lock().unwrap());
        forge.organization("replicas");
        forge.user("strait-bot", BOT_TOKEN);
        forge.user("ada", ADA_TOKEN);
        forge.set_owner("replicas", "strait-bot", true);
        forge.set_owner("replicas", "ada", true);
        let world = World { dir, forge, clock };
        world.create(BOT_TOKEN, "replicas", "widgets").await;
        world.pass(SignedDuration::from_hours(1));
        world
    }

    fn pass(&self, time: SignedDuration) {
        *self.clock.lock().unwrap() += time;
    }

    fn now(&self) -> Timestamp {
        *self.clock.lock().unwrap()
    }

    fn connector(&self, token: &str) -> Arc<dyn Connector> {
        start(FakeForge::new, self.context(token))
    }

    fn context(&self, token: &str) -> ConnectorContext {
        ConnectorContext {
            instance: "fake".into(),
            url: self.forge.url().clone(),
            credential: "test".into(),
            credential_kind: "token".into(),
            engine: Default::default(),
            transport: self.forge.transport(token),
        }
    }

    async fn write(&self, token: &str, item: WriteItem) -> Written {
        let mut written = self.connector(token).write(vec![item]).await;
        written.remove(0).unwrap()
    }

    async fn create(&self, token: &str, owner: &str, name: &str) {
        let kind = match owner {
            "replicas" => NamespaceKind::Organization,
            _ => NamespaceKind::User,
        };
        let object = ReplicaObject::Repository(ReplicaRepository {
            path: None,
            namespace: Some(namespace(kind, owner)),
            name: name.into(),
            visibility: strait_sdk::model::Visibility::Private,
            archived: None,
            object_format: Some(strait_sdk::model::ObjectFormat::Sha1),
            default_branch: None,
            features_off: None,
            description: None,
            topics: Vec::new(),
        });
        let mut item = create(None, object, &[]);
        item.replica = None;
        self.write(token, item).await;
    }

    /// Pushes the marker of the source repository `key` to `owner/name`.
    fn mark(&self, owner: &str, name: &str, key: &str) {
        let marker = marker::encode(&origin(ObjectKind::Repository, key));
        let script = format!(
            "git update-ref {} $(git commit-tree -m '{marker}' \
             $(git hash-object -t tree -w --stdin </dev/null))",
            marker::REPLICA_REF,
        );
        let who = ["AUTHOR", "COMMITTER"].into_iter().flat_map(|who| {
            [
                (format!("GIT_{who}_NAME"), "strait"),
                (format!("GIT_{who}_EMAIL"), "strait@example.org"),
            ]
        });
        let marked = std::process::Command::new("sh")
            .args(["-c", &script])
            .current_dir(self.dir.path().join(format!("{owner}/{name}.git")))
            .envs(who)
            .status()
            .unwrap();
        assert!(marked.success());
    }

    /// A release of `widgets` by the bot, on a tag of its own.
    fn release(&self) -> CopyKey {
        self.mark("replicas", "widgets", "4242");
        let tagged = std::process::Command::new("git")
            .args(["update-ref", "refs/tags/v1", marker::REPLICA_REF])
            .current_dir(self.dir.path().join("replicas/widgets.git"))
            .status()
            .unwrap();
        assert!(tagged.success());
        let release = self
            .forge
            .create_release("replicas", "widgets", "strait-bot", "v1");
        CopyKey {
            key: release.to_string(),
            number: None,
        }
    }

    async fn issue(&self, token: &str, body: &str) -> CopyKey {
        let issue = ReplicaObject::Issue(ReplicaIssue {
            title: "One".into(),
            body: body.into(),
            state: strait_sdk::model::IssueState::Open,
            locked: false,
            lock_reason: None,
            labels: Vec::new(),
            milestone: None,
            number: None,
            created_at: None,
        });
        let item = create(Some(self.replica("widgets")), issue, &["title", "body"]);
        self.write(token, item).await.copy.unwrap()
    }

    async fn comment(&self, issue: &CopyKey, body: &str) -> CopyKey {
        let comment = ReplicaObject::Comment(ReplicaComment {
            body: body.into(),
            created_at: None,
        });
        let mut item = create(Some(self.replica("widgets")), comment, &["body"]);
        item.parent = Some(issue.clone());
        self.write(BOT_TOKEN, item).await.copy.unwrap()
    }

    fn replica(&self, name: &str) -> ReplicaKey {
        ReplicaKey {
            key: self.forge.get("replicas", name).unwrap().id.to_string(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: name.into(),
            },
        }
    }

    /// What the bot's connector finds in `replicas`.
    async fn find(&self, kind: ObjectKind, filter: FindFilter) -> Result<CandidatesFound, Outcome> {
        self.find_in(
            namespace(NamespaceKind::Organization, "replicas"),
            kind,
            filter,
        )
        .await
    }

    async fn find_in(
        &self,
        namespace: Namespace,
        kind: ObjectKind,
        filter: FindFilter,
    ) -> Result<CandidatesFound, Outcome> {
        let bot = Account {
            id: self.forge.id("strait-bot"),
            login: "strait-bot".into(),
        };
        self.connector(BOT_TOKEN)
            .find(Find {
                kind,
                namespace,
                replica: None,
                accounts: vec![bot],
                filter,
            })
            .await
    }

    /// The copies the bot created since `since`, with their origins' keys.
    async fn created(&self, kind: ObjectKind, since: Timestamp) -> Vec<(String, String)> {
        let filter = FindFilter::CreatedBySelfSince { since };
        copies(self.find(kind, filter).await.unwrap())
    }
}

fn copies(found: CandidatesFound) -> Vec<(String, String)> {
    let key = |one: strait_sdk::protocol::Candidate| {
        let origin = one.origin.map(|origin| origin.key);
        (one.copy.unwrap().key, origin.unwrap_or_default())
    };
    found.candidates.into_iter().map(key).collect()
}

fn namespace(kind: NamespaceKind, login: &str) -> Namespace {
    Namespace {
        kind,
        login: login.into(),
    }
}

fn origin(kind: ObjectKind, key: &str) -> Origin {
    Origin {
        instance: "github".into(),
        kind,
        key: key.into(),
    }
}

/// A body as Strait writes it for the object `key`.
fn body(kind: ObjectKind, key: &str) -> String {
    let marker = marker::comment(&origin(kind, key));
    let opening = marker::HEADER_OPENING;
    format!("{opening}\n{marker}\nada on GitHub\n<!-- /strait -->\n\nText.")
}

fn create(replica: Option<ReplicaKey>, object: ReplicaObject, mask: &[&str]) -> WriteItem {
    WriteItem {
        action: Action::Create,
        replica,
        copy: None,
        parent: None,
        mask: mask.iter().map(|field| field.to_string()).collect(),
        object,
    }
}

#[tokio::test]
async fn what_strait_s_account_created_since_a_time_is_found_by_its_marker() {
    let world = World::new().await;
    let first = world.issue(BOT_TOKEN, &body(ObjectKind::Issue, "1")).await;
    world
        .comment(&first, &body(ObjectKind::Comment, "10"))
        .await;
    world.pass(SignedDuration::from_mins(1));
    let since = world.now();
    let second = world.issue(BOT_TOKEN, &body(ObjectKind::Issue, "2")).await;
    // Someone else's, the marker copied; and one of the account's own that has none.
    world.issue(ADA_TOKEN, &body(ObjectKind::Issue, "3")).await;
    world.issue(BOT_TOKEN, "Text.").await;
    let comment = world
        .comment(&second, &body(ObjectKind::Comment, "11"))
        .await;

    assert_eq!(
        world.created(ObjectKind::Issue, since).await,
        [(second.key, "2".to_string())]
    );
    assert_eq!(
        world.created(ObjectKind::Comment, since).await,
        [(comment.key, "11".to_string())]
    );
}

#[tokio::test]
async fn a_search_for_a_marker_returns_only_what_carries_it_where_strait_writes_it() {
    let world = World::new().await;
    let real = world.issue(BOT_TOKEN, &body(ObjectKind::Issue, "1")).await;
    // Its text quotes the other's marker, under a header of its own.
    let quoting = format!(
        "{}\n{}",
        body(ObjectKind::Issue, "2"),
        body(ObjectKind::Issue, "1")
    );
    world.issue(BOT_TOKEN, &quoting).await;

    let origin = origin(ObjectKind::Issue, "1");
    let found = world.find(ObjectKind::Issue, FindFilter::OriginMarker { origin });
    assert_eq!(copies(found.await.unwrap()), [(real.key, "1".to_string())]);
}

#[tokio::test]
async fn what_anyone_changed_since_a_time_is_found_whoever_wrote_it() {
    let world = World::new().await;
    let old = world.issue(BOT_TOKEN, &body(ObjectKind::Issue, "1")).await;
    world.issue(BOT_TOKEN, &body(ObjectKind::Issue, "2")).await;
    world.pass(SignedDuration::from_mins(1));
    let since = world.now();
    world
        .forge
        .edit_issue("replicas", "widgets", old.number.unwrap(), |issue| {
            issue.title = "Edited".into();
        });

    let found = world.find(ObjectKind::Issue, FindFilter::ActivitySince { since });
    assert_eq!(copies(found.await.unwrap()), [(old.key, "1".to_string())]);
}

#[tokio::test]
async fn a_label_is_found_with_its_fields_and_no_origin() {
    let world = World::new().await;
    let label = ReplicaLabel {
        name: "bug".into(),
        color: "#d73a4a".into(),
        description: "Broken".into(),
    };
    let object = ReplicaObject::Label(label);
    let item = create(
        Some(world.replica("widgets")),
        object.clone(),
        &["name", "color", "description"],
    );
    let copy = world.write(BOT_TOKEN, item).await.copy;

    let since = world.now();
    let filter = FindFilter::CreatedBySelfSince { since };
    let found = world.find(ObjectKind::Label, filter).await.unwrap();
    let [candidate] = &found.candidates[..] else {
        panic!("one label, not {found:?}");
    };
    assert_eq!(candidate.copy, copy);
    assert_eq!(candidate.origin, None);
    assert_eq!(candidate.object, Some(object));
}

/// ADR 0010, ADR 0017: a repository is a replica only with both its marker and its creation by
/// Strait's account; either alone is reported, in an organization and in a personal namespace.
#[tokio::test]
async fn a_repository_with_a_marker_or_an_author_alone_is_reported() {
    let world = World::new().await;
    world.mark("replicas", "widgets", "4242");
    let since = world.now();
    world.create(BOT_TOKEN, "replicas", "gadgets").await;
    world.mark("replicas", "gadgets", "4243");
    world.create(BOT_TOKEN, "replicas", "unmarked").await;
    world.create(ADA_TOKEN, "replicas", "forged").await;
    world.mark("replicas", "forged", "4244");
    world.create(ADA_TOKEN, "replicas", "native").await;

    let filter = FindFilter::CreatedBySelfSince { since };
    let found = world.find(ObjectKind::Repository, filter).await.unwrap();
    let names = |found: &CandidatesFound| -> Vec<String> {
        let names = found.candidates.iter().map(|one| &one.replica.path.name);
        names.cloned().collect()
    };
    assert_eq!(names(&found), ["gadgets"]);
    assert_eq!(
        found.candidates[0].origin,
        Some(origin(ObjectKind::Repository, "4243"))
    );
    let reported: Vec<_> = found
        .reported
        .iter()
        .map(|one| (one.replica.path.name.as_str(), one.reason))
        .collect();
    assert_eq!(
        reported,
        [
            ("forged", ReportReason::Unattributed),
            ("unmarked", ReportReason::Unmarked),
        ]
    );

    let at = |name: &str| FindFilter::Path { name: name.into() };
    let found = world.find(ObjectKind::Repository, at("widgets")).await;
    assert_eq!(names(&found.unwrap()), ["widgets"]);
    let found = world.find(ObjectKind::Repository, at("nothing")).await;
    assert_eq!(found.unwrap(), CandidatesFound::default());

    // The account's own namespace.
    world.create(BOT_TOKEN, "strait-bot", "dotfiles").await;
    let own = namespace(NamespaceKind::User, "strait-bot");
    let filter = FindFilter::CreatedBySelfSince { since };
    let found = world.find_in(own, ObjectKind::Repository, filter).await;
    let found = found.unwrap();
    assert_eq!(found.candidates, []);
    assert_eq!(found.reported[0].reason, ReportReason::Unmarked);
}

#[tokio::test]
async fn a_filter_a_kind_is_never_looked_for_by_is_refused() {
    let world = World::new().await;
    let since = world.now();
    for (kind, filter) in [
        (ObjectKind::Label, FindFilter::ActivitySince { since }),
        (ObjectKind::Issue, FindFilter::Path { name: "x".into() }),
        (ObjectKind::Asset, FindFilter::CreatedBySelfSince { since }),
    ] {
        let found = world.find(kind, filter).await;
        assert!(matches!(found, Err(Outcome::Refused { .. })), "{found:?}");
    }
}

/// ENG-85: an attachment that landed is there already, told from another file's of the same
/// name and size, and from an older one.
#[tokio::test]
async fn a_resumed_attachment_that_landed_is_not_uploaded_again() {
    let world = World::new().await;
    let issue = world.issue(BOT_TOKEN, "Text.").await;
    let connector = world.connector(BOT_TOKEN);
    let upload = |content: &[u8], resume| BlobUpload {
        replica: world.replica("widgets"),
        parent: Some(issue.clone()),
        object: ReplicaObject::Attachment(ReplicaAttachment {
            name: "shot.png".into(),
            held_by: Some(ObjectKind::Issue),
        }),
        mask: vec!["name".into()],
        blob: world.forge.hold_blob(content),
        resume,
    };
    let old = connector.blob_upload(upload(b"bytes", None)).await.unwrap();
    world.pass(SignedDuration::from_mins(1));
    let since = world.now();
    let other = connector.blob_upload(upload(b"other", None)).await.unwrap();
    let pending = |taken: &[&Written]| {
        let taken = taken.iter().map(|one| one.copy.clone().unwrap()).collect();
        Some(PendingUpload {
            since,
            accounts: Vec::new(),
            taken,
        })
    };

    // Nothing landed but another file's: it is uploaded.
    let resumed = connector.blob_upload(upload(b"bytes", pending(&[&other])));
    let landed = resumed.await.unwrap();
    assert!(![&old.copy, &other.copy].contains(&&landed.copy));
    // It landed: the same copy, and the same URL.
    let resumed = connector.blob_upload(upload(b"bytes", pending(&[&other])));
    assert_eq!(resumed.await.unwrap(), landed);
    // One of another size isn't it.
    let resumed = connector.blob_upload(upload(b"more bytes", pending(&[&other])));
    assert_ne!(resumed.await.unwrap().copy, landed.copy);
    assert_eq!(world.forge.attachments("replicas", "widgets").len(), 4);
}

/// FJ-31, GL-34: an asset is alone to have its name on its release.
#[tokio::test]
async fn a_resumed_asset_is_completed_by_its_size_or_replaced() {
    let world = World::new().await;
    let release = world.release();
    let since = world.now();
    let resume = Some(PendingUpload {
        since,
        accounts: Vec::new(),
        taken: Vec::new(),
    });
    let asset = || {
        ReplicaObject::Asset(ReplicaAsset {
            name: "tool.tar.gz".into(),
            label: None,
            url: None,
        })
    };
    let upload = |content: &[u8]| BlobUpload {
        replica: world.replica("widgets"),
        parent: Some(release.clone()),
        object: asset(),
        mask: vec!["name".into()],
        blob: world.forge.hold_blob(content),
        resume: resume.clone(),
    };
    let connector = world.connector(BOT_TOKEN);
    let landed = connector.blob_upload(upload(b"bytes")).await.unwrap();
    assert_eq!(connector.blob_upload(upload(b"bytes")).await, Ok(landed));
    let replaced = connector.blob_upload(upload(b"whole bytes")).await.unwrap();
    let id = replaced.copy.unwrap().key.parse().unwrap();
    assert_eq!(&world.forge.asset_content(id).unwrap()[..], b"whole bytes");
    let assets = &world.forge.releases("replicas", "widgets")[0].assets;
    assert_eq!(assets.len(), 1);
}

/// A link has a name of its own on its release: created again after an answer that never came,
/// it is the one there, and another under that name is refused.
#[tokio::test]
async fn a_link_created_twice_is_one_link() {
    let world = World::new().await;
    let release = world.release();
    let link = |url: &str| {
        let asset = ReplicaObject::Asset(ReplicaAsset {
            name: "tool.tar.gz".into(),
            label: None,
            url: Some(url.into()),
        });
        let mut item = create(Some(world.replica("widgets")), asset, &["name", "url"]);
        item.parent = Some(release.clone());
        item
    };
    let landed = world.write(BOT_TOKEN, link("https://one.example/")).await;
    let again = world.write(BOT_TOKEN, link("https://one.example/")).await;
    assert_eq!(again, landed);
    let connector = world.connector(BOT_TOKEN);
    let other = connector.write(vec![link("https://two.example/")]).await;
    let taken = Outcome::Validation {
        field: Some("name".into()),
    };
    assert_eq!(other, [Err(taken)]);
}
