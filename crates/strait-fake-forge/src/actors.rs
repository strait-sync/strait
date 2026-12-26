// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Actors: the forge's accounts as the model has them, and whether they still are what the
//! engine last read of them (PROTO-26).

use http::{Method, StatusCode};
use strait_sdk::model::{Actor, ActorKind};
use strait_sdk::protocol::{Actors, ActorsFound, CheckedActor, Cursor, Outcome};
use strait_sdk::request::url_with_segments;

use crate::cursor::Checked;
use crate::{FakeForge, api, decode, outcome_of};

/// How many accounts one request asks for, and how many one call checks.
const BATCH: usize = 100;

/// What one check of the next of `known` Actors costs from `cursor` on.
pub(crate) fn requests(known: u64, cursor: Option<&Cursor>) -> Result<u64, Outcome> {
    let checked = Checked::decode(cursor)?;
    Ok(match checked.one_by_one {
        true => known.min(BATCH as u64),
        false => 1,
    })
}

impl FakeForge {
    /// An account as the model has it: every deleted one's objects are credited to one account,
    /// the ghost.
    pub(crate) fn actor(&self, user: api::User) -> Actor {
        Actor {
            instance: self.instance.clone(),
            id: user.id,
            url: url_with_segments(&self.url, [user.login.as_str()]).to_string(),
            login: user.login,
            kind: match user.id {
                api::GHOST => ActorKind::Ghost,
                _ => ActorKind::User,
            },
        }
    }

    /// Checks the next hundred Actors. The forge lists the accounts it has of those asked for;
    /// where it lists none, each is asked for on its own, from then on.
    pub(crate) async fn check_actors(&self, arguments: Actors) -> Result<ActorsFound, Outcome> {
        let mut checked = Checked::decode(arguments.cursor.as_ref())?;
        let mut left = arguments.ids;
        left.retain(|id| checked.after.is_none_or(|after| *id > after));
        let asked = &left[..left.len().min(BATCH)];
        let users = match checked.one_by_one {
            true => None,
            false => self.users(asked).await?,
        };
        let actors = match users {
            Some(users) => asked
                .iter()
                .map(|id| match users.iter().find(|user| user.id == *id) {
                    Some(user) => self.found(user.clone()),
                    None => CheckedActor::Deleted { id: *id },
                })
                .collect(),
            None => {
                checked.one_by_one = true;
                self.each_user(asked, &arguments.afresh, &mut checked)
                    .await?
            }
        };
        let more = asked.len() < left.len();
        checked.after = asked.last().copied().filter(|_| more);
        if !more {
            checked.since = checked.started.take().or(checked.since);
        }
        Ok(ActorsFound {
            actors,
            cursor: checked.encode(),
            more: more.then_some(true),
            one_by_one: checked.one_by_one.then_some(true),
        })
    }

    fn found(&self, user: api::User) -> CheckedActor {
        CheckedActor::Found {
            actor: self.actor(user),
        }
    }

    /// The accounts the forge has of these, or none where it doesn't list accounts.
    async fn users(&self, ids: &[u64]) -> Result<Option<Vec<api::User>>, Outcome> {
        if ids.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let ids: Vec<String> = ids.iter().map(u64::to_string).collect();
        let mut url = self.api(["users"]);
        url.query_pairs_mut().append_pair("ids", &ids.join(","));
        let response = self.exchange(Method::GET, url, None::<&()>).await?;
        match response.status() {
            StatusCode::METHOD_NOT_ALLOWED => Ok(None),
            status if status.is_success() => Ok(Some(decode(response.body())?)),
            status => Err(outcome_of(status, response.headers(), response.body())),
        }
    }

    /// Each account by its id, if it changed since the last whole check started; whether or not
    /// it did, for those asked for afresh.
    async fn each_user(
        &self,
        ids: &[u64],
        afresh: &[u64],
        checked: &mut Checked,
    ) -> Result<Vec<CheckedActor>, Outcome> {
        let mut actors = Vec::with_capacity(ids.len());
        for id in ids {
            let mut url = self.api(["users", &id.to_string()]);
            if let Some(since) = checked.since.filter(|_| !afresh.contains(id)) {
                url.query_pairs_mut()
                    .append_pair("since", &since.to_string());
            }
            let response = self.exchange(Method::GET, url, None::<&()>).await?;
            if checked.started.is_none() {
                checked.started = strait_sdk::date::server_date(response.headers());
            }
            actors.push(match response.status() {
                StatusCode::NOT_MODIFIED => CheckedActor::Unchanged { id: *id },
                StatusCode::NOT_FOUND => CheckedActor::Deleted { id: *id },
                status if status.is_success() => self.found(decode(response.body())?),
                status => return Err(outcome_of(status, response.headers(), response.body())),
            });
        }
        Ok(actors)
    }
}
