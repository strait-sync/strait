// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What CI gives the kit's tokens to (KIT-A3): every workflow of the repository is read, and
//! each job's `if` evaluated on the events GitHub sends.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use saphyr::{LoadableYamlNode, Yaml};

const ENVIRONMENT: &str = "kit-live";
const LABEL: &str = "kit-live";
const REPOSITORY: &str = "strait-sync/strait";

/// Every workflow, by its file's name.
fn workflows() -> BTreeMap<String, String> {
    let at = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows");
    let files = std::fs::read_dir(at).unwrap().map(|file| file.unwrap());
    files
        .map(|file| {
            let text = std::fs::read_to_string(file.path()).unwrap();
            (file.file_name().into_string().unwrap(), text)
        })
        .collect()
}

/// One job of one workflow.
struct Job<'a> {
    file: &'a str,
    /// The events that trigger the workflow, with the types it is narrowed to.
    on: BTreeMap<String, Vec<String>>,
    job: Yaml<'a>,
}

fn jobs(workflows: &BTreeMap<String, String>) -> Vec<Job<'_>> {
    let mut found = Vec::new();
    for (file, text) in workflows {
        let read = Yaml::load_from_str(text).unwrap().remove(0);
        let triggers = read["on"].as_mapping().expect("`on` is a mapping");
        let on: BTreeMap<_, _> = triggers
            .iter()
            .map(|(event, narrowed)| {
                let types = narrowed.as_mapping_get("types");
                let types = types.and_then(Yaml::as_vec).into_iter().flatten();
                let types = types.map(|one| one.as_str().unwrap().to_string());
                (event.as_str().unwrap().to_string(), types.collect())
            })
            .collect();
        for (_, job) in read["jobs"].as_mapping().unwrap() {
            found.push(Job {
                file,
                on: on.clone(),
                job: job.clone(),
            });
        }
    }
    found
}

impl Job<'_> {
    fn text(&self) -> String {
        format!("{:?}", self.job)
    }

    /// Whether it is handed the kit's environment, or names a secret of it.
    fn holds_secrets(&self) -> bool {
        self.in_environment() || self.text().contains("secrets.KIT_")
    }

    fn in_environment(&self) -> bool {
        self.job
            .as_mapping_get("environment")
            .is_some_and(|name| name.as_str() == Some(ENVIRONMENT))
    }

    /// Whether `event` starts it.
    fn runs_on(&self, event: &Event) -> bool {
        let Some(types) = self.on.get(event.name) else {
            return false;
        };
        // Those GitHub takes for a pull request that names none.
        let by_default = ["opened", "synchronize", "reopened"];
        let wanted = match types.is_empty() {
            true => by_default.contains(&event.action),
            false => types.iter().any(|one| one == event.action),
        };
        let narrowed = event.name.starts_with("pull_request");
        if narrowed && !wanted {
            return false;
        }
        match self.job.as_mapping_get("if").and_then(Yaml::as_str) {
            Some(condition) => holds(condition, event),
            None => true,
        }
    }

    fn step(&self, holding: &str) -> String {
        let steps = self.job["steps"].as_vec().unwrap().iter();
        let runs = steps.filter_map(|step| step.as_mapping_get("run")?.as_str());
        runs.filter(|run| run.contains(holding)).collect()
    }
}

/// What runs the kit on GitHub.com and GitLab.com, and on the forges the run starts itself.
const HOSTED: &str = "strait-kit-live\" run";
const SELF_MANAGED: &str = "crates/strait-kit-live/forges/run.sh";

fn hosted<'a>(jobs: &'a [Job<'a>]) -> &'a Job<'a> {
    running(jobs, HOSTED)
}

fn self_managed<'a>(jobs: &'a [Job<'a>]) -> &'a Job<'a> {
    running(jobs, SELF_MANAGED)
}

fn running<'a>(jobs: &'a [Job<'a>], command: &str) -> &'a Job<'a> {
    let mut found = jobs.iter().filter(|job| !job.step(command).is_empty());
    let job = found.next().expect("a job runs it");
    assert!(found.next().is_none(), "one job alone runs it");
    job
}

/// An event as GitHub sends it.
#[derive(Clone, Copy)]
struct Event {
    name: &'static str,
    action: &'static str,
    /// The repository the workflow runs in, and the one a pull request's branch is in.
    repository: &'static str,
    head: &'static str,
    git_ref: &'static str,
    /// The label just added, and those the pull request has.
    added: &'static str,
    labels: &'static [&'static str],
}

const NIGHT: Event = Event {
    name: "schedule",
    action: "",
    repository: REPOSITORY,
    head: "",
    git_ref: "refs/heads/main",
    added: "",
    labels: &[],
};

const LABELLED: Event = Event {
    name: "pull_request",
    action: "labeled",
    head: REPOSITORY,
    git_ref: "refs/pull/1/merge",
    added: LABEL,
    labels: &[LABEL],
    ..NIGHT
};

const PUSHED: Event = Event {
    action: "synchronize",
    added: "",
    ..LABELLED
};

impl Event {
    fn value(&self, name: &str) -> &'static str {
        match name {
            "github.event_name" => self.name,
            "github.repository" => self.repository,
            "github.ref" => self.git_ref,
            "github.event.label.name" => self.added,
            "github.event.pull_request.head.repo.full_name" => self.head,
            other => panic!("the test knows no {other}"),
        }
    }
}

/// Evaluates an `if`: comparisons, `contains` of a label, `&&`, `||` and parentheses.
fn holds(condition: &str, event: &Event) -> bool {
    let condition = condition.trim();
    if let Some((left, right)) = apart(condition, "||") {
        return holds(left, event) || holds(right, event);
    }
    if let Some((left, right)) = apart(condition, "&&") {
        return holds(left, event) && holds(right, event);
    }
    let within = condition.strip_prefix('(');
    if let Some(within) = within.and_then(|rest| rest.strip_suffix(')')) {
        return holds(within, event);
    }
    let labels = "contains(github.event.pull_request.labels.*.name, '";
    if let Some(label) = condition.strip_prefix(labels) {
        let label = label.strip_suffix("')").unwrap();
        return event.labels.contains(&label);
    }
    let value = |side: &str| {
        let side = side.trim();
        let quoted = side.strip_prefix('\'');
        match quoted.and_then(|rest| rest.strip_suffix('\'')) {
            Some(literal) => literal.to_string(),
            None => event.value(side).to_string(),
        }
    };
    if let Some((left, right)) = condition.split_once("==") {
        return value(left) == value(right);
    }
    let (left, right) = condition.split_once("!=").expect("a comparison");
    value(left) != value(right)
}

/// Both sides of the first `operator` outside any parenthesis.
fn apart<'a>(condition: &'a str, operator: &str) -> Option<(&'a str, &'a str)> {
    condition.match_indices(operator).find_map(|(at, _)| {
        let before = &condition[..at];
        let outside = before.matches('(').count() == before.matches(')').count();
        outside.then(|| (before, &condition[at + operator.len()..]))
    })
}

/// Every pull request event there is, from a fork, with every label the kit knows.
fn from_a_fork() -> Vec<Event> {
    let mut events = Vec::new();
    for name in ["pull_request", "pull_request_target"] {
        for action in ["opened", "synchronize", "reopened", "labeled"] {
            events.push(Event {
                name,
                action,
                head: "someone/strait",
                ..LABELLED
            });
        }
    }
    events
}

#[test]
fn a_pull_request_from_a_fork_reaches_nothing_of_the_kit_s() {
    let workflows = workflows();
    let jobs = jobs(&workflows);
    let holding: Vec<_> = jobs.iter().filter(|job| job.holds_secrets()).collect();
    assert!(!holding.is_empty(), "the live job is one");
    for job in holding {
        for event in from_a_fork() {
            let (name, action) = (event.name, event.action);
            assert!(!job.runs_on(&event), "{} on {name} {action}", job.file);
        }
    }
    // What runs with the repository's own token on a fork's behalf runs nothing of the fork's.
    for job in jobs
        .iter()
        .filter(|job| job.on.contains_key("pull_request_target"))
    {
        assert!(!job.text().contains("checkout"), "{}", job.file);
    }
}

#[test]
fn the_live_jobs_run_nightly_on_main_and_where_a_maintainer_adds_the_label() {
    let workflows = workflows();
    let others = [
        Event {
            git_ref: "refs/heads/other",
            ..NIGHT
        },
        Event {
            repository: "someone/strait",
            ..NIGHT
        },
        // The label is there already, and another is added.
        Event {
            added: "bug",
            ..LABELLED
        },
        // A push, even one that comes before the label is dropped.
        PUSHED,
        Event {
            action: "opened",
            ..PUSHED
        },
        Event {
            action: "reopened",
            ..PUSHED
        },
        Event {
            name: "push",
            ..NIGHT
        },
    ];
    let jobs = jobs(&workflows);
    for live in [hosted(&jobs), self_managed(&jobs)] {
        assert!(live.in_environment());
        assert!(live.runs_on(&NIGHT));
        assert!(live.runs_on(&LABELLED));
        for event in &others {
            let (name, action) = (event.name, event.action);
            assert!(!live.runs_on(event), "{name} {action}");
        }
    }
    let live = jobs.iter().filter(|job| job.in_environment());
    assert_eq!(live.count(), 2, "no other job is in the environment");
}

/// KIT-12: a forge that doesn't start, or fills its runner, hides nothing of another's results.
#[test]
fn each_self_managed_forge_has_a_runner_of_its_own_and_no_secret() {
    let workflows = workflows();
    let jobs = jobs(&workflows);
    let job = self_managed(&jobs);
    let strategy = &job.job["strategy"];
    let forges = strategy["matrix"]["forge"].as_vec().unwrap().iter();
    let forges: Vec<_> = forges.map(|forge| forge.as_str().unwrap()).collect();
    assert_eq!(forges, ["forgejo", "gitlab"]);
    assert_eq!(strategy["fail-fast"].as_bool(), Some(false));
    assert!(
        !job.text().contains("secrets."),
        "their tokens are the run's"
    );
    // Its forges are its own: it waits for no other run.
    assert!(job.job.as_mapping_get("concurrency").is_none());
}

/// KIT-16: a run deletes what any other left on the forges they share.
#[test]
fn runs_on_the_hosted_forges_never_overlap() {
    let workflows = workflows();
    let jobs = jobs(&workflows);
    let concurrency = &hosted(&jobs).job["concurrency"];
    // Whatever the event, the branch and the run.
    let group = concurrency["group"].as_str().unwrap();
    assert!(!group.contains("${{"), "{group}");
    assert_eq!(concurrency["cancel-in-progress"].as_bool(), Some(false));
}

/// What ran on nothing proves nothing: the step that says so is run as the job's runner would.
#[test]
fn a_run_that_is_told_of_no_instance_fails() {
    let workflows = workflows();
    let jobs = jobs(&workflows);
    let check = hosted(&jobs).step("::error::");
    let run = |instances: &str| {
        let mut bash = Command::new("bash");
        bash.args(["-e", "-o", "pipefail", "-c", &check]);
        bash.env("KIT_INSTANCES", instances).output().unwrap()
    };
    let refused = run("");
    assert!(!refused.status.success());
    let said = String::from_utf8(refused.stdout).unwrap();
    assert!(said.starts_with("::error::"), "{said}");
    assert!(run("[subjects.github]").status.success());
}

#[test]
fn a_push_drops_the_label() {
    let workflows = workflows();
    let jobs = jobs(&workflows);
    let drops = |event: &Event| {
        let run = jobs.iter().filter(|job| job.runs_on(event));
        let delete = format!("--method DELETE \"$LABELS/{LABEL}\"");
        run.filter(|job| !job.step(&delete).is_empty()).count()
    };
    let pushed = Event {
        name: "pull_request_target",
        ..PUSHED
    };
    assert_eq!(drops(&pushed), 1);
    assert_eq!(
        drops(&Event {
            head: "someone/strait",
            ..pushed
        }),
        1
    );
    assert_eq!(
        drops(&Event {
            labels: &["bug"],
            ..pushed
        }),
        0
    );
}

#[test]
fn the_nights_alternate_and_no_plugin_runs() {
    let workflows = workflows();
    let jobs = jobs(&workflows);
    // Which night is which is the runner's own, and so is what it runs: the core connectors,
    // of this workspace (`src/start.rs`).
    let served = "--served-by \"$GITHUB_WORKSPACE/target/debug/strait\" --alternate-nights";
    for run in [
        hosted(&jobs).step(HOSTED),
        self_managed(&jobs).step(SELF_MANAGED),
    ] {
        let nightly = run.split_once("if [ \"$NIGHTLY\" = true ]").unwrap().1;
        assert!(nightly.contains(served), "{run}");
        assert_eq!(run.matches("--served-by").count(), 1);
    }
    for (file, text) in &workflows {
        let serves = text.matches("connector serve").count();
        let named = text.lines().filter(|line| line.contains("connector serve"));
        let commented = named
            .filter(|line| line.trim_start().starts_with('#'))
            .count();
        assert_eq!(serves, commented, "{file} serves a connector itself");
    }
}
