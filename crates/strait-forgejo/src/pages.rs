// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The pages of a replica and of what it holds, which the URLs of its source are rewritten to
//! (CLI-21, ENG-43).

use strait_sdk::protocol::{ObjectPath, Outcome, RepositoryPath, RevisionKind};
use strait_sdk::request::url_with_segments;
use url::Url;

use crate::endpoints::Endpoints;

/// The page of a replica, or of an object it holds. An account or a team has none: a mention
/// never links one of the destination's (ADR 0007).
pub(crate) fn url_of(endpoints: &Endpoints, object: &ObjectPath) -> Result<Url, Outcome> {
    // The page at `segments` then `path` under a repository's.
    let under = |repository: &RepositoryPath, segments: &[&str], path: &str| {
        let page = endpoints.page(&repository.owner, &repository.name);
        url_with_segments(&page, segments.iter().copied().chain(path.split('/')))
    };
    let issue = |repository, number: u64| under(repository, &["issues"], &number.to_string());
    // Forgejo names a revision's kind in the path. Without one it only guesses, on a route it
    // keeps for old links.
    let source = |repository, revision: &Option<RevisionKind>, path| match revision {
        Some(RevisionKind::Branch) => under(repository, &["src", "branch"], path),
        Some(RevisionKind::Tag) => under(repository, &["src", "tag"], path),
        Some(RevisionKind::Commit) => under(repository, &["src", "commit"], path),
        None => under(repository, &["src"], path),
    };
    Ok(match object {
        ObjectPath::Repository { owner, name } => endpoints.page(owner, name),
        ObjectPath::Issue { repository, number } => issue(repository, *number),
        ObjectPath::Comment {
            repository,
            number,
            key,
        } => {
            let mut page = issue(repository, *number);
            page.set_fragment(Some(&format!("issuecomment-{key}")));
            page
        }
        ObjectPath::Release { repository, tag } => under(repository, &["releases", "tag"], tag),
        ObjectPath::Commit { repository, sha } => under(repository, &["commit"], sha),
        ObjectPath::Blob {
            repository,
            path,
            revision,
            first_line,
            last_line,
        } => {
            let mut page = source(repository, revision, path);
            let lines = first_line.map(|first| match last_line {
                Some(last) => format!("L{first}-L{last}"),
                None => format!("L{first}"),
            });
            page.set_fragment(lines.as_deref());
            page
        }
        ObjectPath::Tree {
            repository,
            path,
            revision,
        } => source(repository, revision, path),
        // Nor is an asset's file ever linked: only its release is (ENG-43).
        ObjectPath::Asset { .. } | ObjectPath::Account { .. } | ObjectPath::Team { .. } => {
            return Err(Outcome::refused("the source role"));
        }
    })
}
