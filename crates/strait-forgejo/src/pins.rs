// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The facts of Forgejo the connector relies on, for the conformance kit to check (KIT-3).

use http::StatusCode;
use strait_sdk::pins::{Answer, Pins, Provocation, RefusedName, ReleaseDates, Routes, Uploads};

use crate::endpoints::LISTED;
use crate::probe::TITLE_LIMIT;
use crate::repositories::{RESERVED_SUFFIXES, TOPIC_LIMIT};
use crate::techniques::line;

/// What each error is answered, and what the connector makes of it (FJ-5, FJ-36, FJ-42). The
/// one `5xx` among them says nothing by itself: the read after it does (FJ-37).
const ANSWERS: [Answer; 6] = {
    use Provocation::*;
    [
        Answer::new(MissingObject, StatusCode::NOT_FOUND, "not_found"),
        Answer::new(UnreadableRepository, StatusCode::NOT_FOUND, "no_access"),
        Answer::new(TakenPath, StatusCode::CONFLICT, "path_taken"),
        Answer::new(RefusedName, StatusCode::UNPROCESSABLE_ENTITY, "validation"),
        Answer::new(ArchivedRepository, StatusCode::LOCKED, "refused"),
        // Forgejo 17.0 answers a create past the limit a `500` that says nothing, for an
        // organization as for a user (`CreateUserRepo`).
        Answer::new(
            FullNamespace,
            StatusCode::INTERNAL_SERVER_ERROR,
            "namespace_full",
        ),
    ]
};

/// The names Forgejo refuses (FJ-16): the endings it keeps, and a run of special characters.
const REFUSED_NAMES: [RefusedName; 5] = [
    RefusedName::Ending(RESERVED_SUFFIXES[0]),
    RefusedName::Ending(RESERVED_SUFFIXES[1]),
    RefusedName::Ending(RESERVED_SUFFIXES[2]),
    RefusedName::Ending(RESERVED_SUFFIXES[3]),
    RefusedName::Ending(" +&+ "),
];

/// What the connector pins, each fact the constant it works with.
pub fn pins() -> Pins {
    Pins {
        routes: Routes::Closed(&LISTED),
        line: Some(line),
        answers: &ANSWERS,
        title_limit: Some(TITLE_LIMIT),
        topic_limit: Some(TOPIC_LIMIT),
        // A `varchar(255)`: PostgreSQL holds it to its length, SQLite doesn't.
        column_limit: Some(255),
        lock_needs_reason: true,
        refused_names: &REFUSED_NAMES,
        uploads: Some(Uploads {
            listed_for: None,
            follow_moves: true,
            private_refused_to_tokens: false,
        }),
        // As the user guide lists them, for an organization and for a personal namespace (FJ-6).
        token_scopes: &[
            "write:organization",
            "write:repository",
            "write:issue",
            "read:user",
        ],
        personal_token_scopes: &["write:user", "write:repository", "write:issue"],
        features_off_stop_workflows: true,
        release_dates: Some(ReleaseDates::FromTag),
        ..Pins::default()
    }
}

#[cfg(test)]
mod tests {
    use http::HeaderMap;

    use super::*;
    use crate::outcome::from_status;
    use crate::repositories::derive_path;

    #[test]
    fn what_a_status_is_pinned_as_is_what_the_connector_makes_of_it() {
        for answer in ANSWERS {
            // These two also take what the request was, and what the repository answers.
            if matches!(
                answer.to,
                Provocation::UnreadableRepository | Provocation::FullNamespace
            ) {
                continue;
            }
            let status = StatusCode::from_u16(answer.status).unwrap();
            let outcome = from_status(status, &HeaderMap::new());
            assert_eq!(outcome.name(), answer.outcome, "{:?}", answer.to);
        }
    }

    #[test]
    fn a_name_pinned_as_refused_is_given_another() {
        for name in REFUSED_NAMES {
            let name = match name {
                RefusedName::Ending(ending) => format!("widgets{ending}"),
                RefusedName::Whole(name) => name.to_string(),
            };
            assert_ne!(derive_path(&name).unwrap(), name);
        }
    }
}
