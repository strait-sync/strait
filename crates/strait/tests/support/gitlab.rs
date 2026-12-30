// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A mocked GitLab, as a destination sees it: one group, `replicas`, the projects created
//! in it, and their repositories over smart HTTP. Like GitLab, it protects a project's
//! default branch on its first push unless it already is, with force pushes refused; and it
//! refuses what the role of Strait's account doesn't allow, an Owner's unless a test sets
//! another. An issue takes the number and the date an Owner gives it, and none is reopened
//! while it is locked. A label's name and a milestone's title are each held once, those of the
//! group's own milestones included. A closed milestone put on an issue is ignored.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};

use super::releases::{self, Files};
use super::{Recorded, git_http_backend, json as answer, serve, sh, status};

pub const GITLAB_TOKEN: &str = "glpat-SENTINEL-gitlab-token-55d0";
const GROUP: u64 = 9;
const ACCOUNT: u64 = 21;
/// GitLab's access levels.
pub const REPORTER: u64 = 20;
pub const MAINTAINER: u64 = 40;
pub const OWNER: u64 = 50;

pub struct GitLab {
    _dir: tempfile::TempDir,
    dir: PathBuf,
    pub url: String,
    shared: Arc<Shared>,
}

struct Shared {
    root: PathBuf,
    requests: Mutex<Vec<Recorded>>,
    projects: Mutex<Vec<Value>>,
    /// Each issue with its project's id, in the order they were created.
    issues: Mutex<Vec<(u64, Value)>>,
    /// Each note, with its project's id and its issue's `iid`, by which alone GitLab finds it.
    notes: Mutex<Vec<(u64, String, Value)>>,
    /// Each label, and each milestone, with its project's id.
    labels: Mutex<Vec<(u64, Value)>>,
    milestones: Mutex<Vec<(u64, Value)>>,
    /// The releases, each with its links, of the one project that has any.
    releases: Mutex<Vec<Value>>,
    /// The uploads' bytes, by their ids.
    files: Files,
    /// The titles of the group's own milestones.
    group_milestones: Mutex<Vec<String>>,
    /// The access level of Strait's account in the group.
    level: AtomicU64,
    /// What the next text GitLab gets with it in a line loses that line for, as a command.
    command: Mutex<Option<String>>,
    /// Whether an issue's lock is dropped without a word, as for a role that can't set it.
    drops_locks: AtomicBool,
    /// Whether the next read of one milestone gets an answer nothing can read.
    garbles_milestone: AtomicBool,
}

impl GitLab {
    pub async fn serve() -> GitLab {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repositories");
        std::fs::create_dir_all(root.join("replicas")).unwrap();
        std::fs::write(dir.path().join("token"), format!("{GITLAB_TOKEN}\n")).unwrap();
        let shared = Arc::new(Shared {
            root,
            requests: Mutex::default(),
            projects: Mutex::default(),
            issues: Mutex::default(),
            notes: Mutex::default(),
            labels: Mutex::default(),
            milestones: Mutex::default(),
            releases: Mutex::default(),
            files: Files::default(),
            group_milestones: Mutex::default(),
            level: AtomicU64::new(OWNER),
            command: Mutex::default(),
            drops_locks: AtomicBool::default(),
            garbles_milestone: AtomicBool::default(),
        });
        let app = Router::new().fallback(handler).with_state(shared.clone());
        GitLab {
            dir: dir.path().to_path_buf(),
            _dir: dir,
            url: serve(app).await,
            shared,
        }
    }

    /// The TOML of its instance and its credential, `gl`.
    pub fn instance(&self) -> String {
        format!(
            r#"
            [instances.lab]
            kind = "gitlab"
            url = "{}"

            [credentials.gl]
            instance = "lab"
            kind = "token"
            token_file = "{}"
            "#,
            self.url,
            self.dir.join("token").display(),
        )
    }

    /// Gives Strait's account another role in the group, by its access level.
    pub fn set_level(&self, level: u64) {
        self.shared.level.store(level, Ordering::Relaxed);
    }

    /// Takes the line that holds `command` in the next text written with one for a quick
    /// action, however it is written, as an escape that failed would be: an issue loses it and
    /// is closed, and a comment makes no note.
    pub fn run_once(&self, command: &str) {
        *self.shared.command.lock().unwrap() = Some(command.into());
    }

    /// Drops the lock of every issue written from now on, which stays unlocked.
    pub fn drop_locks(&self) {
        self.shared.drops_locks.store(true, Ordering::Relaxed);
    }

    /// Answers the next read of one milestone with nothing that reads as one.
    pub fn garble_next_milestone(&self) {
        self.shared.garbles_milestone.store(true, Ordering::Relaxed);
    }

    pub fn repository(&self, name: &str) -> PathBuf {
        self.shared.root.join(format!("replicas/{name}.git"))
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.shared.requests.lock().unwrap().clone()
    }

    pub fn clear(&self) {
        self.shared.requests.lock().unwrap().clear();
    }

    /// The requests that write, as `METHOD path`: every API call but a `GET`, and every
    /// push.
    pub fn writes(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .filter(|request| {
                (request.path.starts_with("/api/") && request.method != Method::GET)
                    || (request.path.ends_with("git-receive-pack")
                        && request.method == Method::POST)
            })
            .map(|request| format!("{} {}", request.method, request.path))
            .collect()
    }

    pub fn project(&self, name: &str) -> Value {
        let projects = self.shared.projects.lock().unwrap();
        let project = projects.iter().find(|project| project["path"] == name);
        project.expect("the project was created").clone()
    }

    pub fn holds(&self, name: &str) -> bool {
        let projects = self.shared.projects.lock().unwrap();
        projects.iter().any(|project| project["path"] == name)
    }

    /// The issues of a project, by number.
    pub fn issues(&self, name: &str) -> Vec<Value> {
        let project = self.project(name)["id"].as_u64().unwrap();
        let issues = self.shared.issues.lock().unwrap();
        let mut issues: Vec<Value> = issues
            .iter()
            .filter(|(of, _)| *of == project)
            .map(|(_, issue)| issue.clone())
            .collect();
        issues.sort_by_key(|issue| issue["iid"].as_u64());
        issues
    }

    /// The text of each note of a project's issue, in the order they were created.
    pub fn notes(&self, name: &str, issue: u64) -> Vec<String> {
        let project = self.project(name)["id"].as_u64().unwrap();
        let notes = self.shared.notes.lock().unwrap();
        let held = notes
            .iter()
            .filter(|(of, on, _)| *of == project && *on == issue.to_string());
        held.map(|(_, _, note)| note["body"].as_str().unwrap().into())
            .collect()
    }

    /// The labels of a project, and its milestones, in the order they were created.
    pub fn labels(&self, name: &str) -> Vec<Value> {
        self.held(name, &self.shared.labels)
    }

    pub fn milestones(&self, name: &str) -> Vec<Value> {
        self.held(name, &self.shared.milestones)
    }

    /// The releases, in the order they were created, each with its `links`.
    pub fn releases(&self) -> Vec<Value> {
        self.shared.releases.lock().unwrap().clone()
    }

    /// The bytes of an upload, by the id its URL ends in the secret of.
    pub fn files(&self) -> &Files {
        &self.shared.files
    }

    fn held(&self, name: &str, objects: &Mutex<Vec<(u64, Value)>>) -> Vec<Value> {
        let project = self.project(name)["id"].as_u64().unwrap();
        let objects = objects.lock().unwrap();
        let held = objects.iter().filter(|(of, _)| *of == project);
        held.map(|(_, object)| object.clone()).collect()
    }

    /// Creates a milestone of the group's, as a person there would.
    pub fn create_group_milestone(&self, title: &str) {
        let mut milestones = self.shared.group_milestones.lock().unwrap();
        milestones.push(title.into());
    }

    /// Opens an issue on a project as a person there would, at the next number.
    pub fn open_issue(&self, name: &str, title: &str) {
        let project = self.project(name)["id"].as_u64().unwrap();
        create_issue(
            &self.shared,
            project,
            &json!({ "title": title }),
            MAINTAINER,
        );
    }

    /// Has an issue of a project carry the project's label `label`, as a person there would.
    pub fn carry_label(&self, name: &str, iid: u64, label: &str) {
        let project = self.project(name)["id"].as_u64().unwrap();
        let mut issues = self.shared.issues.lock().unwrap();
        let mut issues = issues.iter_mut();
        let found = issues.find(|(of, issue)| *of == project && issue["iid"] == iid);
        let option = json!({ "labels": label });
        set_collections(&self.shared, project, &mut found.unwrap().1, &option);
    }

    /// The branches of a project protected, each with whether it takes force pushes.
    pub fn protected(&self, name: &str) -> Vec<(String, bool)> {
        let mut protected: Vec<_> = std::fs::read_dir(self.repository(name).join("protected"))
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let branch = path.file_name().unwrap().to_str().unwrap().to_string();
                (branch, takes_force(&path))
            })
            .collect();
        protected.sort();
        protected
    }
}

fn takes_force(protection: &Path) -> bool {
    std::fs::read_to_string(protection).unwrap().trim() == "true"
}

async fn handler(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let recorded = Recorded {
        method: parts.method,
        // The `gitlab` crate ends every path with a query, an empty one too.
        path: {
            let path = parts.uri.path_and_query().unwrap().as_str();
            path.trim_end_matches('?').to_string()
        },
        headers: parts.headers,
        body: axum::body::to_bytes(body, usize::MAX).await.unwrap(),
    };
    shared.requests.lock().unwrap().push(recorded.clone());
    let path = recorded.path.split('?').next().unwrap();
    let Some(path) = path.strip_prefix("/api/v4/") else {
        if recorded.token().as_deref() != Some(GITLAB_TOKEN) {
            return status(StatusCode::UNAUTHORIZED);
        }
        return git_http_backend(&shared.root, &recorded).await;
    };
    let token = recorded.headers.get("private-token");
    if token.is_none_or(|token| token != GITLAB_TOKEN) {
        return status(StatusCode::UNAUTHORIZED);
    }
    let segments: Vec<&str> = path.split('/').collect();
    let body = fields(&recorded);
    let level = shared.level.load(Ordering::Relaxed);
    if recorded.method != Method::GET && level < MAINTAINER {
        return status(StatusCode::FORBIDDEN);
    }
    match (&recorded.method, segments.as_slice()) {
        (&Method::GET, ["user"]) => answer(
            StatusCode::OK,
            json!({ "id": ACCOUNT, "username": "strait-bot" }),
        ),
        (&Method::GET, ["groups", "replicas"]) => answer(
            StatusCode::OK,
            json!({ "id": GROUP, "full_path": "replicas", "lfs_enabled": true }),
        ),
        (&Method::GET, ["groups", "9", "members", "all"]) => answer(
            StatusCode::OK,
            json!([{ "id": ACCOUNT, "access_level": level }]),
        ),
        (&Method::GET, ["metadata"]) => answer(
            StatusCode::OK,
            json!({ "version": "19.6.4", "enterprise": false }),
        ),
        (&Method::GET, ["personal_access_tokens", "self"]) => {
            answer(StatusCode::OK, json!({ "expires_at": "2027-06-30" }))
        }
        (&Method::POST, ["projects"]) => create(&shared, &body),
        (_, ["projects", id, rest @ ..]) => {
            let mut projects = shared.projects.lock().unwrap();
            let id: u64 = id.parse().unwrap();
            if recorded.method == Method::DELETE && rest.is_empty() {
                if level < OWNER {
                    return status(StatusCode::FORBIDDEN);
                }
                projects.retain(|project| project["id"] != id);
                return status(StatusCode::ACCEPTED);
            }
            let Some(project) = projects.iter_mut().find(|project| project["id"] == id) else {
                return status(StatusCode::NOT_FOUND);
            };
            let widens = body
                .get("visibility")
                .is_some_and(|to| *to != project["visibility"]);
            if level < OWNER && (widens || matches!(rest, ["archive" | "unarchive"])) {
                return status(StatusCode::FORBIDDEN);
            }
            if let ["issues", rest @ ..] = rest {
                let query = parts.uri.query().unwrap_or_default();
                return on_issues(&shared, id, (&recorded.method, rest, query), &body, level);
            }
            // Refused as long as they are off, which Strait has them (GL-14).
            if rest == ["merge_requests"] {
                return match project["merge_requests_access_level"].as_str() {
                    Some("disabled") => status(StatusCode::FORBIDDEN),
                    _ => answer(StatusCode::OK, json!([])),
                };
            }
            if let ["labels", rest @ ..] = rest {
                return on_labels(&shared, id, &recorded.method, rest, &body);
            }
            if let ["milestones", rest @ ..] = rest {
                return on_milestones(&shared, id, &recorded.method, rest, &body);
            }
            if let ["uploads", rest @ ..] = rest {
                return releases::gitlab_uploads(id, &shared.files, &recorded, rest);
            }
            if let ["releases", rest @ ..] = rest {
                let path = project["path"].as_str().unwrap();
                let repository = shared.root.join(format!("replicas/{path}.git"));
                let mut held = shared.releases.lock().unwrap();
                return releases::gitlab(&repository, &mut held, &recorded.method, rest, &body);
            }
            on_project(&shared.root, project, &recorded.method, rest, &body)
        }
        _ => status(StatusCode::NOT_FOUND),
    }
}

/// What a request's body sets, JSON or a form, both of which GitLab takes.
fn fields(request: &Recorded) -> Value {
    let kind = request.headers.get("content-type");
    if kind.is_some_and(|kind| kind == "application/json") {
        return serde_json::from_slice(&request.body).unwrap();
    }
    url::form_urlencoded::parse(&request.body)
        .map(|(key, value)| {
            let value = match &*value {
                "true" => json!(true),
                "false" => json!(false),
                other => json!(other),
            };
            (key.into_owned(), value)
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn create(shared: &Shared, option: &Value) -> Response {
    assert_eq!(option["namespace_id"], GROUP);
    let path = option["path"].as_str().unwrap();
    let mut projects = shared.projects.lock().unwrap();
    let mut project = json!({
        "id": 71 + projects.len(),
        "namespace": { "full_path": "replicas" },
        "archived": false,
        "description": null,
        "topics": [],
        "issues_access_level": "enabled",
    });
    for (key, value) in option.as_object().unwrap() {
        project[key] = value.clone();
    }
    let branch = option["default_branch"].as_str().unwrap();
    sh(
        &shared.root,
        &format!(
            r#"git init -q --bare -b {branch} replicas/{path}.git
            cd replicas/{path}.git && mkdir protected
            cat > hooks/update <<'HOOK'
#!/bin/sh
branch=${{1#refs/heads/}}
[ -f "protected/$branch" ] || exit 0
case $3 in *[!0]*) ;; *) echo "protected" >&2; exit 1;; esac
case $2 in *[!0]*) ;; *) exit 0;; esac
[ "$(cat "protected/$branch")" = true ] || git merge-base --is-ancestor $2 $3
HOOK
            cat > hooks/post-receive <<'HOOK'
#!/bin/sh
default=$(git symbolic-ref --short HEAD)
while read old new ref; do
  [ "$ref" = "refs/heads/$default" ] || continue
  case $old in *[!0]*) continue;; esac
  [ -f "protected/$default" ] || echo false > "protected/$default"
done
HOOK
            chmod +x hooks/update hooks/post-receive"#
        ),
    );
    projects.push(project.clone());
    answer(StatusCode::CREATED, project)
}

fn on_issues(
    shared: &Shared,
    project: u64,
    (method, rest, query): (&Method, &[&str], &str),
    body: &Value,
    level: u64,
) -> Response {
    match (method, rest) {
        (&Method::POST, []) => create_issue(shared, project, body, level),
        (&Method::GET, []) => {
            let query: Vec<_> = url::form_urlencoded::parse(query.as_bytes()).collect();
            assert!(query.contains(&("with_labels_details".into(), "true".into())));
            // By their number, or by a label's name or a milestone's title, on one page.
            let given = |name: &str| {
                let mut query = query.iter();
                query
                    .find(|(given, _)| given == name)
                    .map(|(_, value)| value)
            };
            let asked = |issue: &Value| {
                if given("iids[]").is_some() {
                    let iid = issue["iid"].to_string();
                    return query.contains(&("iids[]".into(), iid.into()));
                }
                assert_eq!(given("state").unwrap(), "all");
                let mut labels = issue["labels"].as_array().unwrap().iter();
                given("page").unwrap() == "1"
                    && given("labels")
                        .is_none_or(|asked| labels.any(|held| held["name"] == **asked))
                    && given("milestone").is_none_or(|asked| issue["milestone"]["title"] == **asked)
            };
            let issues = shared.issues.lock().unwrap();
            let found = issues.iter().filter(|(of, _)| *of == project);
            let found = found.map(|(_, issue)| issue.clone());
            answer(StatusCode::OK, found.filter(asked).collect())
        }
        (&Method::PUT, [iid]) => {
            let iid: u64 = iid.parse().unwrap();
            let mut issues = shared.issues.lock().unwrap();
            let held = |(of, issue): &&mut (u64, Value)| *of == project && issue["iid"] == iid;
            let Some((_, issue)) = issues.iter_mut().find(held) else {
                return status(StatusCode::NOT_FOUND);
            };
            match body["state_event"].as_str() {
                Some("close") => issue["state"] = "closed".into(),
                Some("reopen") if issue["discussion_locked"] != true => {
                    issue["state"] = "opened".into();
                }
                _ => {}
            }
            for field in ["title", "description", "discussion_locked"] {
                if let Some(value) = body.get(field) {
                    issue[field] = value.clone();
                }
            }
            set_collections(shared, project, issue, body);
            drop_lock(shared, issue);
            answer(StatusCode::OK, issue.clone())
        }
        (&Method::POST, [_, "notes"]) if ran(shared, &body["body"]).is_some() => {
            let changes = json!({ "state_event": "close" });
            answer(
                StatusCode::ACCEPTED,
                json!({ "commands_changes": changes, "summary": ["Closed this issue."] }),
            )
        }
        (_, [iid, "notes", rest @ ..]) => on_notes(shared, (project, iid), method, rest, body),
        _ => status(StatusCode::NOT_FOUND),
    }
}

/// The notes of one issue: created with the next id, read, edited and deleted by it.
fn on_notes(
    shared: &Shared,
    (project, issue): (u64, &str),
    method: &Method,
    rest: &[&str],
    body: &Value,
) -> Response {
    let mut notes = shared.notes.lock().unwrap();
    let held = notes.iter().position(|(of, on, note)| {
        *of == project && *on == issue && rest.first().is_some_and(|id| is(note, id))
    });
    match (method, held) {
        (&Method::POST, None) if rest.is_empty() => {
            let last = notes.last().map(|(_, _, last)| &last["id"]);
            let note = json!({
                "id": last.map_or(7_001, |last| last.as_u64().unwrap() + 1),
                "body": body["body"],
                "created_at": body["created_at"],
                "commands_changes": {},
            });
            notes.push((project, issue.into(), note.clone()));
            answer(StatusCode::CREATED, note)
        }
        (&Method::GET, Some(held)) => answer(StatusCode::OK, notes[held].2.clone()),
        (&Method::PUT, Some(held)) => {
            notes[held].2["body"] = body["body"].clone();
            answer(StatusCode::OK, notes[held].2.clone())
        }
        (&Method::DELETE, Some(held)) => {
            notes.remove(held);
            status(StatusCode::NO_CONTENT)
        }
        _ => status(StatusCode::NOT_FOUND),
    }
}

/// Whether `object` is the one a path or a form names by `id`.
fn is(object: &Value, id: &str) -> bool {
    object["id"].as_u64() == id.parse().ok()
}

/// Sets an issue's labels, by their names, and its milestone, by its id, those a request
/// gives: a list in JSON, one text in a form.
fn set_collections(shared: &Shared, project: u64, issue: &mut Value, body: &Value) {
    if let Some(labels) = body.get("labels") {
        let names: Vec<&str> = match labels {
            Value::String(names) => names.split(',').filter(|name| !name.is_empty()).collect(),
            names => names
                .as_array()
                .unwrap()
                .iter()
                .flat_map(Value::as_str)
                .collect(),
        };
        let held = shared.labels.lock().unwrap();
        let named = |name: &&str| {
            let label = held
                .iter()
                .find(|(of, l)| *of == project && l["name"] == **name);
            label.expect("an issue names a label that exists").1.clone()
        };
        issue["labels"] = names.iter().map(named).collect();
    }
    if let Some(milestone) = body.get("milestone_id") {
        let id = milestone.to_string();
        let id = id.trim_matches('"');
        let held = shared.milestones.lock().unwrap();
        let found = held.iter().find(|(of, m)| *of == project && is(m, id));
        // A closed one is ignored, even the one it is in, and the issue left as it was.
        if found.is_none_or(|(_, milestone)| milestone["state"] != "closed") {
            issue["milestone"] = found.map_or(Value::Null, |(_, milestone)| milestone.clone());
        }
    }
}

fn on_labels(
    shared: &Shared,
    project: u64,
    method: &Method,
    rest: &[&str],
    body: &Value,
) -> Response {
    let mut labels = shared.labels.lock().unwrap();
    match (method, rest) {
        (&Method::POST, []) => {
            let name = &body["name"];
            if labels
                .iter()
                .any(|(of, held)| *of == project && held["name"] == *name)
            {
                let message = json!({ "message": "Label already exists" });
                return answer(StatusCode::CONFLICT, message);
            }
            let label = json!({
                "id": 501 + labels.len(),
                "name": name,
                "color": body["color"],
                "description": body.get("description"),
                "is_project_label": true,
            });
            labels.push((project, label.clone()));
            answer(StatusCode::CREATED, label)
        }
        (&Method::DELETE, [id]) => {
            let before = labels.len();
            labels.retain(|(of, label)| *of != project || !is(label, id));
            if labels.len() == before {
                return status(StatusCode::NOT_FOUND);
            }
            for (_, issue) in shared.issues.lock().unwrap().iter_mut() {
                let carried = issue["labels"].as_array_mut().unwrap();
                carried.retain(|label| !is(label, id));
            }
            status(StatusCode::NO_CONTENT)
        }
        (_, [id]) => {
            let held = |(of, label): &&mut (u64, Value)| *of == project && is(label, id);
            let Some((_, label)) = labels.iter_mut().find(held) else {
                return status(StatusCode::NOT_FOUND);
            };
            if method == Method::PUT {
                for (sent, field) in [
                    ("new_name", "name"),
                    ("color", "color"),
                    ("description", "description"),
                ] {
                    if let Some(value) = body.get(sent) {
                        label[field] = value.clone();
                    }
                }
            }
            answer(StatusCode::OK, label.clone())
        }
        _ => status(StatusCode::NOT_FOUND),
    }
}

fn on_milestones(
    shared: &Shared,
    project: u64,
    method: &Method,
    rest: &[&str],
    body: &Value,
) -> Response {
    let mut milestones = shared.milestones.lock().unwrap();
    let dated = |due: &Value| match due.as_str() {
        Some("") | None => Value::Null,
        Some(due) => due.into(),
    };
    match (method, rest) {
        (&Method::POST, []) => {
            let title = body["title"].as_str().unwrap();
            let of_group = shared.group_milestones.lock().unwrap();
            let mut held = milestones.iter().filter(|(of, _)| *of == project);
            if of_group.iter().any(|held| held == title)
                || held.any(|(_, held)| held["title"] == title)
            {
                let error = "already being used for another group or project milestone.";
                let shown = format!(r#"Failed to create milestone {{title: ["{error}"]}}"#);
                return answer(StatusCode::BAD_REQUEST, json!({ "message": shown }));
            }
            let milestone = json!({
                "id": 601 + milestones.len(),
                "title": title,
                "description": body.get("description"),
                "state": "active",
                "due_date": dated(&body["due_date"]),
            });
            milestones.push((project, milestone.clone()));
            answer(StatusCode::CREATED, milestone)
        }
        (&Method::DELETE, [id]) => {
            let before = milestones.len();
            milestones.retain(|(of, milestone)| *of != project || !is(milestone, id));
            if milestones.len() == before {
                return status(StatusCode::NOT_FOUND);
            }
            for (_, issue) in shared.issues.lock().unwrap().iter_mut() {
                if is(&issue["milestone"], id) {
                    issue["milestone"] = Value::Null;
                }
            }
            status(StatusCode::NO_CONTENT)
        }
        (_, [id]) => {
            let held = |(of, milestone): &&mut (u64, Value)| *of == project && is(milestone, id);
            let Some((_, milestone)) = milestones.iter_mut().find(held) else {
                return status(StatusCode::NOT_FOUND);
            };
            if method == Method::GET && shared.garbles_milestone.swap(false, Ordering::Relaxed) {
                return answer(StatusCode::OK, json!({}));
            }
            if method == Method::PUT {
                match body["state_event"].as_str() {
                    Some("close") => milestone["state"] = "closed".into(),
                    Some("activate") => milestone["state"] = "active".into(),
                    _ => {}
                }
                for field in ["title", "description"] {
                    if let Some(value) = body.get(field) {
                        milestone[field] = value.clone();
                    }
                }
                if let Some(due) = body.get("due_date") {
                    milestone["due_date"] = dated(due);
                }
            }
            answer(StatusCode::OK, milestone.clone())
        }
        _ => status(StatusCode::NOT_FOUND),
    }
}

fn drop_lock(shared: &Shared, issue: &mut Value) {
    if shared.drops_locks.load(Ordering::Relaxed) {
        issue["discussion_locked"] = false.into();
    }
}

/// `text` without the line GitLab ran in it, if it ran one.
fn ran(shared: &Shared, text: &Value) -> Option<String> {
    let mut command = shared.command.lock().unwrap();
    let text = text.as_str()?;
    let line = command.as_deref().filter(|line| text.contains(line))?;
    let left: Vec<&str> = text.lines().filter(|held| !held.contains(line)).collect();
    let left = left.join("\n");
    *command = None;
    Some(left)
}

fn create_issue(shared: &Shared, project: u64, option: &Value, level: u64) -> Response {
    let mut issues = shared.issues.lock().unwrap();
    let held = || issues.iter().filter(|(of, _)| *of == project);
    let numbers: Vec<u64> = held()
        .map(|(_, issue)| issue["iid"].as_u64().unwrap())
        .collect();
    let given = |field: &str| option.get(field).filter(|_| level >= OWNER);
    let next = numbers.iter().max().map_or(1, |highest| highest + 1);
    let iid = given("iid").map_or(next, |iid| iid.as_u64().unwrap());
    if numbers.contains(&iid) {
        return answer(
            StatusCode::CONFLICT,
            json!({ "message": "Duplicated issue" }),
        );
    }
    let mut issue = json!({
        "id": 301 + issues.len(),
        "iid": iid,
        "title": option["title"],
        "description": option.get("description"),
        "state": "opened",
        "labels": [],
        "milestone": null,
        "discussion_locked": option.get("discussion_locked"),
        "created_at": given("created_at").unwrap_or(&json!("2026-12-23T08:00:00.000Z")),
    });
    set_collections(shared, project, &mut issue, option);
    if let Some(left) = ran(shared, &issue["description"]) {
        issue["description"] = left.into();
        issue["state"] = "closed".into();
    }
    drop_lock(shared, &mut issue);
    issues.push((project, issue.clone()));
    answer(StatusCode::CREATED, issue)
}

fn on_project(
    root: &Path,
    project: &mut Value,
    method: &Method,
    rest: &[&str],
    body: &Value,
) -> Response {
    let repository = root.join(format!(
        "replicas/{}.git",
        project["path"].as_str().unwrap()
    ));
    let protection = |branch: &str| {
        let force = takes_force(&repository.join("protected").join(branch));
        json!({ "name": branch, "allow_force_push": force })
    };
    let protect = |branch: &str| {
        let force = body["allow_force_push"].as_bool().unwrap().to_string();
        std::fs::write(repository.join("protected").join(branch), force).unwrap();
    };
    match (method, rest) {
        (&Method::GET, []) => answer(StatusCode::OK, project.clone()),
        (&Method::PUT, []) => {
            if let Some(branch) = body["default_branch"].as_str() {
                sh(
                    &repository,
                    &format!(
                        "git rev-parse -q --verify refs/heads/{branch} >&2
                         git symbolic-ref HEAD refs/heads/{branch}"
                    ),
                );
            }
            for (key, value) in body.as_object().unwrap() {
                project[key] = value.clone();
            }
            answer(StatusCode::OK, project.clone())
        }
        (&Method::POST, ["protected_branches"]) => {
            let branch = body["name"].as_str().unwrap();
            if repository.join("protected").join(branch).exists() {
                return status(StatusCode::CONFLICT);
            }
            protect(branch);
            answer(StatusCode::CREATED, protection(branch))
        }
        (_, ["protected_branches", branch]) => {
            let file = repository.join("protected").join(branch);
            if !file.exists() {
                return status(StatusCode::NOT_FOUND);
            }
            match *method {
                Method::DELETE => {
                    std::fs::remove_file(file).unwrap();
                    return status(StatusCode::NO_CONTENT);
                }
                Method::PATCH => protect(branch),
                _ => {}
            }
            answer(StatusCode::OK, protection(branch))
        }
        (&Method::PUT, ["integrations", "custom-issue-tracker"]) => {
            project["issue_tracker"] = body.clone();
            answer(StatusCode::OK, json!({ "slug": "custom-issue-tracker" }))
        }
        _ => status(StatusCode::NOT_FOUND),
    }
}
