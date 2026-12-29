// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A GitLab instance, as a destination (KIT-7, KIT-8).

use async_trait::async_trait;
use http::{Method, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use strait_gitlab::API;
use strait_kit::{Change, Fetched, Made, Page, Push, Stage, StageError, Staged};
use strait_sdk::protocol::{RepositoryPath, Side};
use url::Url;

use super::{Answer, Hand, Hands, POLL, POLLS, unanswered};

/// Projects a page: the most GitLab gives.
const PAGE: usize = 100;

/// An issue's texts as its page shows them.
const SHOWN: &str = "query($project: ID!, $issue: String!) { \
    project(fullPath: $project) { issue(iid: $issue) { titleHtml descriptionHtml } } }";

pub struct GitLab {
    hands: Hands,
}

#[derive(Deserialize)]
struct Project {
    path: String,
    marked_for_deletion_on: Option<String>,
}

#[derive(Deserialize)]
struct Issue {
    id: u64,
    iid: u64,
}

/// A release's link, by the URL it was given.
#[derive(Deserialize)]
struct Link {
    name: String,
    url: String,
}

#[derive(Deserialize)]
struct Label {
    name: String,
}

#[derive(Deserialize)]
struct Rendered {
    html: String,
}

#[derive(Deserialize)]
struct Asked {
    data: Option<Data>,
}

#[derive(Deserialize)]
struct Data {
    project: Option<Holding>,
}

#[derive(Deserialize)]
struct Holding {
    issue: Option<Shown>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Shown {
    title_html: Option<String>,
    description_html: Option<String>,
}

impl GitLab {
    pub fn new(hands: Hands) -> GitLab {
        GitLab { hands }
    }

    async fn ask(
        &self,
        what: &'static str,
        method: Method,
        url: Url,
        body: Option<Value>,
    ) -> Staged<Answer> {
        let answer = self.hands.main.ask(API, method, &url, body.as_ref()).await;
        answer.map_err(unanswered(what))
    }

    async fn listed<T: DeserializeOwned>(&self, what: &'static str, at: Url) -> Staged<Vec<T>> {
        let mut found = Vec::new();
        for page in 1.. {
            let mut url = at.clone();
            url.query_pairs_mut()
                .append_pair("per_page", &PAGE.to_string())
                .append_pair("page", &page.to_string());
            let held: Vec<T> = self.ask(what, Method::GET, url, None).await?.read(what)?;
            let last = held.len() < PAGE;
            found.extend(held);
            if last {
                break;
            }
        }
        Ok(found)
    }

    /// The URL of `rest` under a project's, which GitLab takes by its whole path as one segment.
    fn under(&self, repository: &RepositoryPath, rest: &[&str]) -> Url {
        let project = whole(repository);
        let project = ["api", "v4", "projects", &project];
        let hand: &Hand = &self.hands.main;
        hand.at(project.into_iter().chain(rest.iter().copied()))
    }
}

fn whole(repository: &RepositoryPath) -> String {
    format!("{}/{}", repository.owner, repository.name)
}

#[async_trait]
impl Stage for GitLab {
    async fn repositories(&self, namespace: &str) -> Staged<Vec<String>> {
        let url = self
            .hands
            .main
            .at(["api", "v4", "groups", namespace, "projects"]);
        let held: Vec<Project> = self.listed("a group's projects", url).await?;
        let live = held
            .into_iter()
            .filter(|held| held.marked_for_deletion_on.is_none());
        Ok(live.map(|project| project.path).collect())
    }

    /// GitLab keeps a deleted project for days, under another path or its own (KIT-16).
    async fn delete_repository(&self, repository: &RepositoryPath) -> Staged<()> {
        const WHAT: &str = "a project's deletion";
        let url = self.under(repository, &[]);
        let gone = self.ask(WHAT, Method::DELETE, url, None).await?;
        gone.succeeded(WHAT).map(drop)
    }

    async fn delete_issues(&self, repository: &RepositoryPath) -> Staged<()> {
        const WHAT: &str = "the deletion of issues";
        let held: Vec<Issue> = self
            .listed(WHAT, self.under(repository, &["issues"]))
            .await?;
        for issue in held {
            let url = self.under(repository, &["issues", &issue.iid.to_string()]);
            let gone = self.ask(WHAT, Method::DELETE, url, None).await?;
            gone.succeeded(WHAT)?;
        }
        Ok(())
    }

    async fn push(&self, repository: &RepositoryPath, push: Push<'_>) -> Staged<()> {
        let hand = self.hands.of(&repository.owner);
        hand.push(repository, Side::Destination, &push).await
    }

    async fn change(&self, repository: &RepositoryPath, change: Change<'_>) -> Staged<Made> {
        match change {
            Change::OpenIssue { title, body } => {
                const WHAT: &str = "a native issue";
                let issue = Some(json!({ "title": title, "description": body }));
                let url = self.under(repository, &["issues"]);
                let made: Issue = self.ask(WHAT, Method::POST, url, issue).await?.read(WHAT)?;
                Ok(Made {
                    key: made.id.to_string(),
                    number: Some(made.iid),
                })
            }
            Change::Transfer { to } => {
                const WHAT: &str = "a project's transfer";
                let url = self.under(repository, &["transfer"]);
                let body = Some(json!({ "namespace": to }));
                let moved = self.ask(WHAT, Method::PUT, url, body).await?;
                moved.succeeded(WHAT)?;
                // For a second or two, GitLab answers `404` for the project's new path.
                let there = RepositoryPath {
                    owner: to.to_string(),
                    name: repository.name.clone(),
                };
                let there = self.under(&there, &[]);
                for _ in 0..POLLS {
                    let asked = self.ask(WHAT, Method::GET, there.clone(), None).await?;
                    if asked.status != StatusCode::NOT_FOUND {
                        return asked.succeeded(WHAT).map(|_| Made::default());
                    }
                    tokio::time::sleep(POLL).await;
                }
                Err(StageError::Failed(WHAT, StatusCode::NOT_FOUND.as_u16()))
            }
            _ => Err(StageError::Unsupported("a person's change on GitLab")),
        }
    }

    async fn fetch(&self, url: &str, with_credential: bool) -> Staged<Fetched> {
        self.hands.main.fetch(API, url, with_credential).await
    }

    async fn asset_link(
        &self,
        repository: &RepositoryPath,
        tag: &str,
        name: &str,
    ) -> Staged<String> {
        const WHAT: &str = "a release's file";
        let url = self.under(repository, &["releases", tag, "assets", "links"]);
        let links: Vec<Link> = self.listed(WHAT, url).await?;
        let link = links.into_iter().find(|link| link.name == name);
        let link = link.ok_or(StageError::Failed(WHAT, StatusCode::OK.as_u16()))?;
        Ok(link.url)
    }

    async fn render(&self, repository: &RepositoryPath, text: &str) -> Staged<String> {
        const WHAT: &str = "the render endpoint";
        let url = self.hands.main.at(["api", "v4", "markdown"]);
        let text = json!({ "text": text, "gfm": true, "project": whole(repository) });
        let rendered = self.ask(WHAT, Method::POST, url, Some(text)).await?;
        let rendered: Rendered = rendered.read(WHAT)?;
        Ok(rendered.html)
    }

    async fn page(&self, repository: &RepositoryPath, number: u64) -> Staged<Page> {
        const WHAT: &str = "an issue's page";
        let url = self.hands.main.at(["api", "graphql"]);
        let variables = json!({ "project": whole(repository), "issue": number.to_string() });
        let query = json!({ "query": SHOWN, "variables": variables });
        let asked: Asked = self
            .ask(WHAT, Method::POST, url, Some(query))
            .await?
            .read(WHAT)?;
        let project = asked.data.and_then(|data| data.project);
        let shown = project.and_then(|project| project.issue);
        let shown = shown.ok_or(StageError::Failed(WHAT, 200))?;
        // An issue's HTML has a line's end escaped and its links relative, unlike the endpoint's.
        let root = self.hands.main.at([""; 0]);
        let root = root.as_str().trim_end_matches('/');
        let body = shown.description_html.unwrap_or_default();
        let body = body
            .replace("&#x000A;", "\n")
            .replace("href=\"/", &format!("href=\"{root}/"))
            .replace("src=\"/", &format!("src=\"{root}/"));
        Ok(Page {
            title: shown.title_html.unwrap_or_default(),
            body,
        })
    }

    async fn labels(&self, repository: &RepositoryPath) -> Staged<Vec<String>> {
        let mut url = self.under(repository, &["labels"]);
        url.set_query(Some("include_ancestor_groups=false"));
        let labels: Vec<Label> = self.listed("a project's labels", url).await?;
        Ok(labels.into_iter().map(|label| label.name).collect())
    }
}
