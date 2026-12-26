// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What carries a label's or a milestone's copy, which is deleted only when no native object
//! does (FJ-34, ENG-74): Forgejo lists a repository's issues and its pull requests together,
//! in every state.
//!
//! The listing filters by names, cut at commas, and leaves out one it doesn't know, or every
//! filter if it knows none. So it is only a way to read less: each entry says itself which
//! labels it carries and which milestone it belongs to, and that decides.

use forgejo_api::structs::{Issue, Label, Milestone};
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{
    Carrier, CarrierKind, Carriers, CarriersFound, CopyKey, Outcome, RepositoryPath,
};
use strait_sdk::transport::HttpService;

use crate::endpoints::{Endpoints, Route};
use crate::read::not_found_or_no_access;
use crate::write::index;
use crate::{call, decode, listing, missing};

/// Every issue and pull request of a replica that carries a copy.
pub(crate) async fn list(
    transport: &HttpService,
    endpoints: &Endpoints,
    arguments: Carriers,
) -> Result<CarriersFound, Outcome> {
    let Carriers {
        kind,
        replica,
        copy,
    } = arguments;
    if !matches!(kind, ObjectKind::Label | ObjectKind::Milestone) {
        return Err(Outcome::refused(format!("what carries a {kind}")));
    }
    let id = copy.key.parse().map_err(|_| Outcome::ProtocolError {
        detail: format!("what carries a {kind} is asked by no copy id"),
    })?;
    let filter = match filter(transport, endpoints, &replica.path, (kind, id)).await {
        Err(Outcome::NotFound) => {
            return Err(not_found_or_no_access(transport, endpoints, &replica).await);
        }
        filter => filter?,
    };
    // The oldest first, so that one created meanwhile moves none to a page already read.
    let mut query = vec![("state", "all"), ("sort", "oldest")];
    if let Some((name, value)) = &filter {
        query.push((name, value));
    }
    let mut carriers = Vec::new();
    let listed = (Route::Issues(&replica.path), &query[..]);
    let at = (transport, endpoints);
    listing::each(
        at,
        &replica,
        listed,
        |issue: &Issue| issue.id,
        |key, issue| {
            if carries(&issue, (kind, id))? {
                carriers.push(Carrier {
                    kind: match issue.pull_request {
                        Some(_) => CarrierKind::ChangeRequest,
                        None => CarrierKind::Issue,
                    },
                    object: CopyKey {
                        key: key.to_string(),
                        number: Some(index(issue.number, "number")?),
                    },
                });
            }
            Ok(())
        },
    )
    .await?;
    Ok(CarriersFound { carriers })
}

/// The query that lists what carries a copy, by the name it has now, which a person may have
/// changed; none for a label whose name holds a comma. A milestone is asked for by its title
/// and its id: Forgejo takes either, the title first, and another's may be that very number.
async fn filter(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    (kind, id): (ObjectKind, u64),
) -> Result<Option<(&'static str, String)>, Outcome> {
    if kind == ObjectKind::Milestone {
        let request = endpoints.request(&Route::Milestone(replica, id), None);
        let stored: Milestone = decode(call(transport, request).await?)?;
        let title = stored.title.ok_or_else(|| missing("title"))?;
        return Ok(Some(("milestones", format!("{title},{id}"))));
    }
    let request = endpoints.request(&Route::Label(replica, id), None);
    let stored: Label = decode(call(transport, request).await?)?;
    let name = stored.name.ok_or_else(|| missing("name"))?;
    Ok((!name.contains(',')).then_some(("labels", name)))
}

/// Whether an issue says it carries the copy.
fn carries(issue: &Issue, (kind, id): (ObjectKind, u64)) -> Result<bool, Outcome> {
    if kind == ObjectKind::Milestone {
        return match &issue.milestone {
            Some(milestone) => Ok(index(milestone.id, "milestone.id")? == id),
            None => Ok(false),
        };
    }
    for label in issue.labels.iter().flatten() {
        if index(label.id, "labels.id")? == id {
            return Ok(true);
        }
    }
    Ok(false)
}
