// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Replicas renamed on the destination by someone else, whose old path another repository
//! took since: replicas are keyed by id, never by path (ADR 0009), so everything Strait does
//! to one goes where its id is, and the other repository is left as it is (tickets #126 and
//! #128: GIT-9, GIT-13, GIT-34, ENG-32, ENG-63, FJ-17).

#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use jiff::SignedDuration;
use strait_engine::Report;
use strait_engine::purge::Selector;
use strait_engine::sync_log::Kind;
use strait_fake_forge::{Answer, Forge, Recorded};
use strait_sdk::model::Visibility;
use support::{World, refs, sh};

/// `replicas/widgets` renamed to `gears`, and a new `replicas/widgets` with nothing in it.
fn rename_and_take(world: &World) {
    world.destination.rename("replicas", "widgets", "gears");
    world.destination.repository("replicas", "widgets");
}

/// Renames the replica just as the forge gets an issue Strait creates in it, too late for the
/// lookup before that create: the repository that takes its path, changed by `make`, answers it.
fn rename_as_an_issue_is_created(world: &World, make: impl Fn(&Forge) + Send + Sync + 'static) {
    let forge = world.destination.clone();
    world.destination.on_api_request(move |method, path| {
        if method == http::Method::POST && path.ends_with("/replicas/widgets/issues") {
            forge.rename("replicas", "widgets", "gears");
            forge.repository("replicas", "widgets");
            make(&forge);
        }
    });
}

/// The bare repository of the replica, where it was renamed to.
fn gears(world: &World) -> PathBuf {
    world.destination.path("replicas", "gears")
}

/// The new repository at the replica's old path gets a `branch` with a commit of its own.
fn commit_on_other(world: &World, branch: &str) {
    sh(
        &world.dir,
        &format!(
            "git init -q -b {branch} other-{branch} && cd other-{branch}
             echo theirs > theirs && git add theirs && git commit -qm theirs
             git push -q {other} {branch}",
            other = world.replica().display()
        ),
    );
}

/// The branches and tags of a bare repository.
fn replicated(repository: PathBuf) -> BTreeMap<String, String> {
    refs(&repository)
        .into_iter()
        .filter(|(name, _)| !name.starts_with("refs/strait/"))
        .collect()
}

fn source(world: &World) -> BTreeMap<String, String> {
    refs(&world.source.path("acme", "widgets"))
}

/// The path the sync state records for the replica of acme's `widgets`.
fn recorded(world: &World) -> String {
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT copy_owner || '/' || copy_name FROM copies
             WHERE kind = 'repository' AND key = ?1",
            [world.origin("widgets").key],
            |row| row.get(0),
        )
        .unwrap()
}

async fn next_cycle(world: &World) -> Report {
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await
}

/// A new branch, a moved one and a deleted one land on the replica, and change nothing in the
/// repository at its old path, which has no branch of those names.
#[tokio::test(flavor = "multi_thread")]
async fn refs_follow_a_renamed_replica_and_spare_an_empty_repository_at_its_old_path() {
    let world = World::new().await;
    world.run_once().await;
    rename_and_take(&world);

    world.commit_on_source("two");
    world.push(&format!(
        "git push -q {widgets} main:refs/heads/new :feature",
        widgets = world.source.path("acme", "widgets").display()
    ));
    let report = next_cycle(&world).await;
    assert_eq!(
        (
            report.refs_pushed,
            report.refs_deleted,
            report.corrections,
            report.failures
        ),
        (2, 1, 0, 0),
        "{report:?}"
    );
    assert_eq!(replicated(gears(&world)), source(&world));
    assert_eq!(refs(&world.replica()), BTreeMap::new());
    assert!(world.log().is_empty(), "{:#?}", world.log());
    assert_eq!(recorded(&world), "replicas/gears");
}

/// The same where the repository at the old path has branches of those names: a lease that
/// would fail there is never sent, and nothing is taken for drift (GIT-13).
#[tokio::test(flavor = "multi_thread")]
async fn refs_follow_a_renamed_replica_and_spare_the_branches_of_the_repository_at_its_old_path() {
    let world = World::new().await;
    world.run_once().await;
    rename_and_take(&world);
    for branch in ["main", "feature", "new"] {
        commit_on_other(&world, branch);
    }
    let theirs = refs(&world.replica());
    assert_eq!(theirs.len(), 3, "{theirs:?}");

    world.commit_on_source("two");
    world.push(&format!(
        "git push -q {widgets} main:refs/heads/new :feature",
        widgets = world.source.path("acme", "widgets").display()
    ));
    let report = next_cycle(&world).await;
    assert_eq!(
        (
            report.refs_pushed,
            report.refs_deleted,
            report.corrections,
            report.failures
        ),
        (2, 1, 0, 0),
        "{report:?}"
    );
    assert_eq!(replicated(gears(&world)), source(&world));
    assert_eq!(refs(&world.replica()), theirs);
    assert!(world.log().is_empty(), "{:#?}", world.log());
}

/// Drift on a renamed replica is corrected on it, and its overwritten tip kept there: the
/// repository at its old path is neither read for drift nor corrected (GIT-13).
#[tokio::test(flavor = "multi_thread")]
async fn drift_on_a_renamed_replica_is_corrected_there() {
    let world = World::new().await;
    world.run_once().await;
    let drifted = world.drift("main", "native");
    rename_and_take(&world);
    commit_on_other(&world, "main");
    let theirs = refs(&world.replica());

    let tip = world.commit_on_source("two");
    let report = next_cycle(&world).await;
    assert_eq!((report.corrections, report.failures), (1, 0), "{report:?}");
    let held = refs(&gears(&world));
    assert_eq!(held["refs/heads/main"], tip);
    let kept: Vec<_> = held
        .iter()
        .filter(|(name, _)| name.starts_with("refs/strait/overwritten/heads/main/"))
        .map(|(_, value)| value.clone())
        .collect();
    assert_eq!(kept, [drifted]);
    assert_eq!(refs(&world.replica()), theirs);
}

/// A replica deleted, its path taken by another repository: its id finds nothing, so nothing
/// is pushed, no drift is found, and the run says that it couldn't.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_pushed_to_the_repository_at_a_deleted_replicas_path() {
    let world = World::new().await;
    world.run_once().await;
    world.destination.delete("replicas", "widgets");
    world.destination.repository("replicas", "widgets");
    commit_on_other(&world, "main");
    let theirs = refs(&world.replica());

    world.commit_on_source("two");
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.refs_pushed, report.corrections),
        (0, 0),
        "{report:?}"
    );
    assert!(report.failures > 0, "{report:?}");
    assert_eq!(refs(&world.replica()), theirs);
    assert!(world.log().is_empty(), "{:#?}", world.log());
}

/// ENG-32: a replica its id still finds isn't `missing` because another repository holds the
/// path it was recorded at. The copy looked for there is no deleted one either: it isn't
/// created again, there or on the replica, and its update lands on it once the replica is
/// found.
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_replica_is_not_missing_and_its_copies_are_not_taken_for_deleted() {
    let world = World::new().await;
    let issue = world
        .source
        .open_issue("acme", "widgets", "ada", "First", Some("It breaks."));
    world.run_once().await;
    rename_and_take(&world);

    world.clock.advance(SignedDuration::from_mins(1));
    world.source.edit_issue("acme", "widgets", issue, |source| {
        source.body = Some("It breaks often.".into());
    });
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.missing, report.disconnected, report.issues_created),
        (0, 0, 0),
        "{report:?}"
    );
    assert_eq!(recorded(&world), "replicas/gears");

    let report = next_cycle(&world).await;
    assert_eq!(
        (report.missing, report.issues_created, report.failures),
        (0, 0, 0),
        "{report:?}"
    );
    let copies = world.destination.issues("replicas", "gears");
    assert_eq!(copies.len(), 1);
    let body = copies[0].body.as_deref().unwrap();
    assert!(body.contains("It breaks often."), "{body}");
    assert!(world.destination.issues("replicas", "widgets").is_empty());
    let recreated = world
        .log()
        .iter()
        .any(|logged| logged.entry.kind == Kind::Correction);
    assert!(!recreated, "{:#?}", world.log());
}

/// The removal of a copy whose replica moved isn't taken for done because the repository at
/// the old path has no such copy (ENG-75).
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_deleted_at_the_source_goes_from_a_renamed_replica() {
    let world = World::new().await;
    let issue = world
        .source
        .open_issue("acme", "widgets", "ada", "First", Some("It breaks."));
    let comment = world
        .source
        .comment("acme", "widgets", issue, "ada", "Same here.");
    world.run_once().await;
    let copy = world.destination.issues("replicas", "widgets")[0].number;
    assert_eq!(
        world
            .destination
            .comments("replicas", "widgets", copy)
            .len(),
        1
    );
    rename_and_take(&world);

    world.clock.advance(SignedDuration::from_mins(1));
    world.source.delete_comment("acme", "widgets", comment);
    world.source.edit_issue("acme", "widgets", issue, |source| {
        source.body = Some("It breaks often.".into());
    });
    next_cycle(&world).await;
    next_cycle(&world).await;
    let report = next_cycle(&world).await;
    assert_eq!((report.missing, report.failures), (0, 0), "{report:?}");
    let left = world.destination.comments("replicas", "gears", copy);
    assert!(left.is_empty(), "{left:?}");
}

/// ENG-63: with `archive_orphaned`, an orphan renamed on the destination is archived where it
/// is, once, and the repository at its old path isn't.
#[tokio::test(flavor = "multi_thread")]
async fn an_orphan_renamed_on_the_destination_is_archived_there() {
    let world = World::with("archive_orphaned = true").await;
    world.run_once().await;
    rename_and_take(&world);
    let other = world.destination.get("replicas", "widgets").unwrap();
    world.source.delete("acme", "widgets");

    let report = next_cycle(&world).await;
    assert_eq!((report.orphaned, report.failures), (1, 0), "{report:?}");
    let replica = world.destination.get("replicas", "gears").unwrap();
    assert!(replica.archived);
    assert_eq!(world.destination.get("replicas", "widgets"), Some(other));

    let report = next_cycle(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
}

/// ENG-61: a narrowing finds a replica renamed on the destination, which would stay more open
/// than its source if it were taken for a lost one.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_renamed_on_the_destination_is_narrowed_there() {
    let world = World::with("ceiling = \"public\"").await;
    world.run_once().await;
    let visibility = |name: &str| world.destination.get("replicas", name).unwrap().visibility;
    assert_eq!(visibility("widgets"), Visibility::Public);
    rename_and_take(&world);
    world
        .source
        .update_repository("acme", "widgets", |widgets| {
            widgets.visibility = Visibility::Private;
        });

    let report = next_cycle(&world).await;
    assert_eq!(
        (report.narrowed, report.missing, report.failures),
        (1, 0, 0),
        "{report:?}"
    );
    assert_eq!(visibility("gears"), Visibility::Private);
    assert_eq!(visibility("widgets"), Visibility::Public);
}

/// The path a write of the replica answers is recorded, a write of its settings included, and
/// not that of a rename alone.
#[tokio::test(flavor = "multi_thread")]
async fn the_path_a_settings_write_answers_is_recorded() {
    let world = World::new().await;
    world.source.organization("elsewhere");
    world.run_once().await;
    let key = world.origin("widgets").key;
    rename_and_take(&world);
    world.source.transfer("acme", "widgets", "elsewhere");

    let report = next_cycle(&world).await;
    assert_eq!((report.orphaned, report.failures), (1, 0), "{report:?}");
    let recorded: String = rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT copy_name FROM copies WHERE kind = 'repository' AND key = ?1",
            [key],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(recorded, "gears");
}

/// An override always wins (ENG-66): a replica someone moved off it is renamed back once
/// Strait finds it elsewhere, unless another repository took the path, which is left alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_moved_off_its_override_goes_back_when_its_path_is_free() {
    let world = World::with("paths = { \"acme/widgets\" = \"widgets\" }").await;
    world.run_once().await;
    world.destination.rename("replicas", "widgets", "gears");
    world.commit_on_source("two");
    let report = next_cycle(&world).await;
    assert_eq!((report.refs_pushed, report.failures), (1, 0), "{report:?}");
    assert_eq!(recorded(&world), "replicas/gears");

    let report = next_cycle(&world).await;
    assert_eq!((report.renamed, report.failures), (1, 0), "{report:?}");
    assert_eq!(recorded(&world), "replicas/widgets");
}

/// A purge lists and deletes the kept tips of the replica, and not those of a repository that
/// took its path.
#[tokio::test(flavor = "multi_thread")]
async fn a_purge_reaches_a_renamed_replica() {
    let world = World::new().await;
    world.run_once().await;
    world.drift("main", "native");
    world.commit_on_source("two");
    world.run_once().await;
    rename_and_take(&world);
    commit_on_other(&world, "main");
    sh(
        &world.replica(),
        "git update-ref refs/strait/overwritten/heads/main/20260101T000000Z refs/heads/main",
    );
    let theirs = refs(&world.replica());

    let plan = world
        .plan_purge("acme/widgets", &Selector::Ref("main".into()))
        .await
        .unwrap();
    assert_eq!(plan.targets.len(), 1, "{plan:?}");
    let purged = world.purge(&plan).await;
    assert_eq!((purged.deleted, purged.kept.len()), (1, 0), "{purged:?}");
    let kept = refs(&gears(&world))
        .into_keys()
        .filter(|name| name.starts_with("refs/strait/overwritten/"))
        .count();
    assert_eq!(kept, 0);
    assert_eq!(refs(&world.replica()), theirs);
}

/// GIT-21: the LFS objects a ref needs are uploaded where the ref goes.
#[tokio::test(flavor = "multi_thread")]
async fn lfs_objects_follow_a_renamed_replica() {
    let world = World::new().await;
    world.run_once().await;
    rename_and_take(&world);

    let pointer = world.source.lfs_object("acme", "widgets", b"a large file");
    std::fs::write(world.dir.join("work/large.bin"), &pointer).unwrap();
    world.push(&format!(
        "git checkout -q main && git add large.bin && git commit -qm large
         git push -q {widgets} main",
        widgets = world.source.path("acme", "widgets").display()
    ));
    let report = next_cycle(&world).await;
    assert_eq!((report.refs_pushed, report.failures), (1, 0), "{report:?}");
    let held = |name: &str| world.destination.lfs_objects("replicas", name).len();
    assert_eq!((held("gears"), held("widgets")), (1, 0));
}

/// ENG-77: what refuses a write at the path a replica left is another repository. The copy
/// isn't set aside for it: it lands on the replica once that is found.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_of_the_repository_at_the_old_path_sets_no_copy_aside() {
    let world = World::new().await;
    world.run_once().await;
    rename_as_an_issue_is_created(&world, |forge| {
        forge.update_repository("replicas", "widgets", |widgets| widgets.archived = true);
    });

    world.clock.advance(SignedDuration::from_mins(1));
    world
        .source
        .open_issue("acme", "widgets", "ada", "First", Some("It breaks."));
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.rejected, report.missing, report.issues_created),
        (0, 0, 0),
        "{report:?}"
    );

    let report = next_cycle(&world).await;
    assert_eq!(
        (report.issues_created, report.failures),
        (1, 0),
        "{report:?}"
    );
    assert_eq!(world.destination.issues("replicas", "gears").len(), 1);
    assert!(world.destination.issues("replicas", "widgets").is_empty());
}

/// ENG-77: the same where the other repository takes the write for an invalid one.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_invalid_for_the_repository_at_the_old_path_sets_no_copy_aside() {
    let world = World::new().await;
    world.run_once().await;
    rename_as_an_issue_is_created(&world, |_| {});
    world
        .destination
        .refuse_writes(422, |_, path, _| path.contains("/replicas/widgets/"));

    world.clock.advance(SignedDuration::from_mins(1));
    world
        .source
        .open_issue("acme", "widgets", "ada", "First", Some("It breaks."));
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.rejected, report.missing, report.failures),
        (0, 0, 1),
        "{report:?}"
    );

    let report = next_cycle(&world).await;
    assert_eq!(
        (report.issues_created, report.failures),
        (1, 0),
        "{report:?}"
    );
    assert_eq!(world.destination.issues("replicas", "gears").len(), 1);
}

/// GIT-14, GIT-34: a release whose tag was found on the replica is written there too, and not
/// in the repository at its old path, which a forge would give the tag.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_lands_where_its_tag_was_found() {
    let world = World::new().await;
    world.run_once().await;
    rename_and_take(&world);
    commit_on_other(&world, "main");
    sh(&world.replica(), "git tag v1 main");

    world.clock.advance(SignedDuration::from_mins(1));
    let id = world.source.create_release("acme", "widgets", "ada", "v1");
    world
        .source
        .add_asset("acme", "widgets", id, "widgets.bin", b"\x7fELF");
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.releases_created, report.rejected, report.failures),
        (1, 0, 0),
        "{report:?}"
    );
    let landed = world.destination.releases("replicas", "gears");
    assert_eq!((landed.len(), landed[0].assets.len()), (1, 1));
    let theirs = world.destination.releases("replicas", "widgets");
    assert!(theirs.is_empty(), "{theirs:?}");
}

/// ENG-83: what became of a create that got no answer is looked for on the replica, wherever
/// it was renamed since: the other repository doesn't hold it, and it isn't created twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_create_with_no_answer_is_found_on_a_renamed_replica() {
    let world = World::new().await;
    world.run_once().await;
    world.clock.advance(SignedDuration::from_mins(1));
    world.source.create_milestone("acme", "widgets", "Next");
    // It lands, and its answer is lost.
    let forge = world.destination.clone();
    world.destination.on_api_request(move |method, path| {
        if method == http::Method::POST && path.ends_with("/milestones") {
            forge.answer_api([Answer::UnavailableAfter(502)]);
        }
    });
    let report = next_cycle(&world).await;
    assert_eq!(report.failures, 1, "{report:?}");
    world.destination.on_api_request(|_, _| {});
    assert_eq!(
        world.destination.milestones("replicas", "widgets").len(),
        1,
        "it landed"
    );
    rename_and_take(&world);

    for _ in 0..3 {
        world.clock.advance(SignedDuration::from_mins(10));
        next_cycle(&world).await;
    }
    let held = |name| world.destination.milestones("replicas", name).len();
    assert_eq!((held("gears"), held("widgets")), (1, 0));
}

/// What a repository of the destination holds, but for its refs: its issues with their comments,
/// its attachments, its labels, its milestones and its releases.
fn objects(world: &World, name: &str) -> String {
    let (forge, owner) = (&world.destination, "replicas");
    let issues: Vec<_> = forge
        .issues(owner, name)
        .into_iter()
        .map(|issue| (forge.comments(owner, name, issue.number), issue))
        .collect();
    format!(
        "{issues:#?} {:#?} {:#?} {:#?} {:#?}",
        forge.attachments(owner, name),
        forge.labels(owner, name),
        forge.milestones(owner, name),
        forge.releases(owner, name)
    )
}

/// How many times the destination was asked where a repository is by its id, since `seen`.
fn lookups(world: &World, seen: usize) -> usize {
    let requests = world.destination.requests();
    requests[seen..]
        .iter()
        .filter(|request| request.path.starts_with("/api/repository-ids/"))
        .count()
}

/// A replica with an issue #1, renamed, and another repository at its old path with an issue #1
/// of its own.
async fn renamed_with_an_issue_on_each() -> World {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "First", Some("It breaks."));
    let report = world.run_once().await;
    assert_eq!((report.issues_created, report.failures), (1, 0));
    rename_and_take(&world);
    world
        .destination
        .open_issue("replicas", "widgets", "strait-bot", "Theirs", None);
    world.clock.advance(SignedDuration::from_mins(1));
    world
}

/// ENG-32, FJ-17: what is created on the source since goes to the replica, in the cycle that
/// finds it, and none of it to the repository at its old path, whose issue #1 gets no comment and
/// no attachment. Each is the only thing its cycle writes: nothing else finds the replica first.
#[tokio::test(flavor = "multi_thread")]
async fn a_create_goes_to_a_renamed_replica_and_spares_the_repository_at_its_old_path() {
    type Change = fn(&World);
    type Held = fn(&World) -> usize;
    let cases: [(&str, Change, Held); 5] = [
        (
            "an issue",
            |world| {
                world
                    .source
                    .open_issue("acme", "widgets", "ada", "Second", None);
            },
            |world| world.destination.issues("replicas", "gears").len() - 1,
        ),
        (
            "a comment",
            |world| {
                world
                    .source
                    .comment("acme", "widgets", 1, "ada", "Same here.");
            },
            |world| world.destination.comments("replicas", "gears", 1).len(),
        ),
        (
            "an attachment",
            |world| {
                let shot = world.source.attach("shot.png", b"\x89PNG");
                world.source.edit_issue("acme", "widgets", 1, |issue| {
                    issue.body = Some(format!("It breaks: ![]({shot})"));
                });
            },
            |world| world.destination.attachments("replicas", "gears").len(),
        ),
        (
            "a label",
            |world| {
                world
                    .source
                    .create_label("acme", "widgets", "bug", "d73a4a");
            },
            |world| world.destination.labels("replicas", "gears").len(),
        ),
        (
            "a milestone",
            |world| {
                world.source.create_milestone("acme", "widgets", "Next");
            },
            |world| world.destination.milestones("replicas", "gears").len(),
        ),
    ];
    for (what, change, held) in cases {
        let world = renamed_with_an_issue_on_each().await;
        let theirs = objects(&world, "widgets");
        assert_eq!(held(&world), 0, "{what}");
        change(&world);

        let report = next_cycle(&world).await;
        assert_eq!(objects(&world, "widgets"), theirs, "{what}");
        assert_eq!(held(&world), 1, "{what}: {report:?}");
        assert_eq!(
            (report.refs_pushed, report.missing, report.failures),
            (0, 0, 0),
            "{what}: {report:?}"
        );
        assert_eq!(recorded(&world), "replicas/gears", "{what}");
    }
}

/// The same for an asset whose upload is tried again, its release on the replica already: nothing
/// lists the replica's tags for it.
#[tokio::test(flavor = "multi_thread")]
async fn an_asset_goes_to_its_release_on_a_renamed_replica() {
    let world = World::new().await;
    world.run_once().await;
    world.clock.advance(SignedDuration::from_mins(1));
    let id = world.source.create_release("acme", "widgets", "ada", "v1");
    world
        .source
        .add_asset("acme", "widgets", id, "widgets.bin", b"\x7fELF");
    world
        .destination
        .refuse_writes(502, |_, path, _| path.contains("/assets"));
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.releases_created, report.assets_created),
        (1, 0),
        "{report:?}"
    );
    world.destination.accept_writes();
    rename_and_take(&world);
    let theirs = objects(&world, "widgets");

    let report = next_cycle(&world).await;
    assert_eq!(
        (report.assets_created, report.failures),
        (1, 0),
        "{report:?}"
    );
    let landed = world.destination.releases("replicas", "gears");
    assert_eq!((landed.len(), landed[0].assets.len()), (1, 1));
    assert_eq!(objects(&world, "widgets"), theirs);
}

/// ENG-32: a replica deleted, its path taken by another repository, is `missing` as soon as
/// something is to be created in it, and the other repository gets nothing.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_created_in_the_repository_at_a_deleted_replicas_path() {
    let world = World::new().await;
    world.run_once().await;
    world.destination.delete("replicas", "widgets");
    world.destination.repository("replicas", "widgets");

    world.clock.advance(SignedDuration::from_mins(1));
    world
        .source
        .open_issue("acme", "widgets", "ada", "First", None);
    world
        .source
        .create_label("acme", "widgets", "bug", "d73a4a");
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.missing, report.issues_created, report.labels_created),
        (1, 0, 0),
        "{report:?}"
    );
    assert!(world.destination.issues("replicas", "widgets").is_empty());
    assert!(world.destination.labels("replicas", "widgets").is_empty());
}

/// A replica that can't be looked for gets nothing, which the run counts, and what was to be
/// created lands on it once it is found.
#[tokio::test(flavor = "multi_thread")]
async fn a_create_waits_for_a_replica_that_could_not_be_looked_for() {
    let world = renamed_with_an_issue_on_each().await;
    let theirs = objects(&world, "widgets");
    world.source.create_milestone("acme", "widgets", "Next");
    // The probe that opens the cycle finds the replica, which it doesn't record.
    let (forge, probed) = (world.destination.clone(), AtomicBool::new(false));
    world.destination.on_api_request(move |_, path| {
        if path.ends_with("/gears/permissions") {
            probed.store(true, Ordering::SeqCst);
        }
        if path.starts_with("/api/repository-ids/") && probed.load(Ordering::SeqCst) {
            forge.answer_api([Answer::Unavailable(502)]);
        }
    });
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.missing, report.milestones_created),
        (0, 0),
        "{report:?}"
    );
    assert!(report.failures > 0, "{report:?}");
    assert_eq!(objects(&world, "widgets"), theirs);

    world.destination.on_api_request(|_, _| {});
    world.clock.advance(SignedDuration::from_mins(10));
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.milestones_created, report.failures),
        (1, 0),
        "{report:?}"
    );
    assert_eq!(world.destination.milestones("replicas", "gears").len(), 1);
    assert_eq!(objects(&world, "widgets"), theirs);
}

/// ENG-32: one lookup serves all that a batch creates in a replica, and a cycle that creates
/// nothing makes none.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_is_looked_up_once_for_all_that_is_created_in_it() {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "First", Some("It breaks."));
    world.run_once().await;

    // An idle cycle, then one that only updates.
    let seen = world.destination.requests().len();
    let report = next_cycle(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(lookups(&world, seen), 0);
    world.source.edit_issue("acme", "widgets", 1, |issue| {
        issue.body = Some("It breaks often.".into());
    });
    let seen = world.destination.requests().len();
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.issues_updated, report.failures),
        (1, 0),
        "{report:?}"
    );
    assert_eq!(lookups(&world, seen), 0);

    world.clock.advance(SignedDuration::from_mins(1));
    world
        .source
        .create_label("acme", "widgets", "bug", "d73a4a");
    world.source.create_milestone("acme", "widgets", "Next");
    let issue = world
        .source
        .open_issue("acme", "widgets", "ada", "Second", None);
    world
        .source
        .comment("acme", "widgets", issue, "ada", "Same here.");
    let seen = world.destination.requests().len();
    let report = next_cycle(&world).await;
    assert_eq!(
        (
            report.labels_created,
            report.milestones_created,
            report.issues_created,
            report.comments_created,
            report.failures
        ),
        (1, 1, 1, 1, 0),
        "{report:?}"
    );
    assert_eq!(lookups(&world, seen), 1);
}

/// ENG-32: a push may take long, and the replica be renamed meanwhile: what is created after it
/// doesn't go by the lookup that preceded it.
#[tokio::test(flavor = "multi_thread")]
async fn a_create_after_a_push_looks_for_the_replica_again() {
    let world = World::new().await;
    world.run_once().await;
    world.clock.advance(SignedDuration::from_mins(1));
    world.commit_on_source("two");
    world
        .source
        .open_issue("acme", "widgets", "ada", "First", None);
    let (forge, seen) = (
        world.destination.clone(),
        world.destination.requests().len(),
    );
    let renamed = AtomicBool::new(false);
    world.destination.on_api_request(move |_, _| {
        let pushed = forge.requests()[seen..].iter().any(|request| {
            request.method == http::Method::POST && request.path.contains("git-receive-pack")
        });
        if pushed && !renamed.swap(true, Ordering::SeqCst) {
            forge.rename("replicas", "widgets", "gears");
            forge.repository("replicas", "widgets");
        }
    });
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.refs_pushed, report.issues_created, report.failures),
        (1, 1, 0),
        "{report:?}"
    );
    let held = |name| world.destination.issues("replicas", name).len();
    assert_eq!((held("gears"), held("widgets")), (1, 0));
}

/// An archived replica of acme's `widgets`, whose source has an issue to create since.
async fn archived_with_an_issue_due() -> World {
    let world = World::new().await;
    world.run_once().await;
    world.clock.advance(SignedDuration::from_mins(1));
    world
        .source
        .update_repository("acme", "widgets", |widgets| widgets.archived = true);
    let report = next_cycle(&world).await;
    assert_eq!((report.archived, report.failures), (1, 0), "{report:?}");
    world.clock.advance(SignedDuration::from_mins(1));
    world
        .source
        .open_issue("acme", "widgets", "ada", "First", Some("It breaks."));
    world
}

/// ENG-32: a batch that found the replica as it unarchived it goes by that no more once a later
/// lookup finds none, or fails: the replica was deleted since, or renamed, and its path taken.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_created_by_an_earlier_lookup_once_a_later_one_fails() {
    let is_lookup = |path: &str| path.starts_with("/api/repository-ids/");
    for deleted in [true, false] {
        let world = archived_with_an_issue_due().await;
        world.commit_on_source("two");
        world
            .source
            .update_repository("acme", "widgets", |widgets| widgets.archived = false);
        // The lookup that unarchives the replica finds it; the push's own, next, doesn't.
        let (forge, count) = (world.destination.clone(), AtomicUsize::new(0));
        world.destination.on_api_request(move |_, path| {
            if !is_lookup(path) || count.fetch_add(1, Ordering::SeqCst) != 1 {
                return;
            }
            if deleted {
                forge.delete("replicas", "widgets");
            } else {
                forge.rename("replicas", "widgets", "gears");
                forge.answer_api([Answer::Unavailable(502)]);
            }
            forge.repository("replicas", "widgets");
        });
        let report = next_cycle(&world).await;
        assert_eq!(report.unarchived, 1, "{report:?}");
        assert!(report.failures > 0, "{report:?}");
        assert_eq!(report.missing, usize::from(deleted), "{report:?}");
        let theirs = world.destination.issues("replicas", "widgets");
        assert!(theirs.is_empty(), "deleted: {deleted}, {theirs:?}");
    }
}

/// ENG-25, ENG-32: a create for an archived replica lands on it in the same cycle, where its
/// unarchiving found it renamed, and the repository at its old path gets nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_create_lands_where_unarchiving_found_the_replica() {
    let is_lookup = |path: &str| path.starts_with("/api/repository-ids/");
    let world = archived_with_an_issue_due().await;
    let seen = world.destination.requests().len();
    next_cycle(&world).await;
    let requests = world.destination.requests().split_off(seen);
    let create = |request: &Recorded| {
        request.method == http::Method::POST && request.path.ends_with("/issues")
    };
    let created = requests.iter().position(create).expect("the create");
    let before = requests[..created].iter();
    let before = before.filter(|request| is_lookup(&request.path)).count();
    assert!(before > 0, "the replica is looked up to be unarchived");

    for renamed_at in 1..=before {
        let world = archived_with_an_issue_due().await;
        let (forge, count) = (world.destination.clone(), AtomicUsize::new(0));
        world.destination.on_api_request(move |_, path| {
            if is_lookup(path) && count.fetch_add(1, Ordering::SeqCst) + 1 == renamed_at {
                forge.rename("replicas", "widgets", "gears");
                forge.repository("replicas", "widgets");
            }
        });
        let report = next_cycle(&world).await;
        assert_eq!(report.failures, 0, "{renamed_at}: {report:?}");
        let held = |name| world.destination.issues("replicas", name).len();
        assert_eq!((held("gears"), held("widgets")), (1, 0), "{renamed_at}");
    }
}
