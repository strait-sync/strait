// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The probe's limits (FJ-10, FJ-A2).

use std::num::NonZeroU64;

use strait_sdk::protocol::AttachmentLimits;

use super::*;

/// The instance's settings as Forgejo 17.0 answers them: `lfs_disabled` in
/// `/settings/repository`, and `/settings/attachment` with `max_size` in megabytes and
/// `allowed_types` as one comma-separated list.
fn settings(lfs_disabled: bool, attachment: serde_json::Value) -> [Response<Bytes>; 2] {
    [
        respond(
            StatusCode::OK,
            serde_json::json!({
                "mirrors_disabled": false,
                "http_git_disabled": false,
                "migrations_disabled": false,
                "stars_disabled": false,
                "forks_disabled": false,
                "time_tracking_disabled": false,
                "lfs_disabled": lfs_disabled,
            }),
        ),
        respond(StatusCode::OK, attachment),
    ]
}

/// The owner's own namespace: one `GET /user`, then the settings.
async fn probe_with(settings: impl IntoIterator<Item = Response<Bytes>>) -> (Probe, Replay) {
    let replay =
        Replay::new(std::iter::once(respond(StatusCode::OK, user_json(5, "ada"))).chain(settings));
    let probe = forgejo(&replay)
        .probe(&namespace(NamespaceKind::User, "ada"))
        .await
        .unwrap();
    (probe, replay)
}

/// FJ-A2 (part): from recorded answers, the probe reads `lfs_disabled` from
/// `/settings/repository`, and `max_size` and `allowed_types` from `/settings/attachment`,
/// and reports each limit, with the object formats Forgejo creates.
#[tokio::test]
async fn the_probe_reads_the_instances_limits() {
    let (probe, replay) = probe_with(settings(
        true,
        serde_json::json!({
            "enabled": true,
            "allowed_types": ".zip, image/*,,application/pdf",
            "max_size": 4,
            "max_files": 5,
        }),
    ))
    .await;
    assert_eq!(probe.lfs, Some(false), "no LFS server");
    assert_eq!(
        probe.attachments,
        Some(AttachmentLimits {
            enabled: true,
            max_size: NonZeroU64::new(4 * 1024 * 1024),
            allowed_types: vec![".zip".into(), "image/*".into(), "application/pdf".into()],
        })
    );
    assert_eq!(
        probe.object_formats,
        [ObjectFormat::Sha1, ObjectFormat::Sha256]
    );
    // Forgejo exposes neither a repository nor a push limit.
    assert_eq!(
        (probe.repository_size_limit, probe.push_size_limit),
        (None, None)
    );
    let requests: Vec<_> = (0..3)
        .map(|index| {
            let request = replay.request(index);
            (
                request.method().to_string(),
                request.uri().path().to_string(),
            )
        })
        .collect();
    assert_eq!(
        requests,
        [
            ("GET".to_string(), "/api/v1/user".to_string()),
            ("GET".to_string(), "/api/v1/settings/repository".to_string()),
            ("GET".to_string(), "/api/v1/settings/attachment".to_string()),
        ]
    );
    for index in 1..3 {
        let request = replay.request(index);
        assert!(
            route_of(
                request.method().as_str(),
                &request.uri().path()["/api/v1".len()..]
            )
            .is_some(),
            "on the route list"
        );
    }
}

/// An LFS server on, attachments off; any type and no size limit; and an instance that
/// answers neither route, its limits left unread.
#[tokio::test]
async fn the_probe_reports_lfs_on_attachments_off_and_what_it_couldnt_read() {
    let (probe, _) = probe_with(settings(
        false,
        serde_json::json!({ "enabled": false, "allowed_types": "", "max_size": 4, "max_files": 5 }),
    ))
    .await;
    assert_eq!(probe.lfs, Some(true));
    assert_eq!(
        probe.attachments,
        Some(AttachmentLimits {
            enabled: false,
            max_size: NonZeroU64::new(4 * 1024 * 1024),
            allowed_types: Vec::new(),
        })
    );

    let (probe, _) = probe_with(settings(
        false,
        serde_json::json!({ "enabled": true, "allowed_types": "*/*", "max_size": 0 }),
    ))
    .await;
    assert_eq!(
        probe.attachments,
        Some(AttachmentLimits {
            enabled: true,
            max_size: None,
            allowed_types: Vec::new(),
        }),
        "`*/*` is any type"
    );

    let (probe, _) = probe_with([not_found(), not_found()]).await;
    assert_eq!((probe.lfs, probe.attachments), (None, None));
}

/// A settings route the instance fails on, or answers in a way that can't be read, leaves
/// its limits unknown: they are capabilities, and the probe of the account and the
/// namespace stands.
#[tokio::test]
async fn a_settings_route_that_fails_leaves_its_limits_unknown() {
    for answers in [
        [
            respond(StatusCode::UNAUTHORIZED, serde_json::json!({})),
            respond(StatusCode::TOO_MANY_REQUESTS, serde_json::json!({})),
        ],
        [
            respond(StatusCode::OK, serde_json::json!(["not", "settings"])),
            respond(StatusCode::OK, serde_json::json!({ "enabled": "yes" })),
        ],
    ] {
        let (probe, _) = probe_with(answers).await;
        assert_eq!(probe.account.login, "ada");
        assert_eq!((probe.lfs, probe.attachments), (None, None));
    }
}

/// Forgejo also takes `|` between allowed attachment types, as its upload check does.
#[tokio::test]
async fn allowed_attachment_types_split_on_a_bar_too() {
    let (probe, _) = probe_with(settings(
        false,
        serde_json::json!({ "enabled": true, "allowed_types": ".zip|.pdf, image/*", "max_size": 4 }),
    ))
    .await;
    assert_eq!(
        probe.attachments.unwrap().allowed_types,
        [".zip", ".pdf", "image/*"]
    );

    let (probe, _) = probe_with(settings(
        false,
        serde_json::json!({ "enabled": true, "allowed_types": "*/*|.zip", "max_size": 4 }),
    ))
    .await;
    assert!(
        probe.attachments.unwrap().allowed_types.is_empty(),
        "any type"
    );
}
