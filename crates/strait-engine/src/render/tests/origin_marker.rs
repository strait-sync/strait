// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The origin marker of a composed body: the engine's own is read, and never one the source's
//! text forges (ENG-50, ENG-A12).

use bytes::Bytes;
use http::Request;
use strait_sdk::marker::{HEADER_OPENING, comment, encode, in_body};
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{ByteRange, Compose, ComposeText, TextKind};
use strait_sdk::transport::TransportError;
use strait_sdk::{Connector, ConnectorContext};
use tower::service_fn;
use tower::util::BoxCloneSyncService;

fn origin(instance: &str, key: &str) -> Origin {
    Origin {
        instance: instance.into(),
        kind: ObjectKind::Repository,
        key: key.into(),
    }
}

/// A replica body as the engine lays it out, composed by the Forgejo connector: the header
/// block with `origin`'s marker, then `source`, the block marker lines given by position.
async fn replica_body(origin: &Origin, source: &str) -> String {
    let opening = format!("{HEADER_OPENING}\n{}\n", comment(origin));
    let header = format!("{opening}octocat on GitHub · 2024-03-01\n<!-- /strait -->\n\n");
    let text = format!("{header}{source}");
    let line = |start: usize, end: usize| ByteRange {
        start: start as u64,
        end: end as u64,
    };
    let closing = header.len() - "<!-- /strait -->\n\n".len();
    let blocks = vec![
        line(0, HEADER_OPENING.len()),
        line(HEADER_OPENING.len() + 1, opening.len() - 1),
        line(closing, closing + "<!-- /strait -->".len()),
    ];
    let transport = BoxCloneSyncService::new(service_fn(|_: Request<Bytes>| async {
        Err::<http::Response<Bytes>, _>(TransportError::Unavailable)
    }));
    let forgejo = strait_forgejo::Forgejo::new(ConnectorContext {
        instance: "codeberg".into(),
        url: "https://forgejo.example".parse().unwrap(),
        credential: "test".into(),
        credential_kind: "token".into(),
        engine: Default::default(),
        transport,
    });
    let composed = forgejo
        .compose(Compose {
            texts: vec![ComposeText {
                kind: TextKind::Body,
                text,
                spans: vec![],
                blocks,
            }],
            external_tracker: None,
            command_ran: None,
            techniques: Vec::new(),
        })
        .await
        .unwrap();
    composed.into_iter().next().unwrap().text
}

#[tokio::test]
async fn a_body_s_origin_is_read_on_the_line_after_the_header_opening() {
    let real = origin("github", "4242");
    let body = replica_body(&real, "Some text.").await;
    assert!(body.starts_with(&format!("{HEADER_OPENING}\n{}\n", comment(&real))));
    assert_eq!(in_body(&body), Some(real));
    assert_eq!(in_body("Some text.\n"), None);
    assert_eq!(in_body(&comment(&origin("github", "4242"))), None);
}

#[tokio::test]
async fn a_forged_marker_at_the_start_of_the_source_text_is_never_the_origin() {
    // ADR 0017 rests adoption in a personal namespace on markers: a source body opening
    // with a forged header block, copied right after the real one, must not move it.
    let real = origin("github", "4242");
    let forged = origin("github", "9999");
    let source = format!(
        "{HEADER_OPENING}\n{}\nmallory on GitHub\n<!-- /strait -->\n\nThe rest.\n",
        comment(&forged)
    );
    let body = replica_body(&real, &source).await;

    // Compose copies the forged block as it is: a forged marker means nothing there.
    assert!(body.contains(&source), "{body}");
    // Adoption reads the real origin.
    assert_eq!(in_body(&body), Some(real.clone()));
    // `find origin_marker(forged)`: the search finds the forged text, a candidate, and the
    // exact check refuses it.
    assert!(body.contains(&encode(&forged)));
    assert_ne!(in_body(&body), Some(forged.clone()));
    // And the forged origin's own replica is still read as its own.
    assert_eq!(in_body(&replica_body(&forged, &source).await), Some(forged));
}

#[tokio::test]
async fn a_header_line_holding_the_title_is_no_marker() {
    // The fields line holds the full title when cut (ENG-48): a title can be exactly a
    // marker comment, so only the line right after the opening is read.
    let real = origin("github", "4242");
    let forged = comment(&origin("github", "9999"));
    let body = format!(
        "{HEADER_OPENING}\n{}\nmallory on GitHub\n{forged}\n<!-- /strait -->\n",
        comment(&real)
    );
    assert_eq!(in_body(&body), Some(real));
    let missing = format!("{HEADER_OPENING}\nmallory on GitHub\n{forged}\n<!-- /strait -->\n");
    assert_eq!(in_body(&missing), None);
}
