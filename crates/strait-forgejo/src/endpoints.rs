// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Forgejo endpoints Strait calls. Every value from a source goes into its own path
//! segment (FJ-2).

use strait_sdk::protocol::RepositoryPath;
use strait_sdk::request::url_with_segments;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Endpoints {
    api: Url,
    web: Url,
}

impl Endpoints {
    pub(crate) fn for_instance(url: &Url) -> Self {
        Endpoints {
            api: url_with_segments(url, ["api", "v1", ""]),
            web: url_with_segments(url, [""]),
        }
    }

    /// `POST /orgs/{org}/repos`.
    pub(crate) fn organization_repositories(&self, organization: &str) -> Url {
        url_with_segments(&self.api, ["orgs", organization, "repos"])
    }

    /// `/repos/{owner}/{repo}`.
    pub(crate) fn repository(&self, repository: &RepositoryPath) -> Url {
        url_with_segments(
            &self.api,
            ["repos", repository.owner.as_str(), &repository.name],
        )
    }

    pub(crate) fn git_remote(&self, repository: &RepositoryPath) -> Url {
        url_with_segments(
            &self.web,
            [
                repository.owner.as_str(),
                &format!("{}.git", repository.name),
            ],
        )
    }
}
