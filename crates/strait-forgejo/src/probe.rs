// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The probe of a destination namespace (FJ-6): the account the token resolves to, from
//! `GET /user`, the namespace answering to the configured login, with its kind and id, and
//! whether the account owns it: its own personal namespace, or an organization it is an
//! Owner of, from `GET /users/{username}/orgs/{org}/permissions`. The connector reports;
//! the engine refuses a personal namespace the token's account isn't, a site
//! administrator's included.
//!
//! It reads the instance's limits too (FJ-10): whether it runs an LFS server, from
//! `GET /settings/repository`, and what it takes as attachments, from
//! `GET /settings/attachment`. Forgejo exposes no repository size limit and no push
//! limit: a push a proxy in front of it refuses for its size is found from the refusal.
//!
//! A `user` destination whose login is the token's own account is that account, by
//! definition: `GET /user` already says so, and the organization lookup is skipped. That
//! lookup needs `read:organization`, which a personal namespace's whole-account token then
//! doesn't (ADR 0017).

use forgejo_api::structs::{
    GeneralAttachmentSettings, GeneralRepoSettings, Organization, OrganizationPermissions, User,
};
use strait_sdk::model::{ObjectFormat, ObjectKind, Visibility};
use strait_sdk::protocol::{
    Account, AttachmentLimits, KindFields, Namespace, NamespaceKind, Outcome, Probe,
    ProbedNamespace,
};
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
    // Forgejo logins are unique without regard to case; the account's is the namespace's own.
    let (found, owner) =
        if namespace.kind == NamespaceKind::User && account.login.eq_ignore_ascii_case(login) {
            let own = ProbedNamespace {
                kind: NamespaceKind::User,
                login: account.login.clone(),
                id: account.id,
                node_id: None,
            };
            (Some(own), Some(true))
        } else {
            lookup(transport, endpoints, &account, login).await?
        };
    let (lfs, attachments) = limits(transport, endpoints).await;
    Ok(Probe {
        account,
        namespace: found,
        namespace_owner: owner,
        can_create: None,
        version: None,
        keys_only: None,
        drift_check: None,
        lower: Vec::new(),
        // A Forgejo repository is private or public (FJ-9).
        visibilities: vec![Visibility::Private, Visibility::Public],
        // No endpoint states a repository or a push size limit (FJ-10).
        repository_size_limit: None,
        push_size_limit: None,
        // Forgejo creates SHA-256 repositories where its own Git can, 2.42 or later, and no
        // endpoint says whether it does: both are reported, and a create it refuses for its
        // format fails (FJ-10). A GitHub source is SHA-1 only.
        object_formats: vec![ObjectFormat::Sha1, ObjectFormat::Sha256],
        lfs,
        attachments,
        title_limit: Some(TITLE_LIMIT),
        // A destination only, it reads no object as a source.
        readable: Vec::new(),
        // Forgejo records when Strait closes a milestone, never the source's time (FJ-33).
        degraded: vec![KindFields {
            kind: ObjectKind::Milestone,
            fields: vec!["closed_at".to_string()],
        }],
    })
}

/// The namespace answering to `login`, with its kind, and whether `account` owns it; none
/// when no namespace answers.
async fn lookup(
    transport: &HttpService,
    endpoints: &Endpoints,
    account: &Account,
    login: &str,
) -> Result<(Option<ProbedNamespace>, Option<bool>), Outcome> {
    let get = |route| call(transport, endpoints.request(&route, None));
    // An organization is a user to `/users/{username}`, so `/orgs/{org}` is asked first.
    match get(Route::Organization(login)).await {
        Ok(body) => {
            let organization: Organization = decode(body)?;
            let owner = is_owner(transport, endpoints, &account.login, login).await?;
            let found = ProbedNamespace {
                kind: NamespaceKind::Organization,
                login: organization.name.ok_or_else(|| missing("name"))?,
                id: id(organization.id, "id")?,
                node_id: None,
            };
            Ok((Some(found), Some(owner)))
        }
        Err(Outcome::NotFound) => match get(Route::User(login)).await {
            Ok(body) => {
                let user: User = decode(body)?;
                let found = ProbedNamespace {
                    kind: NamespaceKind::User,
                    login: user.login.ok_or_else(|| missing("login"))?,
                    id: id(user.id, "id")?,
                    node_id: None,
                };
                let owner = found.id == account.id;
                Ok((Some(found), Some(owner)))
            }
            Err(Outcome::NotFound) => Ok((None, None)),
            Err(outcome) => Err(outcome),
        },
        Err(outcome) => Err(outcome),
    }
}

/// Whether `username` is an Owner of the organization `org`. One who isn't a member at all
/// has its permissions refused or not found, and owns nothing there.
async fn is_owner(
    transport: &HttpService,
    endpoints: &Endpoints,
    username: &str,
    org: &str,
) -> Result<bool, Outcome> {
    let request = endpoints.request(&Route::OrganizationPermissions(username, org), None);
    match call(transport, request).await {
        Ok(body) => {
            let permissions: OrganizationPermissions = decode(body)?;
            Ok(permissions.is_owner.unwrap_or(false))
        }
        Err(Outcome::NotFound | Outcome::Refused { .. }) => Ok(false),
        Err(outcome) => Err(outcome),
    }
}

/// The instance's limits, from its settings (FJ-10): whether it runs an LFS server, and its
/// attachment limits. Both routes answer without a token scope. The limits are
/// capabilities, not the account's or the namespace's standing: a route the instance doesn't answer, fails on, or answers in a way that can't
/// be read leaves its limits unknown, and the probe stands.
async fn limits(
    transport: &HttpService,
    endpoints: &Endpoints,
) -> (Option<bool>, Option<AttachmentLimits>) {
    let get = |route| call(transport, endpoints.request(&route, None));
    let lfs = match get(Route::RepositorySettings).await {
        Ok(body) => decode::<GeneralRepoSettings>(body)
            .ok()
            .and_then(|settings| settings.lfs_disabled)
            .map(|disabled| !disabled),
        Err(_) => None,
    };
    let attachments = match get(Route::AttachmentSettings).await {
        Ok(body) => decode(body).ok().and_then(attachment_limits),
        Err(_) => None,
    };
    (lfs, attachments)
}

/// Forgejo's attachment settings as limits: `max_size` is in megabytes, of 2^20 bytes as
/// Forgejo counts them, none at `0`; `allowed_types` is one list, its types separated by
/// `,` or `|` as Forgejo's upload check takes them, `*/*` for any type.
fn attachment_limits(settings: GeneralAttachmentSettings) -> Option<AttachmentLimits> {
    let allowed_types: Vec<String> = settings
        .allowed_types
        .unwrap_or_default()
        .split([',', '|'])
        .map(str::trim)
        .filter(|kind| !kind.is_empty())
        .map(str::to_string)
        .collect();
    let any = allowed_types.iter().any(|kind| kind == "*/*");
    Some(AttachmentLimits {
        enabled: settings.enabled?,
        max_size: settings
            .max_size
            .and_then(|megabytes| u64::try_from(megabytes).ok())
            .and_then(|megabytes| std::num::NonZeroU64::new(megabytes.saturating_mul(1 << 20))),
        allowed_types: if any { Vec::new() } else { allowed_types },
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
