// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The probe of a destination namespace (FJ-6): the account the token resolves to, from
//! `GET /user`, and the namespace answering to the configured login, with its kind and id.
//! The connector reports; the engine refuses a personal namespace the token's account
//! isn't, a site administrator's included.

use forgejo_api::structs::{Organization, User};
use strait_sdk::protocol::{Account, Namespace, NamespaceKind, Outcome, Probe, ProbedNamespace};
use strait_sdk::transport::HttpService;

use crate::endpoints::{Endpoints, Route};
use crate::{call, decode, missing};

pub(crate) async fn probe(
    transport: &HttpService,
    endpoints: &Endpoints,
    namespace: &Namespace,
) -> Result<Probe, Outcome> {
    let get = |route| call(transport, endpoints.request(&route, None));
    let account: User = decode(get(Route::CurrentUser).await?)?;
    let account = Account {
        id: id(account.id, "id")?,
        login: account.login.ok_or_else(|| missing("login"))?,
    };
    let login = namespace.login.as_str();
    // An organization is a user to `/users/{username}`, so `/orgs/{org}` is asked first.
    let found = match get(Route::Organization(login)).await {
        Ok(body) => {
            let organization: Organization = decode(body)?;
            Some(ProbedNamespace {
                kind: NamespaceKind::Organization,
                login: organization.name.ok_or_else(|| missing("name"))?,
                id: id(organization.id, "id")?,
                node_id: None,
            })
        }
        Err(Outcome::NotFound) => match get(Route::User(login)).await {
            Ok(body) => {
                let user: User = decode(body)?;
                Some(ProbedNamespace {
                    kind: NamespaceKind::User,
                    login: user.login.ok_or_else(|| missing("login"))?,
                    id: id(user.id, "id")?,
                    node_id: None,
                })
            }
            Err(Outcome::NotFound) => None,
            Err(outcome) => return Err(outcome),
        },
        Err(outcome) => return Err(outcome),
    };
    Ok(Probe {
        account,
        namespace: found,
        repository_size_limit: None,
        title_limit: Some(TITLE_LIMIT),
        // A destination only, it reads no object as a source.
        readable: Vec::new(),
    })
}

/// The longest issue title Forgejo stores, in characters (`binding:"Required;MaxSize(255)"`).
/// Forgejo publishes no limit, so the kit pins it on each release (FJ-21).
pub(crate) const TITLE_LIMIT: std::num::NonZeroU64 = std::num::NonZeroU64::new(255).unwrap();

/// A Forgejo id, which is never negative.
fn id(id: Option<i64>, field: &'static str) -> Result<u64, Outcome> {
    id.and_then(|id| u64::try_from(id).ok())
        .ok_or_else(|| missing(field))
}
