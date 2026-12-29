// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Workflows: a repository whose branch holds a file under [`WORKFLOWS`] runs it at each push
//! and each time its schedule comes round, unless its features are off, as Forgejo's Actions.

use super::{Disagreement, Forge};

/// Where a repository's workflows are.
pub const WORKFLOWS: &str = ".forge/workflows/";

/// How many times the workflows of a repository ran, by what started them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Runs {
    pub branches: u64,
    pub tags: u64,
    pub schedules: u64,
}

/// What starts a workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    Push,
    Schedule,
}

/// The runs of one repository's workflows, and the tags it held at its last push.
#[derive(Debug, Default)]
pub(super) struct Ran {
    runs: Runs,
    tags: String,
}

impl Forge {
    /// How many times a workflow of `owner/name` ran.
    pub fn workflow_runs(&self, owner: &str, name: &str) -> Runs {
        let state = self.state();
        let id = state.repository_id(owner, name);
        state.ran.get(&id).map(|ran| ran.runs).unwrap_or_default()
    }

    /// Lets the schedule of every workflow come round once.
    pub fn run_schedules(&self) {
        let held: Vec<_> = self.state().repositories.keys().cloned().collect();
        for (owner, name) in held {
            self.run_workflows(&owner, &name, Trigger::Schedule);
        }
    }

    /// Runs the workflows a push to `owner/name` starts.
    pub(super) fn run_pushed(&self, owner: &str, name: &str) {
        self.run_workflows(owner, name, Trigger::Push);
    }

    /// Runs the workflows of `owner/name`, if it holds any and may: a push runs them on its
    /// branch, and again on its tags where they aren't those of the last push.
    fn run_workflows(&self, owner: &str, name: &str, trigger: Trigger) {
        let read = |args: &[&str]| {
            let answered = self.git(owner, name, args);
            answered.map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        };
        let files = read(&["ls-tree", "-r", "--name-only", "HEAD"]).unwrap_or_default();
        if !files.lines().any(|file| file.starts_with(WORKFLOWS)) {
            return;
        }
        let tags = read(&["for-each-ref", "refs/tags"]).unwrap_or_default();
        let mut state = self.state();
        let off = state
            .repositories
            .get(&(owner.to_string(), name.to_string()))
            .is_none_or(|repository| repository.features_off);
        let anyway = state.disagrees(Disagreement::WorkflowsRunAnyway)
            || trigger == Trigger::Schedule && state.disagrees(Disagreement::SchedulesRunAnyway);
        let never =
            trigger == Trigger::Schedule && state.disagrees(Disagreement::SchedulesNeverRun);
        if off && !anyway || never {
            return;
        }
        let id = state.repository_id(owner, name);
        let ran = state.ran.entry(id).or_default();
        match trigger {
            Trigger::Schedule => ran.runs.schedules += 1,
            Trigger::Push => {
                ran.runs.branches += 1;
                if !tags.is_empty() && tags != ran.tags {
                    ran.runs.tags += 1;
                }
                ran.tags = tags;
            }
        }
    }
}
