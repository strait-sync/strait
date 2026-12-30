// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A pass cut short at each of its writes to the destination, before the forge takes it or
//! after, and the passes after it (ticket #43: ENG-83 to ENG-86, ENG-A19): the destination ends
//! as if nothing had happened, no object there twice, and what is logged as drift is marked
//! "after a crash". Pushes are cut short in `refs.rs`.

#[allow(dead_code)]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use http::Method;
use jiff::SignedDuration;
use strait_engine::Report;
use strait_engine::sync_log::Kind;
use strait_fake_forge::{Answer, Forge, Recorded};
use strait_sdk::model::{IssueState, MilestoneState};
use support::{World, numbering_registry, refs};

const SHOT: &[u8] = b"\x89PNG, and the rest of an image\n";
const BINARY: &[u8] = b"\x7fELF, and the rest of a program\n";

/// A source with something of each kind: labels, an open and a closed milestone, issues that
/// carry them, one closed and locked, comments, attachments in both, and a release with assets.
fn fill(source: &Forge) {
    let (owner, name) = ("acme", "widgets");
    let bug = source.create_label(owner, name, "bug", "d73a4a");
    source.create_label(owner, name, "docs", "0075ca");
    let next = source.create_milestone(owner, name, "Next");
    let done = source.create_milestone(owner, name, "Done");
    source.edit_milestone(owner, name, done, |milestone| {
        milestone.state = MilestoneState::Closed;
    });
    let shot = source.attach("shot.png", SHOT);
    let first = source.open_issue(owner, name, "ada", "One", Some(&format!("![]({shot})")));
    source.edit_issue(owner, name, first, |issue| {
        issue.labels = vec![bug];
        issue.milestone = Some(next);
    });
    let second = source.open_issue(owner, name, "ada", "Two", Some("Closed since."));
    source.edit_issue(owner, name, second, |issue| {
        issue.state = IssueState::Closed;
        issue.locked = true;
        issue.milestone = Some(done);
    });
    let log = source.attach("run.log", b"it broke\n");
    source.comment(owner, name, first, "ada", "Me too.");
    source.comment(owner, name, first, "ada", &format!("The [log]({log})."));
    let release = source.create_release(owner, name, "ada", "v1");
    source.edit_release(owner, name, release, |release| {
        release.name = Some("Widgets 1".into());
        release.body = Some("The first widgets.".into());
    });
    source.add_asset(owner, name, release, "widgets.bin", BINARY);
    source.add_asset(owner, name, release, "widgets.sig", b"a signature");
}

/// Changes each of them at the source.
fn change(source: &Forge) {
    let (owner, name) = ("acme", "widgets");
    let label = source.labels(owner, name)[0].id;
    source.edit_label(owner, name, label, |label| label.color = "000000".into());
    let milestone = source.milestones(owner, name)[0].id;
    source.edit_milestone(owner, name, milestone, |milestone| {
        milestone.title = "Later".into();
        milestone.state = MilestoneState::Closed;
    });
    let another = source.attach("another.png", SHOT);
    source.edit_issue(owner, name, 1, |issue| {
        issue.body = Some(format!("Now ![]({another})"));
        issue.state = IssueState::Closed;
    });
    source.edit_issue(owner, name, 2, |issue| {
        issue.title = "Two again".into();
        issue.state = IssueState::Open;
        issue.locked = false;
    });
    let comment = source.comments(owner, name, 1)[0].id;
    source.edit_comment(owner, name, comment, |comment| {
        comment.body = Some("Me neither.".into());
    });
    let release = source.releases(owner, name)[0].id;
    source.edit_release(owner, name, release, |release| {
        release.body = Some("The first widgets, again.".into());
        release.assets[0].name = "widgets".into();
    });
}

/// Everything the replica holds, but for the ids and the URLs that differ from a world to the
/// next: each object is listed as often as it is there.
fn held(world: &World) -> Vec<String> {
    let forge = &world.destination;
    let (owner, name) = ("replicas", "widgets");
    if forge.get(owner, name).is_none() {
        return Vec::new();
    }
    let mut attachments: Vec<(u64, String)> = Vec::new();
    let mut held = Vec::new();
    for (attachment, content) in forge.attachments(owner, name) {
        let holder = attachment
            .issue
            .map(|_| "issue")
            .or(attachment.comment.map(|_| "comment"));
        held.push(format!(
            "attachment {} of {holder:?}, {} bytes",
            attachment.name,
            content.len()
        ));
        attachments.push((attachment.id, attachment.name));
    }
    let plain = |body: &Option<String>| {
        let mut body = body.clone().unwrap_or_default();
        for (id, name) in &attachments {
            body = body.replace(&format!("attachments/{id})"), &format!("the {name})"));
        }
        body.replace(world.source.url().as_str(), "source/")
            .replace(forge.url().as_str(), "destination/")
    };
    for label in forge.labels(owner, name) {
        held.push(format!("label {} {}", label.name, label.color));
    }
    let milestones = forge.milestones(owner, name);
    for milestone in &milestones {
        held.push(format!(
            "milestone {} {:?}",
            milestone.title, milestone.state
        ));
    }
    let labels = forge.labels(owner, name);
    for issue in forge.issues(owner, name) {
        let carried: Vec<_> = labels
            .iter()
            .filter(|label| issue.labels.contains(&label.id))
            .map(|label| &label.name)
            .collect();
        let milestone = milestones
            .iter()
            .find(|milestone| Some(milestone.id) == issue.milestone)
            .map(|milestone| &milestone.title);
        held.push(format!(
            "issue {} {} {:?} locked: {} {carried:?} {milestone:?} {}",
            issue.number,
            issue.title,
            issue.state,
            issue.locked,
            plain(&issue.body)
        ));
        for comment in forge.comments(owner, name, issue.number) {
            held.push(format!(
                "comment on {}: {}",
                issue.number,
                plain(&comment.body)
            ));
        }
    }
    for release in forge.releases(owner, name) {
        held.push(format!(
            "release {} {:?} {}",
            release.tag,
            release.name,
            plain(&release.body)
        ));
        for asset in release.assets {
            let content = forge.asset_content(asset.id).map(|content| content.len());
            held.push(format!("asset {}, {content:?} bytes", asset.name));
        }
    }
    let source = refs(&world.source.path("acme", "widgets"));
    for (name, id) in refs(&world.replica()) {
        let same = source.get(&name) == Some(&id);
        held.push(format!("{name}, the source's: {same}"));
    }
    held.sort();
    held
}

/// Which world, and what became of it before the pass that is cut short.
#[derive(Clone, Copy)]
struct Scenario {
    /// Whether the destination gives an issue its source's number, date and author's own upload
    /// list, as GitLab does.
    numbering: bool,
    /// Whether a first pass replicated the source, which then changed.
    changed: bool,
    /// Whether the destination ignores a closed milestone put on an issue, as GitLab before 19.8.
    open_only: bool,
}

async fn world(scenario: Scenario) -> World {
    let mut world = World::new().await;
    if scenario.numbering {
        world.connectors = numbering_registry;
    }
    world
        .destination
        .set_closed_milestones_ignored(scenario.open_only);
    fill(&world.source);
    if scenario.changed {
        settle(&world).await;
        world.clock.advance(SignedDuration::from_mins(5));
        change(&world.source);
    }
    world
}

/// Passes until one writes nothing.
async fn settle(world: &World) -> Report {
    for _ in 0..8 {
        let seen = world.destination.requests().len();
        let report = world.run_once().await;
        let wrote = world.destination.requests()[seen..].iter().any(is_write);
        if !wrote && report.failures == 0 {
            return report;
        }
        world.clock.advance(SignedDuration::from_mins(15));
    }
    panic!("the destination is still written to: {:#?}", held(world));
}

fn is_write(request: &Recorded) -> bool {
    request.method != Method::GET && request.path.starts_with("/api/repositories/")
        || request.path.starts_with("/api/namespaces/") && request.method == Method::POST
}

/// Runs a pass whose destination answers its `index`th API request (from 0) with `answer`: the
/// pass is killed there where it hangs, and goes on otherwise. Returns whether it got there.
async fn cut_short(world: &World, index: usize, answer: Answer) -> bool {
    let forge = &world.destination;
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    forge.on_api_request(move |_, _| {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    let requests = forge.requests().len();
    let hangs = matches!(answer, Answer::Hang | Answer::HangAfter);
    forge.answer_api(std::iter::repeat_n(Answer::Serve, index).chain(std::iter::once(answer)));
    let killed = async {
        let served = || {
            let api = forge.requests()[requests..]
                .iter()
                .filter(|request| request.path.starts_with("/api/"))
                .count();
            seen.load(Ordering::SeqCst) > index && api > index
        };
        while !hangs || !served() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        // The forge serves it all the same, once it is read.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    tokio::select! {
        _ = world.run_once() => {}
        () = killed => {}
    }
    forge.answer_api([]);
    forge.on_api_request(|_, _| {});
    seen.load(Ordering::SeqCst) > index
}

/// Cuts a pass short with `answer` at each of its writes, each time in a world of its own.
/// Returns the corrections logged since, by the write.
async fn at_each_write(scenario: Scenario, answer: fn() -> Answer) -> Vec<(String, usize)> {
    at_each_of(scenario, |_| true, answer, async |_| {}).await
}

/// As [`at_each_write`], for the writes `among` takes, `then` coming after each pass cut short
/// and before those that follow it.
async fn at_each_of(
    scenario: Scenario,
    among: fn(&str) -> bool,
    answer: fn() -> Answer,
    then: impl AsyncFn(&World),
) -> Vec<(String, usize)> {
    let clean = world(scenario).await;
    let seen = clean.destination.requests().len();
    clean.run_once().await;
    let writes: Vec<(usize, String)> = clean.destination.requests()[seen..]
        .iter()
        .filter(|request| request.path.starts_with("/api/"))
        .enumerate()
        .filter(|(_, request)| is_write(request))
        .map(|(index, request)| (index, format!("{} {}", request.method, request.path)))
        .filter(|(_, write)| among(write))
        .collect();
    clean.clock.advance(SignedDuration::from_mins(15));
    settle(&clean).await;
    let expected = held(&clean);
    assert!(writes.len() >= 4, "{writes:?}");

    let mut corrected = Vec::new();
    for (index, write) in writes {
        let world = world(scenario).await;
        let answer = answer();
        let at = format!("{answer:?} at request {index}, {write}");
        assert!(cut_short(&world, index, answer).await, "no {at}");
        world.clock.advance(SignedDuration::from_mins(15));
        then(&world).await;
        settle(&world).await;
        let held = held(&world);
        let missing: Vec<_> = expected.iter().filter(|it| !held.contains(it)).collect();
        let extra: Vec<_> = held.iter().filter(|it| !expected.contains(it)).collect();
        assert!(
            held == expected,
            "after {at}: missing {missing:#?}, and there {extra:#?}, {} objects for {}",
            held.len(),
            expected.len()
        );
        assert_eq!(pending(&world), 0, "after {at}");
        corrected.push((write, corrections(&world).len()));
    }
    corrected
}

/// What each correction logged says the copy held, where nobody changed a copy but by a pass cut
/// short: each is marked so.
fn corrections(world: &World) -> Vec<String> {
    let log = world.log().into_iter().map(|logged| logged.entry);
    log.filter(|entry| entry.kind == Kind::Correction)
        .map(|entry| {
            assert!(entry.after_crash, "{entry:?}");
            entry.content.unwrap_or_default()
        })
        .collect()
}

/// Where the next pass of a world like `prepared` first makes the request wanted, as
/// [`cut_short`] counts them.
async fn index_of(
    prepared: impl AsyncFn() -> World,
    wanted: impl Fn(&Method, &str) -> bool,
) -> usize {
    let world = prepared().await;
    let seen = world.destination.requests().len();
    world.run_once().await;
    world.destination.requests()[seen..]
        .iter()
        .filter(|request| request.path.starts_with("/api/"))
        .position(|request| wanted(&request.method, &request.path))
        .expect("the pass makes the request")
}

const REPOSITORIES: &str = "/api/namespaces/replicas/repositories";
const ISSUES: &str = "/api/repositories/replicas/widgets/issues";

/// How many creates and updates the state still waits to hear of.
fn pending(world: &World) -> i64 {
    let state = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    state
        .query_row(
            "SELECT (SELECT count(*) FROM pending_creates)
                  + (SELECT count(*) FROM copies WHERE status = 'writing')",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

const CREATES: Scenario = Scenario {
    numbering: false,
    changed: false,
    open_only: false,
};
const UPDATES: Scenario = Scenario {
    numbering: false,
    changed: true,
    open_only: false,
};
const NUMBERED: Scenario = Scenario {
    numbering: true,
    changed: false,
    open_only: false,
};

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_killed_before_a_create_lands_creates_everything_once() {
    at_each_write(CREATES, || Answer::Hang).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_killed_after_a_create_landed_creates_everything_once() {
    at_each_write(CREATES, || Answer::HangAfter).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_create_that_landed_and_got_a_5xx_isn_t_created_again() {
    at_each_write(CREATES, || Answer::UnavailableAfter(502)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_killed_before_an_update_lands_writes_it_again() {
    // Each copy still holds what Strait recorded of it: nobody's edit is overwritten.
    let corrected = at_each_write(UPDATES, || Answer::Hang).await;
    assert!(corrected.iter().all(|(_, logged)| *logged == 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_killed_after_an_update_landed_finds_it() {
    // Each copy holds what it is to be written.
    let corrected = at_each_write(UPDATES, || Answer::HangAfter).await;
    assert!(corrected.iter().all(|(_, logged)| *logged == 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_that_landed_and_got_a_5xx_is_found() {
    at_each_write(UPDATES, || Answer::UnavailableAfter(502)).await;
}

/// ENG-85: a second attempt that is refused, throttled as it asks what is there, says nothing of
/// the first, which got no answer: the file that one uploaded is still looked for.
#[tokio::test(flavor = "multi_thread")]
async fn an_upload_that_landed_is_found_after_its_retry_is_throttled() {
    let throttled = async |world: &World| {
        let throttled = Arc::new(AtomicUsize::new(0));
        let (forge, once) = (world.destination.clone(), throttled.clone());
        world.destination.on_api_request(move |method, path| {
            let lists = path.ends_with("/attachments") || path.contains("/releases/");
            if *method == Method::GET && lists && once.fetch_add(1, Ordering::SeqCst) == 0 {
                forge.answer_api([Answer::RateLimited { retry_after: 60 }]);
            }
        });
        world.run_once().await;
        world.destination.on_api_request(|_, _| {});
        assert!(
            throttled.load(Ordering::SeqCst) > 0,
            "nothing was looked for"
        );
        assert_eq!(pending(world), 1);
        world.clock.advance(SignedDuration::from_mins(15));
    };
    let uploads = |write: &str| write.contains("/assets") || write.contains("/attachments");
    at_each_of(CREATES, uploads, || Answer::HangAfter, throttled).await;
}

/// ENG-84: an update in several calls, of which a later one is refused, landed in part. What the
/// copy then holds is Strait's own, whatever the answer was, and nobody's edit.
#[tokio::test(flavor = "multi_thread")]
async fn an_update_throttled_midway_is_strait_s_own() {
    let changed = async || {
        let world = World::new().await;
        let source = &world.source;
        source.open_issue("acme", "widgets", "ada", "One", None);
        world.run_once().await;
        source.edit_issue("acme", "widgets", 1, |issue| issue.title = "Uno".into());
        // A person unlocked the copy: the title is edited, then it is locked again.
        let destination = &world.destination;
        destination.edit_issue("replicas", "widgets", 1, |issue| issue.locked = false);
        world.clock.advance(SignedDuration::from_mins(5));
        world
    };
    let lock = index_of(changed, |method, path| {
        *method != Method::GET && path.ends_with("/lock")
    })
    .await;
    let world = changed().await;
    assert!(cut_short(&world, lock, Answer::RateLimited { retry_after: 60 }).await);
    let copy = || world.destination.issues("replicas", "widgets").remove(0);
    assert_eq!((copy().title.as_str(), copy().locked), ("Uno", false));
    world.clock.advance(SignedDuration::from_mins(15));
    settle(&world).await;
    assert_eq!((copy().title.as_str(), copy().locked), ("Uno", true));
    let log = world.log().into_iter().map(|logged| logged.entry);
    let corrections = log.filter(|entry| entry.kind == Kind::Correction);
    let after_crash: Vec<_> = corrections.map(|entry| entry.after_crash).collect();
    assert_eq!(
        after_crash,
        [false, true],
        "the person's edit, then Strait's"
    );
}

/// Where a destination takes its source's numbers and dates from an owner, and keeps
/// attachments in the repository: a copy found is dated long before it was created.
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_killed_where_copies_take_their_source_s_numbers_creates_everything_once() {
    at_each_write(NUMBERED, || Answer::HangAfter).await;
}

/// GIT-28: where a milestone is closed after its issues, those of a closed one are in it whatever
/// write the pass is cut short at, and it ends closed.
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_killed_before_a_closed_milestone_s_issues_or_its_closing_does_the_rest() {
    let open_only = Scenario {
        open_only: true,
        ..NUMBERED
    };
    let world = world(open_only).await;
    settle(&world).await;
    let held = held(&world);
    assert!(held.contains(&"milestone Done Closed".to_string()));
    let two = held.iter().find(|one| one.starts_with("issue 2 ")).unwrap();
    assert!(two.contains("Some(\"Done\")"), "{two}");

    at_each_write(open_only, || Answer::Hang).await;
}

/// The same, each write landing with no answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_killed_after_a_write_of_a_closed_milestone_or_its_issues_finds_it() {
    let open_only = Scenario {
        open_only: true,
        ..NUMBERED
    };
    at_each_write(open_only, || Answer::HangAfter).await;
    let changed = Scenario {
        changed: true,
        ..open_only
    };
    at_each_write(changed, || Answer::HangAfter).await;
}

/// ENG-83: what became of a create is asked before anything of its kind is created again:
/// while the destination can't say, nothing is.
#[tokio::test(flavor = "multi_thread")]
async fn a_create_waits_while_nothing_says_what_became_of_it() {
    let issues = async || {
        let world = World::new().await;
        world.run_once().await;
        for title in ["One", "Two"] {
            let source = &world.source;
            source.open_issue("acme", "widgets", "ada", title, None);
        }
        world.clock.advance(SignedDuration::from_mins(5));
        world
    };
    let create = |method: &Method, path: &str| method == Method::POST && path == ISSUES;
    let created = index_of(issues, create).await;
    let lost = async || {
        let world = issues().await;
        cut_short(&world, created, Answer::HangAfter).await;
        world.clock.advance(SignedDuration::from_mins(5));
        world
    };
    let asked = index_of(lost, |_, path| {
        path.starts_with("/api/namespaces/replicas/search?kind=issue")
    })
    .await;

    let world = lost().await;
    assert!(cut_short(&world, asked, Answer::Unavailable(503)).await);
    let titles = |world: &World| -> Vec<String> {
        let issues = world.destination.issues("replicas", "widgets").into_iter();
        issues.map(|issue| issue.title).collect()
    };
    assert_eq!(titles(&world), ["One"], "neither is created meanwhile");
    assert_eq!(pending(&world), 1);

    world.clock.advance(SignedDuration::from_mins(15));
    settle(&world).await;
    assert_eq!(titles(&world), ["One", "Two"]);
    assert_eq!(pending(&world), 0);
}

/// ENG-83: a forge may take off the space around a label's name or a milestone's title, as GitLab
/// does: what it made of the one sent is still Strait's, and isn't created twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_label_and_a_milestone_whose_names_were_trimmed_are_found() {
    let named = async || {
        let world = World::new().await;
        world.run_once().await;
        let source = &world.source;
        source.create_label("acme", "widgets", " bug ", "d73a4a");
        source.create_milestone("acme", "widgets", " Next ");
        world.clock.advance(SignedDuration::from_mins(5));
        world
    };
    for kind in ["labels", "milestones"] {
        let created = index_of(named, |method, path| {
            method == Method::POST && path.ends_with(kind)
        });
        let created = created.await;
        let world = named().await;
        cut_short(&world, created, Answer::HangAfter).await;
        let destination = &world.destination;
        let held = || {
            let labels = destination.labels("replicas", "widgets").into_iter();
            let milestones = destination.milestones("replicas", "widgets").into_iter();
            match kind {
                "labels" => labels.map(|label| label.id).collect::<Vec<_>>(),
                _ => milestones.map(|milestone| milestone.id).collect(),
            }
        };
        let made = held();
        assert_eq!(made.len(), 1);
        match kind {
            "labels" => destination.edit_label("replicas", "widgets", made[0], |label| {
                label.name = "bug".into();
            }),
            _ => destination.edit_milestone("replicas", "widgets", made[0], |milestone| {
                milestone.title = "Next".into();
            }),
        }
        world.clock.advance(SignedDuration::from_mins(15));
        settle(&world).await;
        assert_eq!(held(), made, "{kind}");
        assert_eq!(pending(&world), 0);
    }
}

/// ENG-84: a copy whose update got no answer, and that holds neither what it held nor what it
/// is to hold, is corrected as drift: it may be Strait's own write, its source changed since,
/// or a person's.
#[tokio::test(flavor = "multi_thread")]
async fn an_update_cut_short_is_drift_where_the_copy_holds_something_else() {
    let edited = async || {
        let world = World::new().await;
        let source = &world.source;
        source.open_issue("acme", "widgets", "ada", "One", Some("First."));
        settle(&world).await;
        world.clock.advance(SignedDuration::from_mins(5));
        source.edit_issue("acme", "widgets", 1, |issue| {
            issue.title = "One again".into();
        });
        world
    };
    let index = index_of(edited, |method, path| {
        method == Method::PATCH && path == "/api/repositories/replicas/widgets/issues/1"
    })
    .await;

    // It landed, and its source changed again.
    let world = edited().await;
    cut_short(&world, index, Answer::HangAfter).await;
    world.source.edit_issue("acme", "widgets", 1, |issue| {
        issue.title = "One at last".into();
    });
    world.clock.advance(SignedDuration::from_mins(15));
    settle(&world).await;
    let title = |world: &World| {
        world.destination.issues("replicas", "widgets")[0]
            .title
            .clone()
    };
    assert_eq!(title(&world), "One at last");
    let [held] = &corrections(&world)[..] else {
        panic!("{:#?}", world.log());
    };
    assert!(held.contains("One again"), "{held}");

    // It never did, and a person wrote there since.
    let world = edited().await;
    cut_short(&world, index, Answer::Hang).await;
    let destination = &world.destination;
    destination.edit_issue("replicas", "widgets", 1, |issue| {
        issue.title = "Mine".into();
    });
    world.clock.advance(SignedDuration::from_mins(15));
    settle(&world).await;
    assert_eq!(title(&world), "One again");
    let [held] = &corrections(&world)[..] else {
        panic!("{:#?}", world.log());
    };
    assert!(held.contains("Mine"), "{held}");
}

/// An object that changed, or went, since the create that got no answer: its copy is found all
/// the same, then follows it.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_found_follows_what_became_of_its_object() {
    let filled = async || world(CREATES).await;
    let holds = |kind: &'static str| {
        move |method: &Method, path: &str| method == Method::POST && path.ends_with(kind)
    };
    let at = |world: &World| world.clock.advance(SignedDuration::from_mins(15));

    let index = index_of(filled, holds("/issues")).await;
    let edited = filled().await;
    cut_short(&edited, index, Answer::HangAfter).await;
    at(&edited);
    change(&edited.source);
    settle(&edited).await;
    let straight = filled().await;
    settle(&straight).await;
    change(&straight.source);
    at(&straight);
    settle(&straight).await;
    assert_eq!(held(&edited), held(&straight));

    // Deleted there meanwhile: an issue keeps its number as a stub, and a label goes.
    let deleted = filled().await;
    cut_short(&deleted, index, Answer::HangAfter).await;
    deleted.source.delete_issue("acme", "widgets", 1);
    at(&deleted);
    settle(&deleted).await;
    let titles: Vec<_> = deleted
        .destination
        .issues("replicas", "widgets")
        .into_iter()
        .map(|issue| issue.title)
        .collect();
    assert_eq!(titles, ["Deleted at the source", "Two"]);

    let index = index_of(filled, holds("/labels")).await;
    let world = filled().await;
    cut_short(&world, index, Answer::HangAfter).await;
    let labels = |forge: &Forge, owner: &str| -> Vec<String> {
        let labels = forge.labels(owner, "widgets").into_iter();
        labels.map(|label| label.name).collect()
    };
    let there = labels(&world.destination, "replicas");
    assert_eq!(there.len(), 1, "{there:?}");
    let source = &world.source;
    for label in source.labels("acme", "widgets") {
        if label.name == there[0] {
            source.delete_label("acme", "widgets", label.id);
        }
    }
    at(&world);
    settle(&world).await;
    assert_eq!(
        labels(&world.destination, "replicas"),
        labels(&world.source, "acme")
    );
}

/// A create that fails with a `5xx` twice, then lands and gets one too, is rejected, and its
/// copy isn't doubled by the stub that would take its place (ENG-14, ENG-81).
#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_create_that_landed_gets_no_stub() {
    let world = World::new().await;
    for title in ["One", "Two", "Three"] {
        let source = &world.source;
        source.open_issue("acme", "widgets", "ada", title, None);
    }
    world.break_creates("/issues", "Two");
    for _ in 0..2 {
        world.run_once().await;
        world.clock.advance(SignedDuration::from_mins(5));
    }
    world.destination.accept_writes();
    let twice = async || {
        let world = World::new().await;
        for title in ["One", "Two", "Three"] {
            let source = &world.source;
            source.open_issue("acme", "widgets", "ada", title, None);
        }
        world.break_creates("/issues", "Two");
        for _ in 0..2 {
            world.run_once().await;
            world.clock.advance(SignedDuration::from_mins(5));
        }
        world.destination.accept_writes();
        world
    };
    let index = index_of(twice, |method, path| {
        method == Method::POST && path == ISSUES
    })
    .await;
    cut_short(&world, index, Answer::UnavailableAfter(502)).await;
    world.clock.advance(SignedDuration::from_mins(15));
    settle(&world).await;
    world.clock.advance(SignedDuration::from_hours(24));
    settle(&world).await;
    let issues = world.destination.issues("replicas", "widgets");
    let titles: Vec<_> = issues.iter().map(|issue| issue.title.as_str()).collect();
    assert_eq!(titles, ["One", "Two", "Three"]);
}

/// GIT-28, ADR 0017: in an organization, the empty repository without a marker that Strait's
/// account created at the path it asked for is the replica whose create got no answer. One that
/// holds anything is someone's.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_created_with_no_answer_is_taken_only_while_it_is_empty() {
    let index = index_of(World::new, |method, path| {
        method == Method::POST && path == REPOSITORIES
    })
    .await;
    let world = World::new().await;
    cut_short(&world, index, Answer::HangAfter).await;
    let id = world.destination.get("replicas", "widgets").unwrap().id;
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.failures), (1, 0), "{report:?}");
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.id, id);
    assert!(refs(&world.replica()).contains_key("refs/strait/replica"));

    let world = World::new().await;
    cut_short(&world, index, Answer::HangAfter).await;
    let theirs = format!(
        "git push -q {} main:refs/heads/mine",
        world.replica().display()
    );
    world.work(&theirs);
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.not_provisioned), (0, 1));
    let there: Vec<_> = refs(&world.replica()).into_keys().collect();
    assert_eq!(there, ["refs/heads/mine"]);
}

/// A forge that tells who created a repository only later, as Forgejo's activity feed may: the
/// path is taken meanwhile, by the replica itself, which is found once it does. One nobody says
/// is Strait's stays someone else's.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_the_forge_tells_of_late_is_found_then() {
    let index = index_of(World::new, |method, path| {
        method == Method::POST && path == REPOSITORIES
    })
    .await;
    let creator = |world: &World, id: Option<u64>| {
        let mut was = None;
        let destination = &world.destination;
        destination.update_repository("replicas", "widgets", |repository| {
            was = std::mem::replace(&mut repository.creator, id);
        });
        was
    };
    let world = World::new().await;
    cut_short(&world, index, Answer::HangAfter).await;
    let made = world.destination.get("replicas", "widgets").unwrap().id;
    let bot = creator(&world, None);
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.not_provisioned), (0, 1));
    assert_eq!(pending(&world), 1);

    creator(&world, bot);
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.failures), (1, 0), "{report:?}");
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.id, made);

    let world = World::new().await;
    cut_short(&world, index, Answer::HangAfter).await;
    creator(&world, None);
    world.clock.advance(SignedDuration::from_hours(2));
    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.not_provisioned), (0, 1));
    assert_eq!(pending(&world), 0, "asked about no more");
}

/// GIT-28: a create refused at another path, its source renamed since, says nothing of the one
/// before it, which is still looked for where it was asked for.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_is_found_where_it_was_created_though_its_source_was_renamed() {
    let create = |method: &Method, path: &str| method == Method::POST && path == REPOSITORIES;
    let index = index_of(World::new, create).await;
    let world = World::new().await;
    cut_short(&world, index, Answer::HangAfter).await;
    let made = world.destination.get("replicas", "widgets").unwrap();
    let creator = |id: Option<u64>| {
        let destination = &world.destination;
        destination.update_repository("replicas", "widgets", |repository| {
            repository.creator = id;
        });
    };
    creator(None);
    world.source.rename("acme", "widgets", "gadgets");
    world.clock.advance(SignedDuration::from_mins(5));
    let forge = world.destination.clone();
    world.destination.on_api_request(move |method, path| {
        if create(method, path) {
            forge.answer_api([Answer::RateLimited { retry_after: 60 }]);
        }
    });
    world.run_once().await;
    world.destination.on_api_request(|_, _| {});
    assert_eq!(pending(&world), 1);

    creator(made.creator);
    world.clock.advance(SignedDuration::from_mins(15));
    settle(&world).await;
    let replica = world.destination.get("replicas", "gadgets").unwrap();
    assert_eq!(replica.id, made.id);
    assert!(
        refs(&world.destination.path("replicas", "gadgets")).contains_key("refs/strait/replica")
    );
}

/// The forge has as long to tell of each create that got no answer, not of the first alone: one
/// that lands hours after it is found too, however the creates in between are refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_created_long_after_the_first_attempt_is_found() {
    let create = |method: &Method, path: &str| method == Method::POST && path == REPOSITORIES;
    let index = index_of(World::new, create).await;
    let lost = async || {
        let world = World::new().await;
        cut_short(&world, index, Answer::Hang).await;
        world.clock.advance(SignedDuration::from_mins(59));
        world
    };
    let again = index_of(lost, create).await;
    let world = lost().await;
    cut_short(&world, again, Answer::HangAfter).await;
    let made = world.destination.get("replicas", "widgets").unwrap().id;
    let creator = |id: Option<u64>| {
        let mut was = None;
        let destination = &world.destination;
        destination.update_repository("replicas", "widgets", |repository| {
            was = std::mem::replace(&mut repository.creator, id);
        });
        was
    };
    let bot = creator(None);
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.not_provisioned), (0, 1));
    assert_eq!(pending(&world), 1);
    // Throttled this time, which says nothing of the creates before it either.
    world.clock.advance(SignedDuration::from_mins(5));
    let forge = world.destination.clone();
    world.destination.on_api_request(move |method, path| {
        if *method == Method::POST && path == REPOSITORIES {
            forge.answer_api([Answer::RateLimited { retry_after: 60 }]);
        }
    });
    world.run_once().await;
    world.destination.on_api_request(|_, _| {});
    assert_eq!(pending(&world), 1);
    creator(bot);
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.failures), (1, 0), "{report:?}");
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.id, made);
    assert_eq!(pending(&world), 0);
}

/// ADR 0017, FJ-A11 (part): in a personal namespace, whose repositories the same account
/// creates by hand, a repository without a marker is never taken: it waits for a person, who
/// deletes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_created_with_no_answer_waits_in_a_personal_namespace() {
    let personal = async || {
        let mut world = World::new().await;
        let sync = world.config.syncs.get_mut("main").unwrap();
        let home = sync.destinations.get_mut("home").unwrap();
        home.org = None;
        home.user = Some("strait-bot".into());
        world
    };
    let index = index_of(personal, |method, path| {
        method == Method::POST && path == "/api/namespaces/strait-bot/repositories"
    })
    .await;
    let world = personal().await;
    cut_short(&world, index, Answer::HangAfter).await;
    let id = |world: &World| {
        let replica = world.destination.get("strait-bot", "widgets");
        replica.map(|replica| replica.id)
    };
    let made = id(&world);
    assert!(made.is_some());
    for _ in 0..2 {
        world.clock.advance(SignedDuration::from_mins(5));
        let report = world.run_once().await;
        assert_eq!((report.provisioned, report.not_provisioned), (0, 1));
        assert_eq!(report.failures, 0, "{report:?}");
    }
    let empty = world.destination.path("strait-bot", "widgets");
    assert!(refs(&empty).is_empty());

    world.destination.delete("strait-bot", "widgets");
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.failures), (1, 0), "{report:?}");
    assert_ne!(id(&world), made);
    assert_eq!(pending(&world), 0);
}
