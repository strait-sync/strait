// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What the kit has done on a live instance beside the connector: one [`Stage`] a forge. Each
//! asks the forge's documented API directly, on purpose apart from the connectors' own code,
//! which is what the kit checks. A role the milestone doesn't support on a forge has nothing
//! here to do its cases with, and they are skipped before they ask.

mod forgejo;
mod github;
mod gitlab;
mod push;

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{Method, Request, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;
use strait_engine::standalone::Standalone;
use strait_kit::{Fetched, Push, Stage, StageError, Staged};
use strait_sdk::protocol::{RepositoryPath, Side};
use strait_sdk::request::url_with_segments;
use strait_sdk::transport::{Bucket, HttpService, ServerErrors, TransportError};
use tower::ServiceExt;
use url::Url;

/// How many times a request the forge asks to send later is sent.
const TRIES: usize = 4;

/// What the file says is on the instance.
#[derive(Debug, Default)]
pub struct Known {
    pub accounts: Vec<String>,
    pub collaboration: Option<RepositoryPath>,
}

/// The stage of an instance of a core connector's kind.
pub fn of(kind: &str, hands: Hands, known: Known) -> Arc<dyn Stage> {
    match kind {
        strait_forgejo::KIND => Arc::new(forgejo::Forgejo::new(hands)),
        strait_gitlab::KIND => Arc::new(gitlab::GitLab::new(hands)),
        strait_github::KIND => Arc::new(github::GitHub::new(hands, known)),
        _ => unreachable!("only the core connectors are started"),
    }
}

/// `owner/name`, whose owner may itself have a `/` in it.
pub fn repository(path: &str) -> Option<RepositoryPath> {
    let (owner, name) = path.rsplit_once('/')?;
    (!owner.is_empty() && !name.is_empty()).then(|| RepositoryPath {
        owner: owner.to_string(),
        name: name.to_string(),
    })
}

/// The credentials a stage acts with.
pub struct Hands {
    pub main: Hand,
    /// The kit's user, by login: what is under their namespace is theirs alone to change.
    pub personal: Option<(String, Hand)>,
}

impl Hands {
    /// Whoever may change what is under `owner`.
    fn of(&self, owner: &str) -> &Hand {
        match &self.personal {
            Some((login, hand)) if login.eq_ignore_ascii_case(owner) => hand,
            _ => &self.main,
        }
    }
}

/// The REST API of a forge, asked of what is under one repository by whoever may change it.
struct Rest {
    hands: Hands,
    bucket: Bucket,
    /// The URL of a path under a repository's.
    under: fn(&Hand, &RepositoryPath, &[&str]) -> Url,
}

impl Rest {
    async fn ask(
        &self,
        what: &'static str,
        method: Method,
        repository: &RepositoryPath,
        rest: &[&str],
        body: Option<Value>,
    ) -> Staged<Answer> {
        let hand = self.hands.of(&repository.owner);
        let url = (self.under)(hand, repository, rest);
        let answer = hand.ask(self.bucket, method, &url, body.as_ref()).await;
        answer.map_err(unanswered(what))
    }

    async fn get<T: DeserializeOwned>(
        &self,
        what: &'static str,
        repository: &RepositoryPath,
        rest: &[&str],
    ) -> Staged<T> {
        let answer = self.ask(what, Method::GET, repository, rest, None).await?;
        answer.read(what)
    }
}

/// One credential, for requests to its instance.
pub struct Hand {
    started: Standalone,
    url: Url,
    /// What the forge answered, whatever its status.
    transport: HttpService,
}

/// An answer, whatever its status.
struct Answer {
    status: StatusCode,
    body: Bytes,
}

impl Answer {
    fn succeeded(self, what: &'static str) -> Staged<Answer> {
        if self.status.is_success() {
            Ok(self)
        } else {
            Err(StageError::Failed(what, self.status.as_u16()))
        }
    }

    fn read<T: DeserializeOwned>(self, what: &'static str) -> Staged<T> {
        let answer = self.succeeded(what)?;
        let status = answer.status.as_u16();
        serde_json::from_slice(&answer.body).map_err(|_| StageError::Failed(what, status))
    }
}

impl Hand {
    pub fn new(started: Standalone, url: &Url) -> Hand {
        Hand {
            transport: started.transport(),
            started,
            url: url.clone(),
        }
    }

    /// The URL of `segments` under the instance's.
    fn at<'a>(&self, segments: impl IntoIterator<Item = &'a str>) -> Url {
        url_with_segments(&self.url, segments)
    }

    /// Sends a request on `bucket`, again where the forge asks for it later: the transport
    /// waits for as long as it said.
    async fn ask(
        &self,
        bucket: Bucket,
        method: Method,
        url: &Url,
        body: Option<&Value>,
    ) -> Result<Answer, TransportError> {
        self.sent(&self.transport, bucket, method, url, body).await
    }

    async fn sent(
        &self,
        transport: &HttpService,
        bucket: Bucket,
        method: Method,
        url: &Url,
        body: Option<&Value>,
    ) -> Result<Answer, TransportError> {
        let mut tries = 1;
        loop {
            let mut request = Request::builder()
                .method(method.clone())
                .uri(url.as_str())
                .extension(bucket)
                .extension(ServerErrors);
            if body.is_some() {
                request = request.header("content-type", "application/json");
            }
            let body = body.map(|body| Bytes::from(body.to_string()));
            let request = request.body(body.unwrap_or_default());
            let request = request.expect("a request of the stage's own");
            let answer = transport.clone().oneshot(request).await?;
            if answer.status() == StatusCode::TOO_MANY_REQUESTS && tries < TRIES {
                tries += 1;
                continue;
            }
            return Ok(Answer {
                status: answer.status(),
                body: answer.into_body(),
            });
        }
    }

    /// Sends a file as it is.
    async fn upload(
        &self,
        bucket: Bucket,
        url: &Url,
        file: &[u8],
    ) -> Result<Answer, TransportError> {
        let request = Request::post(url.as_str())
            .extension(bucket)
            .extension(ServerErrors)
            .header("content-type", "application/octet-stream")
            .body(Bytes::copy_from_slice(file));
        let request = request.expect("a request of the stage's own");
        let answer = self.transport.clone().oneshot(request).await?;
        Ok(Answer {
            status: answer.status(),
            body: answer.into_body(),
        })
    }

    /// What a link serves, with the credential presented as the API takes it or with none.
    async fn fetch(&self, bucket: Bucket, url: &str, with_credential: bool) -> Staged<Fetched> {
        const WHAT: &str = "a link's download";
        let url = Url::parse(url).map_err(|_| StageError::Failed(WHAT, 0))?;
        let transport = match with_credential {
            true => self.started.transport(),
            false => self.started.anonymous(),
        };
        let answer = self.sent(&transport, bucket, Method::GET, &url, None).await;
        let answer = answer.map_err(|_| StageError::Failed(WHAT, 0))?;
        Ok(Fetched {
            status: answer.status.as_u16(),
            content: answer.body,
        })
    }

    async fn push(&self, to: &RepositoryPath, side: Side, push: &Push<'_>) -> Staged<()> {
        let failed = |_| StageError::Failed("a push", 0);
        let committed = push::commit(push).await.map_err(failed)?;
        let refs: Vec<&str> = committed.refs.iter().map(String::as_str).collect();
        let pushed = self.started.push(to, side, committed.at(), &refs).await;
        pushed.map_err(|error| {
            // Git's own complaint may quote what a forge said: it is for whoever runs the kit
            // on a machine of theirs, never for a public log.
            tracing::debug!("a push failed: {error}");
            StageError::Failed("a push", 0)
        })
    }
}

/// How often a stage asks whether a forge took in what it answered was done, and how many times:
/// half a minute in all.
const POLL: Duration = Duration::from_millis(250);
const POLLS: usize = 120;

/// No answer: the forge, or the way to it, is down; or the forge asked to wait longer than a run
/// does, and the request wasn't sent.
fn unanswered(what: &'static str) -> impl FnOnce(TransportError) -> StageError {
    move |error| match error {
        TransportError::Held { .. } => StageError::Failed(what, 429),
        _ => StageError::Failed(what, 0),
    }
}
