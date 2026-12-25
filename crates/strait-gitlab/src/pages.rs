// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The pages of a replica and of what it holds, which the URLs of its source are rewritten to
//! (CLI-21, ENG-43).

use strait_sdk::protocol::{ObjectPath, Outcome, RepositoryPath, RevisionKind};
use url::Url;

use crate::client::Client;

/// The page of a replica, or of an object it holds. An account or a team has none: a mention
/// never links one of the destination's (ADR 0007).
pub(crate) fn url_of(client: &Client, object: &ObjectPath) -> Result<Url, Outcome> {
    // The page at `segments` then `path` under a project's, whose group has a path of its own.
    // GitLab tells by itself where a revision's name ends in a path, but takes a name for the
    // tag's where a branch has it too, unless `ref_type` says which.
    let under = |repository: &RepositoryPath, segments: &[&str], path: &str| {
        let project = repository.owner.split('/').chain([&*repository.name, "-"]);
        client.under(
            project
                .chain(segments.iter().copied())
                .chain(path.split('/')),
        )
    };
    let at = |mut page: Url, revision: &Option<RevisionKind>| {
        let kind = match revision {
            Some(RevisionKind::Branch) => "heads",
            Some(RevisionKind::Tag) => "tags",
            Some(RevisionKind::Commit) | None => return page,
        };
        page.query_pairs_mut().append_pair("ref_type", kind);
        page
    };
    let issue = |repository, number: u64| under(repository, &["issues"], &number.to_string());
    Ok(match object {
        ObjectPath::Repository { owner, name } => {
            client.under(owner.split('/').chain([name.as_str()]))
        }
        ObjectPath::Issue { repository, number } => issue(repository, *number),
        ObjectPath::Comment {
            repository,
            number,
            key,
        } => {
            let mut page = issue(repository, *number);
            page.set_fragment(Some(&format!("note_{key}")));
            page
        }
        // GitLab takes the tag as one segment, a `/` in it encoded.
        ObjectPath::Release { repository, tag } => {
            let project = repository.owner.split('/');
            client.under(project.chain([&*repository.name, "-", "releases", tag.as_str()]))
        }
        ObjectPath::Commit { repository, sha } => under(repository, &["commit"], sha),
        ObjectPath::Blob {
            repository,
            path,
            revision,
            first_line,
            last_line,
        } => {
            let mut page = at(under(repository, &["blob"], path), revision);
            let lines = first_line.map(|first| match last_line {
                Some(last) => format!("L{first}-{last}"),
                None => format!("L{first}"),
            });
            page.set_fragment(lines.as_deref());
            page
        }
        ObjectPath::Tree {
            repository,
            path,
            revision,
        } => at(under(repository, &["tree"], path), revision),
        // Nor is an asset's file ever linked: only its release is (ENG-43).
        ObjectPath::Asset { .. } | ObjectPath::Account { .. } | ObjectPath::Team { .. } => {
            return Err(Outcome::refused("the source role"));
        }
    })
}
