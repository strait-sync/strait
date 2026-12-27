// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The origin marker: an object's origin in letters, digits and spaces only, so that a
//! forge's full-text search can find it (ADR 0006, ENG-50).
//!
//! `strait origin <instance> <kind> <key>`, the instance id and the native key each in
//! lowercase base32 without padding (RFC 4648), as ENG-87 sets. Instance ids are
//! configuration keys and may hold punctuation too, so they are encoded like keys.

use data_encoding::BASE32_NOPAD;
use strait_sdk::model::{ObjectKind, Origin};

const PREFIX: &str = "strait origin";

/// The first line of a replica body: the header block's opening marker (ENG-45).
const HEADER_OPENING: &str = "<!-- strait:attribution -->";

pub(crate) fn encode(origin: &Origin) -> String {
    format!(
        "{PREFIX} {} {} {}",
        base32(&origin.instance),
        origin.kind.as_str(),
        base32(&origin.key)
    )
}

/// The origin a marker holds, if `text` is exactly one. Adoption reads markers back
/// (ST-33); until it is built, only the tests do.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn decode(text: &str) -> Option<Origin> {
    let rest = text.trim().strip_prefix(PREFIX)?.strip_prefix(' ')?;
    let mut words = rest.split(' ');
    let (instance, kind, key) = (words.next()?, words.next()?, words.next()?);
    if words.next().is_some() {
        return None;
    }
    Some(Origin {
        instance: unbase32(instance)?,
        kind: ObjectKind::parse(kind)?,
        key: unbase32(key)?,
    })
}

/// The marker as a body carries it: an HTML comment, on the line right after the header
/// block's opening marker (ENG-50, ENG-87).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn comment(origin: &Origin) -> String {
    format!("<!-- {} -->", encode(origin))
}

/// The origin a replica body carries, read by position (ADR 0014): its first line is the
/// header block's opening marker and its second line the origin marker, and nothing else is
/// read. A marker anywhere else, such as a forged one at the start of the source text, right
/// after the real header block, or in a header line that holds the source's title, is no
/// marker. Adoption and `find`'s exact check read through this (ST-33, ADR 0017).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn in_body(body: &str) -> Option<Origin> {
    let mut lines = body
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line));
    if lines.next()? != HEADER_OPENING {
        return None;
    }
    let inner = lines.next()?.strip_prefix("<!-- ")?.strip_suffix(" -->")?;
    decode(inner)
}

fn base32(text: &str) -> String {
    BASE32_NOPAD.encode(text.as_bytes()).to_ascii_lowercase()
}

#[cfg_attr(not(test), allow(dead_code))]
fn unbase32(word: &str) -> Option<String> {
    if word.bytes().any(|byte| byte.is_ascii_uppercase()) {
        return None;
    }
    let bytes = BASE32_NOPAD
        .decode(word.to_ascii_uppercase().as_bytes())
        .ok()?;
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use http::Request;
    use strait_sdk::protocol::{ByteRange, Compose, ComposeText, TextKind};
    use strait_sdk::transport::TransportError;
    use strait_sdk::{Connector, ConnectorContext};
    use tower::service_fn;
    use tower::util::BoxCloneSyncService;

    use super::*;

    fn origin(instance: &str, key: &str) -> Origin {
        Origin {
            instance: instance.into(),
            kind: ObjectKind::Repository,
            key: key.into(),
        }
    }

    #[test]
    fn a_marker_round_trips() {
        for (instance, key) in [
            ("github", "4242"),
            ("gh-com_2", "release/x v1.2.0"),
            ("gh-com_2", "release/x: v1.2.0#"),
            ("é", "ü"),
        ] {
            let origin = origin(instance, key);
            assert_eq!(decode(&encode(&origin)), Some(origin));
        }
    }

    #[test]
    fn a_marker_holds_letters_digits_and_spaces_only() {
        let marker = encode(&origin("gh-com_2", "release/x: v1.2.0#"));
        assert!(
            marker
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == ' '),
            "{marker}"
        );
        assert_eq!(
            encode(&origin("github", "4242")),
            "strait origin m5uxi2dvmi repository gqzdimq"
        );
    }

    #[test]
    fn anything_else_is_no_marker() {
        for text in [
            "",
            "strait origin",
            "strait origin m5uxi2dvmi repository",
            "strait origin m5uxi2dvmi wiki gqzdimq",
            "strait origin M5UXI2DVMI repository gqzdimq",
            "strait origin m5uxi2dvmi repository gqzdimq extra",
            "strait origin m5uxi2dvmi repository gqzdimq=",
            "strait  origin m5uxi2dvmi repository gqzdimq",
            // A key whose bytes aren't UTF-8.
            "strait origin m5uxi2dvmi repository 74",
        ] {
            assert_eq!(decode(text), None, "{text:?}");
        }
    }

    /// A replica body as the engine lays it out, composed by the Forgejo connector: the header
    /// block with `origin`'s marker, then `source`, the block marker lines given by position.
    fn replica_body(origin: &Origin, source: &str) -> String {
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
            .unwrap();
        composed.into_iter().next().unwrap().text
    }

    #[test]
    fn a_body_s_origin_is_read_on_the_line_after_the_header_opening() {
        let real = origin("github", "4242");
        let body = replica_body(&real, "Some text.");
        assert!(body.starts_with(&format!("{HEADER_OPENING}\n{}\n", comment(&real))));
        assert_eq!(in_body(&body), Some(real));
        assert_eq!(in_body("Some text.\n"), None);
        assert_eq!(in_body(&comment(&origin("github", "4242"))), None);
    }

    #[test]
    fn a_forged_marker_at_the_start_of_the_source_text_is_never_the_origin() {
        // ADR 0017 rests adoption in a personal namespace on markers: a source body opening
        // with a forged header block, copied right after the real one, must not move it.
        let real = origin("github", "4242");
        let forged = origin("github", "9999");
        let source = format!(
            "{HEADER_OPENING}\n{}\nmallory on GitHub\n<!-- /strait -->\n\nThe rest.\n",
            comment(&forged)
        );
        let body = replica_body(&real, &source);

        // Compose copies the forged block as it is: a forged marker means nothing there.
        assert!(body.contains(&source), "{body}");
        // Adoption reads the real origin.
        assert_eq!(in_body(&body), Some(real.clone()));
        // `find origin_marker(forged)`: the search finds the forged text, a candidate, and the
        // exact check refuses it.
        assert!(body.contains(&encode(&forged)));
        assert_ne!(in_body(&body), Some(forged.clone()));
        // And the forged origin's own replica is still read as its own.
        assert_eq!(in_body(&replica_body(&forged, &source)), Some(forged));
    }

    #[test]
    fn a_header_line_holding_the_title_is_no_marker() {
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
}
