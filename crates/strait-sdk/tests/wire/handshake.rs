// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The handshake and what it settles (PROTO-4, PROTO-11, PROTO-A1).

use serde_json::json;
use strait_schema::Version;
use strait_sdk::wire::{ConnectError, Surface};

use crate::support::{engine, manifest, shake, versions};

fn version(major: u64, minor: u64) -> Version {
    Version {
        major,
        minor,
        patch: 0,
    }
}

#[tokio::test]
async fn an_engine_at_2_5_and_a_plugin_at_2_3_settle_on_2_3() {
    let plugin = versions(&[(1, 0)], &[(2, 3)]);
    let (session, _peer, _) = shake(engine(&[(1, 0)], &[(1, 9), (2, 5)]), manifest(&plugin)).await;
    let session = session.unwrap();
    assert_eq!(session.settled().protocol, version(2, 3));
    assert_eq!(session.settled().model, version(1, 0));
    assert_eq!(session.deprecations(), []);
    assert_eq!(session.manifest().id, "org.example.forge");
}

#[tokio::test]
async fn a_plugin_of_the_major_before_settles_on_it_with_a_deprecation_warning() {
    let plugin = versions(&[(1, 0)], &[(1, 4)]);
    let (session, _peer, _) = shake(engine(&[(1, 0)], &[(1, 9), (2, 5)]), manifest(&plugin)).await;
    let session = session.unwrap();
    assert_eq!(session.settled().protocol, version(1, 4));
    let [warned] = &session.deprecations()[..] else {
        panic!("one surface is deprecated: {:?}", session.deprecations());
    };
    assert_eq!(warned.surface, Surface::Protocol);
    assert_eq!(
        warned.to_string(),
        "the connector org.example.forge speaks version 1.4 of the protocol, older than \
         this engine's 2.5: a later engine won't speak it"
    );
}

#[tokio::test]
async fn the_highest_version_both_share_wins_whatever_the_order() {
    let plugin = versions(&[(1, 2)], &[(3, 1), (1, 9), (2, 7)]);
    let (session, _peer, _) = shake(engine(&[(1, 0)], &[(2, 5), (1, 9)]), manifest(&plugin)).await;
    let session = session.unwrap();
    assert_eq!(session.settled().protocol, version(2, 5));
    assert_eq!(session.settled().model, version(1, 0));
}

#[tokio::test]
async fn each_surface_settles_on_its_own() {
    let plugin = versions(&[(1, 3)], &[(2, 5)]);
    let (session, _peer, _) = shake(
        engine(&[(1, 8), (2, 0)], &[(1, 9), (2, 5)]),
        manifest(&plugin),
    )
    .await;
    let session = session.unwrap();
    assert_eq!(session.settled().protocol, version(2, 5));
    assert_eq!(session.settled().model, version(1, 3));
    let warned: Vec<_> = session.deprecations();
    assert_eq!(warned.len(), 1);
    assert_eq!(warned[0].surface, Surface::Model);
}

#[tokio::test]
async fn a_plugin_with_no_version_in_common_is_refused_at_start() {
    let plugin = versions(&[(1, 0)], &[(0, 9)]);
    let (session, mut peer, _) =
        shake(engine(&[(1, 0)], &[(1, 9), (2, 5)]), manifest(&plugin)).await;
    let refused = session.unwrap_err();
    assert!(matches!(refused, ConnectError::NoSharedVersion { .. }));
    assert_eq!(
        refused.to_string(),
        "the connector org.example.forge is refused: it speaks version 0.9.0 of the protocol and \
         this engine 1.9 and 2.5, which have none in common"
    );
    // Nothing else is asked of it.
    assert_eq!(peer.line().await, None);
}

/// ADR 0012: before 1.0 a minor may break, so 0.31 is no version of 0.32, and a patch adds.
#[tokio::test]
async fn before_1_0_each_minor_is_a_major() {
    let line = |minor, patch| json!({ "major": 0, "minor": minor, "patch": patch });
    let both = |ours: serde_json::Value, theirs: serde_json::Value| async move {
        let mut offer = engine(&[(1, 0)], &[(1, 0)]);
        offer.versions.protocol = serde_json::from_value(ours).unwrap();
        let mut plugin = versions(&[(1, 0)], &[(1, 0)]);
        plugin.protocol = serde_json::from_value(theirs).unwrap();
        shake(offer, manifest(&plugin)).await.0
    };
    let shared = both(json!([line(32, 4)]), json!([line(32, 1), line(31, 7)])).await;
    let settled = shared.unwrap().settled().protocol;
    assert_eq!(settled.to_string(), "0.32.1");
    let refused = both(json!([line(32, 0)]), json!([line(31, 7)])).await;
    assert!(matches!(
        refused,
        Err(ConnectError::NoSharedVersion {
            surface: Surface::Protocol,
            ..
        })
    ));
}

/// PROTO-A10: the engine's capabilities reach the connector in the handshake.
#[tokio::test]
async fn the_first_message_is_the_handshake_with_what_the_engine_speaks_and_can_do() {
    let plugin = versions(&[(1, 0)], &[(2, 3)]);
    let (_session, _peer, shaken) = shake(engine(&[(1, 0)], &[(2, 5)]), manifest(&plugin)).await;
    assert_eq!(
        shaken,
        json!({
            "jsonrpc": "2.0",
            "id": shaken["id"],
            "method": "handshake",
            "params": {
                "versions": {
                    "model": [{ "major": 1, "minor": 0 }],
                    "protocol": [{ "major": 2, "minor": 5 }]
                },
                "capabilities": { "costs": true }
            }
        })
    );
}

/// The versions are read before the rest: a manifest of a protocol this engine doesn't speak
/// is refused for that, whatever else it holds.
#[tokio::test]
async fn a_manifest_of_another_protocol_is_refused_for_its_version() {
    let mut plugin = manifest(&versions(&[(1, 0)], &[(7, 0)]));
    plugin["tenants"] = json!(["a"]);
    let (session, _peer, _) = shake(engine(&[(1, 0)], &[(2, 5)]), plugin).await;
    assert!(matches!(session, Err(ConnectError::NoSharedVersion { .. })));

    let mut plugin = manifest(&versions(&[(1, 0)], &[(2, 5)]));
    plugin["roles"] = json!([]);
    let (session, _peer, _) = shake(engine(&[(1, 0)], &[(2, 5)]), plugin).await;
    assert_eq!(
        session.unwrap_err().to_string(),
        "the connector is refused: `roles` in its answer to `handshake` isn't what the schema \
         takes"
    );
}

/// A minor version only adds, so a plugin of a newer one says more than this engine knows: it
/// is read for what both know, at every depth. One of a version this engine knows says nothing
/// it doesn't.
#[tokio::test]
async fn a_newer_minors_additions_to_the_manifest_are_left_out() {
    let offer = || engine(&[(1, 0)], &[(1, 9), (2, 5)]);
    let more = |minor| {
        let mut more = manifest(&versions(&[(1, 0)], &[(2, minor)]));
        more["new_optional"] = json!(true);
        more["credential_kinds"][0]["new_optional"] = json!({ "a": 1 });
        more
    };
    let (session, _peer, _) = shake(offer(), more(6)).await;
    let session = session.unwrap();
    assert_eq!(session.settled().protocol, version(2, 5));
    assert_eq!(session.manifest().credential_kinds[0].name, "token");

    let (session, _peer, _) = shake(offer(), more(5)).await;
    let refused = session.unwrap_err().to_string();
    assert!(refused.contains("new_optional"), "{refused}");
}
