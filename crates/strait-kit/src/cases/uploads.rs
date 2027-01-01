// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What becomes of a file uploaded to a replica: KIT-C15 to KIT-C17.

use strait_sdk::model::{ObjectKind, Visibility};
use strait_sdk::pins::{ListedFor, Uploads};
use strait_sdk::protocol::{
    Action, BlobUpload, CopyKey, PendingUpload, ReplicaAsset, ReplicaAttachment, ReplicaKey,
    ReplicaObject, ReplicaRelease, RepositoryPath, WriteItem, Written,
};

use super::{World, item, mask, named, repository, whole};
use crate::report::{Checked, Flaw, Parts, ensure};
use crate::stage::{Change, Fetched, Staged, shown};
use crate::subject::Party;
use crate::traffic::Exchange;

/// What the files the kit uploads hold.
const CONTENT: &[u8] = b"Made by Strait's conformance kit.\n";

impl World<'_> {
    pub(super) fn uploads(&self) -> Result<Uploads, Flaw> {
        self.destination()?;
        let pinned = self.subject.pins.uploads;
        pinned.ok_or_else(|| Flaw::skipped("the connector pins nothing of uploads"))
    }

    /// Uploads a file for an issue of a replica to embed, by that credential.
    pub(super) async fn attach(
        &self,
        party: &Party,
        replica: &ReplicaKey,
        on: &CopyKey,
        resume: Option<PendingUpload>,
    ) -> Result<Written, Flaw> {
        let upload = BlobUpload {
            blob: party.traffic.hold(CONTENT),
            mask: mask(&["name"]),
            object: attachment(),
            parent: Some(on.clone()),
            replica: replica.clone(),
            resume,
        };
        whole(self.upload(party, upload).await?)
    }

    /// KIT-C15.
    pub(super) async fn upload_listing(&self, parts: &mut Parts) {
        let listed = self.uploads().and_then(|uploads| {
            let none = "the forge lists no repository's uploads";
            uploads.listed_for.ok_or_else(|| Flaw::skipped(none))
        });
        let Some(listed) = parts.needs("the uploads' listing", listed) else {
            return;
        };
        let replica = self.replica("listing", Visibility::Public).await;
        let Some(replica) = parts.needs("a replica", replica) else {
            return;
        };
        let answered = self.listed_for_roles(&replica, &listed).await;
        parts.add("the uploads' listing by role", answered);
        let deleted = self.deleted_by_id(&replica, &listed).await;
        parts.add("an upload's deletion by its id", deleted);
    }

    /// Each credential the kit has asks for the listing, as resuming an upload does.
    async fn listed_for_roles(&self, replica: &ReplicaKey, listed: &ListedFor) -> Checked {
        let (_, copy) = self.issue(replica, "Kit issue", "Holds a file.").await?;
        let rank = |role: &str| listed.roles.iter().position(|one| *one == role);
        let least = rank(listed.role);
        let mut ranks = Vec::new();
        for party in std::iter::once(self.main()).chain(&self.subject.others) {
            let Some(role) = party.role else {
                continue;
            };
            let missing = |answer: &Option<Exchange>| {
                let answer = answer.as_ref();
                answer.is_some_and(|answer| answer.status == 404)
            };
            let list = || self.uploads_listing(party, replica, &copy, listed);
            let answer = shown(&*self.subject.stage, "a listing", missing, list).await;
            let answer =
                answer.ok_or_else(|| Flaw::failed("the connector doesn't ask for the listing"))?;
            let allowed = rank(role) >= least;
            ensure(
                answer.succeeded() == allowed,
                "the listing answers for another role than the one pinned",
            )?;
            ranks.push(allowed);
        }
        match ranks.contains(&true) && ranks.contains(&false) {
            true => Ok(()),
            false => Err(Flaw::skipped(
                "needs a credential of the pinned role and one below it",
            )),
        }
    }

    /// What the listing answers a credential that resumes an upload.
    async fn uploads_listing(
        &self,
        party: &Party,
        replica: &ReplicaKey,
        on: &CopyKey,
        listed: &ListedFor,
    ) -> Option<Exchange> {
        let resume = PendingUpload {
            accounts: Vec::new(),
            since: jiff::Timestamp::UNIX_EPOCH,
            taken: Vec::new(),
        };
        let mark = party.traffic.mark();
        // Whatever the upload makes of the refusal, the listing's own answer is the fact.
        let _ = self.attach(party, replica, on, Some(resume)).await;
        let asked = party.traffic.since(mark);
        asked.into_iter().rfind(|one| one.is(listed.listing))
    }

    async fn deleted_by_id(&self, replica: &ReplicaKey, listed: &ListedFor) -> Checked {
        let (_, copy) = self.issue(replica, "Kit issue", "Holds a file.").await?;
        let mut parties = std::iter::once(self.main()).chain(&self.subject.others);
        let party = parties.find(|party| party.role == Some(listed.role));
        let party = party.ok_or_else(|| Flaw::skipped("needs a credential of the pinned role"))?;
        let written = self.attach(party, replica, &copy, None).await?;
        let link = written.url.clone();
        let link = link.ok_or_else(|| Flaw::failed("an attachment is given no link"))?;
        self.serves(&link).await?;
        let delete = item(Action::Delete, replica, attachment(), &[]);
        let delete = WriteItem {
            parent: Some(copy.clone()),
            copy: Some(named(&written)?),
            ..delete
        };
        whole(self.write(party, delete).await?)?;
        ensure(
            !self.served(&link, false).await?,
            "an upload is there after its deletion",
        )
    }

    /// KIT-C16.
    pub(super) async fn links(&self, parts: &mut Parts) {
        let uploads = self.uploads();
        let Some(uploads) = parts.needs("the links of a replica's files", uploads) else {
            return;
        };
        let public = self.public_links(parts, &uploads).await;
        parts.add("the links on a public replica", public);
        let private = self.private_link().await;
        parts.add("a link on a private replica, with no access", private);
    }

    async fn public_links(&self, parts: &mut Parts, uploads: &Uploads) -> Checked {
        let replica = self.tagged_replica("links").await?;
        let (_, copy) = self.issue(&replica, "Kit issue", "Holds a file.").await?;
        let attached = self.attach(self.main(), &replica, &copy, None).await?;
        let attached = attached.url;
        let attached = attached.ok_or_else(|| Flaw::failed("an attachment is given no link"))?;
        self.serves(&attached).await?;
        let release = ReplicaObject::Release(ReplicaRelease {
            tag: "v1".into(),
            name: "Kit release".into(),
            body: String::new(),
            prerelease: false,
            latest: None,
            published_at: None,
        });
        let release = self.make(&replica, None, release, &["name"]).await?;
        let upload = BlobUpload {
            blob: self.main().traffic.hold(CONTENT),
            mask: mask(&["name"]),
            object: ReplicaObject::Asset(ReplicaAsset {
                name: "kit.txt".into(),
                label: None,
                url: None,
            }),
            parent: Some(named(&release)?),
            replica: replica.clone(),
            resume: None,
        };
        whole(self.upload(self.main(), upload).await?)?;
        self.serves_the_asset(&replica.path).await?;
        let moved = self.links_after_moves(&replica, uploads, &attached).await;
        parts.add("the links once the replica moved", moved);
        Ok(())
    }

    /// The link the release's page gives a reader. No connector names it: nothing Strait writes
    /// links an asset's file (ENG-43).
    async fn serves_the_asset(&self, repository: &RepositoryPath) -> Checked {
        let link = self.subject.stage.asset_link(repository, "v1", "kit.txt");
        self.serves(&link.await?).await
    }

    async fn serves(&self, link: &str) -> Checked {
        let stage = &*self.subject.stage;
        let missing =
            |served: &Staged<Fetched>| matches!(served, Ok(served) if served.status == 404);
        let served = shown(stage, "a link", missing, || stage.fetch(link, false)).await?;
        ensure(
            holds_the_file(&served),
            "a link doesn't serve the file without a credential",
        )
    }

    /// Whether a link serves the file the kit uploaded.
    async fn served(&self, link: &str, with_credential: bool) -> Result<bool, Flaw> {
        let served = self.subject.stage.fetch(link, with_credential).await?;
        Ok(holds_the_file(&served))
    }

    async fn links_after_moves(
        &self,
        replica: &ReplicaKey,
        uploads: &Uploads,
        attached: &str,
    ) -> Checked {
        if !uploads.follow_moves {
            return Err(Flaw::skipped(
                "the connector pins no link that follows a move",
            ));
        }
        let name = self.name("links-renamed");
        let renamed = repository(&name, Visibility::Public);
        let key = self
            .change(self.main(), replica, renamed, &["name"])
            .await?;
        self.serves(attached).await?;
        let second = self.subject.second.as_ref();
        let second = second.ok_or_else(|| Flaw::skipped("the kit has no second namespace"))?;
        let transfer = Change::Transfer { to: &second.login };
        self.subject.stage.change(&key.path, transfer).await?;
        self.serves(attached).await?;
        let path = RepositoryPath {
            owner: second.login.clone(),
            name,
        };
        self.serves_the_asset(&path).await
    }

    /// A file on a private replica, and its link.
    async fn private_file(&self, name: &str) -> Result<String, Flaw> {
        let replica = self.replica(name, Visibility::Private).await?;
        let (_, copy) = self.issue(&replica, "Kit issue", "Holds a file.").await?;
        let attached = self.attach(self.main(), &replica, &copy, None).await?;
        let link = attached.url;
        link.ok_or_else(|| Flaw::failed("an attachment is given no link"))
    }

    async fn private_link(&self) -> Checked {
        let link = self.private_file("private-links").await?;
        ensure(
            !self.served(&link, false).await?,
            "a private replica's file is served to anyone",
        )
    }

    /// KIT-C17.
    pub(super) async fn private_uploads(&self, parts: &mut Parts) {
        let refused = self.refused_to_the_token().await;
        parts.add("a private replica's file, with the credential", refused);
    }

    async fn refused_to_the_token(&self) -> Checked {
        if !self.uploads()?.private_refused_to_tokens {
            let none = "the connector pins no refusal of them to a credential";
            return Err(Flaw::skipped(none));
        }
        let link = self.private_file("private-uploads").await?;
        ensure(
            !self.served(&link, true).await?,
            "the forge serves it now: the limit the README states is gone",
        )
    }
}

fn holds_the_file(served: &Fetched) -> bool {
    (200..300).contains(&served.status) && served.content == CONTENT
}

/// What the kit says of a file it uploads for an issue.
pub(super) fn attachment() -> ReplicaObject {
    ReplicaObject::Attachment(ReplicaAttachment {
        held_by: Some(ObjectKind::Issue),
        name: "kit.txt".into(),
    })
}
