// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A copy's header block written again alone, for a login that changed or a source repository
//! that was renamed (ENG-55): one read of the copy, one write, and no read of the source. Only
//! where the copy still holds what Strait last wrote: any other is rendered again whole, from
//! what this read of it.

use serde::Serialize;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{IssueState, ObjectKind, Origin};
use strait_sdk::protocol::{ComposeText, ObjectPath, ReplicaObject, RepositoryPath, TextKind};

use super::copies::{CopyWrite, Rendered, Wrote, degraded_body, wrote};
use super::drift::Found;
use super::rejections::Subject;
use super::releases::tags;
use super::{Connected, Destination, Run};
use crate::Error;
use crate::render::{self, Header, header_again};
use crate::store::{ActorStore, People, Queued, RecordedCopy, Replica, Uses};

/// A queued copy, and where it is.
#[derive(Clone, Copy)]
pub(super) struct HeaderOf<'a> {
    pub(super) source: &'a Connected,
    /// The source repository it belongs to, that repository's path there, and its replica.
    pub(super) repository: &'a Origin,
    pub(super) path: &'a RepositoryPath,
    pub(super) replica: &'a Replica,
    pub(super) queued: &'a Queued,
}

/// What became of a copy whose header alone may need writing again.
pub(super) enum Rewrite {
    /// Its write came to something, which is counted: whether it is up to date, or set aside.
    Done(bool),
    /// Nothing more is written to its replica.
    Stopped,
    /// It is to be rendered whole. The copy as it was read, if it was.
    Whole(Option<ReplicaObject>),
}

/// A replica object with a body, as the header rewrite takes it apart.
trait Bodied: Serialize + Clone {
    fn body(&mut self) -> &mut String;
    fn object(self) -> ReplicaObject;
    /// Whether its header says how it was closed.
    fn closed(&self) -> bool {
        false
    }
}

impl Bodied for strait_sdk::protocol::ReplicaIssue {
    fn body(&mut self) -> &mut String {
        &mut self.body
    }

    fn object(self) -> ReplicaObject {
        ReplicaObject::Issue(self)
    }

    fn closed(&self) -> bool {
        self.state == IssueState::Closed
    }
}

impl Bodied for strait_sdk::protocol::ReplicaComment {
    fn body(&mut self) -> &mut String {
        &mut self.body
    }

    fn object(self) -> ReplicaObject {
        ReplicaObject::Comment(self)
    }
}

impl Bodied for strait_sdk::protocol::ReplicaRelease {
    fn body(&mut self) -> &mut String {
        &mut self.body
    }

    fn object(self) -> ReplicaObject {
        ReplicaObject::Release(self)
    }
}

impl Run<'_> {
    /// Writes a queued copy's header again alone, where that may be all there is to do and the
    /// copy still holds what Strait last wrote (ENG-55).
    pub(super) async fn rewrite_header(
        &mut self,
        destination: &Destination,
        of: HeaderOf<'_>,
    ) -> Result<Rewrite, Error> {
        let queued = of.queued;
        let Some(copy) = queued.copy.as_ref().filter(|_| queued.header_alone) else {
            return Ok(Rewrite::Whole(None));
        };
        let kind = queued.origin.kind;
        // A kind the destination refused waits, unread (ENG-37).
        if self.lowered(destination, Some(&of.replica.key.key), kind.as_str())? {
            return Ok(Rewrite::Done(false));
        }
        let (Some(people), Some(page)) = (self.store.people(&queued.origin)?, page(of)) else {
            return Ok(Rewrite::Whole(None));
        };
        let subject = Subject {
            origin: &queued.origin,
            repository: of.repository,
            replica: of.replica,
            copy: Some(&copy.key.key),
            mask: &copy.field_mask,
            source_fingerprint: &queued.fingerprint,
            capability: kind.as_str(),
            stands_in: false,
        };
        let stored = match self
            .read_written(destination, &subject, &copy.key, None)
            .await?
        {
            Ok(stored) => stored,
            Err(Found::Failed(sorted)) => return Ok(self.rewritten(kind, wrote(sorted, false))),
            Err(_) => return Ok(Rewrite::Whole(None)),
        };
        let from = (of, copy, &people, &page);
        match stored {
            ReplicaObject::Issue(issue) => self.write_header(destination, from, issue).await,
            ReplicaObject::Comment(comment) => self.write_header(destination, from, comment).await,
            ReplicaObject::Release(release) => self.write_header(destination, from, release).await,
            other => Ok(Rewrite::Whole(Some(other))),
        }
    }

    async fn write_header<T: Bodied>(
        &mut self,
        destination: &Destination,
        (of, copy, people, page): (HeaderOf<'_>, &RecordedCopy, &People, &ObjectPath),
        stored: T,
    ) -> Result<Rewrite, Error> {
        let queued = of.queued;
        let found = FieldMask::new(&copy.field_mask).fingerprint(&stored);
        if copy.written_fingerprint.as_ref() != Some(&found) {
            return Ok(Rewrite::Whole(Some(stored.object())));
        }
        let (forge, url) = of.source.page_of(page).await?;
        let header = Header {
            origin: &queued.origin,
            people,
            source: render::Source {
                forge: &forge,
                url: &url,
            },
            closed: stored.closed(),
            former_name: queued.former_name.as_deref(),
        };
        let mut rendered = stored.clone();
        let composed = header_again(rendered.body(), &header, async |lines| {
            let [composed] = self.compose(destination, [lines], false).await?;
            Ok::<_, Error>(composed)
        })
        .await?;
        let Some(composed) = composed else {
            return Ok(Rewrite::Whole(Some(stored.object())));
        };
        let degraded = degraded_body(&composed);
        *rendered.body() = composed.text;
        let (kind, again) = (queued.origin.kind, rendered.clone());
        let restored = async move |run: &Run<'_>| {
            let whole = ComposeText {
                kind: TextKind::Body,
                text: again.clone().body().clone(),
                spans: Vec::new(),
                blocks: Vec::new(),
            };
            let [composed] = run.compose(destination, [whole], true).await?;
            let mut object = again.clone();
            let degraded = degraded_body(&composed);
            *object.body() = composed.text;
            Ok(Rendered { object, degraded })
        };
        let name = format!("{}/{}", of.path.owner, of.path.name);
        let actors = [&people.author].into_iter().chain(&people.assignees);
        let uses = Uses {
            source_name: Some(name),
            actors: actors.chain(&people.closed_by).cloned().collect(),
            ..Uses::default()
        };
        let write = CopyWrite {
            origin: &queued.origin,
            repository: of.repository,
            replica: of.replica,
            number: None,
            copy: Some(copy),
            parent: None,
            rendered: &rendered,
            object: T::object,
            mask: &copy.field_mask,
            source_fingerprint: &queued.fingerprint,
            degraded,
            render_restore: Some(&restored),
            uses,
            stands_in: false,
            file: None,
            read: Some(stored.object()),
            header_alone: true,
            to_close: false,
        };
        let wrote = self.write_copy(destination, write).await?;
        Ok(self.rewritten(kind, wrote))
    }

    fn rewritten(&mut self, kind: ObjectKind, wrote: Wrote) -> Rewrite {
        if matches!(wrote, Wrote::Written { .. }) {
            self.report.headers_rewritten += 1;
        }
        match self.count_copy(kind, wrote) {
            Some(up_to_date) => Rewrite::Done(up_to_date),
            None => Rewrite::Stopped,
        }
    }
}

/// Where the source shows a queued object; none where the state doesn't say.
fn page(of: HeaderOf<'_>) -> Option<ObjectPath> {
    let (queued, repository) = (of.queued, of.path.clone());
    match queued.origin.kind {
        ObjectKind::Issue => Some(ObjectPath::Issue {
            repository,
            number: queued.number?,
        }),
        ObjectKind::Comment => Some(ObjectPath::Comment {
            repository,
            number: queued.number?,
            key: queued.origin.key.clone(),
        }),
        ObjectKind::Release => Some(ObjectPath::Release {
            repository,
            tag: tags::name_of(queued.tag.as_deref()?).to_string(),
        }),
        _ => None,
    }
}
