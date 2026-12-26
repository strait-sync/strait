// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Issues: read from the fake forge as a source, and written to it as a destination: the
//! fields in the item's mask and nothing else, the lock a call of its own, as on Forgejo,
//! and its labels and milestone by their copies' ids.

use http::{Method, StatusCode};
use strait_sdk::field_mask::{FieldMask, SET_AT_CREATE};
use strait_sdk::model::{
    Actor, ActorKind, Dialect, Issue, IssueState, LockReason, Markdown, MilestoneReference,
    ObjectKind, Origin, Snapshot,
};
use strait_sdk::protocol::{
    CopyKey, Cursor, CursorNow, IncompleteObject, Keys, KeysFound, LOCK_SIGNPOST, List, Listed,
    ObjectKey, Outcome, Read, ReadObject, ReplicaIssue, ReplicaKey, RepositoryPath, Successor,
    Written,
};
use strait_sdk::request::url_with_segments;
use strait_sdk::transport::Redirected;
use url::Url;

use crate::{FakeForge, answered, api, cursor};

impl FakeForge {
    /// Creates an issue with the fields in the mask, the title always, its number and date
    /// where the mask holds them, locks it with a second call when the mask holds a lock, then
    /// re-reads it for the result. A number another issue holds is `409`: the issue is created
    /// again without one, and takes the next free. Once the forge took the create, a later
    /// call that fails leaves the item unfinished, the copy named, so that it is never created
    /// again.
    pub(crate) async fn create_issue(
        &self,
        replica: ReplicaKey,
        issue: ReplicaIssue,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        if !mask.has("title") {
            return Err(Outcome::Validation {
                field: Some("title".into()),
            });
        }
        let mut create = api::CreateIssue {
            title: issue.title.clone(),
            body: mask.has("body").then(|| issue.body.clone()),
            state: if mask.has("state") {
                issue.state
            } else {
                IssueState::Open
            },
            labels: if mask.has("labels") {
                ids(&issue.labels)?
            } else {
                Vec::new()
            },
            milestone: match &issue.milestone {
                Some(milestone) if mask.has("milestone") => Some(id(milestone)?),
                _ => None,
            },
            number: issue.number.filter(|_| mask.has("number")),
            created_at: issue.created_at.filter(|_| mask.has("created_at")),
        };
        let url = self.issues_url(&replica.path, None);
        let mut response = self
            .exchange(Method::POST, url.clone(), Some(&create))
            .await?;
        let taken = create.number.is_some() && response.status() == StatusCode::CONFLICT;
        if taken {
            create.number = None;
            response = self.exchange(Method::POST, url, Some(&create)).await?;
        }
        let created: api::Issue = answered(&response)?;
        // The number asked for was taken: the one it got instead isn't one dropped.
        let sent = ReplicaIssue {
            number: if taken {
                Some(created.number)
            } else {
                issue.number
            },
            ..issue.clone()
        };
        let finished = async {
            if mask.has("locked") && issue.locked && !created.ran_command {
                self.lock(&replica.path, created.number, &issue).await?;
            }
            self.reread_issue(replica.clone(), created.number, &sent, mask)
                .await
        };
        Ok(finished.await.unwrap_or_else(|outcome| {
            let copy = CopyKey {
                key: created.id.to_string(),
                number: Some(created.number),
            };
            let answered = ReplicaIssue {
                number: Some(created.number),
                created_at: Some(created.created_at),
                ..sent.clone()
            };
            Written {
                dropped: mask.differing(&sent, &answered),
                failed_escapes: failed_escapes(created.ran_command, mask),
                ..unfinished(replica, copy, outcome)
            }
        }))
    }

    /// Updates an issue by its copy's number, the fields in the mask only; a lock in the mask
    /// is set or lifted only when the copy's differs, never set again for another reason.
    /// Then re-reads it for the result.
    pub(crate) async fn update_issue(
        &self,
        replica: ReplicaKey,
        copy: Option<CopyKey>,
        issue: ReplicaIssue,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let Some(number) = copy.and_then(|copy| copy.number) else {
            return Err(Outcome::ProtocolError {
                detail: "an issue update names no copy number".into(),
            });
        };
        let edit = api::EditIssue {
            title: mask.has("title").then(|| issue.title.clone()),
            body: mask.has("body").then(|| issue.body.clone()),
            state: mask.has("state").then_some(issue.state),
            labels: match mask.has("labels") {
                true => Some(ids(&issue.labels)?),
                false => None,
            },
            milestone: match (&issue.milestone, mask.has("milestone")) {
                (Some(milestone), true) => Some(id(milestone)?),
                (None, true) => Some(0),
                (_, false) => None,
            },
        };
        let url = self.issues_url(&replica.path, Some(number));
        let edited: api::Issue = self.call(Method::PATCH, url, Some(&edit)).await?;
        let finished = async {
            if mask.has("locked") && failed_escapes(edited.ran_command, mask).is_empty() {
                if issue.locked && !edited.locked {
                    self.lock(&replica.path, number, &issue).await?;
                } else if !issue.locked && edited.locked {
                    let url = self.lock_url(&replica.path, number);
                    self.send(Method::DELETE, url, None::<&()>).await?;
                }
            }
            self.reread_issue(replica.clone(), number, &issue, mask)
                .await
        };
        let copy = CopyKey {
            key: edited.id.to_string(),
            number: Some(number),
        };
        let ran = failed_escapes(edited.ran_command, mask);
        updated(finished.await, replica, copy, ran)
    }

    /// Locks an issue with its reason, which the forge requires.
    async fn lock(
        &self,
        replica: &RepositoryPath,
        number: u64,
        issue: &ReplicaIssue,
    ) -> Result<(), Outcome> {
        let lock = api::Lock {
            reason: Some(lock_words(issue.lock_reason).to_string()),
        };
        let url = self.lock_url(replica, number);
        self.send(Method::PUT, url, Some(&lock)).await?;
        Ok(())
    }

    fn lock_url(&self, replica: &RepositoryPath, number: u64) -> Url {
        let mut url = self.issues_url(replica, Some(number));
        url.path_segments_mut()
            .expect("an API URL has segments")
            .push("lock");
        url
    }

    /// A window starting at the forge's time, which its cheapest GET gives, for a read about
    /// to start.
    pub(crate) async fn issues_cursor_now(&self, arguments: CursorNow) -> Result<Cursor, Outcome> {
        if arguments.kind != ObjectKind::Issue {
            return Err(Outcome::refused(format!("a cursor of {}", arguments.kind)));
        }
        let (_, date): (api::Limits, _) = self.get_dated(self.api(["limits"])).await?;
        Ok(cursor::Window::at(date).encode())
    }

    /// A repository's issues updated since the cursor's window, oldest update first, every
    /// page, each followed by its comments. A page that fails after the first leaves the
    /// listing cut off: `incomplete`, never a shorter list; a transient failure stays what it
    /// is.
    pub(crate) async fn list_issues(&self, arguments: List) -> Result<Listed, Outcome> {
        if arguments.kind != ObjectKind::Issue {
            return Err(Outcome::refused(format!("a listing of {}", arguments.kind)));
        }
        let window = cursor::Window::decode(arguments.cursor.as_ref())?;
        let mut issues = Vec::new();
        let mut started = None;
        let mut page = Some(1);
        while let Some(number) = page {
            let mut url = self.issues_url(&arguments.path, None);
            if let Some(since) = window.since {
                url.query_pairs_mut()
                    .append_pair("since", &since.to_string());
            }
            url.query_pairs_mut()
                .append_pair("page", &number.to_string());
            let answered: api::IssuePage = match self.get_dated(url).await {
                Ok((answered, date)) => {
                    started.get_or_insert(date);
                    answered
                }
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
        let next = cursor::Window::at(started.expect("the first page answered"));
        let mut listed = Listed {
            snapshots: Vec::new(),
            relations: Vec::new(),
            incomplete: Vec::new(),
            cursor: next.encode(),
        };
        for mut issue in issues {
            let commented = issue.comments > 0;
            let relations = self.issue_relations(issue.id, std::mem::take(&mut issue.relations));
            let issue = match self.issue(&arguments.repository, issue) {
                Ok(issue) => issue,
                Err(incomplete) => {
                    listed.incomplete.push(incomplete);
                    continue;
                }
            };
            // Each issue's comments in one call, after it; an issue with none takes none.
            let comments = if commented {
                match self
                    .issue_comments(
                        &arguments.repository,
                        &arguments.path,
                        &issue.origin,
                        issue.number,
                    )
                    .await
                {
                    Ok(comments) => comments,
                    Err(outcome @ (Outcome::RateLimited { .. } | Outcome::Unavailable)) => {
                        return Err(outcome);
                    }
                    Err(outcome) => {
                        listed.incomplete.push(IncompleteObject {
                            origin: issue.origin,
                            fields: vec!["comments".into()],
                            reason: outcome.to_string(),
                        });
                        continue;
                    }
                }
            } else {
                Vec::new()
            };
            listed.snapshots.push(Snapshot::Issue(issue));
            listed.relations.push(relations);
            for comment in comments {
                match comment {
                    Ok(comment) => listed.snapshots.push(Snapshot::Comment(comment)),
                    Err(incomplete) => listed.incomplete.push(incomplete),
                }
            }
        }
        Ok(listed)
    }

    /// The keys of a repository's issues, which the engine compares with those it knows.
    pub(crate) async fn issue_keys(&self, arguments: Keys) -> Result<KeysFound, Outcome> {
        if arguments.kind != ObjectKind::Issue {
            return Err(Outcome::refused(format!("the keys of {}", arguments.kind)));
        }
        let RepositoryPath { owner, name } = &arguments.path;
        let ids: Vec<u64> = self
            .get(self.api(["repositories", owner, name, "issue-ids"]))
            .await?;
        let keys = ids.into_iter().map(|id| ObjectKey {
            key: id.to_string(),
            updated_at: None,
        });
        Ok(KeysFound {
            keys: keys.collect(),
            relations: Vec::new(),
            incomplete: Vec::new(),
        })
    }

    /// One issue with its relations, by its number; another issue at that number is
    /// `not_found`. The forge redirects the place of an issue transferred to another repository
    /// to its successor, and answers `401`, never `404`, for a repository the token lost: a
    /// `404` is `not_found` as it stands, with nothing to check first.
    pub(crate) async fn read_issue(&self, arguments: Read) -> Result<ReadObject, Outcome> {
        let (Some(repository), Some(number)) = (&arguments.repository, arguments.number) else {
            return Err(Outcome::refused("a read by key"));
        };
        let url = self.issues_url(&arguments.path, Some(number));
        let mut response = self.exchange(Method::GET, url.clone(), None::<&()>).await?;
        // The engine's transport follows a redirect, and says where it led; a test's
        // in-process one leaves it to the connector.
        let mut led_to = response.extensions().get::<Redirected>().cloned();
        if let Some(there) = redirect(&url, &response) {
            response = self
                .exchange(Method::GET, there.clone(), None::<&()>)
                .await?;
            led_to = Some(Redirected(there));
        }
        let mut issue: api::Issue = answered(&response)?;
        if issue.id.to_string() != arguments.origin.key {
            return Err(match led_to {
                Some(Redirected(there)) => self.moved(&issue, &there).await,
                None => Outcome::NotFound,
            });
        }
        let relations = self.issue_relations(issue.id, std::mem::take(&mut issue.relations));
        match self.issue(repository, issue) {
            Ok(issue) => Ok(ReadObject {
                snapshot: Snapshot::Issue(issue),
                relations: Some(relations),
            }),
            Err(incomplete) => Err(Outcome::Incomplete {
                reason: incomplete.reason,
                fields: incomplete.fields,
            }),
        }
    }

    /// `moved`, naming as the successor the issue a redirect led to, at `url`:
    /// `/api/repositories/{owner}/{name}/issues/{number}`.
    async fn moved(&self, issue: &api::Issue, url: &Url) -> Outcome {
        let mut segments = url.path_segments().into_iter().flatten().skip(2);
        let (Some(owner), Some(name)) = (segments.next(), segments.next()) else {
            return Outcome::NotFound;
        };
        let there: Result<api::Repository, _> =
            self.get(self.api(["repositories", owner, name])).await;
        match there {
            Ok(there) => Outcome::Moved {
                successor: Box::new(Successor {
                    key: issue.id.to_string(),
                    repository: there.id.to_string(),
                    path: RepositoryPath {
                        owner: there.owner,
                        name: there.name,
                    },
                    number: issue.number,
                }),
            },
            Err(outcome) => outcome,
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
    /// fields in the mask as the forge stored them, and each of those it didn't store as
    /// sent. The lock reason is neither, as on Forgejo, which never shows it but in a
    /// timeline comment.
    async fn reread_issue(
        &self,
        replica: ReplicaKey,
        number: u64,
        sent: &ReplicaIssue,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let stored: api::Issue = self
            .get(self.issues_url(&replica.path, Some(number)))
            .await?;
        let copy = CopyKey {
            key: stored.id.to_string(),
            number: Some(stored.number),
        };
        let failed_escapes = failed_escapes(stored.ran_command, mask);
        let written = stored_issue(stored);
        // A milestone sent and none kept: the repository keeps no milestone on an issue, a
        // capability lost, not this issue's own loss (ENG-37). So is a number or a date the
        // forge takes from an owner alone.
        let no_milestone = sent.milestone.is_some() && written.milestone.is_none();
        // What a command left otherwise says nothing of what the forge can hold; none
        // changes a number or a date.
        let set_at_create = |field: &str| SET_AT_CREATE.contains(&field);
        let (dropped, degraded) = mask
            .differing(sent, &written)
            .into_iter()
            .filter(|field| failed_escapes.is_empty() || set_at_create(field))
            .partition(|field| set_at_create(field) || (field == "milestone" && no_milestone));
        Ok(Written {
            dropped,
            unfinished: None,
            key: replica,
            degraded,
            copy: Some(copy),
            url: None,
            fingerprint: Some(mask.fingerprint(&written)),
            failed_escapes,
        })
    }

    /// An issue's copy as the forge stores it, by its number, for read before write;
    /// another issue at that number is `not_found`.
    pub(crate) async fn read_issue_copy(
        &self,
        replica: &ReplicaKey,
        copy: &CopyKey,
    ) -> Result<ReplicaIssue, Outcome> {
        let Some(number) = copy.number else {
            return Err(Outcome::ProtocolError {
                detail: "an issue read names no copy number".into(),
            });
        };
        let stored: api::Issue = self
            .get(self.issues_url(&replica.path, Some(number)))
            .await?;
        if stored.id.to_string() != copy.key {
            return Err(Outcome::NotFound);
        }
        Ok(stored_issue(stored))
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
            locked: issue.locked,
            lock_reason: issue
                .lock_reason
                .as_deref()
                .filter(|_| issue.locked)
                .and_then(lock_reason),
            assignees: Vec::new(),
            labels: issue
                .labels
                .iter()
                .map(|id| Origin {
                    instance: self.instance.clone(),
                    kind: ObjectKind::Label,
                    key: id.to_string(),
                })
                .collect(),
            milestone: issue
                .milestone
                .zip(issue.milestone_title)
                .map(|(id, title)| MilestoneReference {
                    origin: Origin {
                        instance: self.instance.clone(),
                        kind: ObjectKind::Milestone,
                        key: id.to_string(),
                    },
                    title,
                }),
            issue_type: None,
            reactions: crate::comments::reactions(issue.reactions),
        })
    }
}

/// An issue as the forge stores it, as a written fingerprint and a read before write take
/// it: its lock reason left out, as on Forgejo, which never shows it but in a timeline
/// comment.
fn stored_issue(stored: api::Issue) -> ReplicaIssue {
    let mut labels: Vec<String> = stored.labels.iter().map(u64::to_string).collect();
    labels.sort();
    ReplicaIssue {
        labels,
        milestone: stored.milestone.map(|id| id.to_string()),
        title: stored.title,
        body: stored.body.unwrap_or_default(),
        state: stored.state,
        locked: stored.locked,
        lock_reason: None,
        number: Some(stored.number),
        created_at: Some(stored.created_at),
    }
}

/// The text fields of a write the forge ran a command in: the body, when the mask holds it.
pub(crate) fn failed_escapes(ran_command: bool, mask: FieldMask<'_>) -> Vec<String> {
    if ran_command && mask.has("body") {
        vec!["body".to_string()]
    } else {
        Vec::new()
    }
}

/// The result of a copy that exists and whose write failed after that (ENG-83).
pub(crate) fn unfinished(replica: ReplicaKey, copy: CopyKey, outcome: Outcome) -> Written {
    Written {
        dropped: Vec::new(),
        key: replica,
        copy: Some(copy),
        degraded: Vec::new(),
        url: None,
        fingerprint: None,
        unfinished: Some(outcome),
        failed_escapes: Vec::new(),
    }
}

/// An update's result. One that failed after the forge ran a command in the texts `ran` is
/// unfinished, so that it reports them: no later write would (NEU-21).
pub(crate) fn updated(
    result: Result<Written, Outcome>,
    replica: ReplicaKey,
    copy: CopyKey,
    ran: Vec<String>,
) -> Result<Written, Outcome> {
    match result {
        Err(outcome) if !ran.is_empty() => Ok(Written {
            failed_escapes: ran,
            ..unfinished(replica, copy, outcome)
        }),
        result => result,
    }
}

/// A copy's key as the forge's id.
pub(crate) fn id(key: &str) -> Result<u64, Outcome> {
    key.parse().map_err(|_| Outcome::ProtocolError {
        detail: "a copy key that isn't the forge's id".into(),
    })
}

fn ids(keys: &[String]) -> Result<Vec<u64>, Outcome> {
    keys.iter().map(|key| id(key)).collect()
}

/// The forge's words for each of the model's lock reasons, which are GitHub's.
const LOCK_WORDS: [(LockReason, &str); 4] = [
    (LockReason::OffTopic, "off-topic"),
    (LockReason::TooHeated, "too heated"),
    (LockReason::Resolved, "resolved"),
    (LockReason::Spam, "spam"),
];

/// The model's reason for the forge's words; another reason isn't read.
fn lock_reason(words: &str) -> Option<LockReason> {
    LOCK_WORDS
        .iter()
        .find(|(_, known)| *known == words)
        .map(|(reason, _)| *reason)
}

/// The words a lock gives for a replica issue's reason: the signposting text for none.
fn lock_words(reason: Option<LockReason>) -> &'static str {
    LOCK_WORDS
        .iter()
        .find(|(known, _)| Some(*known) == reason)
        .map_or(LOCK_SIGNPOST, |(_, words)| words)
}

/// Where a redirect the transport didn't follow leads, from `url`.
pub(crate) fn redirect(url: &Url, response: &http::Response<bytes::Bytes>) -> Option<Url> {
    let location = response.headers().get(http::header::LOCATION)?;
    url.join(location.to_str().ok()?)
        .ok()
        .filter(|_| response.status().is_redirection())
}
