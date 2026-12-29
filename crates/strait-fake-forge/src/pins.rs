// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The facts of the fake forge the connector relies on, for the conformance kit to check
//! (KIT-3): what a connector of a real forge pins, each with the answer this one gives.

use http::StatusCode;
use strait_sdk::pins::{
    Answer, ListedFor, Pins, Provocation, RefusedName, ReleaseDates, Routes, ScopedLabels,
    Template, Uploads,
};
use strait_sdk::protocol::{TextLimit, TextUnit};

use crate::api;

/// The longest title the forge takes, where a test sets it so.
pub const TITLE_LIMIT: TextLimit = TextLimit {
    max: std::num::NonZeroU64::new(255).unwrap(),
    unit: TextUnit::CodePoints,
};

/// The longest milestone title, label name and label description its database takes, where a test
/// sets it so.
pub const COLUMN_LIMIT: usize = 255;

/// The answer to a text it can't store, one with a NUL character: a `5xx` that is about the
/// text, as Forgejo's (PROTO-25).
pub(crate) const TEXT_REFUSED: [StatusCode; 1] = [StatusCode::INTERNAL_SERVER_ERROR];

/// The labels that exclude each other on its [`api::SCOPING_TIER`], as GitLab's.
pub(crate) const SCOPED_LABELS: ScopedLabels = ScopedLabels {
    separator: "::",
    written: ":\u{200b}:",
    tiers: &[api::SCOPING_TIER],
};

/// The release line of a version: its first number.
pub(crate) fn line(version: &str) -> Option<String> {
    version.split('.').next().map(str::to_string)
}

const ANSWERS: [Answer; 8] = {
    use Provocation::*;
    [
        Answer::new(MissingObject, StatusCode::NOT_FOUND, "not_found"),
        // Where a real forge hides what is there behind a `404`, this one says so.
        Answer::new(UnreadableRepository, StatusCode::UNAUTHORIZED, "no_access"),
        Answer::new(TakenPath, StatusCode::CONFLICT, "path_taken"),
        Answer::new(RefusedName, StatusCode::UNPROCESSABLE_ENTITY, "validation"),
        Answer::new(ArchivedRepository, StatusCode::LOCKED, "refused"),
        Answer::new(FullNamespace, StatusCode::FORBIDDEN, "namespace_full"),
        Answer::new(NulCharacter, TEXT_REFUSED[0], "validation"),
        Answer::new(LesserRole, StatusCode::FORBIDDEN, "refused"),
    ]
};

/// What [`FakeForge::new`](crate::FakeForge::new) pins.
pub fn pins() -> Pins {
    Pins {
        routes: Routes::Closed(&ROUTES),
        line: Some(line),
        answers: &ANSWERS,
        title_limit: Some(TITLE_LIMIT),
        topic_limit: Some(api::TOPIC_LIMIT),
        column_limit: Some(COLUMN_LIMIT),
        lock_needs_reason: true,
        quick_actions: &["/close", "/label"],
        refused_names: &[RefusedName::Ending(".git")],
        scoped_labels: None,
        issue_numbers: false,
        uploads: Some(Uploads {
            listed_for: None,
            follow_moves: true,
            private_refused_to_tokens: true,
        }),
        token_scopes: &api::TOKEN_SCOPES,
        personal_token_scopes: &api::TOKEN_SCOPES,
        features_off_stop_workflows: true,
        release_dates: Some(ReleaseDates::FromCreation),
    }
}

/// What [`FakeForge::numbering`](crate::FakeForge::numbering) pins: the same forge, whose
/// owners set numbers and dates, whose repositories hold the attachments, and whose labels may
/// exclude each other.
pub fn numbering_pins() -> Pins {
    Pins {
        scoped_labels: Some(SCOPED_LABELS),
        issue_numbers: true,
        uploads: Some(Uploads {
            listed_for: Some(ListedFor {
                role: "Owner",
                roles: &["Member", "Creator", "Owner"],
                listing: UPLOADS,
            }),
            follow_moves: true,
            private_refused_to_tokens: true,
        }),
        release_dates: None,
        ..pins()
    }
}

const UPLOADS: Template = Template::new("GET", "/api/repositories/{owner}/{name}/attachments");

/// Every request the connector builds.
const ROUTES: [Template; 62] = {
    const fn get(path: &'static str) -> Template {
        Template::new("GET", path)
    }
    const fn post(path: &'static str) -> Template {
        Template::new("POST", path)
    }
    const fn patch(path: &'static str) -> Template {
        Template::new("PATCH", path)
    }
    const fn delete(path: &'static str) -> Template {
        Template::new("DELETE", path)
    }
    [
        get("/api/account"),
        get("/api/limits"),
        get("/api/fields"),
        get("/api/users"),
        get("/api/users/{id}"),
        get("/api/namespaces/{login}"),
        get("/api/namespaces/{login}/role"),
        get("/api/namespaces/{login}/repositories"),
        post("/api/namespaces/{login}/repositories"),
        get("/api/namespaces/{login}/search"),
        get("/api/repository-ids/{id}"),
        get("/api/repositories/{owner}/{name}"),
        patch("/api/repositories/{owner}/{name}"),
        delete("/api/repositories/{owner}/{name}"),
        get("/api/repositories/{owner}/{name}/commit"),
        get("/api/repositories/{owner}/{name}/permissions"),
        get("/api/repositories/{owner}/{name}/rendered"),
        get("/api/repositories/{owner}/{name}/issue-ids"),
        get("/api/repositories/{owner}/{name}/keys"),
        get("/api/repositories/{owner}/{name}/issues"),
        post("/api/repositories/{owner}/{name}/issues"),
        get("/api/repositories/{owner}/{name}/issues/{number}"),
        patch("/api/repositories/{owner}/{name}/issues/{number}"),
        get("/api/repositories/{owner}/{name}/issues/{number}/rendered"),
        Template::new(
            "PUT",
            "/api/repositories/{owner}/{name}/issues/{number}/lock",
        ),
        delete("/api/repositories/{owner}/{name}/issues/{number}/lock"),
        get("/api/repositories/{owner}/{name}/issues/{number}/comments"),
        post("/api/repositories/{owner}/{name}/issues/{number}/comments"),
        get("/api/repositories/{owner}/{name}/comments/{id}"),
        patch("/api/repositories/{owner}/{name}/comments/{id}"),
        delete("/api/repositories/{owner}/{name}/comments/{id}"),
        get("/api/repositories/{owner}/{name}/relations"),
        get("/api/repositories/{owner}/{name}/relation-changes"),
        get("/api/repositories/{owner}/{name}/labels"),
        post("/api/repositories/{owner}/{name}/labels"),
        get("/api/repositories/{owner}/{name}/labels/{id}"),
        patch("/api/repositories/{owner}/{name}/labels/{id}"),
        delete("/api/repositories/{owner}/{name}/labels/{id}"),
        get("/api/repositories/{owner}/{name}/labels/{id}/carriers"),
        get("/api/repositories/{owner}/{name}/milestones"),
        post("/api/repositories/{owner}/{name}/milestones"),
        get("/api/repositories/{owner}/{name}/milestones/{id}"),
        patch("/api/repositories/{owner}/{name}/milestones/{id}"),
        delete("/api/repositories/{owner}/{name}/milestones/{id}"),
        get("/api/repositories/{owner}/{name}/milestones/{id}/carriers"),
        get("/api/repositories/{owner}/{name}/releases"),
        post("/api/repositories/{owner}/{name}/releases"),
        get("/api/repositories/{owner}/{name}/releases/{id}"),
        patch("/api/repositories/{owner}/{name}/releases/{id}"),
        delete("/api/repositories/{owner}/{name}/releases/{id}"),
        post("/api/repositories/{owner}/{name}/releases/{id}/assets"),
        get("/api/repositories/{owner}/{name}/releases/{id}/assets/{asset}"),
        patch("/api/repositories/{owner}/{name}/releases/{id}/assets/{asset}"),
        delete("/api/repositories/{owner}/{name}/releases/{id}/assets/{asset}"),
        get("/api/repositories/{owner}/{name}/assets/{asset}"),
        UPLOADS,
        post("/api/repositories/{owner}/{name}/attachments"),
        delete("/api/repositories/{owner}/{name}/attachments/{id}"),
        get("/api/repositories/{owner}/{name}/{list}/{holder}/attachments"),
        post("/api/repositories/{owner}/{name}/{list}/{holder}/attachments"),
        get("/api/repositories/{owner}/{name}/{list}/{holder}/attachments/{id}"),
        delete("/api/repositories/{owner}/{name}/{list}/{holder}/attachments/{id}"),
    ]
};
