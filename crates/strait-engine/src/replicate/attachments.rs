// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The attachments an issue's or a comment's body embeds (SCOPE-20): copied to the destination's
//! upload store before the body is rendered, which then links to their copies (ENG-43).
//!
//! Where the destination keeps attachments in the list of the issue or comment that embeds
//! them, as Forgejo does, there is a list once its copy exists: a body's first write keeps the
//! source's links, and leaves the copy behind, for the gradual queue to upload them and rewrite
//! it (FJ-30, ENG-54). Where it keeps them in the repository, as GitLab does, they come first.
//!
//! An attachment is an object of its own (ADR 0004): one that can't be downloaded, or that the
//! destination refuses, is a loss logged once, and the body syncs with the source's link
//! (GH-37, ENG-39). It is tried again when what its refusal depended on changes (ENG-78).
//!
//! A copy that no text there embeds any more is deleted (ENG-73).

use std::collections::BTreeSet;

use strait_sdk::fingerprint;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{
    AttachmentHolder, BlobUpload, CopyKey, EmbeddedIn, Outcome, Parsed, ReplicaAttachment,
    ReplicaObject, RepositoryPath, SourceText, Target, TextKind, Written,
};

use super::downloads::SourceFile;
use super::references::{Resolver, parse};
use super::rejections::{Sorted, Subject};
use super::removals::{Removal, Withdrawal, of_withdrawn};
use super::{Connected, Destination, Run};
use crate::Error;
use crate::store::{
    AttachmentCopy, AttachmentStore, Creating, DeletionStore, Dependency, HeldAttachment,
    ObjectStore, PendingStore, RecordedCopy, ReferenceStore, RejectionStore, Replica,
    RepositoryStore,
};

/// The capability of writing attachments, which a GitLab without lasting URLs lacks (GL-32,
/// SCOPE-11).
const CAPABILITY: &str = "attachment";

/// An object about to be written whose body may embed attachments.
#[derive(Clone, Copy)]
pub(super) struct Embedding<'a> {
    pub(super) source: &'a Connected,
    pub(super) destination: &'a Destination,
    /// Its repository, where that is on the source, and its replica.
    pub(super) repository: &'a Origin,
    pub(super) path: &'a RepositoryPath,
    pub(super) replica: &'a Replica,
    pub(super) object: &'a EmbeddedIn,
    /// Its copy, if it has one.
    pub(super) copy: Option<&'a RecordedCopy>,
}

/// An object's texts, once what became of the attachments they embed is known.
pub(super) struct Attached<'a> {
    /// The object's copy, as its write takes it: with nothing to compare it with where an
    /// upload found it gone, so that it is read, and created again.
    pub(super) copy: Option<RecordedCopy>,
    pub(super) parsed: Vec<Parsed>,
    /// Resolves what the texts name, the attachments still to be uploaded among it.
    pub(super) resolver: Resolver<'a>,
}

/// What became of one attachment.
enum Attachment {
    Copied,
    /// It has no copy until something changes: the text keeps the source's link.
    Lost,
    /// It is tried again later.
    Waits,
    /// So is it, once the copy that was to hold it is created again: it is gone.
    HolderGone,
    /// Nothing more is written to the replica.
    ReplicaLost,
}

/// What a process log names an object by: its key, but not that of an attachment known by its
/// path, which ends in the file's name (ADR 0016). The sync log has it.
pub(super) fn logged(origin: &Origin) -> &str {
    match origin.kind {
        ObjectKind::Attachment if origin.key.contains('/') => "(a path)",
        _ => &origin.key,
    }
}

/// What is left of the attachments that were to go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Left {
    Gone,
    /// One is tried again next cycle.
    Waits,
    /// The destination refused one, and nothing waits for it.
    SetAside,
}

impl Run<'_> {
    /// Removes from a repository's replica the attachments that no text there embeds any more:
    /// only once every text is written, since one still to be may take a link away (ENG-73).
    /// Returns whether each is gone, or set aside.
    pub(super) async fn drain_attachments(
        &mut self,
        destination: &Destination,
        repository: &Origin,
    ) -> Result<bool, Error> {
        let Some(replica) = self
            .store
            .replica(repository, &destination.id)?
            .filter(|replica| replica.authority.writes())
        else {
            return Ok(false);
        };
        let unreferenced = self
            .store
            .unreferenced_attachments(repository, &destination.id)?;
        let within = (repository, &replica);
        let removed = self.remove_attachments(destination, within, unreferenced);
        Ok(matches!(removed.await?, Some(Left::Gone | Left::SetAside)))
    }

    /// Removes these copies of attachments, each from what holds it, and forgets each once it is
    /// gone; none once the replica takes no more writes. A GitLab that can't delete an upload
    /// keeps the bytes, which its connector answers success for (GL-33).
    pub(super) async fn remove_attachments(
        &mut self,
        destination: &Destination,
        (repository, replica): (&Origin, &Replica),
        attachments: Vec<HeldAttachment>,
    ) -> Result<Option<Left>, Error> {
        let mut left = Left::Gone;
        for attachment in attachments {
            if self.stopping() {
                return Ok(Some(Left::Waits));
            }
            let holder = &attachment.holder;
            let within = (holder.kind != ObjectKind::Repository).then_some(holder.kind);
            let parent: Option<CopyKey> = match within {
                Some(_) => {
                    let copy = self.store.copy(holder, &destination.id)?;
                    copy.map(|copy| copy.key)
                }
                None => None,
            };
            let refusable = attachment.refusable();
            let removal = Removal {
                origin: &refusable,
                repository,
                replica,
                copy: &attachment.copy,
                parent: parent.as_ref(),
                holder: within,
            };
            match self.remove_withdrawn(destination, removal).await? {
                Withdrawal::Gone => {
                    self.store.forget_attachment(&attachment, &destination.id)?;
                    self.report.count_removed(ObjectKind::Attachment);
                }
                Withdrawal::Waits => left = Left::Waits,
                Withdrawal::Stays if left == Left::Gone => left = Left::SetAside,
                Withdrawal::Stays => {}
                Withdrawal::ReplicaLost => return Ok(None),
            }
        }
        Ok(Some(left))
    }

    /// Parses the texts of an object, and copies each attachment they embed that has no copy
    /// there yet; none once nothing more is written to the replica.
    pub(super) async fn attach<'a>(
        &'a mut self,
        embedding: Embedding<'a>,
        texts: Vec<SourceText>,
    ) -> Result<Option<Attached<'a>>, Error> {
        let mut copy = embedding.copy.cloned();
        let mut waiting = BTreeSet::new();
        let bodies: Vec<_> = texts
            .iter()
            .filter(|text| text.kind == TextKind::Body)
            .collect();
        let body = fingerprint::of(&(&embedding.object.origin, bodies));
        let parsed = parse(&*embedding.source.connector, embedding.path, texts).await?;
        let spans = parsed.iter().flat_map(|text| &text.spans);
        let embedded: BTreeSet<&String> = spans
            .filter_map(|span| match &span.target {
                Target::Attachment { key, .. } => Some(key),
                _ => None,
            })
            .collect();
        for key in embedded {
            match self.attach_one(embedding, &body, key).await? {
                Attachment::Copied | Attachment::Lost => continue,
                Attachment::Waits => {}
                Attachment::HolderGone => {
                    if let Some(copy) = &mut copy {
                        copy.written_fingerprint = None;
                    }
                }
                Attachment::ReplicaLost => return Ok(None),
            }
            waiting.insert(key.clone());
        }
        let Embedding {
            source,
            destination,
            repository,
            path,
            object,
            ..
        } = embedding;
        let mut resolver = self.resolver(source, destination, &object.origin, (repository, path));
        resolver.waiting = waiting;
        Ok(Some(Attached {
            copy,
            parsed,
            resolver,
        }))
    }

    /// Copies one attachment, `body` the fingerprint of the body that embeds it: a file never
    /// changes under its key, but whether the source says where it is depends on the body it is
    /// asked through (GH-37).
    async fn attach_one(
        &mut self,
        embedding: Embedding<'_>,
        body: &str,
        key: &str,
    ) -> Result<Attachment, Error> {
        let Embedding {
            source,
            destination,
            repository,
            path,
            replica,
            object,
            copy,
        } = embedding;
        let origin = Origin {
            instance: object.origin.instance.clone(),
            kind: ObjectKind::Attachment,
            key: key.to_string(),
        };
        let copied = Dependency::Attachment {
            origin: origin.clone(),
        };
        let current = self
            .store
            .current(&copied, &object.origin, &destination.id)?;
        if current.is_some() {
            return Ok(Attachment::Copied);
        }
        let Some(holder) = destination.connected.connector.manifest().attachments else {
            // Its connector writes none.
            self.log_in_scope(destination, CAPABILITY.to_string())?;
            return Ok(Attachment::Lost);
        };
        // Recorded once, for the scope that lacks it (GL-32).
        if self.lowered(destination, Some(&replica.key.key), CAPABILITY)? {
            return Ok(Attachment::Lost);
        }
        let rejection = self.store.rejection(&origin, &destination.id)?;
        // The removal of a copy that nothing embedded any more says nothing of another.
        if let Some(rejection) = rejection.as_ref().filter(|one| !of_withdrawn(one)) {
            let source = match rejection.is_incomplete() {
                true => body,
                false => &rejection.keys.source_fingerprint,
            };
            if !self.retried(destination, repository, replica, rejection, source)? {
                return Ok(Attachment::Lost);
            }
        }
        let (holder, parent) = match (holder, copy) {
            (AttachmentHolder::Repository, _) => (repository, None),
            (AttachmentHolder::Object, Some(copy)) => (&object.origin, Some(copy.key.clone())),
            (AttachmentHolder::Object, None) => return Ok(Attachment::Waits),
        };
        // One attempt a cycle, however many bodies embed it.
        let attempt = (key.to_string(), destination.id.clone());
        if self.stopping() || self.attachments_waiting.contains(&attempt) {
            return Ok(Attachment::Waits);
        }
        let mask = ["name".to_string()];
        let subject = Subject {
            origin: &origin,
            repository,
            replica,
            copy: None,
            mask: &mask,
            source_fingerprint: body,
            capability: CAPABILITY,
            stands_in: false,
        };
        let limits = destination.attachments.as_ref();
        if limits.is_some_and(|limits| !limits.enabled) {
            // Never downloaded for nothing.
            let outcome = Outcome::Validation { field: None };
            self.reject(destination, &subject, &outcome)?;
            return Ok(Attachment::Lost);
        }
        let file = SourceFile {
            source,
            path,
            origin: &origin,
            embedded_in: Some(object),
            size: None,
            digest: None,
            limit: limits.and_then(|limits| limits.max_size.map(|limit| limit.get())),
        };
        let held = match self.download(destination, &subject, &file).await? {
            Ok(held) => held,
            Err(Sorted::Rejected) => return Ok(Attachment::Lost),
            Err(Sorted::ReplicaLost) => return Ok(Attachment::ReplicaLost),
            Err(Sorted::Waits) => {
                self.attachments_waiting.insert(attempt);
                return Ok(Attachment::Waits);
            }
        };
        // An archived replica is unarchived first, once a batch (ENG-25).
        if !self.ready(destination).await? {
            return Ok(Attachment::Waits);
        }
        let looked_for = self.replica_to_create_in(destination, repository, replica);
        let replica = &match looked_for.await? {
            Ok(replica) => replica,
            Err(Sorted::ReplicaLost) => return Ok(Attachment::ReplicaLost),
            Err(Sorted::Waits | Sorted::Rejected) => {
                self.attachments_waiting.insert(attempt);
                return Ok(Attachment::Waits);
            }
        };
        let subject = Subject { replica, ..subject };
        let creating = Creating {
            origin: &origin,
            repository,
            holder: Some(holder),
            account: destination.account.as_ref(),
            fingerprint: None,
            field_mask: &mask,
            rejection_stub: false,
            path: None,
        };
        let earlier = self
            .store
            .pend(&creating, &destination.id, self.clock.now())?;
        let resume = match earlier {
            Some(earlier) => Some(self.resumed(destination, (repository, holder), &earlier)?),
            None => None,
        };
        let last = || key.rsplit('/').next().unwrap_or(key).to_string();
        let upload = BlobUpload {
            replica: replica.key.clone(),
            object: ReplicaObject::Attachment(ReplicaAttachment {
                name: held.name.unwrap_or_else(last),
                held_by: parent.as_ref().map(|_| object.origin.kind),
            }),
            parent,
            mask: mask.to_vec(),
            blob: held.blob.blob.clone(),
            resume,
        };
        let answered = self.answers(&destination.connected);
        let written = destination.connected.connector.blob_upload(upload).await;
        let outcome = match self.settle(&destination.connected, written)? {
            Ok(Written {
                copy: Some(copy),
                url: Some(url),
                ..
            }) => {
                let copy = AttachmentCopy {
                    holder,
                    copy: &copy,
                    url: &url,
                };
                self.attached(&subject, destination, &copy)?;
                return Ok(Attachment::Copied);
            }
            Ok(_) => Outcome::ProtocolError {
                detail: "an attachment's upload answered no copy, or no URL".into(),
            },
            // Refused, it stays pending all the same: an earlier upload may have landed, and this
            // one too, before a later call of it was refused.
            Err(outcome) => outcome,
        };
        let sorted = self.sort(destination, &subject, &outcome, answered).await?;
        Ok(match sorted {
            Sorted::Rejected => Attachment::Lost,
            Sorted::ReplicaLost => Attachment::ReplicaLost,
            // The replica is there, so what isn't is the copy that was to hold it.
            Sorted::Waits
                if outcome == Outcome::NotFound && holder.kind != ObjectKind::Repository =>
            {
                Attachment::HolderGone
            }
            Sorted::Waits => {
                self.attachments_waiting.insert(attempt);
                Attachment::Waits
            }
        })
    }

    /// Records an attachment's copy, just uploaded for `holder`. One that was set aside is so no
    /// more, and whatever else kept the source's link to it is rendered again.
    fn attached(
        &mut self,
        write: &Subject<'_>,
        destination: &Destination,
        copy: &AttachmentCopy<'_>,
    ) -> Result<(), Error> {
        self.store
            .record_attachment(write.origin, &destination.id, copy)?;
        self.store
            .forget_unavailable(write.origin, &destination.id)?;
        // Its key there may open the file to whoever has it: no entry names it.
        self.clear_rejection(&destination.id, write.origin, None)?;
        tracing::debug!(
            attachment = logged(write.origin),
            repository = %write.repository.key,
            destination = %destination.id.destination,
            "copied the attachment"
        );
        self.report.attachments_copied += 1;
        Ok(())
    }

    /// Queues again the copies whose text embeds an attachment set aside in `repository`, once
    /// something its refusal depended on changed (ENG-78): they aren't behind by themselves. A
    /// rejection that no issue nor comment is concerned with any more is cleared. While the
    /// destination can't write any, that alone is waited for.
    pub(super) fn requeue_attachments(
        &mut self,
        destination: &Destination,
        repository: &Origin,
    ) -> Result<(), Error> {
        let kind = ObjectKind::Attachment;
        let rejections = self.store.rejections(repository, kind, &destination.id)?;
        if rejections.is_empty() {
            return Ok(());
        }
        let Some(replica) = self.store.replica(repository, &destination.id)? else {
            return Ok(());
        };
        let holds = &destination.connected.connector.manifest().attachments;
        if holds.is_none() || self.lowered(destination, Some(&replica.key.key), CAPABILITY)? {
            return Ok(());
        }
        for rejection in rejections.into_values() {
            if of_withdrawn(&rejection) {
                continue;
            }
            let source = &rejection.keys.source_fingerprint;
            if self.retried(destination, repository, &replica, &rejection, source)? {
                let origin = &rejection.origin;
                if self.store.requeue_embedding(origin, &destination.id)? == 0 {
                    self.clear_rejection(&destination.id, origin, None)?;
                }
            }
        }
        Ok(())
    }
}
