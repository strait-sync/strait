// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One write queue per destination, each at its own pace: a destination that is down or slow
//! holds back neither the others nor the source cursor, catches up from the state, and what
//! a drain reads again from the source, it reads once for every destination behind on it
//! (ENG-A6, ENG-22 to ENG-24).

#[allow(dead_code)]
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use http::Method;
use jiff::{SignedDuration, Timestamp};
use rusqlite::Connection;
use strait_engine::clock::{Clock, FakeClock, Sleep};
use strait_engine::pacing::Pacing;
use strait_engine::sync_log::Kind;
use strait_engine::{Daemon, Registry, Report, Stop};
use strait_fake_forge::Forge;
use strait_sdk::model::Visibility;
use support::{DESTINATION_TOKEN, World, registry};

const CYCLE: SignedDuration = SignedDuration::from_mins(5);

/// A world with a second destination, `spare`, on a forge of its own, `gamma`, whose
/// organization `spares` Strait's account owns.
struct Two {
    world: World,
    spare: Forge,
    /// The requests to the spare that hang now.
    hanging: Arc<AtomicUsize>,
    _dir: tempfile::TempDir,
}

impl Two {
    /// `gamma` holds the configuration of the second forge's instance, past its kind and URL.
    async fn new(gamma: &str) -> Two {
        Two::with("", gamma, "").await
    }

    /// The same, with `top` added to the top level of the configuration and `each` to both
    /// destinations' tables.
    async fn with(top: &str, gamma: &str, each: &str) -> Two {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<OnceLock<FakeClock>> = Arc::default();
        let shared = clock.clone();
        let spare = Forge::serve(dir.path().join("spare"), move || {
            shared.get().map_or(support::T0, |clock| clock.now())
        })
        .await;
        spare.organization("spares");
        spare.user("strait-bot", DESTINATION_TOKEN);
        spare.set_owner("spares", "strait-bot", true);
        std::fs::write(dir.path().join("token"), DESTINATION_TOKEN).unwrap();
        let world = World::configured(
            &format!(
                r#"
                {top}

                [instances.gamma]
                kind = "fake-forge"
                url = "{url}"
                {gamma}

                [credentials.spare]
                instance = "gamma"
                kind = "token"
                token_file = "{token}""#,
                url = spare.url(),
                token = dir.path().join("token").display(),
            ),
            "",
            &format!(
                r#"
                {each}

                [syncs.main.destinations.spare]
                credential = "spare"
                org = "spares"
                {each}"#
            ),
        )
        .await;
        clock.set(world.clock.clone()).unwrap();
        Two {
            world,
            spare,
            hanging: Arc::default(),
            _dir: dir,
        }
    }

    fn open(&self, title: &str) -> u64 {
        self.world
            .source
            .open_issue("acme", "widgets", "ada", title, None)
    }

    /// Runs on a clock that lets a cycle go on without a request that hangs.
    fn impatient(&mut self) {
        let clock = Impatient {
            clock: self.world.clock.clone(),
            hanging: self.hanging.clone(),
        };
        self.world.pacing = Pacing::with_jitter(Arc::new(clock), Arc::new(|ceiling| ceiling));
    }

    /// Changes the visibility of the source's `name`.
    fn turn(&self, name: &str, visibility: Visibility) {
        self.world
            .source
            .update_repository("acme", name, |repository| {
                repository.visibility = visibility;
            });
    }

    /// The visibility of a repository's replicas, on `home` then on the spare.
    fn visibilities(&self, name: &str) -> [Visibility; 2] {
        let of = |forge: &Forge, org: &str| forge.get(org, name).unwrap().visibility;
        [
            of(&self.world.destination, "replicas"),
            of(&self.spare, "spares"),
        ]
    }

    /// Hangs the spare's API requests that `hangs` picks, each until what is returned is
    /// dropped.
    fn hang(&self, hangs: impl Fn(&Method, &str) -> bool + Send + Sync + 'static) -> Sender<()> {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        let hanging = self.hanging.clone();
        self.spare.on_api_request(move |method, path| {
            if hangs(method, path) {
                hanging.fetch_add(1, Ordering::Relaxed);
                // Off the runtime's worker, which may be the one to drive its I/O.
                tokio::task::block_in_place(|| {
                    let _ = held.lock().unwrap().recv();
                });
                hanging.fetch_sub(1, Ordering::Relaxed);
            }
        });
        release
    }

    fn titles(forge: &Forge, org: &str) -> Vec<String> {
        if forge.get(org, "widgets").is_none() {
            return Vec::new();
        }
        let issues = forge.issues(org, "widgets");
        issues.into_iter().map(|issue| issue.title).collect()
    }

    fn home_titles(&self) -> Vec<String> {
        Two::titles(&self.world.destination, "replicas")
    }

    fn spare_titles(&self) -> Vec<String> {
        Two::titles(&self.spare, "spares")
    }

    /// The reads of one object, not of a listing, the source answered since `seen`.
    fn single_reads(&self, seen: usize) -> Vec<String> {
        let mut reads: Vec<String> = self.world.source.requests()[seen..]
            .iter()
            .filter(|request| {
                let object = |kind: &str| {
                    request
                        .path
                        .split_once(kind)
                        .is_some_and(|(_, rest)| rest.starts_with(|c: char| c.is_ascii_digit()))
                };
                object("/issues/") || object("/comments/")
            })
            .map(|request| request.path.clone())
            .collect();
        reads.sort();
        reads
    }
}

/// The source's detection cursor as the state holds it.
fn detection_cursor(world: &World) -> Option<Vec<u8>> {
    Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT blob FROM cursors WHERE scope = 'acme' AND kind = 'repository'",
            [],
            |row| row.get(0),
        )
        .ok()
}

/// The fake clock, but for its deadlines: once a request hangs, one passes two seconds of
/// real time later, which leaves the others time to land, and the clock moves to it.
struct Impatient {
    clock: FakeClock,
    hanging: Arc<AtomicUsize>,
}

impl Clock for Impatient {
    fn now(&self) -> Timestamp {
        self.clock.now()
    }

    fn sleep_until(&self, at: Timestamp) -> Sleep<'_> {
        self.clock.sleep_until(at)
    }

    fn deadline(&self, at: Timestamp) -> Sleep<'_> {
        Box::pin(async move {
            while self.hanging.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            self.clock.sleep_until(at).await;
        })
    }
}

async fn cycle(daemon: &mut Daemon<'_>) -> Report {
    daemon.next_cycle().await.unwrap()
}

/// ENG-A6: with one destination unavailable for a day, the other keeps its lag within one
/// cycle and the source cursor advances; after a restart the first catches up from the state
/// alone. What it missed is read again from the source once, though both destinations are
/// behind on part of it by then.
#[tokio::test(flavor = "multi_thread")]
async fn a_destination_down_for_a_day_holds_back_neither_the_other_nor_the_source() {
    let two = Two::new("").await;
    let world = &two.world;
    let (registry, stop) = (registry(), Stop::default());
    let open = || Daemon::open(&world.config, &world.data, &registry, &world.pacing, &stop);
    let first = two.open("before");
    let mut daemon = open().await.unwrap();
    let report = cycle(&mut daemon).await;
    assert_eq!((report.provisioned, report.failures), (2, 0), "{report:?}");
    assert_eq!(two.spare_titles(), ["before"]);

    // A day of `503`: an issue opened every hour, and a push.
    two.spare.set_down(true);
    let outage = world.now();
    let mut titles = vec!["before".to_string()];
    let mut cursor = detection_cursor(world).expect("a cursor");
    let mut tip = String::new();
    let mut cycles = 0;
    while world.now() < outage + SignedDuration::from_hours(24) {
        if cycles % 12 == 0 {
            let title = format!("hour {}", cycles / 12);
            two.open(&title);
            titles.push(title);
        }
        if cycles == 6 {
            tip = world.commit_on_source("meanwhile");
        }
        let start = world.now();
        cycle(&mut daemon).await;
        cycles += 1;
        // Within the cycle that detected it, and the cycle on time.
        assert_eq!(two.home_titles(), titles, "at {start}");
        assert!(world.now() <= start + CYCLE + SignedDuration::from_mins(1));
        if (cycles - 1) % 12 == 0 {
            let moved = detection_cursor(world).expect("a cursor");
            assert_ne!(moved, cursor, "the source cursor stood still at {start}");
            cursor = moved;
        }
    }
    assert!(cycles >= 286, "{cycles} cycles in a day");
    assert_eq!(support::refs(&world.replica())["refs/heads/main"], tip);
    assert_eq!(two.spare_titles(), ["before"]);

    // Both are behind on one more issue when the second is back: an edit read while both
    // were down, and written nowhere.
    drop(daemon);
    world.source.edit_issue("acme", "widgets", first, |issue| {
        issue.title = "edited".into();
    });
    titles[0] = "edited".into();
    // The newest change, which the source's next listing gives again.
    world.clock.advance(SignedDuration::from_mins(1));
    two.open("newest");
    titles.push("newest".into());
    {
        world.destination.set_down(true);
        let mut daemon = open().await.unwrap();
        cycle(&mut daemon).await;
        world.destination.set_down(false);
    }
    two.spare.set_down(false);
    world.clock.advance(SignedDuration::from_hours(1));

    // After a restart, from the state alone: each object is read once.
    let seen = world.source.requests().len();
    let mut daemon = open().await.unwrap();
    let report = cycle(&mut daemon).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(two.home_titles(), titles);
    assert_eq!(two.spare_titles(), titles);
    let spare = support::refs(&two.spare.path("spares", "widgets"));
    assert_eq!(spare["refs/heads/main"], tip);
    let reads = two.single_reads(seen);
    let mut once = reads.clone();
    once.dedup();
    assert_eq!(reads, once, "an object was read twice in one drain");
    assert_eq!(reads.len(), titles.len() - 1, "{reads:?}");
    // The edited one among them, which both were behind on.
    assert!(reads.iter().any(|path| path.ends_with("/issues/1")));
}

/// A destination whose budget is spent is drained as far as its budget goes, and no
/// further: the cycle ends on time, the other destination is up to date within it, and the
/// slow one gets the rest over the next cycles (ENG-23, ENG-9).
#[tokio::test(flavor = "multi_thread")]
async fn a_destination_with_a_small_budget_never_stretches_the_cycle() {
    let two = Two::new(r#"budgets.api = { windows = [{ limit = 25, period = "10m" }] }"#).await;
    let world = &two.world;
    let titles: Vec<String> = (1..=30).map(|n| format!("issue {n}")).collect();
    for title in &titles {
        two.open(title);
    }
    let registry = registry();
    let mut daemon = Daemon::open(
        &world.config,
        &world.data,
        &registry,
        &world.pacing,
        &Stop::default(),
    )
    .await
    .unwrap();

    let start = world.now();
    let report = cycle(&mut daemon).await;
    // What waits for the budget isn't a failure.
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(two.home_titles(), titles);
    assert!(two.spare_titles().len() < titles.len());
    assert!(world.now() < start + CYCLE, "the cycle stretched");

    let mut cycles = 1;
    while two.spare_titles().len() < titles.len() {
        let due = start + CYCLE * cycles;
        let report = cycle(&mut daemon).await;
        assert_eq!(report.failures, 0, "{report:?}");
        assert!(world.now() < due + CYCLE, "the cycle stretched");
        cycles += 1;
        assert!(cycles < 24, "the slow destination never caught up");
    }
    assert_eq!(two.spare_titles(), titles);
}

/// NEU-21, ENG-23: a command a destination ran halts the repository and counts as a failure
/// even when the cycle has no time left for the restore: only what wasn't sent waits without
/// one.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_escape_halts_and_counts_when_its_restore_has_no_time_left() {
    let mut restored = Vec::new();
    for limit in 10..=24 {
        let window =
            format!(r#"budgets.api = {{ windows = [{{ limit = {limit}, period = "10m" }}] }}"#);
        let two = Two::new(&window).await;
        two.spare.set_commands(true);
        let source = &two.world.source;
        source.open_issue("acme", "widgets", "ada", "One", Some("Text\n/close"));
        let registry = registry();
        let mut daemon = daemon(&two, &registry).await;
        loop {
            let report = cycle(&mut daemon).await;
            let halted = report.halted;
            assert_eq!(report.failures, halted, "{report:?}");
            if halted == 1 {
                break;
            }
        }
        let log = two.world.log();
        let escapes = log
            .iter()
            .filter(|line| line.entry.kind == Kind::FailedEscape);
        assert_eq!(escapes.count(), 1);
        let copy = two.spare.issues("spares", "widgets").remove(0);
        restored.push(copy.body.unwrap().ends_with("Text\n`/close`"));
    }
    assert!(
        restored.contains(&true) && restored.contains(&false),
        "{restored:?}"
    );
}

/// A destination that answers nothing the first time a sync runs costs the source no read of
/// a repository it alone replicates: that repository is read whole once the destination
/// takes it (ENG-23, ENG-59).
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_no_destination_takes_yet_is_read_once_one_does() {
    let world = World::new().await;
    for n in 1..=3 {
        world
            .source
            .open_issue("acme", "widgets", "ada", &format!("issue {n}"), None);
    }
    world.destination.set_down(true);
    let report = world.run_once().await;
    assert_eq!(report.failures, 1, "{report:?}");
    assert_eq!(report.issues_read, 0);

    world.destination.set_down(false);
    world.clock.advance(SignedDuration::from_hours(1));
    let seen = world.source.requests().len();
    let report = world.run_once().await;
    assert_eq!(
        (report.failures, report.issues_created),
        (0, 3),
        "{report:?}"
    );
    let requests = world.source.requests();
    assert!(
        !requests[seen..]
            .iter()
            .any(|request| request.path.contains("/issues/")),
        "the issues were read one by one"
    );
}

/// A write that outlasts its cycle, as a push of a large repository does, holds back only
/// its own destination: the next cycle starts without it, and the source and the other
/// destination go on. The destination joins again once its write has landed (ENG-23).
#[tokio::test(flavor = "multi_thread")]
async fn a_write_that_outlasts_its_cycle_holds_back_only_its_destination() {
    let mut two = Two::new("").await;
    two.impatient();
    let world = &two.world;
    let registry = registry();
    let mut daemon = Daemon::open(
        &world.config,
        &world.data,
        &registry,
        &world.pacing,
        &Stop::default(),
    )
    .await
    .unwrap();
    cycle(&mut daemon).await;

    // The spare's next issue create hangs until it is let go.
    let release =
        two.hang(|method, path| method == Method::POST && path.ends_with("/spares/widgets/issues"));
    two.open("one");
    cycle(&mut daemon).await;
    assert_eq!(two.home_titles(), ["one"]);
    two.open("two");
    let report = cycle(&mut daemon).await;
    assert_eq!(two.home_titles(), ["one", "two"]);
    assert_eq!(two.spare_titles(), Vec::<String>::new());
    assert_eq!(
        report.failures, 0,
        "a busy destination is no failure: {report:?}"
    );

    drop(release);
    let mut cycles = 0;
    while two.spare_titles().len() < 2 {
        cycle(&mut daemon).await;
        cycles += 1;
        assert!(cycles < 5, "the destination never joined again");
    }
    assert_eq!(two.spare_titles(), ["one", "two"]);
}

/// Opens the daemon of a world of two destinations.
async fn daemon<'a>(two: &'a Two, registry: &'a Registry) -> Daemon<'a> {
    let world = &two.world;
    let stop = Stop::default();
    Daemon::open(&world.config, &world.data, registry, &world.pacing, &stop)
        .await
        .unwrap()
}

const PUBLIC: &str = r#"ceiling = "public""#;

/// A queue left running past its cycle goes by a sweep the next ones made old: it opens no
/// replica, whose source may be private by now (ENG-61, ENG-23).
#[tokio::test(flavor = "multi_thread")]
async fn a_queue_past_its_cycle_opens_no_replica() {
    let mut two = Two::with("", "", PUBLIC).await;
    two.impatient();
    two.turn("widgets", Visibility::Private);
    let registry = registry();
    let mut daemon = daemon(&two, &registry).await;
    cycle(&mut daemon).await;
    assert_eq!(two.visibilities("widgets"), [Visibility::Private; 2]);

    // The source opens, and the spare hangs on the write before the replica's widening.
    let release = two.hang(|method, path| {
        method == Method::PATCH && path.ends_with("/repositories/spares/widgets")
    });
    let source = &two.world.source;
    source.update_repository("acme", "widgets", |widgets| {
        widgets.visibility = Visibility::Public;
        widgets.description = Some("Gears".into());
    });
    let report = cycle(&mut daemon).await;
    assert_eq!(report.widened, 1, "{report:?}");
    assert_eq!(
        two.visibilities("widgets"),
        [Visibility::Public, Visibility::Private]
    );

    // It closes again before that write lands.
    two.turn("widgets", Visibility::Private);
    cycle(&mut daemon).await;
    drop(release);
    for _ in 0..3 {
        let report = cycle(&mut daemon).await;
        assert_eq!(report.widened, 0, "opened from an old sweep: {report:?}");
        assert_eq!(two.visibilities("widgets"), [Visibility::Private; 2]);
    }
    let spare = two.spare.get("spares", "widgets").unwrap();
    assert_eq!(spare.description.as_deref(), Some("Gears"));
}

/// ENG-7, ENG-61: a replica whose source goes private is narrowed within the cycle that
/// detects it, though its destination is still at a write of an earlier one, whether that
/// write is to it or to another.
#[tokio::test(flavor = "multi_thread")]
async fn a_busy_destination_still_gets_its_narrowings() {
    let mut two = Two::with("", "", PUBLIC).await;
    two.impatient();
    two.world.source.repository("acme", "gadgets");
    let registry = registry();
    let mut daemon = daemon(&two, &registry).await;
    cycle(&mut daemon).await;
    for name in ["widgets", "gadgets"] {
        assert_eq!(two.visibilities(name), [Visibility::Public; 2]);
    }

    let release =
        two.hang(|method, path| method == Method::POST && path.ends_with("/spares/widgets/issues"));
    two.open("one");
    cycle(&mut daemon).await;
    for name in ["widgets", "gadgets"] {
        two.turn(name, Visibility::Private);
    }
    let report = cycle(&mut daemon).await;
    for name in ["widgets", "gadgets"] {
        assert_eq!(two.visibilities(name), [Visibility::Private; 2], "{name}");
    }
    assert_eq!((report.narrowed, report.failures), (4, 0), "{report:?}");
    assert_eq!(two.spare_titles(), Vec::<String>::new());

    // One that opens meanwhile waits for the destination's queue.
    two.turn("gadgets", Visibility::Public);
    cycle(&mut daemon).await;
    assert_eq!(
        two.visibilities("gadgets"),
        [Visibility::Public, Visibility::Private]
    );
    drop(release);
    let mut cycles = 0;
    while two.visibilities("gadgets") != [Visibility::Public; 2] {
        let report = cycle(&mut daemon).await;
        assert_eq!(report.failures, 0, "{report:?}");
        cycles += 1;
        assert!(cycles < 5, "the destination never joined again");
    }
    assert_eq!(two.spare_titles(), ["one"]);
    assert_eq!(two.visibilities("widgets"), [Visibility::Private; 2]);
}

/// A destination whose probe takes longer than a cycle leaves the others their narrowings
/// and their writes of that cycle (ENG-23, ENG-61).
#[tokio::test(flavor = "multi_thread")]
async fn a_probe_longer_than_the_cycle_starves_no_other_destination() {
    let two = Two::with(r#"cycle = "1m""#, "", PUBLIC).await;
    let registry = registry();
    let mut daemon = daemon(&two, &registry).await;
    cycle(&mut daemon).await;

    let clock = two.world.clock.clone();
    two.spare.on_api_request(move |_, path| {
        if path.ends_with("/namespaces/spares") {
            clock.advance(SignedDuration::from_secs(90));
        }
    });
    two.turn("widgets", Visibility::Private);
    two.open("one");
    let report = cycle(&mut daemon).await;
    assert_eq!(two.visibilities("widgets")[0], Visibility::Private);
    assert_eq!(two.home_titles(), ["one"], "{report:?}");
}

/// A destination that takes requests and answers none is given up on for the cycle, which
/// counts a failure and serves the others (ENG-23).
#[tokio::test(flavor = "multi_thread")]
async fn a_probe_that_never_answers_is_given_up_on() {
    let mut two = Two::new("").await;
    two.impatient();
    let registry = registry();
    let mut daemon = daemon(&two, &registry).await;
    cycle(&mut daemon).await;

    let release = two.hang(|_, _| true);
    two.open("one");
    let cycled = tokio::time::timeout(Duration::from_secs(20), cycle(&mut daemon)).await;
    let report = cycled.expect("the cycle waited for the destination's answer");
    assert_eq!(two.home_titles(), ["one"]);
    assert_eq!(report.failures, 1, "{report:?}");

    drop(release);
    let mut cycles = 0;
    while two.spare_titles().is_empty() {
        cycle(&mut daemon).await;
        cycles += 1;
        assert!(cycles < 5, "the destination never joined again");
    }
}

/// Each destination that fails is counted, when they all do too.
#[tokio::test(flavor = "multi_thread")]
async fn every_failed_destination_is_counted() {
    let mut two = Two::new("").await;
    let sync = two.world.config.syncs.get_mut("main").unwrap();
    for destination in sync.destinations.values_mut() {
        destination.org = Some("nowhere".into());
    }
    let report = two.world.run_once().await;
    assert_eq!(report.failures, 2, "{report:?}");
}
