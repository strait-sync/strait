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

use std::collections::BTreeSet;

use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{
    AttachmentHolder, BlobUpload, CopyKey, EmbeddedIn, Outcome, Parsed, ReplicaAttachment,
    ReplicaObject, RepositoryPath, Target, Written,
};

use super::downloads::SourceFile;
use super::rejections::{Sorted, Subject};
use super::{Connected, Destination, Run};
use crate::Error;
use crate::store::{
    AttachmentCopy, AttachmentStore, Dependency, RecordedCopy, ReferenceStore, RejectionStore,
    Replica, RepositoryStore,
};

/// The capability of writing attachments, which a GitLab without lasting URLs lacks (GL-32,
/// SCOPE-11).
const CAPABILITY: &str = "attachment";

/// What an attachment's refusal depends on at the source: nothing, since a file never changes
/// under its key.
const SOURCE_FINGERPRINT: &str = "";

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

/// What became of the attachments an object embeds.
pub(super) struct Attached {
    /// The object's copy, as its write takes it: with nothing to compare it with where an
    /// upload found it gone, so that it is read, and created again.
    pub(super) copy: Option<RecordedCopy>,
    /// The keys of those that are still to be uploaded.
    pub(super) waiting: BTreeSet<String>,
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

impl Run<'_> {
    /// Copies each attachment the `parsed` texts of an object embed, those that have no copy
    /// there yet; none once nothing more is written to the replica.
    pub(super) async fn attach(
        &mut self,
        embedding: Embedding<'_>,
        parsed: &[Parsed],
    ) -> Result<Option<Attached>, Error> {
        let mut attached = Attached {
            copy: embedding.copy.cloned(),
            waiting: BTreeSet::new(),
        };
        let spans = parsed.iter().flat_map(|text| &text.spans);
        let embedded: BTreeSet<&String> = spans
            .filter_map(|span| match &span.target {
                Target::Attachment { key, .. } => Some(key),
                _ => None,
            })
            .collect();
        for key in embedded {
            match self.attach_one(embedding, key).await? {
                Attachment::Copied | Attachment::Lost => continue,
                Attachment::Waits => {}
                Attachment::HolderGone => {
                    if let Some(copy) = &mut attached.copy {
                        copy.written_fingerprint = None;
                    }
                }
                Attachment::ReplicaLost => return Ok(None),
            }
            attached.waiting.insert(key.clone());
        }
        Ok(Some(attached))
    }

    async fn attach_one(
        &mut self,
        embedding: Embedding<'_>,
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
        if let Some(rejection) = &rejection
            && !self.retried(
                destination,
                repository,
                replica,
                rejection,
                SOURCE_FINGERPRINT,
            )?
        {
            return Ok(Attachment::Lost);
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
            source_fingerprint: SOURCE_FINGERPRINT,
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
        };
        let answered = self.answers(&destination.connected);
        let written = destination.connected.connector.blob_upload(upload).await;
        let outcome = match self.settle(&destination.connected, written)? {
            Ok(Written {
                copy: Some(copy),
                url: Some(url),
                ..
            }) => {
                self.attached(&subject, destination, (holder, &copy, &url))?;
                return Ok(Attachment::Copied);
            }
            Ok(_) => Outcome::ProtocolError {
                detail: "an attachment's upload answered no copy, or no URL".into(),
            },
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
        (holder, copy, url): (&Origin, &CopyKey, &str),
    ) -> Result<(), Error> {
        let copy = AttachmentCopy { holder, copy, url };
        self.store
            .record_attachment(write.origin, &destination.id, &copy)?;
        self.store
            .forget_unavailable(write.origin, &destination.id)?;
        if self
            .store
            .rejection(write.origin, &destination.id)?
            .is_some()
        {
            self.store
                .requeue_embedding(write.origin, &destination.id)?;
            // Its key there may open the file to whoever has it: no entry names it.
            self.clear_rejection(&destination.id, write.origin, None)?;
        }
        tracing::debug!(
            attachment = %write.origin.key,
            destination = %destination.id.destination,
            "copied the attachment"
        );
        self.report.attachments_copied += 1;
        Ok(())
    }

    /// Queues again the copies whose text embeds an attachment set aside in `repository`, once
    /// something its refusal depended on changed (ENG-78): they aren't behind by themselves. A
    /// rejection that no text is concerned with any more is cleared.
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
        for rejection in rejections.into_values() {
            let fingerprint = SOURCE_FINGERPRINT;
            if self.retried(destination, repository, &replica, &rejection, fingerprint)? {
                let origin = &rejection.origin;
                if self.store.requeue_embedding(origin, &destination.id)? == 0 {
                    self.clear_rejection(&destination.id, origin, None)?;
                }
            }
        }
        Ok(())
    }
}
