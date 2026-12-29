// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! One run: what an earlier one left deleted, then every case, then what this one made (KIT-16).

use std::collections::BTreeSet;

use strait_sdk::protocol::RepositoryPath;
use strait_sdk::techniques::SCRATCH;

use crate::cases::{self, CaseId};
use crate::report::{Fact, Reason, Recorded, Report, shown_version};
use crate::stage::StageError;
use crate::subject::Subject;

/// What every repository of the kit is named after, on any instance.
pub const PREFIX: &str = "strait-kit-";

/// Whether `run` can name a run, and so be in a repository's name on any forge: lowercase
/// letters and digits.
pub fn names_a_run(run: &str) -> bool {
    let mut bytes = run.bytes();
    !run.is_empty() && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

/// Runs every case on `subject`. The repositories it makes are named after [`PREFIX`] and
/// `run`, which no other run of the kit there is given: a few letters and digits.
///
/// # Panics
///
/// Where `run` isn't one that [`names_a_run`].
pub async fn run(subject: &Subject, run: &str) -> Report {
    assert!(
        names_a_run(run),
        "a run is named in lowercase letters and digits"
    );
    let manifest = subject.main.connector.manifest();
    let (left_by_earlier_runs, before) = clean(subject, PREFIX).await;
    let world = cases::World::new(subject, format!("{PREFIX}{run}-"));
    world.begin().await;
    let mut reports = Vec::new();
    for case in CaseId::ALL {
        reports.push(world.case(case).await);
    }
    reports.sort_by_key(|report| report.case);
    let (_, after) = clean(subject, &world.prefix).await;
    let version = world.version();
    let line = version.as_deref().zip(subject.pins.line);
    let line = line.and_then(|(version, line)| line(version));
    let techniques = world.proofs();
    let recorded = line
        .as_deref()
        .and_then(shown_version)
        .map(|line| Recorded {
            connector: manifest.id.clone(),
            line,
            renders_as_stored: world.renders_as_stored(),
            techniques,
        });
    Report {
        connector: manifest.id,
        connector_version: manifest.version,
        version: version.as_deref().and_then(shown_version),
        cases: reports,
        announced: world.announced(),
        recorded: recorded.filter(|recorded| !recorded.techniques.is_empty()),
        left_by_earlier_runs,
        cleaning: before.or(after),
    }
}

/// Deletes every repository of the kit's namespaces whose name starts with `prefix`, and no
/// other: how many there were, and what kept one from going. The one name a case takes without
/// the prefix, it deletes itself (KIT-C12). The repository connectors prove their techniques in
/// is under a name of theirs, and a forge may keep a deleted one's path for days: it stays, and
/// the issues in it go.
async fn clean(subject: &Subject, prefix: &str) -> (usize, Option<Reason>) {
    let personal = subject.personal.as_ref();
    let namespaces = [Some(&subject.namespace), subject.second.as_ref()]
        .into_iter()
        .chain([personal.map(|personal| &personal.namespace)])
        .flatten()
        .map(|namespace| namespace.login.as_str());
    let logins: BTreeSet<&str> = namespaces.chain(subject.scratch.as_deref()).collect();
    let (mut deleted, mut kept) = (0, None);
    for login in logins {
        let held = match subject.stage.repositories(login).await {
            Ok(held) => held,
            Err(error) => {
                kept = Some(uncleaned(error));
                continue;
            }
        };
        let at = |name| RepositoryPath {
            owner: login.to_string(),
            name,
        };
        let proofs = subject.scratch.as_deref() == Some(login);
        if proofs && held.iter().any(|name| name == SCRATCH) {
            let emptied = subject.stage.delete_issues(&at(SCRATCH.into())).await;
            kept = emptied.err().map(uncleaned).or(kept);
        }
        for name in held.into_iter().filter(|name| name.starts_with(prefix)) {
            let repository = at(name);
            match subject.stage.delete_repository(&repository).await {
                Ok(()) => deleted += 1,
                Err(error) => kept = Some(uncleaned(error)),
            }
        }
    }
    (deleted, kept)
}

fn uncleaned(error: StageError) -> Reason {
    match error {
        StageError::Unsupported(what) => Reason::new("nothing does it").with(Fact::Word(what)),
        StageError::Failed(what, status) => Reason::new("a request failed")
            .with(Fact::Word(what))
            .with(Fact::Status(status)),
    }
}
