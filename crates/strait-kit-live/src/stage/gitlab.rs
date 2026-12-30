// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A GitLab instance, as a destination (KIT-7, KIT-8). GitLab.com answers now and then that
//! something it just made isn't there, so what this asks for is asked again for a while (KIT-17).

use std::time::Duration;

use async_trait::async_trait;
use http::{Method, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use strait_gitlab::API;
use strait_kit::{Change, Fetched, Made, Page, Push, Stage, StageError, Staged, shown};
use strait_sdk::protocol::{RepositoryPath, Side};
use strait_sdk::transport::TransportError;
use url::Url;

use super::{Answer, Hand, Hands, unanswered};

/// How long GitLab is given to show what it made before it is asked again, and how many times.
const LATE: Duration = Duration::from_secs(1);
const ASKS: u32 = 15;

/// Projects a page: the most GitLab gives.
const PAGE: usize = 100;

const PAGE_OF: &str = "an issue's page";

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
        let ask = || {
            self.hands
                .main
                .ask(API, method.clone(), &url, body.as_ref())
        };
        // What is to be deleted and isn't there is no one's to wait for.
        let missing = |answer: &Result<Answer, TransportError>| {
            let status = answer.as_ref().map(|answer| answer.status);
            status.is_ok_and(|status| status == StatusCode::NOT_FOUND) && method != Method::DELETE
        };
        let answer = shown(self, what, missing, ask).await;
        answer.map_err(unanswered(what))
    }

    /// An issue as its page shows it; none while GitLab says there is no such issue.
    async fn shown_issue(&self, repository: &RepositoryPath, number: u64) -> Staged<Option<Shown>> {
        let url = self.hands.main.at(["api", "graphql"]);
        let variables = json!({ "project": whole(repository), "issue": number.to_string() });
        let query = json!({ "query": SHOWN, "variables": variables });
        let answer = self.ask(PAGE_OF, Method::POST, url, Some(query)).await?;
        let asked: Asked = answer.read(PAGE_OF)?;
        let project = asked.data.and_then(|data| data.project);
        Ok(project.and_then(|project| project.issue))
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
        let send = || hand.push(repository, Side::Destination, &push);
        let missing = |pushed: &Staged<()>| matches!(pushed, Err(StageError::Failed(_, 404)));
        shown(self, "a push", missing, send).await
    }

    async fn shows_late(&self, what: &'static str, asked: u32) -> bool {
        if asked > ASKS {
            return false;
        }
        tracing::info!("GitLab says what was just made isn't there, {what}: asked again ({asked})");
        tokio::time::sleep(LATE).await;
        true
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
                // For a second or two, GitLab answers `404` for the project's new path, which
                // is waited for as what it shows late.
                let there = RepositoryPath {
                    owner: to.to_string(),
                    name: repository.name.clone(),
                };
                let there = self.under(&there, &[]);
                let there = self.ask(WHAT, Method::GET, there, None).await?;
                there.succeeded(WHAT).map(|_| Made::default())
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
        let list = || self.listed::<Link>(WHAT, url.clone());
        let named = |links: &Vec<Link>| links.iter().any(|link| link.name == name);
        let missing = |links: &Staged<Vec<Link>>| links.as_ref().is_ok_and(|links| !named(links));
        let links = shown(self, WHAT, missing, list).await?;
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
        let ask = || self.shown_issue(repository, number);
        let missing = |issue: &Staged<Option<Shown>>| matches!(issue, Ok(None));
        let issue = shown(self, PAGE_OF, missing, ask).await?;
        let shown = issue.ok_or(StageError::Failed(PAGE_OF, 200))?;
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    use super::*;
    use crate::instances::Instances;
    use crate::start::Connectors;

    /// The stage of an instance that gives these answers, one a request, the last to every one
    /// after it; and the requests it was sent.
    async fn answering(answers: &[(u16, &str)]) -> (Arc<dyn Stage>, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let answers: Vec<_> = answers
            .iter()
            .map(|(status, body)| (*status, body.to_string()))
            .collect();
        let sent: Arc<Mutex<Vec<String>>> = Arc::default();
        let kept = sent.clone();
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let (mut first, mut length) = (String::new(), 0);
                stream.read_line(&mut first).await.unwrap();
                loop {
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    let line = line.trim().to_ascii_lowercase();
                    if let Some(size) = line.strip_prefix("content-length:") {
                        length = size.trim().parse().unwrap();
                    }
                    if line.is_empty() {
                        break;
                    }
                }
                stream.read_exact(&mut vec![0; length]).await.unwrap();
                let nth = kept.lock().unwrap().len().min(answers.len() - 1);
                let (status, body) = &answers[nth];
                let answer = format!(
                    "HTTP/1.1 {status} Kit\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                );
                kept.lock().unwrap().push(first.trim().to_string());
                stream.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("token");
        std::fs::write(&token, "a-token-of-no-one").unwrap();
        let file = dir.path().join("instances.toml");
        let text = include_str!("../../forges/gitlab.toml");
        std::fs::write(&file, one_of(text, &url, token.to_str().unwrap())).unwrap();
        let instances = Instances::load(&file, &[]).unwrap();
        let connectors = Connectors::new(None).await.unwrap();
        let (_, subject) = connectors.subjects(&instances).unwrap().remove(0);
        (subject.stage, sent)
    }

    /// The self-managed instance's file, for one at `url` whose tokens are all in one file.
    fn one_of(text: &str, url: &str, token: &str) -> String {
        let lines = text.lines().map(|line| match line.split_once(" = ") {
            Some(("url", _)) => format!("url = {url:?}"),
            Some(("token_env", _)) => format!("token_file = {token:?}"),
            _ => line.to_string(),
        });
        lines.collect::<Vec<_>>().join("\n")
    }

    fn at() -> RepositoryPath {
        RepositoryPath {
            owner: "kit".into(),
            name: "widgets".into(),
        }
    }

    /// KIT-17, as GitLab.com answered for an issue it had just made.
    #[tokio::test]
    async fn an_issue_gitlab_shows_late_is_asked_for_again() {
        const NONE: &str = r#"{"data":{"project":{"issue":null}}}"#;
        const ISSUE: &str = r#"{"data":{"project":{"issue":{
            "titleHtml":"Kit","descriptionHtml":"<p>shown</p>"}}}}"#;
        let (stage, sent) = answering(&[(200, NONE), (404, "{}"), (200, ISSUE)]).await;
        let page = stage.page(&at(), 1).await.unwrap();
        assert_eq!(page.body, "<p>shown</p>");
        assert_eq!(sent.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_files_link_gitlab_lists_late_is_asked_for_again() {
        const LINK: &str = r#"[{"name":"kit.txt","url":"https://gitlab.example/kit.txt"}]"#;
        let (stage, _) = answering(&[(200, "[]"), (200, LINK)]).await;
        let link = stage.asset_link(&at(), "v1", "kit.txt").await.unwrap();
        assert_eq!(link, "https://gitlab.example/kit.txt");
    }

    /// Git's own words of each, as the engine keeps them: one is waited for, the other told.
    #[tokio::test]
    async fn a_push_to_a_project_gitlab_shows_late_is_sent_again() {
        let (stage, sent) = answering(&[(404, ""), (403, "")]).await;
        let push = Push {
            files: &[("README.md", "Kit\n")],
            ..Push::default()
        };
        let refused = stage.push(&at(), push).await;
        assert_eq!(refused, Err(StageError::Failed("a push", 403)));
        assert_eq!(sent.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_project_gone_before_its_deletion_is_waited_for_by_no_one() {
        let (stage, sent) = answering(&[(404, "{}")]).await;
        let gone = stage.delete_repository(&at()).await;
        assert_eq!(gone, Err(StageError::Failed("a project's deletion", 404)));
        assert_eq!(sent.lock().unwrap().len(), 1);
    }
}
