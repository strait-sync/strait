// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Where an instance's API, GraphQL and Git endpoints are.

use strait_sdk::protocol::RepositoryPath;
use strait_sdk::request::url_with_segments;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Endpoints {
    /// The REST API root, ending in `/`.
    pub(crate) api: Url,
    pub(crate) graphql: Url,
    /// The web and Git root, ending in `/`.
    pub(crate) web: Url,
}

impl Endpoints {
    /// github.com's endpoints for `https://github.com`; for any other base URL, the layout
    /// GitHub Enterprise Server documents (`/api/v3`, `/api/graphql`), which the offline
    /// tests serve. GitHub Enterprise Server itself isn't supported in the milestone.
    pub(crate) fn for_instance(url: &Url) -> Self {
        if url.host_str() == Some("github.com") {
            return Endpoints {
                api: Url::parse("https://api.github.com/").expect("a valid URL"),
                graphql: Url::parse("https://api.github.com/graphql").expect("a valid URL"),
                web: Url::parse("https://github.com/").expect("a valid URL"),
            };
        }
        let web = url_with_segments(url, [""]);
        Endpoints {
            api: url_with_segments(url, ["api", "v3", ""]),
            graphql: url_with_segments(url, ["api", "graphql"]),
            web,
        }
    }

    /// A repository's HTTPS Git remote (GH-40).
    pub(crate) fn git_remote(&self, repository: &RepositoryPath) -> Url {
        url_with_segments(
            &self.web,
            [
                repository.owner.as_str(),
                &format!("{}.git", repository.name),
            ],
        )
    }

    /// A repository's page on the forge.
    pub(crate) fn repository_page(&self, repository: &RepositoryPath) -> Url {
        url_with_segments(&self.web, [repository.owner.as_str(), &repository.name])
    }

    /// The page at `segments` under a repository's.
    pub(crate) fn under<'a>(
        &self,
        repository: &RepositoryPath,
        segments: impl IntoIterator<Item = &'a str>,
    ) -> Url {
        url_with_segments(&self.repository_page(repository), segments)
    }

    /// An issue's page on the forge.
    pub(crate) fn issue_page(&self, repository: &RepositoryPath, number: u64) -> Url {
        self.under(repository, ["issues", &number.to_string()])
    }

    /// An account's profile.
    pub(crate) fn profile(&self, login: &str) -> Url {
        url_with_segments(&self.web, [login])
    }

    /// A team's page.
    pub(crate) fn team(&self, organization: &str, team: &str) -> Url {
        url_with_segments(&self.web, ["orgs", organization, "teams", team])
    }
}
