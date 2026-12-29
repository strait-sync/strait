// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A Forgejo instance, as a destination (KIT-9).

use std::time::Duration;

use async_trait::async_trait;
use http::{Method, StatusCode};
use serde::Deserialize;
use serde_json::json;
use strait_forgejo::API;
use strait_kit::{Change, Fetched, Made, Page, Push, Runs, Stage, StageError, Staged};
use strait_sdk::protocol::{RepositoryPath, Side};
use url::Url;

use super::{Hand, Hands, POLL, POLLS, Rest, unanswered};

/// Repositories a page: the most Forgejo gives by default.
const PAGE: usize = 50;

/// Forgejo starts what is scheduled every minute, up to a minute after its time.
const SCHEDULED: Duration = Duration::from_secs(150);

pub struct Forgejo {
    rest: Rest,
}

#[derive(Deserialize)]
struct Repository {
    id: u64,
    name: String,
    /// Whether it holds no commit, as far as Forgejo knows yet.
    empty: bool,
}

#[derive(Deserialize)]
struct Issue {
    id: u64,
    number: u64,
}

#[derive(Deserialize)]
struct Label {
    name: String,
}

#[derive(Deserialize)]
struct Topics {
    topics: Vec<String>,
}

/// An event of an issue's timeline, whose body holds a lock's reason.
#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    body: Option<String>,
}

#[derive(Deserialize)]
struct WorkflowRuns {
    workflow_runs: Vec<WorkflowRun>,
}

#[derive(Deserialize)]
struct WorkflowRun {
    /// What started it. Its `event` is the last that touched the workflow, a push even then.
    trigger_event: String,
    /// The branch or the tag it ran on.
    prettyref: String,
}

impl Forgejo {
    pub fn new(hands: Hands) -> Forgejo {
        let rest = Rest {
            hands,
            bucket: API,
            under,
        };
        Forgejo { rest }
    }
}

/// The URL of `rest` under a repository's, in the API.
fn under(hand: &Hand, repository: &RepositoryPath, rest: &[&str]) -> Url {
    let repository = ["api", "v1", "repos", &repository.owner, &repository.name];
    hand.at(repository.into_iter().chain(rest.iter().copied()))
}

#[async_trait]
impl Stage for Forgejo {
    async fn repositories(&self, namespace: &str) -> Staged<Vec<String>> {
        const WHAT: &str = "a namespace's repositories";
        let hand = self.rest.hands.of(namespace);
        let mut names = Vec::new();
        for page in 1.. {
            // An organization is an account too here.
            let mut url = hand.at(["api", "v1", "users", namespace, "repos"]);
            url.set_query(Some(&format!("limit={PAGE}&page={page}")));
            let held = hand.ask(API, Method::GET, &url, None).await;
            let held: Vec<Repository> = held.map_err(unanswered(WHAT))?.read(WHAT)?;
            if held.is_empty() {
                break;
            }
            names.extend(held.into_iter().map(|repository| repository.name));
        }
        Ok(names)
    }

    async fn delete_repository(&self, repository: &RepositoryPath) -> Staged<()> {
        const WHAT: &str = "a repository's deletion";
        let gone = self
            .rest
            .ask(WHAT, Method::DELETE, repository, &[], None)
            .await?;
        gone.succeeded(WHAT).map(drop)
    }

    async fn delete_issues(&self, repository: &RepositoryPath) -> Staged<()> {
        const WHAT: &str = "the deletion of issues";
        let hand = self.rest.hands.of(&repository.owner);
        let mut url = under(hand, repository, &["issues"]);
        url.set_query(Some(&format!("state=all&type=issues&limit={PAGE}")));
        loop {
            // The first page each time: what it had is gone by then.
            let held = hand.ask(API, Method::GET, &url, None).await;
            let held: Vec<Issue> = held.map_err(unanswered(WHAT))?.read(WHAT)?;
            if held.is_empty() {
                return Ok(());
            }
            for issue in held {
                let issue = ["issues", &*issue.number.to_string()];
                let gone = self
                    .rest
                    .ask(WHAT, Method::DELETE, repository, &issue, None);
                gone.await?.succeeded(WHAT)?;
            }
        }
    }

    /// What a push does to a release, Forgejo does after it answered the push.
    async fn settle(&self) {
        tokio::time::sleep(Duration::from_secs(5)).await;
    }

    async fn create_repository(&self, repository: &RepositoryPath) -> Staged<Made> {
        const WHAT: &str = "a repository's create";
        let hand = self.rest.hands.of(&repository.owner);
        let url = hand.at(["api", "v1", "orgs", &repository.owner, "repos"]);
        let create = json!({
            "name": repository.name,
            "private": false,
            "auto_init": true,
            "default_branch": "main",
        });
        let made = hand.ask(API, Method::POST, &url, Some(&create)).await;
        let made: Repository = made.map_err(unanswered(WHAT))?.read(WHAT)?;
        Ok(Made {
            key: made.id.to_string(),
            number: None,
        })
    }

    async fn push(&self, repository: &RepositoryPath, push: Push<'_>) -> Staged<()> {
        const WHAT: &str = "a push's end";
        let hand = self.rest.hands.of(&repository.owner);
        hand.push(repository, Side::Destination, &push).await?;
        // Forgejo takes a push in after it answered it, and refuses a release of a repository
        // it still holds for empty.
        for _ in 0..POLLS {
            let held: Repository = self.rest.get(WHAT, repository, &[]).await?;
            if !held.empty {
                return Ok(());
            }
            tokio::time::sleep(POLL).await;
        }
        Err(StageError::Failed(WHAT, StatusCode::OK.as_u16()))
    }

    async fn change(&self, repository: &RepositoryPath, change: Change<'_>) -> Staged<Made> {
        match change {
            Change::OpenIssue { title, body } => {
                const WHAT: &str = "a native issue";
                let issue = Some(json!({ "title": title, "body": body }));
                let made = self
                    .rest
                    .ask(WHAT, Method::POST, repository, &["issues"], issue);
                let made: Issue = made.await?.read(WHAT)?;
                Ok(Made {
                    key: made.id.to_string(),
                    number: Some(made.number),
                })
            }
            Change::Transfer { to } => {
                const WHAT: &str = "a repository's transfer";
                let to = Some(json!({ "new_owner": to }));
                let moved = self
                    .rest
                    .ask(WHAT, Method::POST, repository, &["transfer"], to);
                moved.await?.succeeded(WHAT).map(|_| Made::default())
            }
            _ => Err(StageError::Unsupported("a person's change on Forgejo")),
        }
    }

    async fn fetch(&self, url: &str, with_credential: bool) -> Staged<Fetched> {
        self.rest.hands.main.fetch(API, url, with_credential).await
    }

    async fn asset_link(
        &self,
        repository: &RepositoryPath,
        tag: &str,
        name: &str,
    ) -> Staged<String> {
        let RepositoryPath { owner, name: of } = repository;
        let hand = self.rest.hands.of(owner);
        let url = hand.at([&**owner, of, "releases", "download", tag, name]);
        Ok(url.into())
    }

    async fn render(&self, repository: &RepositoryPath, text: &str) -> Staged<String> {
        const WHAT: &str = "the render endpoint";
        let text = Some(json!({ "Text": text, "Mode": "comment" }));
        let rendered = self
            .rest
            .ask(WHAT, Method::POST, repository, &["markdown"], text);
        let rendered = rendered.await?.succeeded(WHAT)?;
        Ok(String::from_utf8_lossy(&rendered.body).into_owned())
    }

    /// Nothing in the API answers a stored text as rendered: the page a browser gets does.
    async fn page(&self, repository: &RepositoryPath, number: u64) -> Staged<Page> {
        const WHAT: &str = "an issue's page";
        let hand = self.rest.hands.of(&repository.owner);
        let number = number.to_string();
        let url = hand.at([&*repository.owner, &repository.name, "issues", &number]);
        let page = hand.fetch(API, url.as_str(), false).await?;
        let html = String::from_utf8_lossy(&page.content);
        let read = Page {
            title: title_on(&html).ok_or(StageError::Failed(WHAT, page.status))?,
            body: body_on(&html).ok_or(StageError::Failed(WHAT, page.status))?,
        };
        Ok(read)
    }

    async fn labels(&self, repository: &RepositoryPath) -> Staged<Vec<String>> {
        let labels: Vec<Label> = self
            .rest
            .get("a repository's labels", repository, &["labels"])
            .await?;
        Ok(labels.into_iter().map(|label| label.name).collect())
    }

    async fn keeps_topic(&self, repository: &RepositoryPath, topic: &str) -> Staged<bool> {
        const WHAT: &str = "a topic's write";
        let topics = Some(json!({ "topics": [topic] }));
        let sent = self
            .rest
            .ask(WHAT, Method::PUT, repository, &["topics"], topics);
        if sent.await?.status.is_server_error() {
            return Err(StageError::Failed(WHAT, 500));
        }
        let held: Topics = self.rest.get(WHAT, repository, &["topics"]).await?;
        Ok(held.topics == [topic])
    }

    async fn locks_without_reason(&self, repository: &RepositoryPath, number: u64) -> Staged<bool> {
        let number = number.to_string();
        let lock = ["issues", &*number, "lock"];
        let locked = self.rest.ask(
            "an issue's lock",
            Method::PUT,
            repository,
            &lock,
            Some(json!({})),
        );
        Ok(locked.await?.status.is_success())
    }

    async fn lock_reason(
        &self,
        repository: &RepositoryPath,
        number: u64,
    ) -> Staged<Option<String>> {
        let number = number.to_string();
        let timeline = ["issues", &*number, "timeline"];
        let events: Vec<Event> = self
            .rest
            .get("a lock's reason", repository, &timeline)
            .await?;
        let mut locks = events.into_iter().filter(|event| event.kind == "lock");
        Ok(locks.next_back().and_then(|lock| lock.body))
    }

    fn workflow(&self) -> Staged<(&'static str, &'static str)> {
        Ok((
            ".forgejo/workflows/kit.yml",
            "on:\n  push:\n  schedule:\n    - cron: '* * * * *'\n\
             jobs:\n  kit:\n    runs-on: docker\n    steps:\n      - run: 'true'\n",
        ))
    }

    /// A repository with its Actions off lists no run, whether it has any or not: they are
    /// turned on for the question, once nothing more is to come.
    async fn runs(&self, repository: &RepositoryPath) -> Staged<Runs> {
        const WHAT: &str = "a workflow's runs";
        tokio::time::sleep(SCHEDULED).await;
        let on = Some(json!({ "has_actions": true }));
        let on = self.rest.ask(WHAT, Method::PATCH, repository, &[], on);
        on.await?.succeeded(WHAT)?;
        let ran: WorkflowRuns = self
            .rest
            .get(WHAT, repository, &["actions", "runs"])
            .await?;
        let mut runs = Runs::default();
        for run in ran.workflow_runs {
            match (&*run.trigger_event, &*run.prettyref) {
                ("schedule", _) => runs.schedules += 1,
                (_, "main") => runs.branches += 1,
                _ => runs.tags += 1,
            }
        }
        Ok(runs)
    }
}

/// The issue's text on its page, as rendered.
fn body_on(page: &str) -> Option<String> {
    let (_, from) = page.split_once("class=\"render-content markup\"")?;
    let (_, inside) = from.split_once('>')?;
    // Up to the end of its own element, past those it holds.
    let mut depth = 1;
    let mut at = 0;
    while depth > 0 {
        let close = at + inside[at..].find("</div>")?;
        let opened = inside[at..close].matches("<div").count();
        depth = depth + opened - 1;
        if depth == 0 {
            return Some(inside[..close].to_string());
        }
        at = close + "</div>".len();
    }
    None
}

/// The issue's title on its page, as rendered: what is before its number.
fn title_on(page: &str) -> Option<String> {
    let (_, from) = page.split_once("id=\"issue-title-display\"")?;
    let (_, heading) = from.split_once("<h1")?;
    let (_, inside) = heading.split_once('>')?;
    let (title, _) = inside.split_once("<span class=\"index\">")?;
    Some(title.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Forgejo 17.0.3 answers, cut to what is read.
    const PAGE: &str = r##"<div class="issue-title-header">
        <div class="issue-title" id="issue-title-display">
            <h1 class="tw-break-anywhere">
                Kit <code class="inline-code-block">#1</code> title				<span class="index">#1</span>
            </h1>
        </div>
    </div>
    <div class="ui attached segment comment-body" role="article">
        <div id="issue-1-content" class="render-content markup" >
            <p dir="auto">text</p>
            <div class="code-block"><div><pre>code</pre></div></div>
            <p dir="auto">after</p>
        </div>
        <div id="issue-1-raw" class="raw-content tw-hidden">text</div>
    </div>"##;

    #[test]
    fn a_page_is_read_for_the_title_and_the_text_of_its_issue() {
        let title = title_on(PAGE).unwrap();
        assert_eq!(
            title,
            r#"Kit <code class="inline-code-block">#1</code> title"#
        );
        let body = body_on(PAGE).unwrap();
        assert!(body.contains("<pre>code</pre>") && body.contains("after"));
        assert!(!body.contains("raw-content"));
    }

    #[test]
    fn a_page_of_something_else_is_read_for_nothing() {
        assert_eq!(title_on("<h1>Not found</h1>"), None);
        assert_eq!(body_on("<div class=\"render-content markup\"><p>cut"), None);
    }
}
