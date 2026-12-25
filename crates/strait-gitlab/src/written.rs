// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The results of writes, the kinds' own aside: a copy cut short, and one GitLab ran a
//! command in.

use strait_sdk::field_mask::SET_AT_CREATE;
use strait_sdk::protocol::{CopyKey, Outcome, ReplicaKey, Written};

pub(crate) fn written(key: ReplicaKey, dropped: Vec<String>, degraded: Vec<String>) -> Written {
    Written {
        key,
        dropped,
        degraded,
        unfinished: None,
        copy: None,
        url: None,
        fingerprint: None,
        failed_escapes: Vec::new(),
    }
}

/// The result of a copy that exists and whose write failed after that (ENG-83). `dropped`
/// are the fields only a create sets that GitLab's answer to it holds otherwise: no later
/// write would find them.
pub(crate) fn unfinished(
    replica: ReplicaKey,
    copy: CopyKey,
    dropped: Vec<String>,
    outcome: Outcome,
) -> Written {
    Written {
        copy: Some(copy),
        unfinished: Some(outcome),
        ..written(replica, dropped, Vec::new())
    }
}

/// `written`, its body named when GitLab ran a command in it (NEU-21): the fields that
/// differ may be the command's doing, and say nothing of what GitLab can hold. No command
/// changes a number or a date.
pub(crate) fn with_failed_escape(mut written: Written, ran: bool) -> Written {
    if ran {
        let set_at_create = |field: &String| SET_AT_CREATE.contains(&field.as_str());
        written.dropped.retain(set_at_create);
        written.degraded.clear();
        written.failed_escapes = vec!["body".into()];
    }
    written
}

/// An update's result, `ran` saying whether GitLab ran a command in its body. One that failed
/// after that is unfinished, so that it reports it: no later answer would (NEU-21).
pub(crate) fn updated(
    result: Result<Written, Outcome>,
    replica: ReplicaKey,
    copy: CopyKey,
    ran: bool,
) -> Result<Written, Outcome> {
    let written = match result {
        Err(outcome) if ran => unfinished(replica, copy, Vec::new(), outcome),
        result => result?,
    };
    Ok(with_failed_escape(written, ran))
}

/// Whether GitLab ran a command in a body: it takes the lines it ran out of the text it
/// answers.
pub(crate) fn ran_command(sent: &str, answered: Option<&str>) -> bool {
    answered.unwrap_or_default() != sent
}
