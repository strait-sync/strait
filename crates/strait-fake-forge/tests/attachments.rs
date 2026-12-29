// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Attachments through the example connector, in process: found in a body by their URL,
//! downloaded from the storage at a URL signed for the object that embeds them, and uploaded
//! into the copy that holds them or into its repository.

use std::sync::Arc;

use bytes::Bytes;
use http::Request;
use jiff::Timestamp;
use strait_fake_forge::{API, FakeForge, Forge};
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{
    Action, AttachmentHolder, BlobRequest, BlobSource, BlobUpload, CopyKey, EmbeddedIn, Namespace,
    NamespaceKind, Outcome, Parse, ReplicaAttachment, ReplicaKey, ReplicaObject, RepositoryPath,
    SourceText, Target, TextKind, WriteItem, Written,
};
use strait_sdk::testing::{start, start_here};
use strait_sdk::transport::send;
use strait_sdk::{Connector, ConnectorContext};

const ADA_TOKEN: &str = "fake-SENTINEL-ada-token";

struct World {
    _dir: tempfile::TempDir,
    forge: Forge,
}

impl World {
    /// A forge with the organization `acme`, the user `ada` and acme's `widgets`.
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let forge = Forge::new(dir.path(), || Timestamp::UNIX_EPOCH);
        forge.organization("acme");
        forge.user("ada", ADA_TOKEN);
        forge.repository("acme", "widgets");
        World { _dir: dir, forge }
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

    /// Opens an issue whose body is `body`, and returns its number and its id.
    fn issue(&self, body: &str) -> (u64, u64) {
        let forge = &self.forge;
        let number = forge.open_issue("acme", "widgets", "ada", "One", Some(body));
        let issues = forge.issues("acme", "widgets");
        let issue = issues.iter().find(|issue| issue.number == number);
        (number, issue.unwrap().id)
    }

    /// The download of the attachment `url` embeds, from the object of `kind` and `id`.
    async fn source(
        &self,
        url: &str,
        (kind, id): (ObjectKind, u64),
        number: u64,
    ) -> Result<BlobRequest, Outcome> {
        let origin = |kind, key: String| Origin {
            instance: "fake".into(),
            kind,
            key,
        };
        let key = url.rsplit('/').next().unwrap().to_string();
        let source = BlobSource {
            origin: origin(ObjectKind::Attachment, key),
            path: path(),
            embedded_in: Some(EmbeddedIn {
                origin: origin(kind, id.to_string()),
                number,
            }),
        };
        start(FakeForge::new, self.context())
            .blob_source(source)
            .await
    }

    async fn upload(
        &self,
        connector: &Arc<dyn Connector>,
        (held_by, parent): (Option<ObjectKind>, Option<CopyKey>),
        content: &[u8],
    ) -> Result<Written, Outcome> {
        let upload = BlobUpload {
            replica: ReplicaKey {
                key: self.forge.get("acme", "widgets").unwrap().id.to_string(),
                path: path(),
            },
            parent,
            object: ReplicaObject::Attachment(ReplicaAttachment {
                name: "shot.png".into(),
                held_by,
            }),
            mask: vec!["name".into()],
            blob: self.forge.hold_blob(content),
            resume: None,
        };
        connector.blob_upload(upload).await
    }

    async fn get(&self, url: &str, credential: Option<&str>) -> http::Response<Bytes> {
        let mut request = Request::get(url).body(Bytes::new()).unwrap();
        request.extensions_mut().insert(API);
        if let Some(credential) = credential {
            let headers = request.headers_mut();
            headers.insert("authorization", credential.parse().unwrap());
        }
        send(&self.forge.transport(ADA_TOKEN), request)
            .await
            .unwrap()
    }
}

fn path() -> RepositoryPath {
    RepositoryPath {
        owner: "acme".into(),
        name: "widgets".into(),
    }
}

fn copy(key: u64, number: Option<u64>) -> Option<CopyKey> {
    Some(CopyKey {
        key: key.to_string(),
        number,
    })
}

#[tokio::test]
async fn an_attachment_is_a_span_of_the_text_that_embeds_it() {
    let world = World::new();
    let url = world.forge.attach("shot.png", b"bytes");
    let key = url.rsplit('/').next().unwrap();
    let text = format!("![a #1]({url}) and {}attachments/none", world.forge.url());
    let parse = Parse {
        repository: path(),
        texts: vec![SourceText {
            kind: TextKind::Body,
            text: text.clone(),
        }],
    };
    let parsed = start(FakeForge::new, world.context())
        .parse(parse)
        .await
        .unwrap();
    let [number, attachment] = &parsed[0].spans[..] else {
        panic!("two spans, not {:?}", parsed[0].spans);
    };
    assert!(matches!(number.target, Target::Number { .. }));
    let written = &text[attachment.start as usize..attachment.end as usize];
    assert_eq!(written, url);
    let target = Target::Attachment {
        key: key.into(),
        url: url.clone(),
    };
    assert_eq!(attachment.target, target);
}

#[tokio::test]
async fn an_attachment_is_signed_for_the_object_that_embeds_it_and_takes_no_credential() {
    let world = World::new();
    let url = world.forge.attach("shot.png", b"bytes");
    let (number, issue) = world.issue(&format!("![shot]({url})"));
    let (bare, other) = world.issue("nothing");
    let comment = world
        .forge
        .comment("acme", "widgets", bare, "ada", &format!("see {url}"));

    for (object, number) in [
        ((ObjectKind::Issue, issue), number),
        ((ObjectKind::Comment, comment), bare),
    ] {
        let download = world.source(&url, object, number).await.unwrap();
        assert_eq!(download.anonymous, Some(true));
        assert_eq!(download.name.as_deref(), Some("shot.png"));
        assert!(download.url.starts_with(world.forge.storage_url().as_str()));
        assert_eq!(world.get(&download.url, None).await.body(), &b"bytes"[..]);
        let leaked = world.get(&download.url, Some("Bearer leaked")).await;
        assert_eq!(leaked.status(), 400);
    }
    let elsewhere = world.source(&url, (ObjectKind::Issue, other), bare).await;
    assert_eq!(elsewhere, Err(Outcome::NotFound));

    let issue = (ObjectKind::Issue, issue);
    let download = world.source(&url, issue, number).await.unwrap();
    world.forge.lose_attachment(&url);
    assert_eq!(world.get(&download.url, None).await.status(), 404);
}

/// Each flavour declares who holds an attachment, and links it on the configured URL.
#[tokio::test]
async fn an_attachment_goes_to_its_object_s_list_or_to_its_repository() {
    let world = World::new();
    let (number, issue) = world.issue("a body");
    let comment = world.forge.comment("acme", "widgets", number, "ada", "b");
    let plain = start(FakeForge::new, world.context());
    let numbering = start_here(FakeForge::numbering, world.context());
    let (object, repository) = (AttachmentHolder::Object, AttachmentHolder::Repository);
    assert_eq!(plain.manifest().attachments, Some(object));
    assert_eq!(numbering.manifest().attachments, Some(repository));

    let on_issue = (Some(ObjectKind::Issue), copy(issue, Some(number)));
    let on_comment = (Some(ObjectKind::Comment), copy(comment, None));
    for (connector, holder) in [
        (&plain, on_issue),
        (&plain, on_comment),
        (&numbering, (None, None)),
    ] {
        let written = world.upload(connector, holder, b"bytes").await.unwrap();
        let key = written.copy.unwrap().key;
        let url = format!("{}attachments/{key}", world.forge.url());
        assert_eq!(written.url, Some(url));
    }
    let held = world.forge.attachments("acme", "widgets");
    let lists: Vec<_> = held
        .iter()
        .map(|(held, content)| (held.issue, held.comment, &content[..]))
        .collect();
    assert_eq!(
        lists,
        [
            (Some(number), None, &b"bytes"[..]),
            (None, Some(comment), b"bytes"),
            (None, None, b"bytes"),
        ]
    );
    let gone = (Some(ObjectKind::Issue), copy(issue, Some(99)));
    let written = world.upload(&plain, gone, b"bytes").await;
    assert_eq!(written, Err(Outcome::NotFound));
}

#[tokio::test]
async fn an_attachment_the_forge_refuses_says_for_what_and_its_probe_says_the_rest() {
    let world = World::new();
    let (number, issue) = world.issue("a body");
    let numbering = start_here(FakeForge::numbering, world.context());
    let connector = start(FakeForge::new, world.context());
    let acme = Namespace {
        kind: NamespaceKind::Organization,
        login: "acme".into(),
    };
    let upload = async |content: &[u8]| {
        let holder = (Some(ObjectKind::Issue), copy(issue, Some(number)));
        world.upload(&connector, holder, content).await
    };
    let refused = |field: Option<&str>| {
        let field = field.map(str::to_string);
        Err(Outcome::Validation { field })
    };

    world.forge.set_attachment_size_limit(Some(4));
    let limits = connector.probe(&acme).await.unwrap().attachments.unwrap();
    assert_eq!(limits.max_size.map(u64::from), Some(4));
    assert_eq!(upload(b"bytes").await, refused(Some("size")));
    world.forge.refuse_attachment_types(&[".png"]);
    assert_eq!(upload(b"byte").await, refused(Some("content_type")));
    world.forge.disable_attachments(true);
    let limits = connector.probe(&acme).await.unwrap().attachments.unwrap();
    assert!(!limits.enabled);
    assert_eq!(upload(b"byte").await, refused(None));

    let lower = async |connector: &Arc<dyn Connector>| {
        let probe = connector.probe(&acme).await.unwrap();
        let lower = probe.lower.into_iter();
        lower.map(|lower| lower.capability).collect::<Vec<_>>()
    };
    world.forge.set_attachments_unwritable(true);
    assert!(lower(&numbering).await.contains(&"attachment".to_string()));
    assert!(!lower(&connector).await.contains(&"attachment".to_string()));
}

/// An attachment is deleted from the list that holds it, by its id, and nothing else's.
#[tokio::test]
async fn an_attachment_is_deleted_from_what_holds_it() {
    let world = World::new();
    let (number, issue) = world.issue("a body");
    let comment = world.forge.comment("acme", "widgets", number, "ada", "b");
    let plain = start(FakeForge::new, world.context());
    let numbering = start_here(FakeForge::numbering, world.context());
    let on_issue = (Some(ObjectKind::Issue), copy(issue, Some(number)));
    let on_comment = (Some(ObjectKind::Comment), copy(comment, None));
    let delete = async |connector: &Arc<dyn Connector>, holder, copy| {
        let (held_by, parent) = holder;
        let object = ReplicaObject::Attachment(ReplicaAttachment {
            name: String::new(),
            held_by,
        });
        let item = WriteItem {
            action: Action::Delete,
            replica: Some(ReplicaKey {
                key: world.forge.get("acme", "widgets").unwrap().id.to_string(),
                path: path(),
            }),
            copy,
            parent,
            object,
            mask: Vec::new(),
        };
        connector.write(vec![item]).await.remove(0)
    };
    for (connector, holder, elsewhere) in [
        (&plain, on_issue.clone(), on_comment.clone()),
        (&plain, on_comment, on_issue),
        (&numbering, (None, None), (None, None)),
    ] {
        let written = world.upload(connector, holder.clone(), b"bytes").await;
        let held = written.unwrap().copy;
        if elsewhere != holder {
            let missed = delete(connector, elsewhere, held.clone()).await;
            assert_eq!(missed, Err(Outcome::NotFound));
        }
        let deleted = delete(connector, holder.clone(), held.clone()).await;
        assert!(deleted.is_ok(), "{deleted:?}");
        assert!(world.forge.attachments("acme", "widgets").is_empty());
        let again = delete(connector, holder, held).await;
        assert_eq!(again, Err(Outcome::NotFound));
    }
}
