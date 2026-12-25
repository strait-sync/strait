// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The bytes of assets and attachments, from the source's storage to the engine, through a
//! file with no name: no connector sees them (PROTO-24). They are held for one upload.

use strait_sdk::model::Origin;
use strait_sdk::protocol::{BlobSource, EmbeddedIn, Outcome, RepositoryPath};

use super::attachments::logged;
use super::rejections::{Class, Sorted, Subject, class};
use super::{Connected, Destination, Run};
use crate::Error;
use crate::pacing::blobs::HeldBlob;
use crate::pacing::transport::Downloaded;

/// A file at the source, as it is downloaded for one upload.
#[derive(Clone, Copy)]
pub(super) struct SourceFile<'a> {
    pub(super) source: &'a Connected,
    /// Where its repository is on the source.
    pub(super) path: &'a RepositoryPath,
    pub(super) origin: &'a Origin,
    /// For an attachment, the object whose body embeds it.
    pub(super) embedded_in: Option<&'a EmbeddedIn>,
    /// Its size and its digest, where the source says them.
    pub(super) size: Option<u64>,
    pub(super) digest: Option<&'a str>,
    /// The largest the destination takes.
    pub(super) limit: Option<u64>,
}

/// A file's bytes, held for one upload, and its name, where the source says it with them.
pub(super) struct HeldFile {
    pub(super) blob: HeldBlob,
    pub(super) name: Option<String>,
}

impl Run<'_> {
    /// Downloads a file for its upload to `destination` (GH-37, GH-38). Bytes that aren't those
    /// the source said are never uploaded. A download that fails is tried again next cycle; the
    /// third in a row, from a source that answers, sets the file aside for a day (ENG-14,
    /// ENG-39). One that can't succeed sets it aside at once: the destination doesn't take that
    /// many bytes, or an attachment isn't where the object that embeds it says.
    pub(super) async fn download(
        &mut self,
        destination: &Destination,
        subject: &Subject<'_>,
        file: &SourceFile<'_>,
    ) -> Result<Result<HeldFile, Sorted>, Error> {
        let answered = self.answers(file.source);
        let failed = match self.fetch(destination, file).await? {
            Ok(held) => return Ok(Ok(held)),
            Err(failed) => failed,
        };
        tracing::warn!(
            object = logged(file.origin),
            kind = %file.origin.kind,
            embedded_in = file.embedded_in.map(|object| object.origin.key.as_str()),
            destination = %destination.id.destination,
            "the file's bytes weren't downloaded: {failed}"
        );
        if class(&failed) == Class::Rejected && file.embedded_in.is_some() {
            self.reject(destination, subject, &failed)?;
            return Ok(Err(Sorted::Rejected));
        }
        // A request that wasn't sent, a source that is down, or one that asks to wait, says
        // nothing of the file.
        let its_own = answered && !matches!(failed, Outcome::RateLimited { .. });
        if its_own && self.poisonous(destination, subject)? {
            self.reject(destination, subject, &Outcome::Unavailable)?;
            return Ok(Err(Sorted::Rejected));
        }
        self.failure();
        Ok(Err(Sorted::Waits))
    }

    async fn fetch(
        &mut self,
        destination: &Destination,
        file: &SourceFile<'_>,
    ) -> Result<Result<HeldFile, Outcome>, Error> {
        let request = file
            .source
            .connector
            .blob_source(BlobSource {
                origin: file.origin.clone(),
                path: file.path.clone(),
                embedded_in: file.embedded_in.cloned(),
            })
            .await;
        let request = match self.settle(file.source, request)? {
            Ok(request) => request,
            Err(outcome) => return Ok(Err(outcome)),
        };
        std::fs::create_dir_all(&self.cache_root)
            .map_err(Error::io(format!("creating {}", self.cache_root.display())))?;
        let what = "keeping a file's bytes for its upload";
        let to = tempfile::tempfile_in(&self.cache_root).map_err(Error::io(what))?;
        let mut kept = tokio::fs::File::from_std(to.try_clone().map_err(Error::io(what))?);
        let most = file.size.or(file.limit);
        let downloaded = file.source.transport.download(&request, &mut kept, most);
        let refused = match downloaded.await {
            Ok(Ok(Downloaded::Whole { size, sha256 }))
                if file.size.is_none_or(|said| said == size)
                    && file.digest.is_none_or(|said| said == sha256) =>
            {
                return Ok(Ok(HeldFile {
                    blob: destination.connected.transport.hold(to, size),
                    name: request.name,
                }));
            }
            Ok(Ok(refused)) => refused,
            Ok(Err(error)) => return Err(Error::io(what)(error)),
            Err(error) => return Ok(Err(Outcome::from(error))),
        };
        Ok(Err(match refused {
            Downloaded::Throttled => Outcome::RateLimited { retry_after: None },
            Downloaded::TooLong if file.size.is_none() => Outcome::Validation {
                field: Some("size".into()),
            },
            Downloaded::Refused(_) if file.embedded_in.is_some() => Outcome::Incomplete {
                fields: vec!["bytes".into()],
                reason: refused.to_string(),
            },
            refused => {
                tracing::warn!(
                    object = logged(file.origin),
                    kind = %file.origin.kind,
                    "the download isn't what the source says it holds: {refused}"
                );
                Outcome::Unavailable
            }
        }))
    }
}
