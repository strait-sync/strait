// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Labels (FJ-32): `name`, `color` and `description` native, created and edited by their
//! copy's id, and re-read for the result (FJ-35). Strait never sets `exclusive`, so a name
//! containing `/` is written as it is and never scopes the labels sharing its prefix.

use bytes::Bytes;
use forgejo_api::structs::{CreateLabelOption, EditLabelOption, Label};
use http::Request;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::protocol::{CopyKey, Outcome, ReplicaKey, ReplicaLabel, RepositoryPath, Written};
use strait_sdk::transport::HttpService;

use crate::endpoints::{Endpoints, Route};
use crate::write::{answer, index, json_request, named, unfinished};
use crate::{call, decode, missing};

/// Creates a label, then re-reads it. From the create on, a call that fails leaves the item
/// unfinished, never failed, so that it is never created again (ENG-83).
pub(crate) async fn create(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    label: ReplicaLabel,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    for field in ["name", "color"] {
        if !mask.has(field) {
            // Forgejo creates no label without either.
            return Err(Outcome::Validation {
                field: Some(field.into()),
            });
        }
    }
    let request = create_request(endpoints, &replica.path, &label, mask);
    let created: Label = decode(call(transport, request).await?)?;
    let id = index(created.id, "id")?;
    let copy = CopyKey {
        key: id.to_string(),
        number: None,
    };
    Ok(
        reread(transport, endpoints, replica.clone(), id, &label, mask)
            .await
            .unwrap_or_else(|outcome| unfinished(replica, copy, outcome)),
    )
}

/// Edits a label's fields in the mask by its copy's id, then re-reads it.
pub(crate) async fn update(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
    label: ReplicaLabel,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let Some(id) = copy.and_then(|copy| copy.key.parse::<u64>().ok()) else {
        return Err(Outcome::ProtocolError {
            detail: "a label update names no copy id".into(),
        });
    };
    let request = edit_request(endpoints, &replica.path, id, &label, mask);
    let _: Label = decode(call(transport, request).await?)?;
    reread(transport, endpoints, replica, id, &label, mask).await
}

/// Deletes a label by its copy's id. Forgejo takes it off every issue, its past timeline
/// entries included, so the engine looked at what carries it first (FJ-34).
pub(crate) async fn delete(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
) -> Result<Written, Outcome> {
    let id = named(copy.as_ref())?;
    let request = endpoints.request(&Route::DeleteLabel(&replica.path, id), None);
    call(transport, request).await?;
    Ok(answer(replica))
}

/// A label's create: its name and colour, and its description when the mask holds it.
/// `exclusive` and `is_archived` are never sent (FJ-32).
pub(crate) fn create_request(
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    label: &ReplicaLabel,
    mask: FieldMask<'_>,
) -> Request<Bytes> {
    let option = CreateLabelOption {
        color: label.color.clone(),
        description: mask.has("description").then(|| label.description.clone()),
        exclusive: None,
        is_archived: None,
        name: label.name.clone(),
    };
    json_request(endpoints, &Route::CreateLabel(replica), &option)
}

/// A label's edit: the fields in the mask, and nothing else.
pub(crate) fn edit_request(
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    id: u64,
    label: &ReplicaLabel,
    mask: FieldMask<'_>,
) -> Request<Bytes> {
    let option = EditLabelOption {
        color: mask.has("color").then(|| label.color.clone()),
        description: mask.has("description").then(|| label.description.clone()),
        exclusive: None,
        is_archived: None,
        name: mask.has("name").then(|| label.name.clone()),
    };
    json_request(endpoints, &Route::EditLabel(replica, id), &option)
}

/// The written result from a re-read, never the write's response (FJ-35).
async fn reread(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    id: u64,
    sent: &ReplicaLabel,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let request = endpoints.request(&Route::Label(&replica.path, id), None);
    let (copy, written) = stored_label(decode(call(transport, request).await?)?)?;
    Ok(Written {
        dropped: Vec::new(),
        unfinished: None,
        key: replica,
        degraded: mask.differing(sent, &written),
        copy: Some(copy),
        url: None,
        fingerprint: Some(mask.fingerprint(&written)),
        failed_escapes: Vec::new(),
    })
}

/// A label as Forgejo stores it, with its copy's key: the replica label a written
/// fingerprint and a read before write take. Forgejo answers its colour without `#`, which
/// is normalised as the model writes it (FJ-35).
pub(crate) fn stored_label(stored: Label) -> Result<(CopyKey, ReplicaLabel), Outcome> {
    let copy = CopyKey {
        key: index(stored.id, "id")?.to_string(),
        number: None,
    };
    let color = stored.color.ok_or_else(|| missing("color"))?;
    let digits = color.strip_prefix('#').unwrap_or(&color);
    let label = ReplicaLabel {
        name: stored.name.ok_or_else(|| missing("name"))?,
        color: format!("#{}", digits.to_ascii_lowercase()),
        description: stored.description.unwrap_or_default(),
    };
    Ok((copy, label))
}
