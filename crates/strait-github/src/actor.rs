// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Actors as GitHub's REST API answers them (GH-29), and the node ids they are asked for by
//! (GH-25, GH-26).

use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use serde::Deserialize;
use strait_sdk::model::{Actor, ActorKind};
use strait_sdk::request::uri;
use url::Url;

use crate::client::Client;

/// The shared account GitHub credits a deleted account's objects to (GH-29).
const GHOST_ID: u64 = 10137;

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RestUser {
    login: String,
    pub(crate) id: u64,
    #[serde(default)]
    node_id: Option<String>,
    html_url: String,
    #[serde(rename = "type")]
    kind: String,
}

impl RestUser {
    /// The Actor: `{ instance, id, login, url, kind }`, with no email, display name or avatar.
    /// The shared `ghost` is kind `ghost`, an app kind `bot` (GH-29). Its node id is compared
    /// with the one derived for it (GH-26).
    pub(crate) fn actor(&self, client: &Client, instance: &str) -> Result<Actor, String> {
        if let Some(node_id) = &self.node_id {
            client.node_ids.compare(self.id, node_id);
        }
        let kind = match self.kind.as_str() {
            "Bot" => ActorKind::Bot,
            _ => person(self.id),
        };
        let url = Url::parse(&self.html_url).map_err(|_| "url".to_string())?;
        Ok(Actor {
            instance: instance.to_string(),
            id: self.id,
            login: self.login.clone(),
            url: uri(&url),
            kind,
        })
    }
}

/// The kind of an account that is no app.
pub(crate) fn person(id: u64) -> ActorKind {
    if id == GHOST_ID {
        ActorKind::Ghost
    } else {
        ActorKind::User
    }
}

/// The node id of the account `id`: `U_`, which stands for an organization or a bot as well as
/// for a user, and base64url of the MessagePack array `[0, id]` (GH-25, ADR 0008).
pub(crate) fn node_id(id: u64) -> String {
    format!("U_{}", payload(id))
}

fn payload(id: u64) -> String {
    let mut packed = vec![0x92, 0];
    let bytes = id.to_be_bytes();
    // MessagePack writes an integer in the smallest form that holds it.
    match id {
        0..=0x7f => packed.push(bytes[7]),
        0x80..=0xff => packed.extend([0xcc, bytes[7]]),
        0x100..=0xffff => {
            packed.push(0xcd);
            packed.extend(&bytes[6..]);
        }
        0x1_0000..=0xffff_ffff => {
            packed.push(0xce);
            packed.extend(&bytes[4..]);
        }
        _ => {
            packed.push(0xcf);
            packed.extend(bytes);
        }
    }
    BASE64_URL_SAFE_NO_PAD.encode(packed)
}

/// Whether the node ids derived are still those GitHub gives, for as long as the connector
/// runs: once one disagrees, none is trusted (GH-26).
#[derive(Default)]
pub(crate) struct NodeIds {
    disagree: AtomicBool,
}

impl NodeIds {
    /// Compares the node id GitHub gave the account `id` with the one derived for it. GitHub's
    /// begins with the account's type, `O_` or `BOT_` among them, and only what follows it says
    /// which account it is. One in the form GitHub gave before, with no such prefix, says
    /// nothing of the encoding.
    pub(crate) fn compare(&self, id: u64, node_id: &str) {
        let Some((_, given)) = node_id.split_once('_') else {
            return;
        };
        if given != payload(id) && !self.disagree.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                actor = id,
                "GitHub gives an Actor another node id than the one derived for it: each Actor \
                 is checked by itself, once a day"
            );
        }
    }

    pub(crate) fn disagree(&self) -> bool {
        self.disagree.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GH-25: each form MessagePack writes an integer in. Those of the recorded accounts are
    /// compared with GitHub's own in the connector's tests; the others are written out by hand.
    #[test]
    fn a_node_id_is_the_packed_id_in_base64url() {
        for (id, expected) in [
            (2, "U_kgAC"),
            (200, "U_kgDMyA"),
            (10137, "U_kgDNJ5k"),
            (583231, "U_kgDOAAjmPw"),
            (0x1_0000_0000, "U_kgDPAAAAAQAAAAA"),
        ] {
            assert_eq!(node_id(id), expected, "{id}");
        }
    }
}
