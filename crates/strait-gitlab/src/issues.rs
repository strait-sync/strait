// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Issues as copies: a plain issue of the replica each, under its source's number where the
//! account may give it (GL-21 to GL-25, GL-28). A copy's key is the issue's id, and it is
//! reached by its `iid`, which another issue can take once it is deleted: nothing is
//! written before the id is checked.

use gitlab::api::endpoint_prelude::*;
use gitlab::api::projects::issues::{EditIssue, IssueStateEvent};
use gitlab::api::projects::labels::Label as GetLabel;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::json;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::IssueState;
use strait_sdk::protocol::{CopyKey, Outcome, ReplicaIssue, ReplicaKey, Written};

use crate::client::Client;
use crate::compose::{as_stored, title_as_stored};
use crate::outcome::Refusal;
use crate::projects::id_of;
use crate::repositories::built;

/// The fields GitLab drops whatever their value, without a word, where the account's role
/// doesn't let it set them (GL-8, GL-24): the others it changes for the value they have.
const DROPPED: [&str; 3] = ["locked", "number", "created_at"];

/// `POST /projects/:id/issues`: a whole issue but its state, locked from the start, which
/// the `gitlab` crate's can't be. Its type and whether it is confidential are never written
/// (GL-25).
#[derive(Debug)]
pub(crate) struct CreateIssue<'a> {
    pub(crate) project: u64,
    pub(crate) title: &'a str,
    pub(crate) description: Option<&'a str>,
    pub(crate) labels: &'a [String],
    pub(crate) milestone_id: Option<u64>,
    pub(crate) discussion_locked: Option<bool>,
    pub(crate) iid: Option<u64>,
    pub(crate) created_at: Option<Timestamp>,
}

impl Endpoint for CreateIssue<'_> {
    fn method(&self) -> Method {
        Method::POST
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}/issues", self.project).into()
    }

    fn body(&self) -> Result<Option<(&'static str, Vec<u8>)>, BodyError> {
        let mut body = json!({ "title": self.title });
        if let Some(description) = self.description {
            body["description"] = json!(description);
        }
        if !self.labels.is_empty() {
            body["labels"] = json!(self.labels);
        }
        if let Some(milestone) = self.milestone_id {
            body["milestone_id"] = json!(milestone);
        }
        if let Some(locked) = self.discussion_locked {
            body["discussion_locked"] = json!(locked);
        }
        if let Some(iid) = self.iid {
            body["iid"] = json!(iid);
        }
        if let Some(at) = self.created_at {
            body["created_at"] = json!(at);
        }
        JsonParams::into_body(&body)
    }
}

/// `GET /projects/:id/issues` for one `iid`, with its labels' ids: a single issue's own
/// endpoint answers their names alone.
#[derive(Debug)]
pub(crate) struct FindIssue {
    pub(crate) project: u64,
    pub(crate) iid: u64,
}

impl Endpoint for FindIssue {
    fn method(&self) -> Method {
        Method::GET
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}/issues", self.project).into()
    }

    fn parameters(&self) -> QueryParams<'_> {
        let mut parameters = QueryParams::default();
        parameters
            .push("iids[]", self.iid)
            .push("with_labels_details", true);
        parameters
    }
}

/// An issue, as that listing answers it.
#[derive(Debug, Clone, Deserialize)]
struct Issue {
    id: u64,
    iid: u64,
    title: String,
    description: Option<String>,
    state: State,
    labels: Vec<Id>,
    milestone: Option<Id>,
    /// Null on an issue never locked.
    discussion_locked: Option<bool>,
    created_at: Timestamp,
}

/// An issue, as a write answers it.
#[derive(Debug, Clone, Deserialize)]
struct Answered {
    id: u64,
    iid: u64,
    description: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Opened,
    Closed,
}

#[derive(Debug, Clone, Deserialize)]
struct Id {
    id: u64,
}

/// A label, as GitLab answers one.
#[derive(Debug, Clone, Deserialize)]
struct Label {
    id: u64,
    name: String,
}

impl Issue {
    fn key(&self) -> CopyKey {
        CopyKey {
            key: self.id.to_string(),
            number: Some(self.iid),
        }
    }

    /// The replica issue a written fingerprint and a read before write take (GL-39).
    fn copy(self) -> ReplicaIssue {
        let mut labels: Vec<_> = self
            .labels
            .iter()
            .map(|label| label.id.to_string())
            .collect();
        labels.sort();
        ReplicaIssue {
            labels,
            milestone: self.milestone.map(|milestone| milestone.id.to_string()),
            title: self.title,
            body: self.description.unwrap_or_default(),
            state: match self.state {
                State::Opened => IssueState::Open,
                State::Closed => IssueState::Closed,
            },
            locked: self.discussion_locked == Some(true),
            lock_reason: None,
            number: Some(self.iid),
            created_at: Some(self.created_at),
        }
    }
}

/// Creates an issue, with its source's number and date when the mask holds them (GL-21),
/// locked in the same request (GL-24), then closes it if it is closed, and re-reads it.
///
/// A number another issue holds gives way to the next free one, which GitLab picks. Once
/// the issue exists, a request that fails leaves the item unfinished, never failed, so that
/// it is never created again (ENG-83).
pub(crate) async fn create(
    client: &Client,
    replica: ReplicaKey,
    issue: ReplicaIssue,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let project = id_of(&replica)?;
    if !mask.has("title") {
        // GitLab creates no issue without one.
        return Err(Outcome::Validation {
            field: Some("title".into()),
        });
    }
    let issue = sent(issue);
    let labels = match mask.has("labels") {
        true => label_names(client, project, &issue.labels).await?,
        false => Vec::new(),
    };
    let mut request = CreateIssue {
        project,
        title: &issue.title,
        description: mask.has("body").then_some(issue.body.as_str()),
        labels: &labels,
        milestone_id: milestone(&issue).filter(|_| mask.has("milestone")),
        discussion_locked: mask.has("locked").then_some(issue.locked),
        iid: issue.number.filter(|_| mask.has("number")),
        created_at: issue.created_at.filter(|_| mask.has("created_at")),
    };
    let mut answer = client.get(&request).await;
    let taken = request.iid.is_some()
        && answer
            .as_ref()
            .is_err_and(|refusal: &Refusal| refusal.conflict());
    if taken {
        request.iid = None;
        answer = client.get(&request).await;
    }
    let created: Answered = answer.map_err(refused_field)?;
    let copy = CopyKey {
        key: created.id.to_string(),
        number: Some(created.iid),
    };
    let ran = mask.has("body") && ran_command(&issue.body, created.description.as_deref());
    let finished = async {
        if mask.has("state") && issue.state == IssueState::Closed {
            let close = edit(project, created.iid)
                .state_event(IssueStateEvent::Close)
                .build();
            client.call(&built(close)?).await?;
        }
        let mut written = reread(client, replica.clone(), &copy, &issue, mask).await?;
        if taken {
            written.dropped.retain(|field| field != "number");
        }
        Ok(written)
    };
    let written = finished
        .await
        .unwrap_or_else(|outcome| unfinished(replica, copy.clone(), outcome));
    Ok(with_failed_escape(written, ran))
}

/// Sets the issue's fields the mask names, in one request, then re-reads it. A reopen is
/// three (GL-24): GitLab reopens no locked issue, whatever else the request says, so it is
/// unlocked with the other fields, reopened, and locked again, even when it can't be
/// reopened.
pub(crate) async fn update(
    client: &Client,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
    issue: ReplicaIssue,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let project = id_of(&replica)?;
    let (copy, iid) = numbered(copy)?;
    let stored = find(client, project, &copy, iid).await?;
    let issue = sent(issue);
    let mut content = edit(project, iid);
    let mut changes = mask.has("title") || mask.has("body");
    if mask.has("title") {
        content.title(issue.title.as_str());
    }
    if mask.has("body") {
        content.description(issue.body.as_str());
    }
    if mask.has("milestone") {
        // GitLab clears it at 0.
        content.milestone_id(milestone(&issue).unwrap_or(0));
        changes = true;
    }
    if mask.has("labels") {
        let names = label_names(client, project, &issue.labels).await?;
        match names.is_empty() {
            true => content.clear_labels(),
            false => content.labels(names),
        };
        changes = true;
    }
    let stored_locked = stored.discussion_locked == Some(true);
    let locked = if mask.has("locked") {
        issue.locked
    } else {
        stored_locked
    };
    let reopened = mask.has("state") && issue.state == IssueState::Open;
    let reopened = reopened && stored.state == State::Closed;
    if reopened && stored_locked {
        content.discussion_locked(false);
        changes = true;
    }
    if !reopened {
        if mask.has("state") && issue.state == IssueState::Closed {
            content.state_event(IssueStateEvent::Close);
            changes = true;
        }
        if mask.has("locked") {
            content.discussion_locked(locked);
            changes = true;
        }
    }
    let mut ran = false;
    if changes {
        let answered: Answered = client
            .get(&built(content.build())?)
            .await
            .map_err(refused_field)?;
        ran = mask.has("body") && ran_command(&issue.body, answered.description.as_deref());
    }
    if reopened {
        let reopen = edit(project, iid)
            .state_event(IssueStateEvent::Reopen)
            .build();
        let reopened = client.call(&built(reopen)?).await;
        if locked {
            let lock = edit(project, iid).discussion_locked(true).build();
            client.call(&built(lock)?).await?;
        }
        reopened?;
    }
    let written = reread(client, replica, &copy, &issue, mask).await?;
    Ok(with_failed_escape(written, ran))
}

/// An issue's copy as GitLab stores it (GL-39).
pub(crate) async fn read(
    client: &Client,
    replica: &ReplicaKey,
    copy: CopyKey,
) -> Result<ReplicaIssue, Outcome> {
    let (copy, iid) = numbered(Some(copy))?;
    Ok(find(client, id_of(replica)?, &copy, iid).await?.copy())
}

/// The issue of a copy, by its `iid`. None there, or another issue, is `not_found`.
async fn find(client: &Client, project: u64, copy: &CopyKey, iid: u64) -> Result<Issue, Outcome> {
    let found: Vec<Issue> = client.get(&FindIssue { project, iid }).await?;
    found
        .into_iter()
        .find(|issue| issue.key() == *copy)
        .ok_or(Outcome::NotFound)
}

/// The written result from a re-read, never the write's answer (GL-40): the fingerprint of
/// the fields as GitLab stored them, and those it dropped or stored otherwise.
async fn reread(
    client: &Client,
    replica: ReplicaKey,
    copy: &CopyKey,
    sent: &ReplicaIssue,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let stored = read(client, &replica, copy.clone()).await?;
    let differing = mask.differing(sent, &stored).into_iter();
    let (dropped, degraded) = differing.partition(|field| DROPPED.contains(&field.as_str()));
    Ok(Written {
        key: replica,
        copy: Some(copy.clone()),
        fingerprint: Some(mask.fingerprint(&stored)),
        dropped,
        degraded,
        unfinished: None,
        failed_escapes: Vec::new(),
    })
}

/// The result of a copy that exists and whose write failed after that (ENG-83).
pub(crate) fn unfinished(replica: ReplicaKey, copy: CopyKey, outcome: Outcome) -> Written {
    Written {
        key: replica,
        copy: Some(copy),
        fingerprint: None,
        dropped: Vec::new(),
        degraded: Vec::new(),
        unfinished: Some(outcome),
        failed_escapes: Vec::new(),
    }
}

/// `written`, its body named when GitLab ran a command in it (NEU-21): the fields that
/// differ may be the command's doing, and say nothing of what GitLab can hold.
pub(crate) fn with_failed_escape(written: Written, ran: bool) -> Written {
    if !ran {
        return written;
    }
    Written {
        dropped: Vec::new(),
        degraded: Vec::new(),
        failed_escapes: vec!["body".into()],
        ..written
    }
}

/// Whether GitLab ran a command in a body: it takes the lines it ran out of the text it
/// answers.
pub(crate) fn ran_command(sent: &str, answered: Option<&str>) -> bool {
    answered.unwrap_or_default() != sent
}

/// The issue as it is sent: its texts as GitLab stores them.
fn sent(issue: ReplicaIssue) -> ReplicaIssue {
    ReplicaIssue {
        title: title_as_stored(&issue.title),
        body: as_stored(&issue.body),
        ..issue
    }
}

fn edit<'a>(project: u64, iid: u64) -> gitlab::api::projects::issues::EditIssueBuilder<'a> {
    let mut edit = EditIssue::builder();
    edit.project(project).issue(iid);
    edit
}

/// A copy with its `iid`, which an update and a read reach it by.
fn numbered(copy: Option<CopyKey>) -> Result<(CopyKey, u64), Outcome> {
    let number = copy.as_ref().and_then(|copy| copy.number);
    copy.zip(number).ok_or_else(|| Outcome::ProtocolError {
        detail: "an issue's copy names no number".into(),
    })
}

fn milestone(issue: &ReplicaIssue) -> Option<u64> {
    issue.milestone.as_deref().and_then(|id| id.parse().ok())
}

/// The names the label copies have now, which is what GitLab takes. One that is gone is left
/// out, and the read back names the labels. GitLab looks a name up by the same path: an
/// answer with another id isn't the label.
async fn label_names(
    client: &Client,
    project: u64,
    copies: &[String],
) -> Result<Vec<String>, Outcome> {
    let mut names = Vec::with_capacity(copies.len());
    for id in copies.iter().filter_map(|key| key.parse::<u64>().ok()) {
        let get = GetLabel::builder().project(project).label(id).build();
        match client.get::<Label, _>(&built(get)?).await {
            Ok(label) if label.id == id => names.push(label.name),
            Ok(_) => {}
            Err(refusal) if refusal.outcome == Outcome::NotFound => {}
            Err(refusal) => return Err(refusal.into()),
        }
    }
    Ok(names)
}

/// The outcome of a refused write, the field GitLab names under the protocol's name.
fn refused_field(refusal: Refusal) -> Outcome {
    let field = [("title", "title"), ("description", "body")]
        .into_iter()
        .find(|(named, _)| refusal.names(named));
    match field {
        Some((_, field)) => refusal.of_field(field),
        None => refusal.outcome,
    }
}
