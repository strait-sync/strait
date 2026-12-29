// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The origin marker: an object's origin in letters, digits and spaces only, so that a
//! forge's full-text search can find it (ADR 0006, ENG-50). The engine writes it; a connector's
//! `find` checks it exactly on what its forge lists (PROTO-26, FJ-38, GL-43).
//!
//! `strait origin <instance> <kind> <key>`, the instance id and the native key each in
//! lowercase base32 without padding (RFC 4648), as ENG-87 sets. Instance ids are
//! configuration keys and may hold punctuation too, so they are encoded like keys.

use crate::model::{ObjectKind, Origin};
use crate::protocol::{Candidate, CandidatesFound, ReplicaKey, ReportReason, ReportedReplica};
use data_encoding::BASE32_NOPAD;

const PREFIX: &str = "strait origin";

/// The ref that marks a repository as a replica: a commit whose message is the marker of the
/// repository it replicates (GIT-20).
pub const REPLICA_REF: &str = "refs/strait/replica";

/// The first line of a replica body: the header block's opening marker (ENG-45).
pub const HEADER_OPENING: &str = "<!-- strait:attribution -->";

/// The opening marker of a minimized comment's collapse (ENG-45).
pub const MINIMIZED_OPENING: &str = "<!-- strait:minimized -->";

/// The opening marker of the reactions footer (ENG-45).
pub const REACTIONS_OPENING: &str = "<!-- strait:reactions -->";

/// The closing marker of each block (ENG-45).
pub const BLOCK_CLOSING: &str = "<!-- /strait -->";

/// An origin's marker.
pub fn encode(origin: &Origin) -> String {
    format!(
        "{PREFIX} {} {} {}",
        base32(&origin.instance),
        origin.kind.as_str(),
        base32(&origin.key)
    )
}

/// The origin a marker holds, if `text` is exactly one, whatever space is around it: a commit's
/// message ends in a line feed.
pub fn decode(text: &str) -> Option<Origin> {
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

/// Files a repository under what tells a replica from anyone else's repository: `origin`, which
/// its marker holds, and whether one of Strait's accounts created it. Only both make it a
/// candidate. Either alone is for a person to confirm (ADR 0010): whoever may push can push a
/// marker, and an account may have created more than replicas. Neither is nobody's business.
///
/// Every connector's `find` answers its repositories through this, so that none takes one that
/// another would leave.
pub fn recognise(
    found: &mut CandidatesFound,
    replica: ReplicaKey,
    origin: Option<Origin>,
    ours: bool,
) {
    let reason = match (&origin, ours) {
        (Some(_), true) => {
            found.candidates.push(Candidate {
                replica,
                copy: None,
                origin,
                object: None,
            });
            return;
        }
        (Some(_), false) => ReportReason::Unattributed,
        (None, true) => ReportReason::Unmarked,
        (None, false) => return,
    };
    found.reported.push(ReportedReplica {
        replica,
        reason,
        origin,
    });
}

/// The marker as a body carries it: an HTML comment, on the line right after the header
/// block's opening marker (ENG-50, ENG-87).
pub fn comment(origin: &Origin) -> String {
    format!("<!-- {} -->", encode(origin))
}

/// The origin a replica body carries, read by position (ADR 0014): its first line is the
/// header block's opening marker and its second line the origin marker, and nothing else is
/// read. A marker anywhere else, such as a forged one at the start of the source text, right
/// after the real header block, or in a header line that holds the source's title, is no
/// marker. Adoption and `find`'s exact check read through this (ST-33, ADR 0017).
pub fn in_body(body: &str) -> Option<Origin> {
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

    /// FJ-A9, GL-A8: a marker alone and an account alone are reported, never returned.
    #[test]
    fn a_replica_is_recognised_by_its_marker_and_its_creator() {
        let replica = |key: &str| ReplicaKey {
            key: key.into(),
            path: crate::protocol::RepositoryPath {
                owner: "acme".into(),
                name: key.into(),
            },
        };
        let marked = Some(origin("github", "4242"));
        let mut found = CandidatesFound::default();
        recognise(&mut found, replica("both"), marked.clone(), true);
        recognise(&mut found, replica("marked"), marked.clone(), false);
        recognise(&mut found, replica("ours"), None, true);
        recognise(&mut found, replica("neither"), None, false);
        let candidates = [Candidate {
            replica: replica("both"),
            copy: None,
            origin: marked.clone(),
            object: None,
        }];
        assert_eq!(found.candidates, candidates);
        let reported = [
            ("marked", ReportReason::Unattributed, marked),
            ("ours", ReportReason::Unmarked, None),
        ];
        let reported = reported.map(|(key, reason, origin)| ReportedReplica {
            replica: replica(key),
            reason,
            origin,
        });
        assert_eq!(found.reported, reported);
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

    #[test]
    fn a_body_holds_its_origin_on_its_second_line_alone() {
        let real = origin("github", "4242");
        let body = format!("{HEADER_OPENING}\n{}\noctocat\n", comment(&real));
        assert_eq!(in_body(&body), Some(real.clone()));
        // A forge that stores lines the way a browser posts them.
        assert_eq!(in_body(&body.replace('\n', "\r\n")), Some(real.clone()));
        for body in [
            comment(&real),
            format!("\n{body}"),
            format!("{HEADER_OPENING}\noctocat\n{}\n", comment(&real)),
            format!("{HEADER_OPENING}\n{} and more\n", comment(&real)),
            HEADER_OPENING.to_string(),
        ] {
            assert_eq!(in_body(&body), None, "{body:?}");
        }
    }
}
