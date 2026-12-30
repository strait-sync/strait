// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What a run killed midway leaves, what the next one makes of it, and what no run touches
//! (KIT-16, KIT-A5).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::fake::{Driven, Fake, Flavour, ORGANIZATION, USER};
use strait_kit::{CaseId, CaseResult, PREFIX, run};
use strait_sdk::pins::RefusedName;
use strait_sdk::techniques::SCRATCH;
use tokio::sync::Notify;

const NAMESPACES: [&str; 4] = [ORGANIZATION, "kit-second", "kit-scratch", USER];

fn held(fake: &Fake, prefix: &str) -> Vec<String> {
    let held = NAMESPACES.map(|namespace| fake.forge.repositories_of(namespace));
    let held = held.into_iter().flatten();
    held.filter(|name| name.starts_with(prefix)).collect()
}

/// Runs the kit until its connectors have made `requests` requests, then drops it: over the
/// wire, where it waits for each, and so can be dropped there.
async fn killed_after(fake: &Fake, name: &str, requests: usize) {
    let (asked, enough) = (AtomicUsize::new(0), Arc::new(Notify::new()));
    let reached = enough.clone();
    fake.forge.on_api_request(move |_, _| {
        if asked.fetch_add(1, Ordering::Relaxed) == requests {
            reached.notify_one();
        }
    });
    let subject = fake.subject(Flavour::Plain, Driven::OverTheWire);
    tokio::select! {
        biased;
        () = enough.notified() => {}
        report = run(&subject, name) => panic!("it ended first: {report}"),
    }
}

#[tokio::test]
async fn a_run_deletes_what_one_killed_midway_left_before_its_own_cases() {
    let fake = Fake::new();
    // Not the kit's, though someone else's: it stays.
    fake.forge.repository(ORGANIZATION, "strait-website");
    // Well before KIT-C12 takes a name without the prefix, at about the 300th: a run killed
    // right then leaves it, and no later one could tell it from someone else's (KIT-16).
    killed_after(&fake, "a5", 150).await;
    let mut others = fake.forge.repositories_of(ORGANIZATION);
    others.retain(|name| !name.starts_with(PREFIX));
    assert_eq!(others, ["strait-website"], "killed too late: in KIT-C12");
    let left = held(&fake, &format!("{PREFIX}a5-"));
    assert!(left.len() > 1, "{left:?}");

    let (forge, at_first) = (fake.clone(), Arc::new(Mutex::new(None)));
    let seen = at_first.clone();
    fake.forge.on_api_request(move |_, _| {
        let mut seen = seen.lock().unwrap();
        seen.get_or_insert_with(|| held(&forge, PREFIX));
    });
    let subject = fake.subject(Flavour::Plain, Driven::InProcess);
    let report = run(&subject, "a6").await;

    let before_its_cases = at_first.lock().unwrap().take();
    assert_eq!(before_its_cases, Some(Vec::new()), "deleted first");
    assert_eq!(report.left_by_earlier_runs, left.len(), "{report}");
    let line = format!("deleted {} repositories an earlier run left", left.len());
    assert!(report.to_string().contains(&line), "{report}");
    assert_eq!(held(&fake, PREFIX), Vec::<String>::new(), "nor its own");
    assert_eq!(fake.forge.repositories_of(ORGANIZATION), ["strait-website"]);
}

/// The repository a connector proves its techniques in is the connector's to name (NEU-19): it
/// stays, and the issues in it go.
#[tokio::test]
async fn a_run_leaves_no_issue_in_the_scratch_repository() {
    let fake = Fake::new();
    let (owner, name) = ("kit-scratch", SCRATCH);
    fake.forge.repository(owner, name);
    fake.forge
        .open_issue(owner, name, "kit-bot", "A killed run's proof", None);
    let written = Arc::new(AtomicUsize::new(0));
    let (seen, forge) = (written.clone(), fake.forge.clone());
    fake.forge.on_api_request(move |_, _| {
        let held = forge.issues("kit-scratch", SCRATCH).len();
        seen.fetch_max(held, Ordering::Relaxed);
    });
    let subject = fake.subject(Flavour::Numbering, Driven::InProcess);
    let report = run(&subject, "a8").await;
    assert_eq!(report.cleaning, None, "{report}");
    let at_most = written.load(Ordering::Relaxed);
    assert_eq!(at_most, 1, "the earlier one goes before the run's own");
    assert_eq!(fake.forge.repositories_of(owner), [SCRATCH], "it stays");
    assert_eq!(fake.forge.issues(owner, name).len(), 0);
}

/// KIT-C12 takes a name that no prefix can be on: its path is the run's only where it made it.
#[tokio::test]
async fn a_repository_at_a_derived_path_is_the_runs_only_where_it_made_it() {
    let mut pins = strait_fake_forge::pins::pins();
    pins.refused_names = &[
        RefusedName::Whole("website.git"),
        RefusedName::Ending(".git"),
    ];
    for theirs in [&["website-git", ".github"][..], &[]] {
        let fake = Fake::new();
        for name in theirs {
            fake.forge.repository(ORGANIZATION, name);
        }
        let subject = fake.pinned(pins, Flavour::Plain, Driven::InProcess);
        let report = run(&subject, "a7").await;
        let case = report.case(CaseId::new(12)).unwrap();
        assert_eq!(case.result(), CaseResult::Pass, "{report}");
        let mut left = fake.forge.repositories_of(ORGANIZATION);
        left.sort_by_key(|name| name.starts_with('.'));
        assert_eq!(left, theirs, "{report}");
    }
}
