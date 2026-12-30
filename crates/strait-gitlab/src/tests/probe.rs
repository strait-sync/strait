// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The probe of a destination group: the account's standing in it, what its instance says of
//! itself, and what both make lower than full (GL-6 to GL-13, SCOPE-11).

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{
    AccountRole, AttachmentLimits, BucketLimit, CapabilityLevel, CapabilityReason, FeatureAccess,
    FeatureAccessLevel, KindFields, ProbedNamespace, TextUnit,
};

use super::*;

fn user() -> Response<Bytes> {
    respond(
        200,
        json!({ "id": 7, "username": "strait", "name": "Strait" }),
    )
}

fn members(levels: &[(u64, u64)]) -> Response<Bytes> {
    let members: Vec<Value> = levels
        .iter()
        .map(|(id, level)| json!({ "id": id, "username": "someone", "access_level": level }))
        .collect();
    respond(200, json!(members))
}

fn acme() -> Namespace {
    Namespace {
        kind: NamespaceKind::Organization,
        login: "acme/replicas".into(),
    }
}

/// What an instance says of itself: a self-managed GitLab 19.6 under an Ultimate licence.
fn metadata(version: &str) -> Response<Bytes> {
    respond(
        200,
        json!({ "version": version, "enterprise": true, "plan": "ultimate" }),
    )
}

/// The token as it reads itself.
fn token(expires_at: Value) -> Response<Bytes> {
    respond(200, json!({ "id": 3, "expires_at": expires_at }))
}

/// GitLab's answer about the group as a namespace, with the plan its Owners read.
fn plan(plan: Value) -> Response<Bytes> {
    respond(
        200,
        json!({ "id": 9, "full_path": "acme/replicas", "plan": plan }),
    )
}

/// The probe on a self-managed 19.6, by an account with these memberships.
async fn probed(levels: &[(u64, u64)]) -> Probe {
    let replay = Replay::new([
        user(),
        group(),
        members(levels),
        metadata("19.6.4-ee"),
        token(json!("2027-06-30")),
    ]);
    let probe = gitlab(&replay).probe(&acme()).await.unwrap();
    assert_eq!(
        replay.sent(),
        [
            "GET /user",
            "GET /groups/acme%2Freplicas",
            "GET /groups/9/members/all?user_ids%5B%5D=7",
            "GET /metadata",
            "GET /personal_access_tokens/self",
        ]
    );
    probe
}

/// The probe by an Owner of an instance at `url` that answers `rest` about itself.
async fn probed_at(url: &str, rest: impl IntoIterator<Item = Response<Bytes>>) -> Probe {
    let known = [user(), group(), members(&[(7, 50)])];
    let replay = Replay::new(known.into_iter().chain(rest));
    gitlab_at(url, &replay).probe(&acme()).await.unwrap()
}

const SELF_MANAGED: &str = "https://gitlab.example/";
const GITLAB_COM: &str = "https://gitlab.com/";

/// What GitLab doesn't hold before 19.8, whoever asks (GL-37).
const BEFORE_19_8: (&str, CapabilityLevel, CapabilityReason) = (
    "issue.closed_milestone",
    CapabilityLevel::NotHeld,
    CapabilityReason::Version,
);

/// What the probe found lower than full.
fn lower(probe: &Probe) -> Vec<(&str, CapabilityLevel, CapabilityReason)> {
    probe
        .lower
        .iter()
        .map(|lower| (lower.capability.as_str(), lower.level, lower.reason))
        .collect()
}

#[tokio::test]
async fn an_owner_holds_everything_in_the_group() {
    // Two memberships of one account, inherited and direct: the highest counts.
    let probe = probed(&[(7, 30), (7, 50)]).await;
    assert_eq!(
        (probe.account.id, probe.account.login.as_str()),
        (7, "strait")
    );
    assert_eq!(
        probe.namespace,
        Some(ProbedNamespace {
            kind: NamespaceKind::Organization,
            login: "acme/replicas".into(),
            id: 9,
            node_id: None,
        })
    );
    assert_eq!(
        (probe.namespace_owner, probe.can_create),
        (Some(true), Some(true))
    );
    assert_eq!(probe.lfs, Some(true));
    assert_eq!(lower(&probe), [BEFORE_19_8]);
    assert_eq!(
        probe.visibilities,
        [
            Visibility::Private,
            Visibility::Internal,
            Visibility::Public
        ]
    );
}

/// GL-6: the role by GitLab's own name for its level, the token's expiry, the version and
/// the tier.
#[tokio::test]
async fn the_probe_reports_the_accounts_role_and_what_its_token_and_instance_say() {
    let probe = probed(&[(7, 50)]).await;
    assert_eq!(probe.role, Some(role(Some("Owner"))));
    assert_eq!(probe.version.as_deref(), Some("19.6.4-ee"));
    assert_eq!(probe.tier.as_deref(), Some("ultimate"));
    assert_eq!(
        probe.expires_at,
        Some("2027-06-30T00:00:00Z".parse().unwrap())
    );

    let expiry = |expires_at: Value| async {
        let rest = [metadata("19.6.4-ee"), token(expires_at)];
        probed_at(SELF_MANAGED, rest).await.expires_at
    };
    // A time is taken as it is; a token without an expiry has none.
    assert_eq!(
        expiry(json!("2027-06-30T12:00:00.000Z")).await,
        Some("2027-06-30T12:00:00Z".parse().unwrap())
    );
    assert_eq!(expiry(json!(null)).await, None);
    assert_eq!(expiry(json!("soon")).await, None);
}

fn role(held: Option<&str>) -> AccountRole {
    AccountRole {
        held: held.map(str::to_string),
        needed: "Maintainer".into(),
    }
}

/// SCOPE-3: the role a refusal names is GitLab's for the level, never a custom role's own
/// name, which a person gave.
#[tokio::test]
async fn a_role_is_named_by_its_level() {
    for (level, name) in [
        (5, "Minimal Access"),
        (10, "Guest"),
        (15, "Planner"),
        (20, "Reporter"),
        (25, "Security Manager"),
        (30, "Developer"),
        (40, "Maintainer"),
        (50, "Owner"),
    ] {
        let probe = probed(&[(7, level)]).await;
        assert_eq!(probe.role, Some(role(Some(name))), "{level}");
        assert_eq!(probe.can_create, Some(level >= 40), "{level}");
    }
    assert_eq!(probed(&[(8, 50)]).await.role, Some(role(None)));

    let custom = respond(
        200,
        json!([{ "id": 7, "access_level": 20, "member_role": { "name": "Ada's helper" } }]),
    );
    let replay = Replay::new([
        user(),
        group(),
        custom,
        metadata("19.6.4-ee"),
        token(json!(null)),
    ]);
    let probe = gitlab(&replay).probe(&acme()).await.unwrap();
    assert_eq!(probe.role, Some(role(Some("Reporter"))));
}

/// GL-6, GL-13: the tier is the instance's licence on self-managed, and the top-level
/// group's plan on GitLab.com, by the tier it belongs to.
#[tokio::test]
async fn the_tier_is_the_licences_or_the_groups_plan() {
    let instance = |answer: Value| async {
        let rest = [respond(200, answer), token(json!(null))];
        probed_at(SELF_MANAGED, rest).await.tier
    };
    let version = "18.0.0";
    let free = json!({ "version": version, "enterprise": false });
    assert_eq!(instance(free).await.as_deref(), Some("free"));
    // Before 19.6, an Enterprise Edition doesn't say its licence's plan.
    let silent = json!({ "version": version, "enterprise": true });
    assert_eq!(instance(silent).await, None);
    let premium = json!({ "version": "19.6.4-ee", "enterprise": true, "plan": "premium" });
    assert_eq!(instance(premium).await.as_deref(), Some("premium"));

    for (named, tier) in [
        ("free", Some("free")),
        ("bronze", Some("premium")),
        ("silver", Some("premium")),
        ("premium_trial", Some("premium")),
        ("gold", Some("ultimate")),
        ("ultimate_trial_paid_customer", Some("ultimate")),
        ("opensource", Some("ultimate")),
        // A plan the connector doesn't know is never repeated.
        ("Acme special", None),
    ] {
        let replay = Replay::new([
            user(),
            group(),
            members(&[(7, 50)]),
            metadata_of_gitlab_com(),
            token(json!(null)),
            plan(json!(named)),
        ]);
        let probe = gitlab_at(GITLAB_COM, &replay).probe(&acme()).await.unwrap();
        assert_eq!(probe.tier.as_deref(), tier, "{named}");
        assert_eq!(replay.sent()[5], "GET /namespaces/9");
    }
}

/// GL-10: a self-managed instance states no repository or push limit; GitLab.com's push
/// limit holds on every plan, its repository limit is the Free plan's.
#[tokio::test]
async fn the_limits_are_gitlab_coms_by_plan_and_unknown_on_self_managed() {
    let probe = probed(&[(7, 50)]).await;
    assert_eq!(
        (probe.repository_size_limit, probe.push_size_limit),
        (None, None)
    );
    assert_eq!(probe.object_formats, [ObjectFormat::Sha1]);
    assert_eq!(
        (probe.keys_only, probe.drift_check),
        (Some(true), Some(true))
    );

    let gitlab_com = |plan: Response<Bytes>| {
        let rest = [metadata_of_gitlab_com(), token(json!(null)), plan];
        probed_at(GITLAB_COM, rest)
    };
    let gib = 1024 * 1024 * 1024;
    let free = gitlab_com(plan(json!("free"))).await;
    assert_eq!(free.repository_size_limit, Some(10 * gib));
    assert_eq!(free.push_size_limit.unwrap().get(), 5 * gib);
    // Another plan's limit isn't known, nor that of a group whose plan only its Owners read.
    for unknown in [
        plan(json!("premium")),
        respond(200, json!({ "id": 9 })),
        respond(403, json!({ "message": "403 Forbidden" })),
    ] {
        let probe = gitlab_com(unknown).await;
        assert_eq!(probe.repository_size_limit, None);
        assert_eq!(probe.push_size_limit.unwrap().get(), 5 * gib);
    }
}

fn metadata_of_gitlab_com() -> Response<Bytes> {
    respond(
        200,
        json!({ "version": "19.7.0-pre", "enterprise": true, "plan": null }),
    )
}

/// GL-6: each bucket's limits: the one GitLab states with its answers, and the Free plan's
/// on GitLab.com.
#[tokio::test]
async fn the_limits_of_each_bucket_are_what_gitlab_states_and_its_free_plans() {
    let limit = |bucket: &str, limit: u64, period: u64| BucketLimit {
        bucket: bucket.into(),
        limit: limit.try_into().unwrap(),
        period: period.try_into().unwrap(),
    };
    assert_eq!(probed(&[(7, 50)]).await.bucket_limits, []);

    let limited = |mut response: Response<Bytes>| {
        for (name, value) in [
            ("ratelimit-name", "throttle_authenticated_api"),
            ("ratelimit-limit", "2000"),
            ("ratelimit-remaining", "1999"),
            ("ratelimit-reset", "1798000000"),
        ] {
            response.headers_mut().insert(name, value.parse().unwrap());
        }
        response
    };
    let stated = [limited(metadata("19.6.4-ee")), token(json!(null))];
    let probe = probed_at(SELF_MANAGED, stated).await;
    assert_eq!(probe.bucket_limits, [limit("api", 2_000, 60)]);

    let gitlab_com = |first: Response<Bytes>, named: &str| {
        let rest = [first, token(json!(null)), plan(json!(named))];
        probed_at(GITLAB_COM, rest)
    };
    let hourly = limit("api", 5_000, 3_600);
    let uploads = limit("uploads", 300, 60);
    let probe = gitlab_com(metadata_of_gitlab_com(), "free").await;
    let free = [limit("api", 100, 60), hourly.clone(), uploads.clone()];
    assert_eq!(probe.bucket_limits, free);
    let probe = gitlab_com(limited(metadata_of_gitlab_com()), "free").await;
    let stated = [limit("api", 2_000, 60), hourly, uploads];
    assert_eq!(probe.bucket_limits, stated);
    let probe = gitlab_com(metadata_of_gitlab_com(), "premium").await;
    assert_eq!(probe.bucket_limits, []);
}

/// GL-10, SCOPE-11: asset bytes and attachments need the upload URL GitLab builds from the
/// project's id, from 17.1 on; deleting and listing uploads, 17.2; putting an issue in a closed
/// milestone, 19.8 (GL-37). What a version proves of the text is the techniques' (NEU-20), and
/// lowers nothing here.
#[tokio::test]
async fn what_depends_on_the_version_is_lower_below_it() {
    let at = |version: &str| {
        let rest = [metadata(version), token(json!(null))];
        probed_at(SELF_MANAGED, rest)
    };
    let unwritable = [
        (
            "asset.bytes",
            CapabilityLevel::NotHeld,
            CapabilityReason::Version,
        ),
        (
            "attachment",
            CapabilityLevel::NotHeld,
            CapabilityReason::Version,
        ),
    ];
    let kept = [
        (
            "upload.delete",
            CapabilityLevel::Degraded,
            CapabilityReason::Version,
        ),
        (
            "upload.list",
            CapabilityLevel::NotHeld,
            CapabilityReason::Version,
        ),
        BEFORE_19_8,
    ];
    let mib = 1024 * 1024;

    for version in ["17.0.8-ee", "16.11.0"] {
        let probe = at(version).await;
        let expected = [&unwritable[..], &kept[..]].concat();
        assert_eq!(lower(&probe), expected, "{version}");
        assert_eq!(probe.asset_size_limit, None);
        let none = AttachmentLimits {
            enabled: false,
            max_size: None,
            allowed_types: Vec::new(),
        };
        assert_eq!(probe.attachments, Some(none));
    }
    let probe = at("17.1.0-ee").await;
    assert_eq!(lower(&probe), kept);
    assert_eq!(probe.asset_size_limit.unwrap().get(), 100 * mib);
    let writable = AttachmentLimits {
        enabled: true,
        max_size: Some((100 * mib).try_into().unwrap()),
        allowed_types: Vec::new(),
    };
    assert_eq!(probe.attachments, Some(writable));
    for version in ["17.2.0", "19.6.0", "19.7.0-pre", "19.7.1-ee"] {
        assert_eq!(lower(&at(version).await), [BEFORE_19_8], "{version}");
    }
    for version in ["19.8.0-pre", "19.8.0-ee", "20.0.0"] {
        assert_eq!(lower(&at(version).await), [], "{version}");
    }
}

/// GIT-26, ENG-38: a request GitLab failed to answer says nothing, unlike a refused one: the
/// probe fails and runs again next cycle. A plan read as none would drop the repository limit
/// for the cycle, and lift what the namespace holds lowered.
#[tokio::test]
async fn an_instance_that_fails_to_answer_fails_the_probe() {
    let limited = || respond(429, json!({ "message": "Retry later" }));
    let answers = || {
        [
            metadata_of_gitlab_com(),
            token(json!(null)),
            plan(json!("free")),
        ]
    };
    for at in 0..3 {
        let mut rest = answers();
        rest[at] = limited();
        let known = [user(), group(), members(&[(7, 50)])];
        let replay = Replay::new(known.into_iter().chain(rest));
        let probed = gitlab_at(GITLAB_COM, &replay).probe(&acme()).await;
        assert_eq!(
            probed,
            Err(Outcome::RateLimited { retry_after: None }),
            "{at}"
        );

        // And one that never answered.
        let known = [user(), group(), members(&[(7, 50)])];
        let answered = answers().into_iter().take(at);
        let replay = Replay::new(known.into_iter().chain(answered));
        let probed = gitlab_at(GITLAB_COM, &replay).probe(&acme()).await;
        assert_eq!(probed, Err(Outcome::Unavailable), "{at}");
    }
}

/// An instance that doesn't say its version, or a token that can't read itself, leaves the
/// probe standing: what depends on the version isn't held until it is read (SCOPE-10).
#[tokio::test]
async fn what_gitlab_doesnt_answer_is_unknown() {
    let refused = || respond(403, json!({ "message": "403 Forbidden" }));
    let probe = probed_at(SELF_MANAGED, [refused(), refused()]).await;
    assert_eq!(
        (probe.namespace_owner, probe.can_create),
        (Some(true), Some(true))
    );
    assert_eq!((&probe.version, &probe.tier), (&None, &None));
    assert_eq!((probe.expires_at, &probe.attachments), (None, &None));
    let lowered: Vec<&str> = lower(&probe)
        .into_iter()
        .map(|(capability, ..)| capability)
        .collect();
    assert_eq!(
        lowered,
        [
            "asset.bytes",
            "attachment",
            "upload.delete",
            "upload.list",
            "issue.closed_milestone"
        ]
    );
}

/// GL-8, GL-16, GL-20: without Owner, no visibility change, no archiving, no deletion, and
/// GitLab drops an issue's number and date and a note's date silently.
#[tokio::test]
async fn a_maintainer_creates_and_holds_none_of_what_takes_owner() {
    let probe = probed(&[(7, 40)]).await;
    assert_eq!(
        (probe.namespace_owner, probe.can_create),
        (Some(false), Some(true))
    );
    let role = CapabilityReason::Role;
    assert_eq!(
        lower(&probe),
        [
            ("repository.visibility", CapabilityLevel::NotHeld, role),
            ("repository.archived", CapabilityLevel::NotHeld, role),
            ("repository.delete", CapabilityLevel::Degraded, role),
            ("issue.number", CapabilityLevel::NotHeld, role),
            ("issue.created_at", CapabilityLevel::NotHeld, role),
            ("comment.created_at", CapabilityLevel::NotHeld, role),
            BEFORE_19_8,
        ]
    );
    // A Developer, or a member of nothing, creates none: the engine refuses it.
    for levels in [&[(7, 30)][..], &[(8, 50)][..], &[][..]] {
        let probe = probed(levels).await;
        assert_eq!(probe.can_create, Some(false), "{levels:?}");
    }
}

/// GL-37: every kind a source has is written, and what GitLab holds nothing of is named, for
/// the engine to record once.
#[tokio::test]
async fn every_kind_is_written_and_what_gitlab_holds_nothing_of_is_named() {
    let replay = Replay::new([
        user(),
        group(),
        members(&[(7, 40)]),
        metadata("17.0.0"),
        token(json!(null)),
    ]);
    let probe = gitlab(&replay).probe(&acme()).await.unwrap();
    let unwritten = |(_, _, reason): &(_, _, _)| *reason == CapabilityReason::Connector;
    assert!(!lower(&probe).iter().any(unwritten), "{:?}", probe.lower);
    let named = |kind, fields: &[&str]| KindFields {
        kind,
        fields: fields.iter().map(|field| field.to_string()).collect(),
    };
    assert_eq!(
        probe.degraded,
        [
            named(
                ObjectKind::Milestone,
                &["number", "created_at", "closed_at"]
            ),
            named(ObjectKind::Asset, &["created_at"]),
        ]
    );
    assert_eq!(
        probe.rendered,
        [named(ObjectKind::Release, &["prerelease"])]
    );
    let limit = probe.title_limit.unwrap();
    assert_eq!((limit.max.get(), limit.unit), (255, TextUnit::CodePoints));
    let declared: Vec<String> = manifest()
        .capabilities
        .into_iter()
        .map(|declared| declared.name)
        .collect();
    for lower in &probe.lower {
        assert!(declared.contains(&lower.capability), "{}", lower.capability);
    }
}

#[tokio::test]
async fn no_group_at_the_path_is_no_namespace() {
    let itself = || [metadata("19.6.4-ee"), token(json!(null))];
    let replay = Replay::new([user(), not_found()].into_iter().chain(itself()));
    let probe = gitlab(&replay).probe(&acme()).await.unwrap();
    assert_eq!(probe.namespace, None);
    assert_eq!((probe.namespace_owner, probe.can_create), (None, None));

    // GitLab takes a path of digits for an id, and answers another group.
    let replay = Replay::new([user(), group()].into_iter().chain(itself()));
    let digits = Namespace {
        login: "9".into(),
        ..acme()
    };
    let probe = gitlab(&replay).probe(&digits).await.unwrap();
    assert_eq!(probe.namespace, None);

    let replay = Replay::new([]);
    let personal = Namespace {
        kind: NamespaceKind::User,
        login: "someone".into(),
    };
    assert!(matches!(
        gitlab(&replay).probe(&personal).await,
        Err(Outcome::Refused { .. })
    ));
}

/// The token's own refusals reach the engine as what they are.
#[tokio::test]
async fn a_token_gitlab_refuses_is_no_access() {
    let replay = Replay::new([respond(401, json!({ "message": "401 Unauthorized" }))]);
    assert_eq!(gitlab(&replay).probe(&acme()).await, Err(Outcome::NoAccess));
}

#[tokio::test]
async fn the_container_probe_reads_whether_issues_are_on() {
    let probe = |project| async {
        let replay = Replay::new([project]);
        gitlab(&replay)
            .probe_container(ProbeContainer {
                namespace: acme(),
                replica: widgets(),
            })
            .await
    };
    assert_eq!(probe(project(json!({}))).await.unwrap().issues, Some(true));
    let off = project(json!({ "issues_access_level": "disabled" }));
    assert_eq!(probe(off).await.unwrap().issues, Some(false));
    assert_eq!(probe(not_found()).await, Err(Outcome::NotFound));
}

/// GL-13: each of the project's features with its access level, by GitLab's own names.
#[tokio::test]
async fn the_container_probe_reads_each_features_access_level() {
    let replay = Replay::new([project(json!({
        "issues_access_level": "enabled",
        "wiki_access_level": "disabled",
        "pages_access_level": "public",
        "snippets_access_level": "private",
        "releases_access_level": "something else",
    }))]);
    let probed = gitlab(&replay)
        .probe_container(ProbeContainer {
            namespace: acme(),
            replica: widgets(),
        })
        .await
        .unwrap();
    let access = |feature: &str, access| FeatureAccess {
        feature: feature.into(),
        access,
    };
    assert_eq!(
        probed.features,
        [
            access("issues", FeatureAccessLevel::Enabled),
            access("wiki", FeatureAccessLevel::Disabled),
            access("snippets", FeatureAccessLevel::Private),
            access("pages", FeatureAccessLevel::Public),
        ]
    );
    assert_eq!((probed.push, probed.role), (None, None));
}
