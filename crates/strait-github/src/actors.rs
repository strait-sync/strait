// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Actor check: whether Actors still go by their login, or exist at all (GH-25, GH-26).
//!
//! One GraphQL query asks for 100 Actors by the node ids derived from their numeric ids. What it
//! doesn't answer, the account's own REST page does: an id with no node, since only a `404`
//! there says the account is gone; and a bot, which GraphQL gives another name than the one its
//! objects carry. That request carries a condition, and is free while the account didn't change.
//!
//! Once GitHub gives an Actor another node id than the one derived for it, no derived id can be
//! trusted: the check starts over, with a request of its own for each Actor, and says so for
//! the engine to check them once a day.

use http::StatusCode;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::json;
use strait_sdk::model::Actor;
use strait_sdk::protocol::{Actors, ActorsFound, CheckedActor, Cursor, Outcome, Unreadable};
use strait_sdk::request::url_with_segments;

use crate::actor::{self, RestUser};
use crate::client::Client;
use crate::endpoints::Endpoints;
use crate::page::{self, PageSize};
use crate::{graphql, outcome, rest};

/// Actors per query (GH-25), and per call where each takes its own request.
pub(crate) const BATCH: u32 = 100;

const VERSION: u32 = 1;

/// How long before the last whole check an account still counts as changed since: GitHub may
/// answer from a copy that lags behind its changes.
const MARGIN: SignedDuration = SignedDuration::from_mins(1);

const ACTORS_QUERY: &str = "query Actors($ids: [ID!]!) {
  nodes(ids: $ids) {
    __typename
    id
    ... on User { databaseId login url }
    ... on Organization { databaseId login url }
    ... on Bot { databaseId login url }
  }
  rateLimit { cost limit remaining resetAt }
}";

/// How far a check came, and when the last whole one started: positions only, never a login
/// (GH-41).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ActorsCursor {
    version: u32,
    /// The server's time when the last whole check started.
    #[serde(default)]
    since: Option<Timestamp>,
    /// The server's time when the check under way started, and the last id it checked.
    #[serde(default)]
    started: Option<Timestamp>,
    #[serde(default)]
    after: Option<u64>,
    /// Whether each Actor takes a request of its own (GH-26).
    #[serde(default)]
    pub(crate) one_by_one: bool,
}

impl ActorsCursor {
    fn new(one_by_one: bool) -> Self {
        ActorsCursor {
            version: VERSION,
            since: None,
            started: None,
            after: None,
            one_by_one,
        }
    }

    pub(crate) fn decode(cursor: Option<&Cursor>) -> Result<Self, Outcome> {
        let Some(Cursor(text)) = cursor else {
            return Ok(ActorsCursor::new(false));
        };
        match serde_json::from_str::<ActorsCursor>(text) {
            Ok(cursor) if cursor.version == VERSION => Ok(cursor),
            _ => Err(Outcome::CursorUnusable),
        }
    }

    fn answer(&self, actors: Vec<CheckedActor>, more: bool) -> ActorsFound {
        let cursor = serde_json::to_string(self).expect("a cursor always serializes");
        ActorsFound {
            actors,
            cursor: Cursor(cursor),
            more: more.then_some(true),
            one_by_one: self.one_by_one.then_some(true),
        }
    }
}

/// Checks the next Actors after the cursor. A request that fails leaves what was found before
/// it to stand, and the next call goes on from there; an answer about one account that can't be
/// read is that account's alone.
pub(crate) async fn check(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    arguments: Actors,
) -> Result<ActorsFound, Outcome> {
    let mut cursor = ActorsCursor::decode(arguments.cursor.as_ref())?;
    if client.node_ids.disagree() && !cursor.one_by_one {
        cursor = ActorsCursor::new(true);
    }
    let mut left = arguments.ids;
    left.retain(|id| cursor.after.is_none_or(|after| *id > after));
    let mut together = Vec::new();
    if !cursor.one_by_one && !left.is_empty() {
        let (answered, date) = by_node_id(client, endpoints, instance, &left).await?;
        cursor.started.get_or_insert(date);
        together = answered;
    }
    let asked = if cursor.one_by_one {
        left.len().min(BATCH as usize)
    } else {
        together.len()
    };
    let mut answered = together.into_iter();
    let mut found = Vec::with_capacity(asked);
    for id in &left[..asked] {
        let afresh = arguments.afresh.contains(id);
        let checked = match answered.next().flatten() {
            Some(actor) => CheckedActor::Found { actor },
            None => {
                match by_itself(client, endpoints, (instance, *id), afresh, &mut cursor).await {
                    Ok(checked) => checked,
                    Err(
                        outcome @ (Outcome::Incomplete { .. } | Outcome::UnreadableResponse { .. }),
                    ) => {
                        tracing::warn!(actor = id, "an Actor's account can't be read: {outcome}");
                        CheckedActor::Unread { id: *id }
                    }
                    Err(outcome) if found.is_empty() => return Err(outcome),
                    Err(outcome) => {
                        tracing::warn!(actor = id, "an Actor wasn't checked, next time: {outcome}");
                        break;
                    }
                }
            }
        };
        found.push(checked);
        cursor.after = Some(*id);
    }
    if client.node_ids.disagree() && !cursor.one_by_one {
        return Ok(ActorsCursor::new(true).answer(Vec::new(), true));
    }
    let more = found.len() < left.len();
    if !more {
        cursor.since = cursor.started.take().or(cursor.since);
        cursor.after = None;
    }
    Ok(cursor.answer(found, more))
}

/// The first of these Actors, as many as one query asks for, by their derived node ids, with
/// the server's time: none for one that takes a request of its own.
async fn by_node_id(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    ids: &[u64],
) -> Result<(Vec<Option<Actor>>, Timestamp), Outcome> {
    let mut page = PageSize::full(BATCH);
    let mut asked = ids;
    let (body, date) = page::sized(client, &mut page, |size| {
        asked = &ids[..ids.len().min(size as usize)];
        let node_ids: Vec<_> = asked.iter().map(|id| actor::node_id(*id)).collect();
        graphql::request(endpoints, ACTORS_QUERY, json!({ "ids": node_ids }))
    })
    .await?;
    let date = rest::require_server_date(date)?;
    let (data, _) = graphql::nodes::<Nodes>(&body)?;
    if data.nodes.len() != asked.len() {
        return Err(Outcome::Incomplete {
            reason: "the Actor check answered another number of Actors".into(),
            fields: Vec::new(),
        });
    }
    let nodes = data.nodes.into_iter().zip(asked);
    let actors = nodes.map(|(node, id)| {
        let node = node?;
        client.node_ids.compare(*id, &node.id);
        // The account's own id, should the node ids still agree and not stand for it.
        if let Some(of) = node.database_id {
            client.node_ids.compare(of, &actor::node_id(*id));
        }
        let (login, url) = node.login.zip(node.url)?;
        (node.kind != "Bot").then(|| Actor {
            instance: instance.to_string(),
            id: *id,
            login,
            url,
            kind: actor::person(*id),
        })
    });
    Ok((actors.collect(), date))
}

/// One Actor, by a request of its own. The condition on it is when the last whole check
/// started, by GitHub's clock (GH-41): none for one it didn't check, asked for `afresh`.
async fn by_itself(
    client: &Client,
    endpoints: &Endpoints,
    (instance, id): (&str, u64),
    afresh: bool,
    cursor: &mut ActorsCursor,
) -> Result<CheckedActor, Outcome> {
    let url = url_with_segments(&endpoints.api, ["user", &*id.to_string()]);
    let since = cursor.since.filter(|_| !afresh);
    let since = since.map(|since| since - MARGIN);
    let (status, headers, answer) = rest::send_if_modified(client, url.as_str(), since).await?;
    if cursor.started.is_none() {
        cursor.started = Some(rest::require_server_date(answer.date)?);
    }
    match status {
        StatusCode::NOT_MODIFIED => Ok(CheckedActor::Unchanged { id }),
        StatusCode::NOT_FOUND => Ok(CheckedActor::Deleted { id }),
        status if status.is_success() => {
            let user: RestUser = rest::decode(&answer.body)?;
            if user.id != id {
                return Err(Outcome::Incomplete {
                    reason: "another account answered at an Actor's id".into(),
                    fields: Vec::new(),
                });
            }
            let actor = user
                .actor(client, instance)
                .map_err(|field| Outcome::from(Unreadable::MissingField { field }))?;
            Ok(CheckedActor::Found { actor })
        }
        status => Err(outcome::from_response(status, &headers, &answer.body)),
    }
}

#[derive(Deserialize)]
struct Nodes {
    nodes: Vec<Option<Node>>,
}

/// A `User`, an `Organization` or a `Bot`: a node of another type has an id alone.
#[derive(Deserialize)]
struct Node {
    #[serde(rename = "__typename")]
    kind: String,
    id: String,
    #[serde(rename = "databaseId")]
    database_id: Option<u64>,
    login: Option<String>,
    url: Option<String>,
}
