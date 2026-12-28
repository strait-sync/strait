// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The neutralisation technique in use for what the destination links, from a fake forge that
//! links an external tracker's `ABC-N` (ticket #42: NEU-15 to NEU-20, ST-16; NEU-A5): how each
//! was proven, as a capability row with its reason; the copies rendered again when a technique
//! changes; the scratch namespace's proof, written once and tried again when it failed; and no
//! probe's write outside that namespace.

#[allow(dead_code)]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use http::Method;
use jiff::SignedDuration;
use rusqlite::Connection;
use strait_engine::sync_log::Kind;
use strait_engine::{Error, Report, credential, run_once};
use strait_fake_forge::Answer;
use support::{World, numbering_registry, registry};

const SCRATCH: &str = "scratch_namespace = \"scratch\"";

/// A world whose destination, on `version`, links `ABC-N`, and whose source says one in an
/// issue's title, its body and a comment.
async fn world(version: &str, destination: &str) -> World {
    let mut world = World::between("", ("", destination), "").await;
    world.connectors = numbering_registry;
    world.destination.organization("scratch");
    world.destination.set_owner("scratch", "strait-bot", true);
    world.destination.set_version(Some(version));
    let source = &world.source;
    source.open_issue("acme", "widgets", "ada", "On ABC-1", Some("See ABC-1"));
    source.comment("acme", "widgets", 1, "ada", "See ABC-1");
    world
}

async fn next(world: &World, later: SignedDuration) -> Report {
    world.clock.advance(later);
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    report
}

const CYCLE: SignedDuration = SignedDuration::from_mins(5);
const DAY: SignedDuration = SignedDuration::from_hours(24);

fn state(world: &World) -> Connection {
    Connection::open(world.dir.join("data/state.sqlite")).unwrap()
}

/// The techniques in use, by syntax and place, with their reasons.
fn techniques(world: &World) -> Vec<[String; 5]> {
    let state = state(world);
    let mut rows = state
        .prepare(
            "SELECT scope, capability, value, source, reason FROM capabilities
              WHERE capability GLOB 'neutralisation*' ORDER BY capability",
        )
        .unwrap();
    let rows = rows.query_map([], |row| {
        Ok([
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
        ])
    });
    rows.unwrap().map(Result::unwrap).collect()
}

/// The rows of the body's technique and the title's, each a value and a reason.
fn rows(body: (&str, &str), title: (&str, &str)) -> Vec<[String; 5]> {
    [("body", body), ("title", title)]
        .into_iter()
        .map(|(place, (value, reason))| {
            let capability = format!("neutralisation.{place}.external_reference");
            ["beta", &capability, value, "probe", reason].map(str::to_string)
        })
        .collect()
}

/// The scratch namespace's last proof: its version, and why it failed, if it did.
fn proof(world: &World) -> Option<(String, Option<String>)> {
    let state = state(world);
    let mut rows = state
        .prepare("SELECT version, failure FROM scratch_proofs WHERE instance = 'beta'")
        .unwrap();
    let mut rows = rows
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap();
    rows.next().map(Result::unwrap)
}

/// The writes in no replica of Strait's, by path.
fn elsewhere(world: &World) -> Vec<String> {
    let requests = world.destination.requests().into_iter();
    requests
        .filter(|request| request.method != Method::GET && !request.path.contains(".git/"))
        .filter(|request| !request.path.contains("/repositories/replicas/widgets"))
        .filter(|request| request.path != "/api/namespaces/replicas/repositories")
        .map(|request| request.path)
        .collect()
}

/// The requests that render a text, which write nothing.
fn renders(world: &World) -> usize {
    let requests = world.destination.requests().into_iter();
    let rendered = requests.filter(|request| request.path.contains("/widgets/rendered?"));
    rendered.count()
}

/// The text of the copy of the issue's title, of its body and of its comment, after the header.
fn copied(world: &World) -> [String; 3] {
    let issue = world.destination.issues("replicas", "widgets").remove(0);
    let comment = world.destination.comments("replicas", "widgets", 1);
    let written = |body: Option<String>| {
        let body = body.unwrap();
        let (_, text) = body.split_once("<!-- /strait -->").unwrap();
        text.trim().to_string()
    };
    [
        issue.title,
        written(issue.body),
        written(comment[0].body.clone()),
    ]
}

const CODED: [&str; 3] = ["On `ABC-1`", "See `ABC-1`", "See `ABC-1`"];
const COMMENTED: [&str; 3] = ["On `ABC-1`", "See ABC-<!-- -->1", "See ABC-<!-- -->1"];

const FALLBACK: (&str, &str) = ("inline_code", "unproven_version");
const TABLE: [(&str, &str); 2] = [
    ("empty_comment", "version_table"),
    ("inline_code", "version_table"),
];

/// NEU-A5: each layer of proof gives the technique, its row and its reason, from the first
/// write on, and none of them writes anything.
#[tokio::test(flavor = "multi_thread")]
async fn each_proof_is_recorded_with_its_reason_and_the_probe_writes_nothing() {
    // The endpoint renders inside a replica, so its first answer comes with the first one.
    let endpoint = [("empty_comment", "render_endpoint"), FALLBACK];
    for (version, expected, copy) in [
        ("3.1.0", endpoint, COMMENTED),
        ("4.0.0", TABLE, COMMENTED),
        ("5.0.0", [FALLBACK, FALLBACK], CODED),
    ] {
        let world = world(version, "").await;
        let report = next(&world, CYCLE).await;
        assert_eq!((report.issues_created, report.issues_updated), (1, 0));
        assert_eq!(techniques(&world), rows(expected[0], expected[1]));
        assert_eq!(copied(&world), copy);
        assert_eq!(renders(&world), usize::from(version == "3.1.0"));
        assert_eq!(elsewhere(&world), [""; 0], "{version}");
        assert_eq!(proof(&world), None);

        // Nothing changed: nothing is rendered again.
        let report = next(&world, CYCLE).await;
        assert_eq!(report.issues_updated + report.comments_updated, 0);
    }
}

/// NEU-A5, NEU-19: what nothing else proves, the scratch namespace does, written once for a
/// version; and once it is taken out of the configuration, the fallbacks are back.
#[tokio::test(flavor = "multi_thread")]
async fn the_scratch_namespace_proves_the_rest_and_is_the_only_place_written_to() {
    let mut world = world("5.0.0", SCRATCH).await;
    next(&world, CYCLE).await;
    let scratch = ("empty_comment", "scratch");
    let proven = rows(scratch, ("inline_code", "scratch"));
    assert_eq!(techniques(&world), proven);
    assert_eq!(copied(&world), COMMENTED);
    let written = [
        "/api/namespaces/scratch/repositories",
        "/api/repositories/scratch/strait-scratch/issues",
    ];
    assert_eq!(elsewhere(&world), written);
    assert_eq!(proof(&world), Some(("5.0.0".into(), None)));

    // It stands across restarts and days, until the version changes.
    next(&world, DAY).await;
    next(&world, DAY).await;
    assert_eq!(elsewhere(&world), written);
    world.destination.set_version(Some("6.0.0"));
    let report = next(&world, CYCLE).await;
    assert_eq!(elsewhere(&world)[2..], written[1..]);
    assert_eq!(proof(&world), Some(("6.0.0".into(), None)));
    assert_eq!(techniques(&world), proven);
    assert_eq!(report.issues_updated, 0, "the techniques are the same");

    world
        .config
        .instances
        .get_mut("beta")
        .unwrap()
        .scratch_namespace = None;
    let report = next(&world, CYCLE).await;
    assert_eq!(techniques(&world), rows(FALLBACK, FALLBACK));
    assert_eq!(proof(&world), None);
    assert_eq!((report.issues_updated, report.comments_updated), (1, 1));
    assert_eq!(copied(&world), CODED);
    assert_eq!(elsewhere(&world).len(), 3);
}

/// CLI-14: another account behind a later sync's credential stops the run before anything is
/// written, a proof in the scratch namespace included.
#[tokio::test(flavor = "multi_thread")]
async fn no_proof_is_written_in_a_cycle_that_another_account_stops() {
    const OTHER: &str = "fake-SENTINEL-other-token";
    let mut world = world("3.0.0", "").await;
    let token = world.dir.join("again-token");
    std::fs::copy(world.dir.join("source-token"), &token).unwrap();
    let mut again = world.config.credentials["ada"].clone();
    again.token_file = Some(token.clone());
    world.config.credentials.insert("again".into(), again);
    let mut later = world.config.syncs["main"].clone();
    later.source.credential = "again".into();
    let destination = later.destinations.values_mut().next().unwrap();
    destination.org = Some("spares".into());
    world.destination.organization("spares");
    world.destination.set_owner("spares", "strait-bot", true);
    world.config.syncs.insert("zz-later".into(), later);
    next(&world, CYCLE).await;

    // A proof is due: a new version, and a scratch namespace.
    world.destination.set_version(Some("5.0.0"));
    let instance = world.config.instances.get_mut("beta").unwrap();
    instance.scratch_namespace = Some("scratch".into());
    world.source.user("eve", OTHER);
    std::fs::write(&token, OTHER).unwrap();
    world.clock.advance(CYCLE);
    let scratched = |world: &World| {
        let written = elsewhere(world).into_iter();
        written.filter(|path| path.contains("scratch")).count()
    };
    let stopped = run_once(
        &world.config,
        &world.data,
        &(world.connectors)(),
        &world.pacing,
    )
    .await;
    assert!(matches!(stopped, Err(Error::AccountChanged { .. })));
    assert_eq!(scratched(&world), 0);

    credential::accept(&world.config, &world.data, "again").unwrap();
    next(&world, CYCLE).await;
    assert_eq!(
        scratched(&world),
        2,
        "it is written once every account is known"
    );
}

/// NEU-19: a proof that failed leaves the fallbacks, and is recorded with why. One nothing was
/// written for is tried again whenever the probe runs; one that was stored and didn't hold, a
/// day later.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_proof_is_recorded_and_tried_again() {
    let world = world("5.0.0", "scratch_namespace = \"later\"").await;
    world.destination.set_links_across_comments(true);
    next(&world, CYCLE).await;
    let failed = |why: &str| Some(("5.0.0".to_string(), Some(why.to_string())));
    assert_eq!(proof(&world), failed("not_found"));
    assert_eq!(techniques(&world), rows(FALLBACK, FALLBACK));

    world.destination.organization("later");
    world.destination.set_owner("later", "strait-bot", true);
    let before = elsewhere(&world).len();
    next(&world, CYCLE).await;
    assert_eq!(proof(&world), failed("unproven"));
    let half = rows(FALLBACK, ("inline_code", "scratch"));
    assert_eq!(techniques(&world), half);
    assert_eq!(elsewhere(&world).len(), before + 2);

    world.destination.set_links_across_comments(false);
    next(&world, CYCLE).await;
    assert_eq!(techniques(&world), half);
    assert_eq!(elsewhere(&world).len(), before + 2);
    next(&world, DAY).await;
    assert_eq!(proof(&world), Some(("5.0.0".into(), None)));
    assert_eq!(
        techniques(&world)[0][2..],
        ["empty_comment", "probe", "scratch"]
    );
    assert_eq!(elsewhere(&world).len(), before + 3);
}

/// NEU-19: a proof that was stored and can't be read as rendered isn't written again before a
/// day, a restart included.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_that_cant_be_read_isnt_written_with_every_probe() {
    let world = world("5.0.0", SCRATCH).await;
    world.destination.set_issue_pages(false);
    next(&world, CYCLE).await;
    assert_eq!(
        proof(&world),
        Some(("5.0.0".into(), Some("unreadable".into())))
    );
    let written = elsewhere(&world).len();
    next(&world, CYCLE).await;
    next(&world, CYCLE).await;
    assert_eq!(elsewhere(&world).len(), written);

    world.destination.set_issue_pages(true);
    next(&world, DAY).await;
    assert_eq!(proof(&world), Some(("5.0.0".into(), None)));
    assert_eq!(elsewhere(&world).len(), written + 1);
}

/// ENG-38, NEU-20: a technique that changes renders the copies again, and each change is one
/// entry of the sync log; a version the probe couldn't read changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_technique_that_changes_renders_the_copies_again() {
    let world = world("5.0.0", "").await;
    next(&world, CYCLE).await;
    assert_eq!(copied(&world), CODED);

    world.destination.set_version(Some("4.0.0"));
    let report = next(&world, CYCLE).await;
    assert_eq!((report.issues_updated, report.comments_updated), (1, 1));
    assert_eq!(copied(&world), COMMENTED);
    let proven = rows(TABLE[0], TABLE[1]);
    assert_eq!(techniques(&world), proven);

    world.destination.set_version(None);
    let report = next(&world, CYCLE).await;
    assert_eq!(techniques(&world), proven);
    assert_eq!(report.issues_updated, 0);

    let entries: Vec<_> = world
        .log()
        .into_iter()
        .map(|logged| logged.entry)
        .filter(|entry| entry.kind == Kind::Capability)
        .map(|entry| {
            assert_eq!(entry.scope.as_deref(), Some("beta"));
            let capability = entry.field.unwrap();
            let place = capability.strip_prefix("neutralisation.").unwrap();
            let place = place.strip_suffix(".external_reference").unwrap();
            (place.to_string(), entry.before, entry.after)
        })
        .collect();
    let entry = |place: &str, before: Option<&str>, after: &str| {
        let value = |value: &str| value.to_string();
        (value(place), before.map(value), Some(value(after)))
    };
    assert_eq!(
        entries,
        [
            entry("body", None, "inline_code"),
            entry("title", None, "inline_code"),
            entry("body", Some("inline_code"), "empty_comment"),
            entry("title", Some("inline_code"), "inline_code"),
        ]
    );
}

/// NEU-16: a render endpoint that no longer answers takes back nothing it proved on the same
/// version; on another, it proves nothing.
#[tokio::test(flavor = "multi_thread")]
async fn an_endpoint_that_doesnt_answer_takes_back_no_proof_of_the_same_version() {
    let world = world("3.1.0", "").await;
    next(&world, CYCLE).await;
    let proven = rows(("empty_comment", "render_endpoint"), FALLBACK);
    assert_eq!(techniques(&world), proven);

    world.destination.set_render_endpoint(false);
    next(&world, DAY).await;
    assert_eq!(techniques(&world), proven);

    world.destination.set_version(Some("3.2.0"));
    next(&world, CYCLE).await;
    let gone = ("inline_code", "no_render_endpoint");
    assert_eq!(techniques(&world), rows(gone, FALLBACK));
    assert_eq!(copied(&world), CODED);
}

/// NEU-18: a probe that fails takes no technique back on the version it was proven on. On
/// another one, nothing proves it any more: the fallbacks are used until a probe answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_probe_that_fails_on_a_new_version_leaves_no_technique_of_the_old_one() {
    let world = world("3.1.0", "").await;
    next(&world, CYCLE).await;
    let proven = rows(("empty_comment", "render_endpoint"), FALLBACK);
    assert_eq!(techniques(&world), proven);
    assert_eq!(copied(&world), COMMENTED);

    let failing = Arc::new(AtomicBool::new(true));
    let (fails, forge) = (failing.clone(), world.destination.clone());
    world.destination.on_api_request(move |_, path| {
        if path.ends_with("/rendered") && fails.load(Ordering::SeqCst) {
            forge.answer_api([Answer::Unavailable(503)]);
        }
    });
    next(&world, DAY).await;
    assert_eq!(techniques(&world), proven);

    world.destination.set_version(Some("3.2.0"));
    next(&world, CYCLE).await;
    assert_eq!(techniques(&world), [[""; 5]; 0]);
    assert_eq!(copied(&world), CODED);

    failing.store(false, Ordering::SeqCst);
    next(&world, CYCLE).await;
    assert_eq!(techniques(&world), proven);
    assert_eq!(copied(&world), COMMENTED);
}

/// A destination that links nothing its connector would unlink has no technique to record.
#[tokio::test(flavor = "multi_thread")]
async fn a_connector_without_techniques_has_no_rows() {
    let mut world = world("5.0.0", SCRATCH).await;
    world.connectors = registry;
    next(&world, CYCLE).await;
    assert_eq!(techniques(&world), [[""; 5]; 0]);
    assert_eq!(elsewhere(&world), [""; 0]);
    assert_eq!(copied(&world)[1], "See ABC-1");
}
