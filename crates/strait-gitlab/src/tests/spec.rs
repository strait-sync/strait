// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GL-1, GL-2: the connector's own endpoints and structs, checked against the names and
//! types of GitLab's pinned API description (`scripts/gitlab-spec`), and that none of its
//! text came along.

use std::collections::BTreeSet;

use gitlab::api::Endpoint;
use strait_sdk::protocol::CarrierKind;

use super::*;
use crate::assets;
use crate::carriers::ListCarriers;
use crate::comments::GetNote;
use crate::instance::GetMetadata;
use crate::issues::{CreateIssue, FindIssue};
use crate::labels::{self, EditLabel};
use crate::milestones::{self, DeleteMilestone, EditMilestone, GetMilestone, StateEvent};
use crate::probe::{FEATURES, access_level_of};
use crate::projects::{CreateProject, Describe, TurnOff};
use crate::releases::{DeleteRelease, EditRelease, LatestRelease};
use crate::techniques::RenderMarkdown;
use crate::uploads::{self, DeleteUpload};

/// The names, types, paths and enumerated values extracted from the description.
const EXTRACT: &str = include_str!("../../tests/fixtures/openapi.json");
const NOTICE: &str = include_str!("../../NOTICE");

fn extract() -> Value {
    serde_json::from_str(EXTRACT).unwrap()
}

/// The fields of a schema named in the extract.
fn schema<'a>(extract: &'a Value, name: &Value) -> &'a Value {
    let name = name.as_str().unwrap_or_else(|| panic!("no schema: {name}"));
    &extract["schemas"][name]
}

/// Checks that a `GET` a test saw sent is one GitLab describes, and that it takes every
/// parameter in it.
pub(super) fn check_sent(request: &str) {
    let extract = extract();
    let (sent, query) = request.split_once('?').unwrap_or((request, ""));
    let mut endpoints = extract["endpoints"].as_object().unwrap().iter();
    let described = endpoints.find(|(template, _)| {
        // GitLab routes a search with that part and without it.
        let template = template.replace("(-/)", "");
        let (sent, template) = (sent.split('/'), template.split('/'));
        sent.clone().count() == template.clone().count()
            && sent
                .zip(template)
                .all(|(sent, described)| described.starts_with('{') || sent == described)
    });
    let (template, described) = described.unwrap_or_else(|| panic!("{sent} isn't described"));
    assert!(template.starts_with("GET "), "{template}");
    for parameter in query.split('&').filter(|parameter| !parameter.is_empty()) {
        let (name, _) = parameter.split_once('=').unwrap();
        let taken = described["query"].as_array().unwrap();
        let name = name.trim_end_matches("%5B%5D").trim_end_matches("[]");
        assert!(taken.contains(&json!(name)), "{template}: ?{name}");
    }
}

/// Checks that an endpoint is one GitLab describes, at `template`, and that every parameter
/// it sends is one it takes, of the type and among the values it takes.
fn check(extract: &Value, template: &str, endpoint: &dyn Endpoint) {
    let described = &extract["endpoints"][template];
    assert!(described.is_object(), "{template} isn't described");
    let (method, path) = template.split_once(' ').unwrap();
    assert_eq!(endpoint.method().as_str(), method);
    let sent = endpoint.endpoint();
    let (sent, path): (Vec<_>, Vec<_>) = (
        sent.split('/').collect(),
        path.trim_start_matches('/').split('/').collect(),
    );
    assert_eq!(sent.len(), path.len(), "{template}: {sent:?}");
    for (sent, described) in sent.iter().zip(&path) {
        assert!(
            described.starts_with('{') || sent == described,
            "{template}: {sent}"
        );
    }
    let mut url = Url::parse("https://gitlab.example").unwrap();
    endpoint.parameters().add_to_url(&mut url);
    for (name, _) in url.query_pairs() {
        // An array's parameter is described without the brackets it is sent with.
        let name = name.trim_end_matches("[]");
        assert!(
            described["query"]
                .as_array()
                .unwrap()
                .contains(&json!(name)),
            "{template}: ?{name}"
        );
    }
    let Some((mime, body)) = endpoint.body().unwrap() else {
        return;
    };
    assert_eq!(mime, "application/json", "{template}");
    let taken = schema(extract, &described["body"]);
    let body: Value = serde_json::from_slice(&body).unwrap();
    for (name, value) in body.as_object().unwrap() {
        let taken = &taken[name];
        let fits = match (value, taken) {
            (Value::String(value), Value::Object(taken)) => {
                taken["enum"].as_array().unwrap().contains(&json!(value))
            }
            (Value::String(_), taken) => taken == "string",
            (Value::Bool(_), taken) => taken == "boolean",
            (Value::Number(_), taken) => taken == "integer",
            (Value::Array(_), taken) => taken == &json!(["string"]),
            _ => false,
        };
        assert!(fits, "{template}: {name}={value} isn't {taken}");
    }
}

#[test]
fn the_endpoints_written_by_hand_are_ones_gitlab_describes() {
    let extract = extract();
    let create = CreateProject {
        namespace_id: 9,
        path: "widgets",
        visibility: Visibility::Internal,
        object_format: ObjectFormat::Sha256,
        default_branch: Some("main"),
        features_off: true,
    };
    check(&extract, "POST /projects", &create);
    check(&extract, "GET /metadata", &GetMetadata);
    let render = RenderMarkdown {
        text: "#1",
        project: "acme/replicas/widgets",
    };
    check(&extract, "POST /markdown", &render);
    let turn_off = TurnOff {
        project: 17,
        features: true,
        forking: true,
        lfs: true,
    };
    check(&extract, "PUT /projects/{id}", &turn_off);
    let topics = ["sync".to_string()];
    let describe = Describe {
        project: 17,
        description: Some("Widgets"),
        topics: Some(&topics),
    };
    check(&extract, "PUT /projects/{id}", &describe);
    for endpoint in crate::protections::by_hand() {
        let template = match endpoint.method().as_str() {
            "PATCH" => "PATCH /projects/{id}/protected_branches/{name}",
            _ => "PUT /projects/{id}/integrations/custom-issue-tracker",
        };
        check(&extract, template, endpoint.as_ref());
    }

    let (project, milestone, page) = (17, 12, 1);
    let labels = ["bug".to_string()];
    let create = CreateIssue {
        project,
        title: "It breaks",
        description: Some("On Tuesdays."),
        labels: &labels,
        milestone_id: Some(milestone),
        discussion_locked: Some(true),
        iid: Some(5),
        created_at: Some(jiff::Timestamp::UNIX_EPOCH),
    };
    check(&extract, "POST /projects/{id}/issues", &create);
    let find = FindIssue { project, iid: 5 };
    check(&extract, "GET /projects/{id}/issues", &find);
    let get = GetNote {
        project,
        issue: 5,
        note: 71,
    };
    for (kind, by, listing) in [
        (CarrierKind::Issue, "labels", "issues"),
        (CarrierKind::Issue, "milestone", "issues"),
        (CarrierKind::ChangeRequest, "labels", "merge_requests"),
        (CarrierKind::ChangeRequest, "milestone", "merge_requests"),
    ] {
        let list = ListCarriers {
            project,
            kind,
            by: Some((by, "v1")),
            page,
        };
        check(&extract, &format!("GET /projects/{{id}}/{listing}"), &list);
    }
    let note = "GET /projects/{id}/issues/{noteable_id}/notes/{note_id}";
    check(&extract, note, &get);

    let list = milestones::listing(project);
    check(&extract, "GET /projects/{id}/milestones", &list);
    let edit = EditLabel {
        project,
        label: 12,
        new_name: Some("bug"),
        color: Some("#c5def5"),
        description: Some("How soon"),
    };
    check(&extract, "PUT /projects/{id}/labels/{name}", &edit);
    let one = "/projects/{id}/milestones/{milestone_id}";
    let get = GetMilestone { project, milestone };
    check(&extract, &format!("GET {one}"), &get);
    for state_event in [StateEvent::Close, StateEvent::Activate] {
        let edit = EditMilestone {
            project,
            milestone,
            title: Some("v1"),
            description: Some("First"),
            due_date: Some("2026-06-30"),
            state_event: Some(state_event),
        };
        check(&extract, &format!("PUT {one}"), &edit);
    }
    let delete = DeleteMilestone { project, milestone };
    check(&extract, &format!("DELETE {one}"), &delete);

    let list = labels::listing(project);
    check(&extract, "GET /projects/{id}/labels", &list);
    let list = assets::listing(project, "v1");
    let links = "GET /projects/{id}/releases/{tag_name}/assets/links";
    check(&extract, links, &list);

    let latest = LatestRelease { project };
    check(&extract, "GET /projects/{id}/releases", &latest);
    let release = "/projects/{id}/releases/{tag_name}";
    let tag_name = "v1";
    let edit = EditRelease {
        project,
        tag_name,
        name: Some("One"),
        description: Some("Notes"),
        released_at: Some(jiff::Timestamp::UNIX_EPOCH),
    };
    check(&extract, &format!("PUT {release}"), &edit);
    let delete = DeleteRelease { project, tag_name };
    check(&extract, &format!("DELETE {release}"), &delete);

    let list = uploads::listing(project);
    check(&extract, "GET /projects/{id}/uploads", &list);
    let delete = DeleteUpload { project, upload: 5 };
    check(
        &extract,
        "DELETE /projects/{id}/uploads/{upload_id}",
        &delete,
    );
    let upload = &extract["endpoints"]["POST /projects/{id}/uploads"];
    assert_eq!(upload["status"], 201);
    assert_eq!(
        schema(&extract, &upload["body"]),
        &json!({ "file": "string" })
    );
}

/// Checks that a struct reads fields GitLab describes in the answer of `template`, each of
/// its type: `sample` holds each field it reads, as the tests answer it.
fn reads(extract: &Value, template: &str, fields: &[(&str, &str)]) {
    let response = &extract["endpoints"][template]["response"];
    let response = response.as_array().map_or(response, |list| &list[0]);
    let described = schema(extract, response);
    for (field, kind) in fields {
        let held = &described[*field];
        let fits = held == *kind || (held.is_object() && *kind == "string");
        assert!(fits, "{template}: {field} is {held}, not {kind}");
    }
}

#[test]
fn the_structs_read_fields_gitlab_describes() {
    let extract = extract();
    let project = [
        ("id", "integer"),
        ("path", "string"),
        ("visibility", "string"),
        ("archived", "boolean"),
        ("default_branch", "string"),
        ("description", "string"),
        ("repository_object_format", "string"),
        ("marked_for_deletion_on", "string"),
    ];
    for template in [
        "POST /projects",
        "GET /projects/{id}",
        "PUT /projects/{id}",
        "POST /projects/{id}/archive",
        "POST /projects/{id}/unarchive",
    ] {
        reads(&extract, template, &project);
        let answer = schema(&extract, &extract["endpoints"][template]["response"]);
        assert_eq!(answer["topics"], json!(["string"]));
        assert_eq!(
            schema(&extract, &answer["namespace"])["full_path"],
            "string"
        );
    }
    let levels = FEATURES.map(access_level_of);
    let levels = levels.each_ref().map(|level| (level.as_str(), "string"));
    reads(&extract, "GET /projects/{id}", &levels);
    let metadata = [
        ("version", "string"),
        ("enterprise", "boolean"),
        ("plan", "string"),
    ];
    reads(&extract, "GET /metadata", &metadata);
    let token = [("expires_at", "string")];
    reads(&extract, "GET /personal_access_tokens/self", &token);
    reads(&extract, "GET /namespaces/{id}", &[("plan", "string")]);
    let user = [("id", "integer"), ("username", "string")];
    reads(&extract, "GET /user", &user);
    let group = [
        ("id", "integer"),
        ("full_path", "string"),
        ("lfs_enabled", "boolean"),
    ];
    reads(&extract, "GET /groups/{id}", &group);
    // The description calls a member's access level a string: GitLab answers the number its
    // documentation lists.
    let member = [("id", "integer"), ("access_level", "string")];
    reads(&extract, "GET /groups/{id}/members/all", &member);
    reads(
        &extract,
        "GET /projects/{id}/protected_branches/{name}",
        &[("allow_force_push", "boolean")],
    );
    let issue = [
        ("id", "integer"),
        ("iid", "integer"),
        ("title", "string"),
        ("description", "string"),
        ("state", "string"),
        ("discussion_locked", "boolean"),
        ("created_at", "string"),
    ];
    for template in [
        "POST /projects/{id}/issues",
        "GET /projects/{id}/issues",
        "PUT /projects/{id}/issues/{issue_iid}",
    ] {
        reads(&extract, template, &issue);
    }
    let created = [("created_at", "string"), ("creator_id", "integer")];
    for template in ["GET /groups/{id}/projects", "GET /projects/{id}"] {
        reads(&extract, template, &project);
        reads(&extract, template, &created);
    }
    let found = [
        ("id", "integer"),
        ("iid", "integer"),
        ("project_id", "integer"),
        ("description", "string"),
        ("author", "APIEntitiesUserBasic"),
    ];
    for template in ["GET /groups/{id}/issues", "GET /projects/{id}/issues"] {
        reads(&extract, template, &found);
    }
    assert_eq!(extract["schemas"]["APIEntitiesUserBasic"]["id"], "integer");
    let event = [
        ("id", "integer"),
        ("created_at", "string"),
        ("note", "APIEntitiesNote"),
    ];
    reads(&extract, "GET /users/{id}/events", &event);
    // The description says no answer of a search: GitLab's source has one of notes as these.
    let found = [
        ("id", "integer"),
        ("body", "string"),
        ("project_id", "integer"),
        ("author", "APIEntitiesUserBasic"),
        ("noteable_type", "string"),
        ("noteable_iid", "integer"),
        ("updated_at", "string"),
        ("system", "boolean"),
    ];
    let notes = "GET /projects/{id}/issues/{noteable_id}/notes";
    reads(&extract, notes, &found);
    let commit = "GET /projects/{id}/repository/commits/{sha}";
    reads(&extract, commit, &[("message", "string")]);
    let carrier = [
        ("id", "integer"),
        ("iid", "integer"),
        ("milestone", "APIEntitiesMilestone"),
    ];
    for template in [
        "GET /projects/{id}/issues",
        "GET /projects/{id}/merge_requests",
    ] {
        reads(&extract, template, &carrier);
    }
    let note = [
        ("id", "integer"),
        ("body", "string"),
        ("created_at", "string"),
        ("commands_changes", "object"),
    ];
    for template in [
        "POST /projects/{id}/issues/{noteable_id}/notes",
        "GET /projects/{id}/issues/{noteable_id}/notes/{note_id}",
        "PUT /projects/{id}/issues/{noteable_id}/notes/{note_id}",
    ] {
        reads(&extract, template, &note);
    }
    let label = [
        ("id", "integer"),
        ("name", "string"),
        ("color", "string"),
        ("description", "string"),
        ("is_project_label", "boolean"),
    ];
    for template in [
        "POST /projects/{id}/labels",
        "GET /projects/{id}/labels/{name}",
        "GET /projects/{id}/labels",
    ] {
        reads(&extract, template, &label);
    }
    let milestone = [
        ("id", "integer"),
        ("title", "string"),
        ("description", "string"),
        ("state", "string"),
        ("due_date", "string"),
    ];
    for template in [
        "GET /projects/{id}/milestones",
        "POST /projects/{id}/milestones",
        "GET /projects/{id}/milestones/{milestone_id}",
    ] {
        reads(&extract, template, &milestone);
    }
    let dated = [("created_at", "string")];
    reads(&extract, "GET /projects/{id}/milestones", &dated);
    let release = [
        ("tag_name", "string"),
        ("name", "string"),
        ("description", "string"),
        ("released_at", "string"),
    ];
    for template in [
        "GET /projects/{id}/releases",
        "GET /projects/{id}/releases/{tag_name}",
    ] {
        reads(&extract, template, &release);
    }
    let found = [
        ("tag_name", "string"),
        ("description", "string"),
        ("created_at", "string"),
        ("author", "APIEntitiesUserBasic"),
        ("tag_path", "string"),
    ];
    for template in ["GET /groups/{id}/releases", "GET /projects/{id}/releases"] {
        reads(&extract, template, &found);
    }
    let link = [
        ("id", "integer"),
        ("name", "string"),
        ("url", "string"),
        ("direct_asset_url", "string"),
    ];
    for template in [
        "POST /projects/{id}/releases/{tag_name}/assets/links",
        "GET /projects/{id}/releases/{tag_name}/assets/links",
        "GET /projects/{id}/releases/{tag_name}/assets/links/{link_id}",
        "PUT /projects/{id}/releases/{tag_name}/assets/links/{link_id}",
    ] {
        reads(&extract, template, &link);
    }
    let upload = [("id", "integer"), ("full_path", "string")];
    reads(&extract, "POST /projects/{id}/uploads", &upload);
    let listed = [
        ("id", "integer"),
        ("size", "integer"),
        ("filename", "string"),
        ("created_at", "string"),
        ("uploaded_by", "APIEntitiesUserSafe"),
    ];
    reads(&extract, "GET /projects/{id}/uploads", &listed);
}

/// Every string of a JSON value, its keys included.
fn strings<'a>(value: &'a Value, into: &mut BTreeSet<&'a str>) {
    match value {
        Value::String(text) => {
            into.insert(text);
        }
        Value::Array(values) => values.iter().for_each(|value| strings(value, into)),
        Value::Object(fields) => {
            for (name, value) in fields {
                into.insert(name);
                strings(value, into);
            }
        }
        _ => {}
    }
}

/// GL-2: the extract holds words, never a sentence of GitLab's, and the NOTICE credits
/// GitLab Inc. and names the commit the extract was made from.
#[test]
fn the_extract_holds_no_prose_and_the_notice_names_its_commit() {
    let extract = extract();
    let mut held = BTreeSet::new();
    strings(&extract, &mut held);
    for text in &held {
        // An endpoint is a method and a path.
        let words = text.split_whitespace().count();
        let endpoint = extract["endpoints"].get(*text).is_some();
        assert!(words == 1 || (endpoint && words == 2), "{text:?}");
    }
    for key in ["summary", "example"] {
        assert!(!held.contains(key), "{key}");
    }
    let commit = extract["commit"].as_str().unwrap();
    assert_eq!(commit.len(), 40);
    assert!(NOTICE.contains(&format!("commit {commit}")));
    assert!(NOTICE.contains("GitLab Inc."));
    assert!(NOTICE.contains("CC BY-SA 4.0"));
}
