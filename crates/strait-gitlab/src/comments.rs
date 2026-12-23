// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Comments as copies: a note of the issue's copy each (GL-26, GL-27). A copy's key is the
//! note's id, and its number its issue's `iid`: GitLab finds a note under its issue alone.

use gitlab::api::endpoint_prelude::*;
use gitlab::api::projects::issues::notes::{CreateIssueNote, DeleteIssueNote, EditIssueNote};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Map, Value};
use strait_sdk::field_mask::FieldMask;
use strait_sdk::protocol::{CopyKey, Outcome, ReplicaComment, ReplicaKey, Written};

use crate::client::Client;
use crate::compose::as_stored;
use crate::outcome::Refusal;
use crate::projects::id_of;
use crate::repositories::built;
use crate::written::{ran_command, unfinished, updated, with_failed_escape, written};

/// `GET /projects/:id/issues/:iid/notes/:note_id`: the `gitlab` crate only lists them.
#[derive(Debug)]
pub(crate) struct GetNote {
    pub(crate) project: u64,
    pub(crate) issue: u64,
    pub(crate) note: u64,
}

impl Endpoint for GetNote {
    fn method(&self) -> Method {
        Method::GET
    }

    fn endpoint(&self) -> Cow<'static, str> {
        let GetNote {
            project,
            issue,
            note,
        } = self;
        format!("projects/{project}/issues/{issue}/notes/{note}").into()
    }
}

/// A note, as GitLab answers one.
#[derive(Debug, Clone, Deserialize)]
struct Note {
    id: u64,
    body: String,
    created_at: Timestamp,
    /// What the commands in its text changed, in the answer to a write alone.
    #[serde(default)]
    commands_changes: Map<String, Value>,
}

/// The answer to a write, which has no `id` when its text was commands and nothing else: no
/// note was made.
#[derive(Debug, Deserialize)]
struct Made {
    id: Option<u64>,
    #[serde(default)]
    commands_changes: Map<String, Value>,
}

impl Note {
    /// Reads the answer to a write: none when GitLab ran all of its text as commands, and
    /// made no note of it.
    fn answered(answer: &[u8]) -> Result<Option<Self>, Outcome> {
        let made: Made = crate::client::decode(answer)?;
        match made.id {
            Some(_) => crate::client::decode(answer).map(Some),
            None if !made.commands_changes.is_empty() => Ok(None),
            None => Err(Outcome::ProtocolError {
                detail: "GitLab answered a comment's write with no note".into(),
            }),
        }
    }

    /// Whether GitLab ran a command in the text sent (NEU-21). One that changes nothing
    /// leaves no change listed, but its line is gone all the same.
    fn ran_command(&self, sent: &str) -> bool {
        !self.commands_changes.is_empty() || ran_command(sent, Some(&self.body))
    }

    fn copy(self) -> ReplicaComment {
        ReplicaComment {
            body: self.body,
            created_at: Some(self.created_at),
        }
    }
}

/// Creates a note under its issue's copy, with its source's date when the mask holds it
/// (GL-26), then re-reads it. Once it exists, a request that fails leaves the item
/// unfinished, never failed, so that it is never created again (ENG-83).
pub(crate) async fn create(
    client: &Client,
    replica: ReplicaKey,
    parent: Option<CopyKey>,
    comment: ReplicaComment,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let project = id_of(&replica)?;
    let Some(issue) = parent.and_then(|parent| parent.number) else {
        return Err(Outcome::ProtocolError {
            detail: "a comment create names no issue copy number".into(),
        });
    };
    if !mask.has("body") {
        // GitLab creates no note without one, and the attribution header is in it.
        return Err(Outcome::Validation {
            field: Some("body".into()),
        });
    }
    let comment = sent(comment);
    let mut create = CreateIssueNote::builder();
    create
        .project(project)
        .issue(issue)
        .body(comment.body.as_str());
    let created_at = comment.created_at.filter(|_| mask.has("created_at"));
    if let Some(at) = created_at {
        // The crate takes another library's date.
        create.created_at(at.to_string().parse().map_err(|_| Outcome::Validation {
            field: Some("created_at".into()),
        })?);
    }
    let answer = client.call(&built(create.build())?).await;
    let Some(created) = Note::answered(&answer.map_err(refused_field)?)? else {
        let none = written(replica, Vec::new(), Vec::new());
        return Ok(with_failed_escape(none, true));
    };
    let ran = created.ran_command(&comment.body);
    let copy = CopyKey {
        key: created.id.to_string(),
        number: Some(issue),
    };
    let reread = reread(client, replica.clone(), &copy, &comment, mask).await;
    let written = reread.unwrap_or_else(|outcome| {
        let answered = ReplicaComment {
            created_at: Some(created.created_at),
            ..comment.clone()
        };
        let dropped = mask.differing(&comment, &answered);
        unfinished(replica, copy, dropped, outcome)
    });
    Ok(with_failed_escape(written, ran))
}

/// Edits a note's text, when the mask holds it, then re-reads it. An edit runs commands too.
pub(crate) async fn update(
    client: &Client,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
    comment: ReplicaComment,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let (copy, issue, note) = note_of(copy)?;
    let comment = sent(comment);
    let mut ran = false;
    if mask.has("body") {
        let edit = EditIssueNote::builder()
            .project(id_of(&replica)?)
            .issue(issue)
            .note(note)
            .body(comment.body.as_str())
            .build();
        let answer = client.call(&built(edit)?).await;
        let edited = Note::answered(&answer.map_err(refused_field)?)?;
        ran = edited.is_none_or(|edited| edited.ran_command(&comment.body));
    }
    let reread = reread(client, replica.clone(), &copy, &comment, mask).await;
    updated(reread, replica, copy, ran)
}

/// Deletes a note, which its author may at any role (GL-27).
pub(crate) async fn delete(
    client: &Client,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
) -> Result<Written, Outcome> {
    let (_, issue, note) = note_of(copy)?;
    let delete = DeleteIssueNote::builder()
        .project(id_of(&replica)?)
        .issue(issue)
        .note(note)
        .build();
    client.call(&built(delete)?).await?;
    Ok(written(replica, Vec::new(), Vec::new()))
}

/// A note's copy as GitLab stores it (GL-39).
pub(crate) async fn read(
    client: &Client,
    replica: &ReplicaKey,
    copy: CopyKey,
) -> Result<ReplicaComment, Outcome> {
    let (_, issue, note) = note_of(Some(copy))?;
    let project = id_of(replica)?;
    let get = GetNote {
        project,
        issue,
        note,
    };
    Ok(client.get::<Note, _>(&get).await?.copy())
}

/// The written result from a re-read, never the write's answer (GL-40).
async fn reread(
    client: &Client,
    replica: ReplicaKey,
    copy: &CopyKey,
    sent: &ReplicaComment,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let stored = read(client, &replica, copy.clone()).await?;
    let differing = mask.differing(sent, &stored).into_iter();
    let (dropped, degraded) = differing.partition(|field| field == "created_at");
    Ok(Written {
        copy: Some(copy.clone()),
        fingerprint: Some(mask.fingerprint(&stored)),
        ..written(replica, dropped, degraded)
    })
}

/// The comment as it is sent: its text as GitLab stores it.
fn sent(comment: ReplicaComment) -> ReplicaComment {
    ReplicaComment {
        body: as_stored(&comment.body),
        ..comment
    }
}

/// A copy, with its issue's `iid` and its own id.
fn note_of(copy: Option<CopyKey>) -> Result<(CopyKey, u64, u64), Outcome> {
    let missing = || Outcome::ProtocolError {
        detail: "a comment's copy names no issue number or no note id".into(),
    };
    let copy = copy.ok_or_else(missing)?;
    let issue = copy.number.ok_or_else(missing)?;
    let note = copy.key.parse().map_err(|_| missing())?;
    Ok((copy, issue, note))
}

/// The outcome of a refused write, the text GitLab names under the protocol's name.
fn refused_field(refusal: Refusal) -> Outcome {
    if refusal.names("note") || refusal.names("body") {
        refusal.of_field("body")
    } else {
        refusal.outcome
    }
}
