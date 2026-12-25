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
//!
//! It reads the account's role and the instance's version, and reports what they make lower
//! than full: deletion without `is_owner`, and the rendering proofs off the proven line
//! (SCOPE-10). The container probe reads one replica's `permissions` and `internal_tracker`
//! (FJ-13). Token scopes aren't probed: a missing one shows on the first request that needs
//! it, named in its refusal (FJ-6).

use forgejo_api::structs::{
    GeneralAttachmentSettings, GeneralRepoSettings, Organization, OrganizationPermissions,
    Permission, Repository, ServerVersion, User,
};
use strait_sdk::model::{ObjectFormat, ObjectKind, Visibility};
use strait_sdk::protocol::{
    Account, AccountRole, AttachmentLimits, CapabilityLevel, CapabilityReason, KindFields,
    LowerCapability, Namespace, NamespaceKind, Outcome, Probe, ProbeContainer, ProbedContainer,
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
    let (found, role) =
        if namespace.kind == NamespaceKind::User && account.login.eq_ignore_ascii_case(login) {
            let own = ProbedNamespace {
                kind: NamespaceKind::User,
                login: account.login.clone(),
                id: account.id,
                node_id: None,
            };
            (Some(own), Some(Role::OWNER))
        } else {
            lookup(transport, endpoints, &account, login).await?
        };
    let (lfs, attachments) = limits(transport, endpoints).await;
    let version = version(transport, endpoints).await;
    let mut lower = Vec::new();
    // Only an Owner of an organization deletes its repositories (FJ-6): a replica a person
    // decides to delete is refused by the forge, and reported.
    if found
        .as_ref()
        .is_some_and(|found| found.kind == NamespaceKind::Organization)
        && role.is_some_and(|role| !role.owner)
    {
        lower.push(lowered(
            DELETE,
            CapabilityLevel::Degraded,
            CapabilityReason::Role,
        ));
    }
    // Off the proven line, Forgejo's own linking may differ from what the kit proved: titles
    // take the fallback that works by construction (ADR 0007, ADR 0011).
    if version.as_deref().is_some_and(|version| !proven(version)) {
        lower.push(lowered(
            NEUTRALISATION,
            CapabilityLevel::Degraded,
            CapabilityReason::UnprovenVersion,
        ));
    }
    Ok(Probe {
        account,
        namespace: found,
        namespace_owner: role.map(|role| role.owner),
        can_create: role.map(|role| role.create),
        // A team may let its members create repositories whatever their role: none is the
        // least one that does.
        role: None,
        // A Forgejo token never expires, and no endpoint states a tier or a rate limit
        // (FJ-4, ADR 0010).
        expires_at: None,
        tier: None,
        bucket_limits: Vec::new(),
        version,
        // Forgejo's REST lists full objects (FJ-11); a replica can be read whole, so a drift
        // check is possible, and the engine never runs one (ENG-34).
        keys_only: Some(false),
        drift_check: Some(true),
        lower,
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
        // A release's assets are attachments, under the same limit (FJ-10, FJ-29).
        asset_size_limit: attachments.as_ref().and_then(|limits| limits.max_size),
        attachments,
        title_limit: Some(TITLE_LIMIT),
        // A destination only, it reads no object as a source.
        readable: Vec::new(),
        // Forgejo records when Strait closes a milestone (FJ-33), dates a release by its tag
        // (FJ-28), and holds neither an asset's type nor when its source got it (ADR 0014).
        degraded: vec![
            fields(ObjectKind::Milestone, &["closed_at"]),
            fields(ObjectKind::Release, &["published_at"]),
            fields(ObjectKind::Asset, &["content_type", "created_at"]),
        ],
        // An asset has no label there: it goes on its release's fields line (FJ-29).
        rendered: vec![fields(ObjectKind::Asset, &["label"])],
    })
}

fn fields(kind: ObjectKind, fields: &[&str]) -> KindFields {
    KindFields {
        kind,
        fields: fields.iter().map(|field| field.to_string()).collect(),
    }
}

/// The capability of deleting a replica, which takes an Owner (FJ-6).
pub(crate) const DELETE: &str = "repository.delete";
/// The capability of a replica's settings, which take Admin on it (FJ-6, FJ-19).
pub(crate) const SETTINGS: &str = "replica_settings";
/// The capability of archiving a replica, which takes Admin on it (FJ-18).
pub(crate) const ARCHIVING: &str = "repository.archived";
/// The capability of rendering copied text unlinked as the kit proved it (NEU-11).
pub(crate) const NEUTRALISATION: &str = "neutralisation";

/// The release line the conformance kit proved (FJ-7, KIT-C24): its major and minor version.
const PROVEN_LINE: (u64, u64) = (17, 0);

/// Whether a version Forgejo reports, such as `17.0.3+gitea-1.22.0`, is on the proven line.
fn proven(version: &str) -> bool {
    let mut parts = version
        .trim_start_matches('v')
        .split(['.', '+', '-'])
        .map(|part| part.parse::<u64>().ok());
    matches!(
        (parts.next(), parts.next()),
        (Some(Some(major)), Some(Some(minor))) if (major, minor) == PROVEN_LINE
    )
}

fn lowered(capability: &str, level: CapabilityLevel, reason: CapabilityReason) -> LowerCapability {
    LowerCapability {
        capability: capability.to_string(),
        level,
        reason,
    }
}

/// The account's role in a namespace: whether it owns it, and whether it may create
/// repositories there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Role {
    owner: bool,
    create: bool,
}

impl Role {
    const OWNER: Role = Role {
        owner: true,
        create: true,
    };
    const NONE: Role = Role {
        owner: false,
        create: false,
    };
}

/// The namespace answering to `login`, with its kind, and the account's role there; none
/// when no namespace answers.
async fn lookup(
    transport: &HttpService,
    endpoints: &Endpoints,
    account: &Account,
    login: &str,
) -> Result<(Option<ProbedNamespace>, Option<Role>), Outcome> {
    let get = |route| call(transport, endpoints.request(&route, None));
    // An organization is a user to `/users/{username}`, so `/orgs/{org}` is asked first.
    match get(Route::Organization(login)).await {
        Ok(body) => {
            let organization: Organization = decode(body)?;
            let role = role(transport, endpoints, &account.login, login).await?;
            let found = ProbedNamespace {
                kind: NamespaceKind::Organization,
                login: organization.name.ok_or_else(|| missing("name"))?,
                id: id(organization.id, "id")?,
                node_id: None,
            };
            Ok((Some(found), Some(role)))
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
                let role = if found.id == account.id {
                    Role::OWNER
                } else {
                    Role::NONE
                };
                Ok((Some(found), Some(role)))
            }
            Err(Outcome::NotFound) => Ok((None, None)),
            Err(outcome) => Err(outcome),
        },
        Err(outcome) => Err(outcome),
    }
}

/// The role of `username` in the organization `org`: `is_owner` and
/// `can_create_repository`. One who isn't a member at all has its permissions refused or not
/// found, and holds nothing there.
async fn role(
    transport: &HttpService,
    endpoints: &Endpoints,
    username: &str,
    org: &str,
) -> Result<Role, Outcome> {
    let request = endpoints.request(&Route::OrganizationPermissions(username, org), None);
    match call(transport, request).await {
        Ok(body) => {
            let permissions: OrganizationPermissions = decode(body)?;
            let owner = permissions.is_owner.unwrap_or(false);
            Ok(Role {
                owner,
                // An Owner creates repositories whatever the flag says.
                create: owner || permissions.can_create_repository.unwrap_or(false),
            })
        }
        Err(Outcome::NotFound | Outcome::Refused { .. }) => Ok(Role::NONE),
        Err(outcome) => Err(outcome),
    }
}

/// The instance's version, from `GET /version`, which takes no token scope. An instance
/// that doesn't answer leaves it unknown: the probe stands, and a version read later reruns
/// it (ENG-36).
async fn version(transport: &HttpService, endpoints: &Endpoints) -> Option<String> {
    let body = call(transport, endpoints.request(&Route::Version, None))
        .await
        .ok()?;
    decode::<ServerVersion>(body)
        .ok()?
        .version
        .filter(|version| !version.is_empty())
}

/// The container probe of one existing replica (FJ-6, FJ-13): `push` and `admin` from its
/// `permissions`, its issue tracker and the dependency switch of its `internal_tracker`.
/// Without `admin`, the replica's settings and its archiving are not held there. The engine
/// refuses the destination when `push` is missing.
///
/// It reads `GET /repos/{owner}/{repo}` at the path the engine knows. A repository there
/// under another id isn't the replica, which moved: it is read by its id instead, and a
/// replica gone is `not_found` (ENG-32).
pub(crate) async fn container(
    transport: &HttpService,
    endpoints: &Endpoints,
    arguments: ProbeContainer,
) -> Result<ProbedContainer, Outcome> {
    let replica = &arguments.replica;
    let request = endpoints.request(&Route::Repository(&replica.path), None);
    let at_path = match call(transport, request).await {
        Ok(body) => Some(decode::<Repository>(body)?),
        Err(Outcome::NotFound) => None,
        Err(outcome) => return Err(outcome),
    };
    let repository = match at_path {
        Some(repository) if repository.id.map(|id| id.to_string()) == Some(replica.key.clone()) => {
            repository
        }
        _ => {
            let request = endpoints.request(&Route::RepositoryById(&replica.key), None);
            decode(call(transport, request).await?)?
        }
    };
    let permissions = repository.permissions;
    let push = permissions
        .as_ref()
        .and_then(|permissions| permissions.push);
    let admin = permissions
        .as_ref()
        .and_then(|permissions| permissions.admin);
    let lower = if admin == Some(false) {
        [SETTINGS, ARCHIVING]
            .into_iter()
            .map(|capability| lowered(capability, CapabilityLevel::NotHeld, CapabilityReason::Role))
            .collect()
    } else {
        Vec::new()
    };
    Ok(ProbedContainer {
        push,
        admin,
        role: permissions.map(|permissions| role_on(&permissions)),
        // Its features are on or off, with no level of their own.
        features: Vec::new(),
        issues: repository.has_issues,
        issue_dependencies: repository
            .internal_tracker
            .and_then(|tracker| tracker.enable_issue_dependencies),
        lower,
    })
}

/// The account's role on a repository, by Forgejo's name for its highest permission, and the
/// least one that pushes to it (SCOPE-3).
fn role_on(permissions: &Permission) -> AccountRole {
    let held = [
        (permissions.admin, "Admin"),
        (permissions.push, "Write"),
        (permissions.pull, "Read"),
    ]
    .into_iter()
    .find_map(|(granted, role)| (granted == Some(true)).then_some(role));
    AccountRole {
        held: held.map(str::to_string),
        needed: "Write".to_string(),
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
