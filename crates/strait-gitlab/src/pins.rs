// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The facts of GitLab the connector relies on, for the conformance kit to check (KIT-3).

use http::StatusCode;
use strait_sdk::pins::{
    Answer, ListedFor, Pins, Provocation, RefusedName, Routes, ScopedLabels, Template, Uploads,
};

use crate::instance::release_line;
use crate::labels::UNSCOPED;
use crate::probe::{ROLES, TITLE_LIMIT};
use crate::repositories::{RESERVED, RESERVED_ENDINGS, TOPIC_LIMIT};

/// What each error is answered, and what the connector makes of it (GL-41, GL-42). No `5xx` is
/// among them: none is known that is about a body.
const ANSWERS: [Answer; 6] = {
    use Provocation::*;
    [
        Answer::new(MissingObject, StatusCode::NOT_FOUND, "not_found"),
        Answer::new(UnreadableRepository, StatusCode::NOT_FOUND, "no_access"),
        Answer::new(TakenPath, StatusCode::BAD_REQUEST, "path_taken"),
        Answer::new(RefusedName, StatusCode::BAD_REQUEST, "validation"),
        Answer::new(ArchivedRepository, StatusCode::FORBIDDEN, "refused"),
        // The Owner's alone, as is archiving or a change of visibility.
        Answer::new(LesserRole, StatusCode::FORBIDDEN, "refused"),
    ]
};

/// The names GitLab refuses (GL-18): its reserved endings, a run of special characters, one that
/// starts with a dot, and each word it keeps but `-`, which leaves nothing to derive a path of.
const REFUSED_NAMES: [RefusedName; RESERVED.len() + 3] = {
    let mut names = [RefusedName::Whole(".github"); RESERVED.len() + 3];
    names[0] = RefusedName::Ending(RESERVED_ENDINGS[0]);
    names[1] = RefusedName::Ending(RESERVED_ENDINGS[1]);
    names[2] = RefusedName::Ending("--._+");
    let mut at = 0;
    while at < RESERVED.len() - 1 {
        names[at + 3] = RefusedName::Whole(RESERVED[at]);
        at += 1;
    }
    names
};

/// GitLab's quick actions, each as a line starts with it (`doc/user/project/quick_actions.md`,
/// v19.6.4). The connector escapes any line that starts with a `/`: these are what the kit
/// writes to see that it is enough (NEU-10).
const QUICK_ACTIONS: [&str; 81] = [
    "/add_child",
    "/add_contacts",
    "/add_email",
    "/approve",
    "/assign",
    "/assign_reviewer",
    "/award",
    "/blocked_by",
    "/blocks",
    "/board_move",
    "/checkin_reminder",
    "/clear_health_status",
    "/clear_weight",
    "/clone",
    "/close",
    "/confidential",
    "/convert_to_ticket",
    "/copy_metadata",
    "/create_merge_request",
    "/done",
    "/draft",
    "/due",
    "/duplicate",
    "/epic",
    "/estimate",
    "/health_status",
    "/internal_note",
    "/iteration",
    "/label",
    "/link",
    "/lock",
    "/merge",
    "/milestone",
    "/move",
    "/page",
    "/promote_to",
    "/promote_to_incident",
    "/publish",
    "/react",
    "/ready",
    "/reassign",
    "/reassign_reviewer",
    "/rebase",
    "/relabel",
    "/relate",
    "/remove_child",
    "/remove_contacts",
    "/remove_due_date",
    "/remove_email",
    "/remove_estimate",
    "/remove_iteration",
    "/remove_milestone",
    "/remove_parent",
    "/remove_time_spent",
    "/remove_zoom",
    "/reopen",
    "/request_review",
    "/run_pipeline",
    "/set_parent",
    "/severity",
    "/shrug",
    "/spend",
    "/status",
    "/submit_review",
    "/subscribe",
    "/tableflip",
    "/tag",
    "/target_branch",
    "/timeline",
    "/title",
    "/todo",
    "/type",
    "/unapprove",
    "/unassign",
    "/unassign_reviewer",
    "/unlabel",
    "/unlink",
    "/unlock",
    "/unsubscribe",
    "/weight",
    "/zoom",
];

/// The roles by name, from the least to the most.
const ROLE_NAMES: [&str; ROLES.len()] = {
    let mut names = [""; ROLES.len()];
    let mut at = 0;
    while at < ROLES.len() {
        names[at] = ROLES[ROLES.len() - 1 - at].1;
        at += 1;
    }
    names
};

/// The words of the paths the connector's requests have, its own and the `gitlab` crate's.
const WORDS: [&str; 32] = [
    "all",
    "api",
    "archive",
    "assets",
    "branches",
    "commits",
    "custom-issue-tracker",
    "events",
    "graphql",
    "groups",
    "integrations",
    "issues",
    "labels",
    "links",
    "markdown",
    "members",
    "merge_requests",
    "metadata",
    "milestones",
    "namespaces",
    "notes",
    "personal_access_tokens",
    "projects",
    "protected_branches",
    "releases",
    "repository",
    "search",
    "self",
    "unarchive",
    "uploads",
    "user",
    "users",
];

/// What the connector pins, each fact the constant it works with.
pub fn pins() -> Pins {
    Pins {
        routes: Routes::Words(&WORDS),
        line: Some(release_line),
        answers: &ANSWERS,
        title_limit: Some(TITLE_LIMIT.get() as usize),
        topic_limit: Some(TOPIC_LIMIT),
        quick_actions: &QUICK_ACTIONS,
        refused_names: &REFUSED_NAMES,
        scoped_labels: Some(ScopedLabels {
            separator: "::",
            written: UNSCOPED,
            tiers: &["premium", "ultimate"],
        }),
        issue_numbers: true,
        uploads: Some(Uploads {
            listed_for: Some(ListedFor {
                role: "Maintainer",
                roles: &ROLE_NAMES,
                listing: Template::new("GET", "/api/v4/projects/{id}/uploads"),
            }),
            follow_moves: true,
            private_refused_to_tokens: true,
        }),
        // As the user guide lists it.
        token_scopes: &["api"],
        ..Pins::default()
    }
}

#[cfg(test)]
mod tests {
    use http::HeaderMap;

    use super::*;
    use crate::instance::Tier;
    use crate::labels::unscoped;
    use crate::outcome::Refusal;
    use crate::repositories::derive_path;

    #[test]
    fn what_a_status_is_pinned_as_is_what_the_connector_makes_of_it() {
        for answer in ANSWERS {
            // These two also take what the request was, and what the project answers.
            if matches!(
                answer.to,
                Provocation::UnreadableRepository | Provocation::TakenPath
            ) {
                continue;
            }
            let status = StatusCode::from_u16(answer.status).unwrap();
            let refusal = Refusal::read(status, &HeaderMap::new(), b"");
            assert_eq!(refusal.outcome.name(), answer.outcome, "{:?}", answer.to);
        }
    }

    #[test]
    fn a_scope_is_pinned_as_the_connector_writes_it() {
        assert_eq!(unscoped("a::b"), format!("a{UNSCOPED}b"));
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

    #[test]
    fn roles_and_tiers_are_named_as_the_probe_names_them() {
        assert_eq!(ROLE_NAMES.first(), Some(&"Minimal Access"));
        assert_eq!(ROLE_NAMES.last(), Some(&"Owner"));
        let pins = pins();
        let scoping = [Tier::Premium, Tier::Ultimate].map(Tier::name);
        assert_eq!(pins.scoped_labels.unwrap().tiers, scoping);
        let listed = pins.uploads.unwrap().listed_for.unwrap();
        assert!(listed.roles.contains(&listed.role));
    }
}
