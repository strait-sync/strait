// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The kit's subject with no network (KIT-2): the example connector, and the fake forge it
//! targets as a [`Stage`] acts on it. A connector's author writes the same of their forge.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use jiff::{SignedDuration, Timestamp};
use serde::de::DeserializeOwned;
use strait_fake_forge::{FakeForge, Forge, WORKFLOWS, api, numbering_manifest, pins};
use strait_kit::{
    Change, Fetched, KnownAccount, Made, Page, Party, Personal, Push, Runs, Stage, StageError,
    Staged, Subject, Traffic, shown,
};
use strait_sdk::model::{MilestoneState, Visibility};
use strait_sdk::pins::{Pins, Routes, Template};
use strait_sdk::protocol::{Namespace, NamespaceKind, ReplicaKey, RepositoryPath};
use strait_sdk::testing::looped;
use strait_sdk::transport::{Bucket, HttpService, TransportError};
use strait_sdk::{Connector, ConnectorContext};
use tower::ServiceExt;
use tower::util::BoxCloneSyncService;

pub const ORGANIZATION: &str = "kit";
pub const USER: &str = "kit-user";
/// The credentials, which no report may hold.
pub const TOKENS: [&str; 4] = [
    "fake-SENTINEL-bot-token",
    "fake-SENTINEL-member-token",
    "fake-SENTINEL-user-token",
    "fake-SENTINEL-user-other-token",
];

/// Which of the two connectors of the fake forge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavour {
    /// [`FakeForge::new`]: a forge that gives a copy its own number and date.
    Plain,
    /// [`FakeForge::numbering`]: one whose owners set both.
    Numbering,
}

/// How the kit drives the connector (KIT-1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Driven {
    InProcess,
    OverTheWire,
}

/// A fake forge set up for the kit, as an instance is once (KIT-6 to KIT-11).
#[derive(Clone)]
pub struct Fake {
    pub forge: Forge,
    /// How far the forge's clock is ahead of this one.
    ahead: Arc<Mutex<SignedDuration>>,
    unreadable: ReplicaKey,
    late: Arc<Late>,
    _dir: Arc<tempfile::TempDir>,
}

/// A forge that doesn't show at once what it made, as GitLab.com (KIT-17).
#[derive(Default)]
struct Late {
    /// How many times each kind of object of a repository of the kit's, and the repository,
    /// answers `404` before it is served.
    unseen: AtomicU32,
    /// Whether its stage says so.
    told: AtomicBool,
    /// How many times each was asked for, by its path with no number in it.
    asked: Mutex<BTreeMap<String, u32>>,
    /// How many times the kit asked whether to ask again.
    waits: AtomicU32,
}

impl Late {
    fn hides(&self, path: &str) -> bool {
        let unseen = self.unseen.load(Ordering::Relaxed);
        if unseen == 0 || !path.starts_with("/api/repositories/kit") || path.contains("/releases") {
            return false;
        }
        let kind = path.split('/').map(|word| match word.parse::<u64>() {
            Ok(_) => "{}",
            Err(_) => word,
        });
        let mut asked = self.asked.lock().unwrap();
        let asked = asked.entry(kind.collect::<Vec<_>>().join("/")).or_default();
        *asked = asked.saturating_add(1);
        *asked <= unseen
    }
}

impl Fake {
    pub fn new() -> Fake {
        let dir = tempfile::tempdir().unwrap();
        let ahead = Arc::new(Mutex::new(SignedDuration::ZERO));
        let clock = ahead.clone();
        let now = move || Timestamp::now() + *clock.lock().unwrap();
        let forge = Forge::new(dir.path(), now);
        for organization in [ORGANIZATION, "kit-second", "kit-scratch"] {
            forge.organization(organization);
        }
        for (login, token) in ["kit-bot", "kit-member", USER].into_iter().zip(TOKENS) {
            forge.user(login, token);
        }
        forge.token(USER, TOKENS[3]);
        for organization in [ORGANIZATION, "kit-second", "kit-scratch"] {
            forge.set_owner(organization, "kit-bot", true);
        }
        forge.set_can_create(ORGANIZATION, "kit-member", false);
        forge.set_token_expiry(
            TOKENS[1],
            Some(Timestamp::now() + SignedDuration::from_hours(24)),
        );
        forge.set_version(Some("5.2.0"));
        forge.set_tier_for_owners(Some(api::SCOPING_TIER));
        forge.set_title_limit(Some(pins::TITLE_LIMIT));
        forge.set_commands(true);
        forge.set_repository_limit(USER, Some(3));
        forge.organization("elsewhere");
        forge.repository("elsewhere", "shared");
        forge.collaborate(USER, "elsewhere", "shared");
        forge.repository("elsewhere", "hidden");
        forge.set_access("elsewhere", "hidden", false);
        let hidden = forge.get("elsewhere", "hidden").unwrap();
        Fake {
            unreadable: ReplicaKey {
                key: hidden.id.to_string(),
                path: path("elsewhere", "hidden"),
            },
            forge,
            ahead,
            late: Arc::default(),
            _dir: Arc::new(dir),
        }
    }

    /// Has the forge answer `404` the first `times` it is asked for a repository of the kit's,
    /// and for each kind of object in it. Releases are shown at once: the example connector
    /// doesn't leave one's create unfinished.
    pub fn show_late(&self, times: u32) {
        self.show_late_untold(times);
        self.late.told.store(true, Ordering::Relaxed);
    }

    /// The same, of a forge whose stage says it shows at once what it makes.
    pub fn show_late_untold(&self, times: u32) {
        self.late.unseen.store(times, Ordering::Relaxed);
    }

    /// How many times the kit asked whether to ask again.
    pub fn waits(&self) -> u32 {
        self.late.waits.load(Ordering::Relaxed)
    }

    /// The forge as whoever holds `token` reaches it.
    fn transport(&self, token: &str) -> HttpService {
        let (forge, late) = (self.forge.transport(token), self.late.clone());
        BoxCloneSyncService::new(tower::service_fn(move |request: Request<Bytes>| {
            let (forge, late) = (forge.clone(), late.clone());
            async move {
                if late.hides(request.uri().path()) {
                    let answer = Response::builder().status(StatusCode::NOT_FOUND);
                    return Ok::<_, TransportError>(answer.body(Bytes::new()).unwrap());
                }
                forge.oneshot(request).await
            }
        }))
    }

    /// What the kit runs on.
    pub fn subject(&self, flavour: Flavour, driven: Driven) -> Subject {
        // One on each kind of database, as Forgejo: one that holds a column to its length, and
        // one that doesn't.
        let column = (flavour == Flavour::Plain).then_some(pins::COLUMN_LIMIT);
        self.forge.set_column_limit(column);
        let pins = match flavour {
            Flavour::Plain => pins::pins(),
            Flavour::Numbering => pins::numbering_pins(),
        };
        self.pinned(pins, flavour, driven)
    }

    /// The connector with one credential, its requests held to `routes`.
    pub fn party(&self, token: &str, routes: Routes, flavour: Flavour, driven: Driven) -> Party {
        let traffic = Traffic::new(routes, [self.forge.url().clone()]);
        let context = ConnectorContext {
            instance: "fake".into(),
            url: self.forge.url().clone(),
            credential: "kit".into(),
            credential_kind: "token".into(),
            engine: Default::default(),
            transport: traffic.record(self.transport(token)),
        };
        Party::new(connector(flavour, driven, context), traffic)
    }

    /// The same, of a connector that pins `pins`.
    pub fn pinned(&self, pins: Pins, flavour: Flavour, driven: Driven) -> Subject {
        let party = |token: &str| self.party(token, pins.routes, flavour, driven);
        Subject {
            pins,
            source: true,
            destination: true,
            main: party(TOKENS[0]).with_role("Owner"),
            namespace: namespace(NamespaceKind::Organization, ORGANIZATION),
            second: Some(namespace(NamespaceKind::Organization, "kit-second")),
            scratch: Some("kit-scratch".into()),
            others: vec![party(TOKENS[1]).with_role("Member").expiring()],
            personal: Some(Personal {
                party: party(TOKENS[2]),
                others: vec![party(TOKENS[3])],
                namespace: namespace(NamespaceKind::User, USER),
                limit: Some(3),
            }),
            unreadable: Some(self.unreadable.clone()),
            stage: Arc::new(self.clone()),
        }
    }

    /// Asks the forge for something as a script with a token would, or with one of no one's.
    async fn ask(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Vec<u8>,
    ) -> Staged<(u16, Bytes)> {
        let url = self.forge.url().join(path).expect("a path");
        let request = Request::builder()
            .method(method)
            .uri(url.as_str())
            .header("content-type", "application/json")
            .extension(Bucket("api"))
            .body(Bytes::from(body))
            .expect("a request");
        let answered = self.transport(token).oneshot(request).await;
        let answered = answered.map_err(|_| StageError::Failed("a request", 0))?;
        Ok((answered.status().as_u16(), answered.into_body()))
    }

    async fn get<T: DeserializeOwned>(&self, what: &'static str, path: &str) -> Staged<T> {
        let ask = || self.ask(TOKENS[0], Method::GET, path, Vec::new());
        let unseen = |answered: &Staged<(u16, Bytes)>| matches!(answered, Ok((404, _)));
        let answered = shown(self, what, unseen, ask).await?;
        let failed = StageError::Failed(what, answered.0);
        serde_json::from_slice(&answered.1).map_err(|_| failed)
    }
}

fn connector(flavour: Flavour, driven: Driven, context: ConnectorContext) -> Arc<dyn Connector> {
    let started = move |context| -> Arc<dyn Connector> {
        match flavour {
            Flavour::Plain => Arc::new(FakeForge::new(context)),
            Flavour::Numbering => Arc::new(FakeForge::numbering(context)),
        }
    };
    let manifest = match flavour {
        Flavour::Plain => strait_fake_forge::manifest(),
        Flavour::Numbering => numbering_manifest(),
    };
    match driven {
        Driven::InProcess => started(context),
        Driven::OverTheWire => looped(manifest, started).connector(context),
    }
}

fn namespace(kind: NamespaceKind, login: &str) -> Namespace {
    Namespace {
        kind,
        login: login.into(),
    }
}

fn path(owner: &str, name: &str) -> RepositoryPath {
    RepositoryPath {
        owner: owner.into(),
        name: name.into(),
    }
}

/// Commits `push` in a clone of its own and pushes it over what the bare repository holds.
fn push_to(bare: &Path, push: &Push<'_>) {
    let work = tempfile::tempdir().unwrap();
    let git = |args: &[&str], at: Option<Timestamp>| {
        let mut git = Command::new("git");
        let date = at.map(|at| format!("{} +0000", at.as_second()));
        for (role, name) in [("AUTHOR", "Kit"), ("COMMITTER", "Kit")] {
            git.env(format!("GIT_{role}_NAME"), name);
            git.env(format!("GIT_{role}_EMAIL"), "kit@example.invalid");
            if let Some(date) = &date {
                git.env(format!("GIT_{role}_DATE"), date);
            }
        }
        git.env("GIT_CONFIG_NOSYSTEM", "1");
        git.env("GIT_CONFIG_GLOBAL", "/dev/null");
        let output = git.current_dir(work.path()).args(args).output().unwrap();
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "git {args:?}: {said}");
    };
    git(&["init", "--quiet", "--initial-branch", "main"], None);
    for (name, content) in push.files {
        let file = work.path().join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    git(&["add", "--all"], None);
    git(
        &["commit", "--quiet", "--message", "Kit"],
        push.committed_at,
    );
    if let Some(tag) = push.tag {
        match tag.tagged_at {
            Some(at) => git(
                &["tag", "--annotate", "--message", "Kit", tag.name],
                Some(at),
            ),
            None => git(&["tag", tag.name], None),
        }
    }
    let bare = bare.to_str().unwrap();
    git(
        &["push", "--quiet", "--force", "--tags", bare, "main"],
        None,
    );
}

#[async_trait]
impl Stage for Fake {
    async fn repositories(&self, namespace: &str) -> Staged<Vec<String>> {
        Ok(self.forge.repositories_of(namespace))
    }

    async fn delete_repository(&self, repository: &RepositoryPath) -> Staged<()> {
        self.forge.delete(&repository.owner, &repository.name);
        Ok(())
    }

    async fn delete_issues(&self, repository: &RepositoryPath) -> Staged<()> {
        let (owner, name) = (&repository.owner, &repository.name);
        for issue in self.forge.issues(owner, name) {
            self.forge.delete_issue(owner, name, issue.number);
        }
        Ok(())
    }

    /// The forge's dates have a second's resolution.
    async fn settle(&self) {
        *self.ahead.lock().unwrap() += SignedDuration::from_secs(2);
    }

    /// Longer than any connector takes to find each path an operation asks for.
    async fn shows_late(&self, _what: &'static str, asked: u32) -> bool {
        self.late.waits.fetch_add(1, Ordering::Relaxed);
        self.late.told.load(Ordering::Relaxed) && asked < 20
    }

    async fn create_repository(&self, repository: &RepositoryPath) -> Staged<Made> {
        let (owner, name) = (&repository.owner, &repository.name);
        self.forge.repository(owner, name);
        let push = Push {
            files: &[("README.md", "Kit\n")],
            ..Push::default()
        };
        self.push(repository, push).await?;
        let made = self.forge.get(owner, name);
        let made = made.ok_or(StageError::Failed("a repository's create", 404))?;
        Ok(Made {
            key: made.id.to_string(),
            number: None,
        })
    }

    async fn push(&self, repository: &RepositoryPath, push: Push<'_>) -> Staged<()> {
        let (owner, name) = (&repository.owner, &repository.name);
        push_to(&self.forge.path(owner, name), &push);
        self.forge.pushed(owner, name);
        Ok(())
    }

    async fn change(&self, repository: &RepositoryPath, change: Change<'_>) -> Staged<Made> {
        let (forge, owner, name) = (&self.forge, &repository.owner[..], &repository.name[..]);
        let numbered = |repository: &str, number: u64| {
            let issues = forge.issues(owner, repository);
            let issue = issues.iter().find(|issue| issue.number == number);
            Made {
                key: issue.expect("it was just made").id.to_string(),
                number: Some(number),
            }
        };
        let keyed = |id: u64| Made {
            key: id.to_string(),
            number: None,
        };
        let related = |number| (owner, name, number);
        Ok(match change {
            Change::OpenIssue { title, body } => {
                let number = forge.open_issue(owner, name, USER, title, Some(body));
                numbered(name, number)
            }
            Change::EditIssue { number, title } => {
                forge.edit_issue(owner, name, number, |issue| issue.title = title.into());
                Made::default()
            }
            Change::Comment { number, body } => {
                keyed(forge.comment(owner, name, number, USER, body))
            }
            Change::CreateLabel { name: label } => {
                keyed(forge.create_label(owner, name, label, "#1d76db"))
            }
            Change::CreateMilestone { title, due } => {
                let id = forge.create_milestone(owner, name, title);
                forge.edit_milestone(owner, name, id, |milestone| {
                    milestone.due = due;
                    milestone.state = MilestoneState::Open;
                });
                keyed(id)
            }
            Change::CreateRelease { tag } => keyed(forge.create_release(owner, name, USER, tag)),
            Change::AddAsset {
                release,
                file,
                content,
            } => {
                let release = release.parse().expect("the stage's own key");
                keyed(forge.add_asset(owner, name, release, file, content))
            }
            Change::Relate { kind, from, to } => {
                forge.relate(kind, related(from), related(to));
                Made::default()
            }
            Change::Attach {
                number,
                file,
                content,
            } => {
                let url = forge.attach(file, content);
                let body = format!("What a person sees: ![kit]({url})");
                keyed(forge.comment(owner, name, number, USER, &body))
            }
            Change::Rename { to } => {
                forge.rename(owner, name, to);
                Made::default()
            }
            Change::Archive => {
                forge.update_repository(owner, name, |repository| repository.archived = true);
                Made::default()
            }
            Change::MakePrivate => {
                forge.update_repository(owner, name, |repository| {
                    repository.visibility = Visibility::Private;
                });
                Made::default()
            }
            Change::TransferIssue { number, to } => {
                let number = forge.transfer_issue(owner, name, number, to);
                numbered(to, number)
            }
            Change::DeleteIssue { number } => {
                forge.delete_issue(owner, name, number);
                Made::default()
            }
            Change::Transfer { to } => {
                forge.transfer(owner, name, to);
                Made::default()
            }
        })
    }

    async fn fetch(&self, url: &str, with_credential: bool) -> Staged<Fetched> {
        let token = if with_credential { TOKENS[0] } else { "" };
        let answered = self.ask(token, Method::GET, url, Vec::new()).await?;
        let (status, content) = answered;
        Ok(Fetched { status, content })
    }

    async fn asset_link(
        &self,
        repository: &RepositoryPath,
        tag: &str,
        name: &str,
    ) -> Staged<String> {
        let RepositoryPath { owner, name: of } = repository;
        let mut url = self.forge.url().clone();
        url.set_path(&format!("/{owner}/{of}/releases/download/{tag}/{name}"));
        Ok(url.into())
    }

    async fn render(&self, repository: &RepositoryPath, text: &str) -> Staged<String> {
        let RepositoryPath { owner, name } = repository;
        let mut url = self.forge.url().clone();
        url.set_path(&format!("/api/repositories/{owner}/{name}/rendered"));
        url.query_pairs_mut().append_pair("text", text);
        let rendered: api::Rendered = self.get("the render endpoint", url.as_str()).await?;
        Ok(rendered.html)
    }

    async fn page(&self, repository: &RepositoryPath, number: u64) -> Staged<Page> {
        let RepositoryPath { owner, name } = repository;
        let page = format!("/api/repositories/{owner}/{name}/issues/{number}/rendered");
        let page: api::RenderedIssue = self.get("an issue's page", &page).await?;
        Ok(Page {
            title: page.title,
            body: page.body,
        })
    }

    async fn labels(&self, repository: &RepositoryPath) -> Staged<Vec<String>> {
        let labels = self.forge.labels(&repository.owner, &repository.name);
        Ok(labels.into_iter().map(|label| label.name).collect())
    }

    async fn keeps_topic(&self, repository: &RepositoryPath, topic: &str) -> Staged<bool> {
        let RepositoryPath { owner, name } = repository;
        let edit = api::EditRepository {
            topics: Some(vec![topic.into()]),
            ..Default::default()
        };
        let url = format!("/api/repositories/{owner}/{name}");
        let edit = serde_json::to_vec(&edit).unwrap();
        self.ask(TOKENS[0], Method::PATCH, &url, edit).await?;
        let kept = self.forge.get(owner, name).expect("a repository");
        Ok(kept.topics == [topic])
    }

    async fn locks_without_reason(&self, repository: &RepositoryPath, number: u64) -> Staged<bool> {
        let RepositoryPath { owner, name } = repository;
        let url = format!("/api/repositories/{owner}/{name}/issues/{number}/lock");
        let lock = serde_json::to_vec(&api::Lock { reason: None }).unwrap();
        let (status, _) = self.ask(TOKENS[0], Method::PUT, &url, lock).await?;
        Ok((200..300).contains(&status))
    }

    async fn lock_reason(
        &self,
        repository: &RepositoryPath,
        number: u64,
    ) -> Staged<Option<String>> {
        let issues = self.forge.issues(&repository.owner, &repository.name);
        let mut issues = issues.into_iter();
        let issue = issues.find(|issue| issue.number == number);
        Ok(issue.and_then(|issue| issue.lock_reason))
    }

    fn workflow(&self) -> Staged<(&'static str, &'static str)> {
        const FILE: &str = ".forge/workflows/kit.yml";
        assert!(FILE.starts_with(WORKFLOWS));
        Ok((FILE, "on: [push, schedule]\n"))
    }

    async fn runs(&self, repository: &RepositoryPath) -> Staged<Runs> {
        self.forge.run_schedules();
        let RepositoryPath { owner, name } = repository;
        let ran = self.forge.workflow_runs(owner, name);
        Ok(Runs {
            branches: ran.branches,
            tags: ran.tags,
            schedules: ran.schedules,
        })
    }

    async fn accounts(&self) -> Staged<Vec<KnownAccount>> {
        let known = [USER, ORGANIZATION, "kit-bot"].map(|login| KnownAccount {
            id: self.forge.id(login),
            login: login.into(),
        });
        Ok(known.into())
    }

    async fn collaboration(&self) -> Staged<Made> {
        let shared = self.forge.get("elsewhere", "shared").unwrap();
        Ok(Made {
            key: shared.id.to_string(),
            number: None,
        })
    }

    fn deprecated(&self) -> Staged<Template> {
        Ok(DEPRECATED)
    }
}

/// The route the forge announces the end of, in the runs that have it do so.
pub const DEPRECATED: Template = Template::new("GET", "/api/limits");
