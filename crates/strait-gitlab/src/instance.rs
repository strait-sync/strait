// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What an instance and a token say of themselves, for the probe (GL-6, GL-10): the
//! instance's version, from `GET /metadata`; the token's expiry, from
//! `GET /personal_access_tokens/self`, which answers for a group access token too; and the
//! tier the destination group runs under, which is the instance's licence on self-managed
//! and the top-level group's plan on GitLab.com.
//!
//! None of it is the account's standing: a request GitLab refuses, or an answer that can't
//! be read, leaves its part unknown and the probe stands (SCOPE-10). One GitLab failed to
//! answer fails the probe, which runs again next cycle: nothing unknown follows from it.
//! What follows from a version or a tier, the limits and the capabilities lower than full, is
//! here too.

use std::num::NonZeroU64;

use gitlab::api::endpoint_prelude::*;
use gitlab::api::namespaces::Namespace as GetNamespace;
use gitlab::api::personal_access_tokens::PersonalAccessTokenSelf;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde::Deserialize;
use strait_sdk::protocol::{
    AttachmentLimits, BucketLimit, CapabilityLevel, CapabilityReason, LowerCapability, Outcome,
};

use crate::client::Client;
use crate::outcome::Refusal;
use crate::probe::lowered;
use crate::repositories::built;
use crate::{API, UPLOADS};

/// The capability of writing a release asset's bytes, which takes an upload URL that
/// outlives a rename (GL-10, SCOPE-11).
pub(crate) const ASSET_BYTES: &str = "asset.bytes";
/// The capability of writing a body's attachments, which takes the same (GL-10, SCOPE-11).
pub(crate) const ATTACHMENTS: &str = "attachment";
/// The capability of deleting an upload by its id: below it, the bytes stay on the replica
/// (SCOPE-11, ADR 0013).
pub(crate) const UPLOAD_DELETE: &str = "upload.delete";
/// The capability of listing a project's uploads, to complete the pending row of one
/// (SCOPE-11, ADR 0015). The kit pins its version and role (KIT-C15).
pub(crate) const UPLOAD_LIST: &str = "upload.list";
/// The capability of rendering copied text unlinked as the kit proved it (NEU-11).
pub(crate) const NEUTRALISATION: &str = "neutralisation";

/// The first version whose upload answers a URL built from the project's id: an older one
/// builds it from the project's path, which a rename breaks.
const UPLOAD_URL_BY_ID: Version = Version(17, 1);
/// The first version that lists a project's uploads, and deletes one by its id.
const UPLOADS_API: Version = Version(17, 2);
/// The release line the conformance kit proves (SCOPE-9).
const PROVEN_LINE: Version = Version(19, 6);
/// The release lines on which the kit proved the backslash in bodies and before a quick
/// action (NEU-17). A line enters it from a passing run alone (KIT-4), and none ran yet: until
/// one does (#42, #55), `compose` writes what works on any version.
const PROVEN_TECHNIQUES: [Version; 0] = [];

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
/// The largest file a project upload takes, on GitLab.com and by default on self-managed,
/// for an asset and an attachment alike (GL-10). No endpoint an ordinary account reads
/// states another.
const UPLOAD_SIZE: NonZeroU64 = NonZeroU64::new(100 * MIB).unwrap();
/// The largest repository on GitLab.com's Free plan, LFS objects included (GL-10).
const FREE_REPOSITORY_SIZE: u64 = 10 * GIB;
/// The largest push GitLab.com takes, on every plan (GL-10).
const GITLAB_COM_PUSH_SIZE: NonZeroU64 = NonZeroU64::new(5 * GIB).unwrap();

const MINUTE: NonZeroU64 = NonZeroU64::new(60).unwrap();
const HOUR: NonZeroU64 = NonZeroU64::new(3_600).unwrap();
/// What GitLab.com's Free plan takes of each account on each bucket, in requests (GL-5). Its
/// 10 GiB of uploads a day isn't a number of them, and isn't here.
const FREE_API_A_MINUTE: NonZeroU64 = NonZeroU64::new(100).unwrap();
const FREE_API_AN_HOUR: NonZeroU64 = NonZeroU64::new(5_000).unwrap();
const FREE_UPLOADS_A_MINUTE: NonZeroU64 = NonZeroU64::new(300).unwrap();

/// A release line: its major and minor version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Version(u64, u64);

impl Version {
    /// Reads a version GitLab reports, such as `19.6.4-ee` or `19.7.0-pre`.
    fn parse(version: &str) -> Option<Version> {
        let mut parts = version.split(['.', '-']);
        let mut number = || parts.next()?.parse().ok();
        Some(Version(number()?, number()?))
    }
}

/// GitLab's tiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tier {
    Free,
    Premium,
    Ultimate,
}

impl Tier {
    /// The tier a plan belongs to, trials and former names included; none for a plan this
    /// list doesn't know, as the `default` one every self-managed group has.
    fn of(plan: &str) -> Option<Tier> {
        match plan {
            "free" => Some(Tier::Free),
            "bronze" | "silver" | "premium" | "premium_trial" => Some(Tier::Premium),
            "gold"
            | "ultimate"
            | "ultimate_trial"
            | "ultimate_trial_paid_customer"
            | "opensource" => Some(Tier::Ultimate),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Tier::Free => "free",
            Tier::Premium => "premium",
            Tier::Ultimate => "ultimate",
        }
    }
}

/// `GET /metadata`: the instance's version and licence. Hand-written: the `gitlab` crate has
/// no endpoint for it (GL-1).
#[derive(Debug)]
pub(crate) struct GetMetadata;

impl Endpoint for GetMetadata {
    fn method(&self) -> Method {
        Method::GET
    }

    fn endpoint(&self) -> Cow<'static, str> {
        "metadata".into()
    }
}

/// What an instance says of itself.
#[derive(Debug, Default, Deserialize)]
struct Metadata {
    version: Option<String>,
    enterprise: Option<bool>,
    /// The licence's plan, from 19.6 on; null on GitLab.com, whose plans are its groups'.
    plan: Option<String>,
}

/// A token, as it reads itself.
#[derive(Debug, Default, Deserialize)]
struct Token {
    expires_at: Option<String>,
}

/// A group as a namespace.
#[derive(Debug, Default, Deserialize)]
struct Subscribed {
    /// Left out for an account that isn't an Owner of the group.
    plan: Option<String>,
}

/// What the probe read of an instance, and of the token that reads it.
#[derive(Debug)]
pub(crate) struct Instance {
    gitlab_com: bool,
    /// As the instance reports it.
    pub(crate) version: Option<String>,
    pub(crate) tier: Option<Tier>,
    pub(crate) expires_at: Option<Timestamp>,
}

impl Instance {
    /// Reads the instance, for a destination in `group` when it was found.
    pub(crate) async fn read(client: &Client, group: Option<u64>) -> Result<Instance, Outcome> {
        let metadata: Metadata = told(client.get(&GetMetadata).await)?;
        let itself = built(PersonalAccessTokenSelf::builder().build())?;
        let token: Token = told(client.get(&itself).await)?;
        let gitlab_com = client.is_gitlab_com();
        let tier = match (gitlab_com, group) {
            (true, Some(group)) => plan(client, group).await?,
            (true, None) => None,
            // A Community Edition has no licence, and its features are the Free tier's.
            (false, _) if metadata.enterprise == Some(false) => Some(Tier::Free),
            (false, _) => metadata.plan.as_deref().and_then(Tier::of),
        };
        Ok(Instance {
            gitlab_com,
            version: metadata.version.filter(|version| !version.is_empty()),
            tier,
            expires_at: token.expires_at.as_deref().and_then(expiry),
        })
    }

    /// Whether the group is on GitLab.com's Free plan, whose limits are published.
    fn is_free_plan(&self) -> bool {
        self.gitlab_com && self.tier == Some(Tier::Free)
    }

    /// The limits of each bucket (GL-5, GL-6): the one GitLab stated for the API with the
    /// answers the probe read, a minute's, and those of GitLab.com's Free plan, which no
    /// answer states whole.
    pub(crate) fn bucket_limits(&self, stated: Option<NonZeroU64>) -> Vec<BucketLimit> {
        let by_plan = |limit| self.is_free_plan().then_some(limit);
        [
            (API, stated.or(by_plan(FREE_API_A_MINUTE)), MINUTE),
            (API, by_plan(FREE_API_AN_HOUR), HOUR),
            (UPLOADS, by_plan(FREE_UPLOADS_A_MINUTE), MINUTE),
        ]
        .into_iter()
        .filter_map(|(bucket, limit, period)| {
            Some(BucketLimit {
                bucket: bucket.0.to_string(),
                limit: limit?,
                period,
            })
        })
        .collect()
    }

    /// The largest repository it takes, known on GitLab.com's Free plan alone: a group whose
    /// plan the account can't read may have a larger one.
    pub(crate) fn repository_size_limit(&self) -> Option<u64> {
        self.is_free_plan().then_some(FREE_REPOSITORY_SIZE)
    }

    pub(crate) fn push_size_limit(&self) -> Option<NonZeroU64> {
        self.gitlab_com.then_some(GITLAB_COM_PUSH_SIZE)
    }

    /// The largest release asset it takes, where it takes their bytes.
    pub(crate) fn asset_size_limit(&self) -> Option<NonZeroU64> {
        self.reaches(UPLOAD_URL_BY_ID).then_some(UPLOAD_SIZE)
    }

    /// What it takes as attachments; nothing is known of an instance whose version isn't.
    pub(crate) fn attachments(&self) -> Option<AttachmentLimits> {
        self.line()?;
        let enabled = self.reaches(UPLOAD_URL_BY_ID);
        Some(AttachmentLimits {
            enabled,
            max_size: enabled.then_some(UPLOAD_SIZE),
            allowed_types: Vec::new(),
        })
    }

    /// The capabilities its version makes lower than full (SCOPE-10, SCOPE-11). A version
    /// that couldn't be read reaches none and is on no proven line: a capability it has is
    /// held once a probe reads it.
    pub(crate) fn lower(&self) -> Vec<LowerCapability> {
        use CapabilityLevel::{Degraded, NotHeld};
        let below = CapabilityReason::Version;
        let unproven = CapabilityReason::UnprovenVersion;
        [
            (
                self.reaches(UPLOAD_URL_BY_ID),
                (ASSET_BYTES, NotHeld, below),
            ),
            (
                self.reaches(UPLOAD_URL_BY_ID),
                (ATTACHMENTS, NotHeld, below),
            ),
            (self.reaches(UPLOADS_API), (UPLOAD_DELETE, Degraded, below)),
            (self.reaches(UPLOADS_API), (UPLOAD_LIST, NotHeld, below)),
            (
                self.line() == Some(PROVEN_LINE),
                (NEUTRALISATION, Degraded, unproven),
            ),
        ]
        .into_iter()
        .filter(|(full, _)| !full)
        .map(|(_, (name, level, reason))| lowered(name, level, reason))
        .collect()
    }

    fn line(&self) -> Option<Version> {
        self.version.as_deref().and_then(Version::parse)
    }

    fn reaches(&self, version: Version) -> bool {
        self.line().is_some_and(|line| line >= version)
    }
}

/// Whether the kit proved the techniques of `compose` on an instance's version, as it
/// reports it.
pub(crate) fn proves_techniques(version: Option<&str>) -> bool {
    let line = version.and_then(Version::parse);
    line.is_some_and(|line| PROVEN_TECHNIQUES.contains(&line))
}

/// What GitLab told, or nothing where it refused to. An instance that failed to answer, or a
/// token it no longer takes, told nothing at all: that fails the probe.
fn told<T: Default>(answer: Result<T, Refusal>) -> Result<T, Outcome> {
    match answer {
        Ok(told) => Ok(told),
        Err(Refusal { outcome, .. })
            if matches!(
                outcome,
                Outcome::Unavailable | Outcome::RateLimited { .. } | Outcome::NoAccess
            ) =>
        {
            Err(outcome)
        }
        Err(_) => Ok(T::default()),
    }
}

/// The tier of a group on GitLab.com, from its plan, which a subgroup answers for its
/// top-level group; none for an account GitLab doesn't tell.
async fn plan(client: &Client, group: u64) -> Result<Option<Tier>, Outcome> {
    let get = built(GetNamespace::builder().namespace(group).build())?;
    let subscribed: Subscribed = told(client.get(&get).await)?;
    Ok(subscribed.plan.as_deref().and_then(Tier::of))
}

/// A token's expiry. GitLab keeps a date, at whose start the token stops working, read here
/// in UTC; a time is taken as it is.
fn expiry(text: &str) -> Option<Timestamp> {
    let midnight = |date: Date| Some(date.to_zoned(TimeZone::UTC).ok()?.timestamp());
    text.parse()
        .ok()
        .or_else(|| text.parse().ok().and_then(midnight))
}
