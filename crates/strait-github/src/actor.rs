// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Actors as GitHub's REST API answers them (GH-29).

use serde::Deserialize;
use strait_sdk::model::{Actor, ActorKind};
use url::Url;

/// The shared account GitHub credits a deleted account's objects to (GH-29).
const GHOST_ID: u64 = 10137;

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RestUser {
    login: String,
    id: u64,
    html_url: String,
    #[serde(rename = "type")]
    kind: String,
}

impl RestUser {
    /// The Actor: `{ instance, id, login, url, kind }`, with no email, display name or avatar.
    /// The shared `ghost` is kind `ghost`, an app kind `bot` (GH-29).
    pub(crate) fn actor(&self, instance: &str) -> Result<Actor, String> {
        let kind = match self.kind.as_str() {
            "Bot" => ActorKind::Bot,
            _ if self.id == GHOST_ID => ActorKind::Ghost,
            _ => ActorKind::User,
        };
        let url = Url::parse(&self.html_url).map_err(|_| "url".to_string())?;
        Ok(Actor {
            instance: instance.to_string(),
            id: self.id,
            login: self.login.clone(),
            url: url.to_string(),
            kind,
        })
    }
}
