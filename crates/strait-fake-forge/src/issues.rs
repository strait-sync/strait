// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Issues: read from the fake forge as a source, and written to it as a destination.

use http::Method;
use strait_sdk::fingerprint;
use strait_sdk::model::{
    Actor, ActorKind, Dialect, Issue, IssueState, Markdown, ObjectKind, Origin, Snapshot,
};
use strait_sdk::protocol::{
    CopyKey, IncompleteObject, List, Listed, Outcome, Read, ReplicaIssue, ReplicaKey,
    RepositoryPath, Written,
};
use strait_sdk::request::url_with_segments;
use url::Url;

use crate::{FakeForge, api, cursor};

impl FakeForge {
    /// Creates an issue, then re-reads it for the result.
    pub(crate) async fn create_issue(
        &self,
        replica: ReplicaKey,
        issue: ReplicaIssue,
    ) -> Result<Written, Outcome> {
        let create = api::CreateIssue {
            title: issue.title.clone(),
            body: Some(issue.body.clone()),
            state: issue.state,
        };
        let url = self.issues_url(&replica.path, None);
        let created: api::Issue = self.call(Method::POST, url, Some(&create)).await?;
        self.reread_issue(replica, created.number, &issue).await
    }

    /// Updates an issue by its copy's number, then re-reads it for the result.
    pub(crate) async fn update_issue(
        &self,
        replica: ReplicaKey,
        copy: Option<CopyKey>,
        issue: ReplicaIssue,
    ) -> Result<Written, Outcome> {
        let Some(number) = copy.and_then(|copy| copy.number) else {
            return Err(Outcome::ProtocolError {
                detail: "an issue update names no copy number".into(),
            });
        };
        let edit = api::EditIssue {
            title: Some(issue.title.clone()),
            body: Some(issue.body.clone()),
            state: Some(issue.state),
        };
        let url = self.issues_url(&replica.path, Some(number));
        let _: api::Issue = self.call(Method::PATCH, url, Some(&edit)).await?;
        self.reread_issue(replica, number, &issue).await
    }

    /// A repository's issues updated since the cursor's window, oldest update first, every
    /// page. A page that fails after the first leaves the listing cut off: `incomplete`,
    /// never a shorter list; a transient failure stays what it is.
    pub(crate) async fn list_issues(&self, arguments: List) -> Result<Listed, Outcome> {
        if arguments.kind != ObjectKind::Issue {
            return Err(Outcome::Refused {
                lacking: format!("a listing of {}", arguments.kind),
            });
        }
        let mut window = cursor::Window::decode(arguments.cursor.as_ref())?;
        let mut issues = Vec::new();
        let mut page = Some(1);
        while let Some(number) = page {
            let mut url = self.issues_url(&arguments.path, None);
            if let Some(since) = window.since {
                url.query_pairs_mut()
                    .append_pair("since", &since.to_string());
            }
            url.query_pairs_mut()
                .append_pair("page", &number.to_string());
            let answered: api::IssuePage = match self.get(url).await {
                Ok(answered) => answered,
                Err(outcome) if number == 1 => return Err(outcome),
                Err(outcome @ (Outcome::RateLimited { .. } | Outcome::Unavailable)) => {
                    return Err(outcome);
                }
                Err(_) => {
                    return Err(Outcome::Incomplete {
                        reason: "the listing was cut off mid-pagination".into(),
                        fields: vec!["issues".into()],
                    });
                }
            };
            issues.extend(answered.issues);
            page = answered.next_page;
        }
        window.since = window
            .since
            .max(issues.iter().map(|issue| issue.updated_at).max());
        let mut listed = Listed {
            snapshots: Vec::new(),
            incomplete: Vec::new(),
            cursor: window.encode(),
        };
        for issue in issues {
            match self.issue(&arguments.repository, issue) {
                Ok(issue) => listed.snapshots.push(Snapshot::Issue(issue)),
                Err(incomplete) => listed.incomplete.push(incomplete),
            }
        }
        Ok(listed)
    }

    /// One issue, by its number; another issue at that number is `not_found`.
    pub(crate) async fn read_issue(&self, arguments: Read) -> Result<Snapshot, Outcome> {
        let (Some(repository), Some(number)) = (&arguments.repository, arguments.number) else {
            return Err(Outcome::Refused {
                lacking: "a read by key".into(),
            });
        };
        let issue: api::Issue = self
            .get(self.issues_url(&arguments.path, Some(number)))
            .await?;
        if issue.id.to_string() != arguments.origin.key {
            return Err(Outcome::NotFound);
        }
        match self.issue(repository, issue) {
            Ok(issue) => Ok(Snapshot::Issue(issue)),
            Err(incomplete) => Err(Outcome::Incomplete {
                reason: incomplete.reason,
                fields: incomplete.fields,
            }),
        }
    }

    /// `/api/repositories/{owner}/{name}/issues`, or one issue's under it.
    fn issues_url(&self, repository: &RepositoryPath, number: Option<u64>) -> Url {
        let number = number.map(|number| number.to_string());
        self.api(
            [
                "repositories",
                &repository.owner,
                &repository.name,
                "issues",
            ]
            .into_iter()
            .chain(number.as_deref()),
        )
    }

    /// A written issue's result, from a re-read: its key and number, the fingerprint of the
    /// fields Strait writes as the forge stored them, and each of those it didn't store as
    /// sent.
    async fn reread_issue(
        &self,
        replica: ReplicaKey,
        number: u64,
        sent: &ReplicaIssue,
    ) -> Result<Written, Outcome> {
        let stored: api::Issue = self
            .get(self.issues_url(&replica.path, Some(number)))
            .await?;
        let written = ReplicaIssue {
            title: stored.title,
            body: stored.body.unwrap_or_default(),
            state: stored.state,
        };
        let degraded = [
            ("title", sent.title == written.title),
            ("body", sent.body == written.body),
            ("state", sent.state == written.state),
        ]
        .into_iter()
        .filter(|(_, kept)| !kept)
        .map(|(field, _)| field.to_string())
        .collect();
        Ok(Written {
            key: replica,
            degraded,
            copy: Some(CopyKey {
                key: stored.id.to_string(),
                number: Some(stored.number),
            }),
            fingerprint: Some(fingerprint::of(&written)),
        })
    }

    /// A forge issue as a canonical one, its origin on this instance, or what keeps it from
    /// being one: an issue whose author the forge didn't say is incomplete, never one with
    /// no author.
    fn issue(&self, repository: &Origin, issue: api::Issue) -> Result<Issue, IncompleteObject> {
        let instance = self.instance.clone();
        let origin = Origin {
            instance: instance.clone(),
            kind: ObjectKind::Issue,
            key: issue.id.to_string(),
        };
        let Some(author) = issue.author else {
            return Err(IncompleteObject {
                origin,
                fields: vec!["author".into()],
                reason: "the forge served the issue without its author".into(),
            });
        };
        Ok(Issue {
            origin,
            repository: repository.clone(),
            number: issue.number,
            title: issue.title,
            body: issue.body.map(|text| Markdown {
                dialect: Dialect::Gfm,
                text,
            }),
            author: Actor {
                instance,
                id: author.id,
                url: url_with_segments(&self.url, [author.login.as_str()]).to_string(),
                login: author.login,
                kind: ActorKind::User,
            },
            state: issue.state,
            close_reason: None,
            closed_by: None,
            created_at: issue.created_at,
            updated_at: issue.updated_at,
            closed_at: (issue.state == IssueState::Closed)
                .then_some(issue.closed_at)
                .flatten(),
            locked: false,
            lock_reason: None,
            assignees: Vec::new(),
            milestone: None,
            issue_type: None,
        })
    }
}
