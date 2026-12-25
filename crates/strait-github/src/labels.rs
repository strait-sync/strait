// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reading labels (GH-15, GH-20, GH-28, GH-34).
//!
//! A flagged repository's labels are listed whole, `GET /repos/{o}/{r}/labels`, every page,
//! and diffed by the engine against the sync state: labels can't be read by update time. An
//! issue read carries its labels whole too, so the issue listing reports them in the same
//! pass (GH-20). A label's origin is its `id`, never its name; its colour is normalised to
//! `#rrggbb` in lowercase.

use serde::Deserialize;
use strait_sdk::model::{Label, ObjectKind, Origin, Snapshot};
use strait_sdk::protocol::{Cursor, IncompleteObject, List, Listed, Outcome, RepositoryPath};
use strait_sdk::request::{url_with_segments, with_query};

use crate::client::Client;
use crate::endpoints::Endpoints;
use crate::{WHOLE_LISTING, rest};

/// Every label of a repository.
pub(crate) async fn list(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    arguments: List,
) -> Result<Listed, Outcome> {
    let url = with_query(labels_url(endpoints, &arguments.path), "per_page", "100");
    let listing: rest::Listing<RestLabel> = rest::all_pages(client, url.as_str(), "labels").await?;
    let mut listed = Listed {
        relations: Vec::new(),
        snapshots: Vec::new(),
        incomplete: Vec::new(),
        cursor: Cursor(WHOLE_LISTING.to_string()),
    };
    for label in listing.items {
        match label.into_label(instance, &arguments.repository) {
            Ok(label) => listed.snapshots.push(Snapshot::Label(label)),
            Err(incomplete) => listed.incomplete.push(incomplete),
        }
    }
    Ok(listed)
}

fn labels_url(endpoints: &Endpoints, path: &RepositoryPath) -> url::Url {
    url_with_segments(
        &endpoints.api,
        ["repos", path.owner.as_str(), &path.name, "labels"],
    )
}

/// A label as GitHub's REST API answers it, in a listing or on an issue.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RestLabel {
    pub(crate) id: u64,
    name: String,
    color: String,
    description: Option<String>,
}

impl RestLabel {
    pub(crate) fn origin(&self, instance: &str) -> Origin {
        Origin {
            instance: instance.to_string(),
            kind: ObjectKind::Label,
            key: self.id.to_string(),
        }
    }

    /// The label's snapshot, or the field that keeps it from being one (GH-36).
    pub(crate) fn into_label(
        self,
        instance: &str,
        repository: &Origin,
    ) -> Result<Label, IncompleteObject> {
        let Some(color) = color(&self.color) else {
            // The forge's value itself is never logged (ADR 0016).
            return Err(IncompleteObject {
                origin: self.origin(instance),
                fields: vec!["color".into()],
                reason: "GitHub answered a colour the model can't read".into(),
            });
        };
        Ok(Label {
            origin: self.origin(instance),
            repository: repository.clone(),
            name: self.name,
            color,
            description: self.description.filter(|text| !text.is_empty()),
        })
    }
}

/// A colour as the model holds it: `#rrggbb` in lowercase. GitHub answers six hex digits
/// without `#` (GH-34); anything else isn't a colour.
pub(crate) fn color(github: &str) -> Option<String> {
    let digits = github.strip_prefix('#').unwrap_or(github);
    (digits.len() == 6 && digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| format!("#{}", digits.to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_colour_is_normalised_to_lowercase_hex_with_a_hash() {
        assert_eq!(color("d73a4a").as_deref(), Some("#d73a4a"));
        assert_eq!(color("D73A4A").as_deref(), Some("#d73a4a"));
        assert_eq!(color("#00ff00").as_deref(), Some("#00ff00"));
        for not_a_colour in ["", "fff", "d73a4a0", "g73a4a", "##d73a4a"] {
            assert_eq!(color(not_a_colour), None, "{not_a_colour:?}");
        }
    }
}
