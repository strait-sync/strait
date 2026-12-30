// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GitHub, as a source (KIT-6): everything a person changes there. The connector's own
//! credentials only read, so the file gives this one another.

use std::time::Duration;

use async_trait::async_trait;
use http::{Method, StatusCode};
use jiff::civil::Date;
use serde::Deserialize;
use serde_json::{Value, json};
use strait_github::{GRAPHQL, REST};
use strait_kit::{Change, KnownAccount, Made, Push, Stage, StageError, Staged};
use strait_sdk::model::RelationKind;
use strait_sdk::protocol::{RepositoryPath, Side};
use url::Url;

use super::{Hand, Hands, Known, Rest, unanswered};

/// Repositories a page: the most GitHub gives.
const PAGE: usize = 100;

/// How long GitHub's reads may still answer from before a write.
const SETTLED: Duration = Duration::from_secs(5);

const TRANSFER_ISSUE: &str = "mutation($issue: ID!, $to: ID!) { \
    transferIssue(input: { issueId: $issue, repositoryId: $to }) { \
    issue { fullDatabaseId number } } }";

const DELETE_ISSUE: &str = "mutation($issue: ID!) { \
    deleteIssue(input: { issueId: $issue }) { clientMutationId } }";

pub struct GitHub {
    rest: Rest,
    known: Known,
}

/// Anything GitHub names by an id, with a number where it has one.
#[derive(Deserialize)]
struct Object {
    id: u64,
    node_id: String,
    number: Option<u64>,
}

#[derive(Deserialize)]
struct Repository {
    name: String,
    owner: Owner,
}

#[derive(Deserialize)]
struct Owner {
    login: String,
}

#[derive(Deserialize)]
struct Account {
    id: u64,
    login: String,
}

#[derive(Deserialize)]
struct Mutated {
    data: Option<Value>,
    errors: Option<Value>,
}

impl GitHub {
    pub fn new(hands: Hands, known: Known) -> GitHub {
        let rest = Rest {
            hands,
            bucket: REST,
            under,
        };
        GitHub { rest, known }
    }

    async fn make(
        &self,
        what: &'static str,
        repository: &RepositoryPath,
        rest: &[&str],
        body: Value,
    ) -> Staged<Made> {
        let made = self
            .rest
            .ask(what, Method::POST, repository, rest, Some(body));
        let made: Object = made.await?.read(what)?;
        Ok(Made {
            key: made.id.to_string(),
            number: made.number,
        })
    }

    async fn edit(
        &self,
        what: &'static str,
        repository: &RepositoryPath,
        rest: &[&str],
        body: Value,
    ) -> Staged<Made> {
        let edited = self
            .rest
            .ask(what, Method::PATCH, repository, rest, Some(body));
        edited.await?.succeeded(what).map(|_| Made::default())
    }

    async fn issue(&self, repository: &RepositoryPath, number: u64) -> Staged<Object> {
        let number = number.to_string();
        self.rest
            .get("an issue", repository, &["issues", &number])
            .await
    }

    /// GitHub answers `200` to a mutation it refuses, with why in its body.
    async fn mutate(&self, what: &'static str, query: &str, variables: Value) -> Staged<Value> {
        let hand = &self.rest.hands.main;
        let mut url = api(hand);
        url.set_path(match url.path() {
            "/" => "/graphql",
            _ => "/api/graphql",
        });
        let body = json!({ "query": query, "variables": variables });
        let answer = hand.ask(GRAPHQL, Method::POST, &url, Some(&body)).await;
        let mutated: Mutated = answer.map_err(unanswered(what))?.read(what)?;
        let refused = StageError::Failed(what, StatusCode::OK.as_u16());
        match mutated {
            Mutated {
                data: Some(data),
                errors: None,
            } => Ok(data),
            _ => Err(refused),
        }
    }

    async fn relate(
        &self,
        repository: &RepositoryPath,
        kind: RelationKind,
        (from, to): (u64, u64),
    ) -> Staged<Made> {
        const WHAT: &str = "a relation between issues";
        match kind {
            // A sub-issue is added to its parent, by its id.
            RelationKind::Parent => {
                let child = self.issue(repository, from).await?.id;
                let parent = to.to_string();
                let rest = ["issues", &*parent, "sub_issues"];
                self.make(WHAT, repository, &rest, json!({ "sub_issue_id": child }))
                    .await
            }
            RelationKind::Blocks => {
                let blocking = self.issue(repository, from).await?.id;
                let blocked = to.to_string();
                let rest = ["issues", &*blocked, "dependencies", "blocked_by"];
                self.make(WHAT, repository, &rest, json!({ "issue_id": blocking }))
                    .await
            }
            RelationKind::RelatesTo | RelationKind::DuplicateOf => {
                Err(StageError::Unsupported("that relation on GitHub"))
            }
        }
    }

    async fn transfer_issue(
        &self,
        repository: &RepositoryPath,
        number: u64,
        to: &str,
    ) -> Staged<Made> {
        const WHAT: &str = "an issue's transfer";
        let there = RepositoryPath {
            owner: repository.owner.clone(),
            name: to.to_string(),
        };
        let issue = self.issue(repository, number).await?.node_id;
        let to: Object = self.rest.get(WHAT, &there, &[]).await?;
        let ids = json!({ "issue": issue, "to": to.node_id });
        let moved = self.mutate(WHAT, TRANSFER_ISSUE, ids).await?;
        let moved = &moved["transferIssue"]["issue"];
        // A `BigInt`, which GitHub writes as a string.
        let id = &moved["fullDatabaseId"];
        let key = id.as_str().map(str::to_string);
        Ok(Made {
            key: key
                .or_else(|| id.as_u64().map(|id| id.to_string()))
                .ok_or(StageError::Failed(WHAT, StatusCode::OK.as_u16()))?,
            number: moved["number"].as_u64(),
        })
    }

    /// Answered `202` at once, and done a little later.
    async fn transfer(&self, repository: &RepositoryPath, to: &str) -> Staged<Made> {
        const WHAT: &str = "a repository's transfer";
        let asked = Some(json!({ "new_owner": to }));
        let asked = self
            .rest
            .ask(WHAT, Method::POST, repository, &["transfer"], asked);
        asked.await?.succeeded(WHAT)?;
        let there = RepositoryPath {
            owner: to.to_string(),
            name: repository.name.clone(),
        };
        for _ in 0..12 {
            tokio::time::sleep(SETTLED).await;
            let found = self.rest.ask(WHAT, Method::GET, &there, &[], None).await?;
            if found.status.is_success() {
                return Ok(Made::default());
            }
        }
        Err(StageError::Failed(WHAT, StatusCode::ACCEPTED.as_u16()))
    }

    async fn add_asset(
        &self,
        repository: &RepositoryPath,
        (release, file, content): (&str, &str, &[u8]),
    ) -> Staged<Made> {
        const WHAT: &str = "a release's asset";
        let hand = self.rest.hands.of(&repository.owner);
        let mut url = under(hand, repository, &["releases", release, "assets"]);
        if url.host_str() == Some("api.github.com") {
            url.set_host(Some("uploads.github.com")).expect("a host");
        }
        url.query_pairs_mut().append_pair("name", file);
        let made = hand.upload(REST, &url, content).await;
        let made: Object = made.map_err(unanswered(WHAT))?.read(WHAT)?;
        Ok(Made {
            key: made.id.to_string(),
            number: None,
        })
    }

    async fn made(&self, repository: &RepositoryPath, change: Change<'_>) -> Staged<Made> {
        let numbered = |number: u64| number.to_string();
        match change {
            Change::OpenIssue { title, body } => {
                let issue = json!({ "title": title, "body": body });
                self.make("an issue", repository, &["issues"], issue).await
            }
            Change::EditIssue { number, title } => {
                let rest = ["issues", &*numbered(number)];
                let title = json!({ "title": title });
                self.edit("an issue's edit", repository, &rest, title).await
            }
            Change::Comment { number, body } => {
                let rest = ["issues", &*numbered(number), "comments"];
                let comment = json!({ "body": body });
                self.make("a comment", repository, &rest, comment).await
            }
            Change::CreateLabel { name } => {
                let label = json!({ "name": name, "color": "1d76db" });
                self.make("a label", repository, &["labels"], label).await
            }
            Change::CreateMilestone { title, due } => {
                let milestone = milestone(title, due);
                self.make("a milestone", repository, &["milestones"], milestone)
                    .await
            }
            Change::CreateRelease { tag } => {
                let release = json!({ "tag_name": tag, "name": tag });
                self.make("a release", repository, &["releases"], release)
                    .await
            }
            Change::AddAsset {
                release,
                file,
                content,
            } => self.add_asset(repository, (release, file, content)).await,
            Change::Relate { kind, from, to } => self.relate(repository, kind, (from, to)).await,
            // Only its web page takes a file for a comment.
            Change::Attach { .. } => Err(StageError::Unsupported("an attachment on GitHub")),
            Change::Rename { to } => {
                let name = json!({ "name": to });
                self.edit("a repository's rename", repository, &[], name)
                    .await
            }
            Change::Archive => {
                let archived = json!({ "archived": true });
                self.edit("a repository's archive", repository, &[], archived)
                    .await
            }
            Change::MakePrivate => {
                let private = json!({ "private": true });
                self.edit("a repository's visibility", repository, &[], private)
                    .await
            }
            Change::TransferIssue { number, to } => {
                self.transfer_issue(repository, number, to).await
            }
            Change::DeleteIssue { number } => {
                let issue = self.issue(repository, number).await?.node_id;
                let issue = json!({ "issue": issue });
                let gone = self.mutate("an issue's deletion", DELETE_ISSUE, issue);
                gone.await.map(|_| Made::default())
            }
            Change::Transfer { to } => self.transfer(repository, to).await,
        }
    }
}

/// The root of the API of the instance.
fn api(hand: &Hand) -> Url {
    match hand.url.host_str() {
        Some("github.com") => Url::parse("https://api.github.com/").expect("a valid URL"),
        _ => hand.at(["api", "v3"]),
    }
}

/// The URL of `rest` under a repository's, in the API.
fn under(hand: &Hand, repository: &RepositoryPath, rest: &[&str]) -> Url {
    let repository = ["repos", &repository.owner, &repository.name];
    let segments = repository.into_iter().chain(rest.iter().copied());
    strait_sdk::request::url_with_segments(&api(hand), segments)
}

#[async_trait]
impl Stage for GitHub {
    /// Those the credential's user may change, whichever account owns them: an organization's
    /// listing leaves out the private ones a token isn't asked for, and a user's all of them.
    async fn repositories(&self, namespace: &str) -> Staged<Vec<String>> {
        const WHAT: &str = "a namespace's repositories";
        let hand = self.rest.hands.of(namespace);
        let mut names = Vec::new();
        for page in 1.. {
            let mut url = strait_sdk::request::url_with_segments(&api(hand), ["user", "repos"]);
            let query =
                format!("affiliation=owner,organization_member&per_page={PAGE}&page={page}");
            url.set_query(Some(&query));
            let held = hand.ask(REST, Method::GET, &url, None).await;
            let held: Vec<Repository> = held.map_err(unanswered(WHAT))?.read(WHAT)?;
            let last = held.len() < PAGE;
            let theirs = held
                .into_iter()
                .filter(|held| held.owner.login.eq_ignore_ascii_case(namespace));
            names.extend(theirs.map(|repository| repository.name));
            if last {
                break;
            }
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

    async fn settle(&self) {
        tokio::time::sleep(SETTLED).await;
    }

    async fn create_repository(&self, repository: &RepositoryPath) -> Staged<Made> {
        const WHAT: &str = "a repository's create";
        let hand = self.rest.hands.of(&repository.owner);
        let personal = self.rest.hands.personal.as_ref();
        let own = personal.is_some_and(|(login, _)| *login == repository.owner);
        let of = match own {
            true => vec!["user", "repos"],
            false => vec!["orgs", &repository.owner, "repos"],
        };
        let url = strait_sdk::request::url_with_segments(&api(hand), of);
        let create = json!({ "name": repository.name, "private": false, "auto_init": true });
        let made = hand.ask(REST, Method::POST, &url, Some(&create)).await;
        let made: Object = made.map_err(unanswered(WHAT))?.read(WHAT)?;
        tokio::time::sleep(SETTLED).await;
        Ok(Made {
            key: made.id.to_string(),
            number: None,
        })
    }

    async fn push(&self, repository: &RepositoryPath, push: Push<'_>) -> Staged<()> {
        let hand = self.rest.hands.of(&repository.owner);
        hand.push(repository, Side::Source, &push).await
    }

    /// Returns once a read may see it.
    async fn change(&self, repository: &RepositoryPath, change: Change<'_>) -> Staged<Made> {
        let made = self.made(repository, change).await?;
        tokio::time::sleep(SETTLED).await;
        Ok(made)
    }

    async fn accounts(&self) -> Staged<Vec<KnownAccount>> {
        const WHAT: &str = "a known account";
        if self.known.accounts.is_empty() {
            return Err(StageError::Unsupported("known accounts"));
        }
        let hand = &self.rest.hands.main;
        let mut accounts = Vec::new();
        for login in &self.known.accounts {
            let url = strait_sdk::request::url_with_segments(&api(hand), ["users", login]);
            let found = hand.ask(REST, Method::GET, &url, None).await;
            let found: Account = found.map_err(unanswered(WHAT))?.read(WHAT)?;
            accounts.push(KnownAccount {
                id: found.id,
                login: found.login,
            });
        }
        Ok(accounts)
    }

    async fn collaboration(&self) -> Staged<Made> {
        let shared = self.known.collaboration.as_ref();
        let shared = shared.ok_or(StageError::Unsupported("a collaboration"))?;
        let hand = match &self.rest.hands.personal {
            Some((_, hand)) => hand,
            None => &self.rest.hands.main,
        };
        const WHAT: &str = "a collaboration";
        let url = under(hand, shared, &[]);
        let found = hand.ask(REST, Method::GET, &url, None).await;
        let found: Object = found.map_err(unanswered(WHAT))?.read(WHAT)?;
        Ok(Made {
            key: found.id.to_string(),
            number: None,
        })
    }
}

fn milestone(title: &str, due: Option<Date>) -> Value {
    let mut milestone = json!({ "title": title });
    if let Some(due) = due {
        // GitHub keeps its date in Pacific time, the day before at midnight UTC (GH-34).
        milestone["due_on"] = json!(format!("{due}T12:00:00Z"));
    }
    milestone
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GitHub stores a `due_on`'s date in Pacific time, and answers `422` to a null one.
    #[test]
    fn a_milestone_is_due_on_the_same_day_in_utc_and_in_pacific_time_or_names_none() {
        let due = Some(Date::constant(2030, 7, 1));
        let dated = json!({ "title": "Kit", "due_on": "2030-07-01T12:00:00Z" });
        assert_eq!(milestone("Kit", due), dated);
        assert_eq!(milestone("Kit", None), json!({ "title": "Kit" }));
    }
}
