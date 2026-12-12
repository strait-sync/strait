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
            "strait origin m5uxi2dvmi issue gqzdimq",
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
}
