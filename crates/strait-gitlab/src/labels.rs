// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Labels as copies: a label of the replica's own project each, never a group's (GL-35),
//! its name, colour and description native. A copy's key is the label's id. GitLab looks a
//! title up by the same path where no label has that id, and answers the labels of the
//! project's groups there too, one a person promoted keeping its id: a label is the copy
//! only once its id and its project are checked, and nothing is written before.
//!
//! From Premium up, a name containing `::` scopes a label, and an issue holds one label of
//! a scope at most. So a zero-width space is written between two colons, whatever the tier,
//! and taken out on read (GL-36).

use gitlab::api::endpoint_prelude::*;
use gitlab::api::projects::labels::{CreateLabel, DeleteLabel, Label as GetLabel};
use serde::Deserialize;
use serde_json::json;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::protocol::{CopyKey, Outcome, ReplicaKey, ReplicaLabel, Written};

use crate::client::Client;
use crate::compose::title_as_stored;
use crate::listing::Listing;
use crate::outcome::Refusal;
use crate::projects::{id_of, identified};
use crate::repositories::built;
use crate::written::{unfinished, written};

/// What keeps two colons from scoping a label.
const ZERO_WIDTH_SPACE: char = '\u{200B}';

/// Two colons as [`unscoped`] writes them, which the kit checks scope nothing (KIT-3).
pub(crate) const UNSCOPED: &str = ":\u{200B}:";

/// A label, as GitLab answers one.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Label {
    pub(crate) id: u64,
    /// As GitLab holds it, which is what an issue takes.
    pub(crate) name: String,
    color: String,
    description: Option<String>,
    /// Whether it is the project's own: false for a group's.
    is_project_label: bool,
}

/// `GET /projects/:id/labels`, without those of its groups.
pub(crate) fn listing(project: u64) -> Listing {
    Listing::new(format!("projects/{project}/labels")).with("include_ancestor_groups", false)
}

impl Label {
    /// Whether it is the project's own.
    pub(crate) fn is_own(&self) -> bool {
        self.is_project_label
    }

    /// The replica label a written fingerprint and a read before write take (GL-39).
    pub(crate) fn copy(self) -> ReplicaLabel {
        ReplicaLabel {
            name: rescoped(&self.name),
            color: self.color.to_ascii_lowercase(),
            description: self.description.unwrap_or_default(),
        }
    }
}

/// `name` with no two colons side by side, which GitLab would take for a scope wherever they
/// are in it.
pub(crate) fn unscoped(name: &str) -> String {
    let mut written = String::with_capacity(name.len());
    for c in name.chars() {
        if c == ':' && written.ends_with(':') {
            written.push(ZERO_WIDTH_SPACE);
        }
        written.push(c);
    }
    written
}

/// The name [`unscoped`] wrote as `stored`.
fn rescoped(stored: &str) -> String {
    let mut name = String::with_capacity(stored.len());
    let mut rest = stored.chars().peekable();
    while let Some(c) = rest.next() {
        let between = name.ends_with(':') && rest.peek() == Some(&':');
        if c != ZERO_WIDTH_SPACE || !between {
            name.push(c);
        }
    }
    name
}

/// `PUT /projects/:id/labels/:label_id`: the fields given, and nothing else. The `gitlab`
/// crate's own sends no description without a name or a colour, which would write a field
/// outside the mask.
#[derive(Debug)]
pub(crate) struct EditLabel<'a> {
    pub(crate) project: u64,
    pub(crate) label: u64,
    pub(crate) new_name: Option<&'a str>,
    pub(crate) color: Option<&'a str>,
    pub(crate) description: Option<&'a str>,
}

impl Endpoint for EditLabel<'_> {
    fn method(&self) -> Method {
        Method::PUT
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}/labels/{}", self.project, self.label).into()
    }

    fn body(&self) -> Result<Option<(&'static str, Vec<u8>)>, BodyError> {
        let mut body = json!({});
        for (field, value) in [
            ("new_name", self.new_name),
            ("color", self.color),
            ("description", self.description),
        ] {
            if let Some(value) = value {
                body[field] = json!(value);
            }
        }
        JsonParams::into_body(&body)
    }
}

/// Creates a label on the project, then re-reads it. Once it exists, a request that fails
/// leaves the item unfinished, never failed, so that it is never created again (ENG-83).
pub(crate) async fn create(
    client: &Client,
    replica: ReplicaKey,
    label: ReplicaLabel,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    for field in ["name", "color"] {
        if !mask.has(field) {
            // GitLab creates no label without either.
            return Err(Outcome::Validation {
                field: Some(field.into()),
            });
        }
    }
    let label = sent(label);
    let mut create = CreateLabel::builder();
    create
        .project(id_of(&replica)?)
        .name(unscoped(&label.name))
        .color(label.color.as_str());
    if mask.has("description") {
        create.description(label.description.as_str());
    }
    let created: Label = client
        .get(&built(create.build())?)
        .await
        .map_err(refused_field)?;
    let copy = CopyKey {
        key: created.id.to_string(),
        number: None,
    };
    let reread = reread(client, replica.clone(), &copy, &label, mask).await;
    Ok(reread.unwrap_or_else(|outcome| Written {
        // The next pass may find the copy as it was sent, and write nothing that would say it.
        degraded: rewritten(&label, mask)
            .then(|| "name".into())
            .into_iter()
            .collect(),
        ..unfinished(replica, copy, Vec::new(), outcome)
    }))
}

/// Edits the label's fields the mask names, once it is known for the copy, then re-reads it.
pub(crate) async fn update(
    client: &Client,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
    label: ReplicaLabel,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let project = id_of(&replica)?;
    let (copy, id) = identified(copy, "label")?;
    find(client, project, id).await?;
    let label = sent(label);
    let name = unscoped(&label.name);
    let edit = EditLabel {
        project,
        label: id,
        new_name: mask.has("name").then_some(name.as_str()),
        color: mask.has("color").then_some(label.color.as_str()),
        description: mask
            .has("description")
            .then_some(label.description.as_str()),
    };
    client.call(&edit).await.map_err(refused_field)?;
    reread(client, replica, &copy, &label, mask).await
}

/// Deletes the label, once it is known for the copy. GitLab strips it from every issue, so the
/// engine looked at what carries it first (GL-38).
pub(crate) async fn delete(
    client: &Client,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
) -> Result<Written, Outcome> {
    let project = id_of(&replica)?;
    let (_, id) = identified(copy, "label")?;
    find(client, project, id).await?;
    let delete = DeleteLabel::builder().project(project).label(id).build();
    client.call(&built(delete)?).await?;
    Ok(written(replica, Vec::new(), Vec::new()))
}

/// A label's copy as GitLab stores it (GL-39).
pub(crate) async fn read(
    client: &Client,
    replica: &ReplicaKey,
    copy: CopyKey,
) -> Result<ReplicaLabel, Outcome> {
    let (_, id) = identified(Some(copy), "label")?;
    Ok(find(client, id_of(replica)?, id).await?.copy())
}

/// The project's own label `id`: none there, or another label, is `not_found`.
pub(crate) async fn find(client: &Client, project: u64, id: u64) -> Result<Label, Outcome> {
    let get = GetLabel::builder().project(project).label(id).build();
    let found: Label = client.get(&built(get)?).await?;
    Some(found)
        .filter(|label| label.id == id && label.is_own())
        .ok_or(Outcome::NotFound)
}

/// The written result from a re-read, never the write's answer (GL-40). A name written
/// unscoped is degraded, though it reads back as it was sent: a filter on the source's name
/// finds nothing (GL-36).
async fn reread(
    client: &Client,
    replica: ReplicaKey,
    copy: &CopyKey,
    sent: &ReplicaLabel,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let stored = read(client, &replica, copy.clone()).await?;
    let mut degraded = mask.differing(sent, &stored);
    if rewritten(sent, mask) && !degraded.iter().any(|field| field == "name") {
        degraded.insert(0, "name".into());
    }
    Ok(Written {
        copy: Some(copy.clone()),
        fingerprint: Some(mask.fingerprint(&stored)),
        ..written(replica, Vec::new(), degraded)
    })
}

/// Whether the name is written, and not as the source has it.
fn rewritten(label: &ReplicaLabel, mask: FieldMask<'_>) -> bool {
    mask.has("name") && unscoped(&label.name) != label.name
}

/// The label as it is sent: its name as GitLab stores one.
fn sent(label: ReplicaLabel) -> ReplicaLabel {
    ReplicaLabel {
        name: title_as_stored(&label.name),
        ..label
    }
}

/// The outcome of a refused write: `path_taken` for a name another label holds, which GitLab
/// answers with a `409` to a create (ADR 0015), and otherwise the field it names under the
/// protocol's name.
fn refused_field(refusal: Refusal) -> Outcome {
    if refusal.conflict() || refusal.taken("title") {
        return Outcome::PathTaken;
    }
    refusal.of_named(&[
        ("title", "name"),
        ("color", "color"),
        ("description", "description"),
    ])
}
