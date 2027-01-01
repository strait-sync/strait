// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Releases and their assets from a fake-forge source to a fake-forge destination: written
//! published, after their tag, their assets' bytes moved by the engine, and removed when the
//! source turns them back into drafts (ticket #36).

#[allow(dead_code)]
mod support;

use std::sync::{Arc, Mutex};

use http::Method;
use jiff::SignedDuration;
use strait_engine::Report;
use strait_engine::sync_log::Kind;
use strait_fake_forge::api::Release;
use strait_sdk::protocol::{TextLimit, TextUnit};
use support::{World, numbering_registry, refs, sh};

const BINARY: &[u8] = b"\x7fELF, and the rest of a program\n";

/// Under a public ceiling a replica is widened once its provisioning completes.
const PUBLIC: &str = "ceiling = \"public\"";

/// The body of each write the destination gets at a path of its releases, with its method.
type Writes = Arc<Mutex<Vec<(Method, String, String)>>>;

/// Notes every write to the destination's releases and their assets.
fn note_writes(world: &World) -> Writes {
    let writes = Writes::default();
    let noted = writes.clone();
    world
        .destination
        .refuse_writes(500, move |method, path, body| {
            if path.contains("/releases") {
                noted
                    .lock()
                    .unwrap()
                    .push((method.clone(), path.to_string(), body.to_string()));
            }
            false
        });
    writes
}

fn taken(writes: &Writes) -> Vec<(Method, String, String)> {
    std::mem::take(&mut writes.lock().unwrap())
}

/// A release on `v1` with a name, a body and one labelled asset. Returns its id.
fn release_v1(world: &World) -> u64 {
    let id = world.source.create_release("acme", "widgets", "ada", "v1");
    world.source.edit_release("acme", "widgets", id, |release| {
        release.name = Some("Widgets 1".into());
        release.body = Some("The first widgets.".into());
    });
    world
        .source
        .add_asset("acme", "widgets", id, "widgets.bin", BINARY);
    world.source.edit_release("acme", "widgets", id, |release| {
        release.assets[0].label = Some("Linux build".into());
    });
    id
}

fn copies(world: &World) -> Vec<Release> {
    world.destination.releases("replicas", "widgets")
}

fn degraded(world: &World, field: &str) -> usize {
    let entries = world.log();
    entries
        .iter()
        .filter(|logged| {
            logged.entry.kind == Kind::Degraded && logged.entry.field.as_deref() == Some(field)
        })
        .count()
}

/// A pass five minutes later.
async fn next(world: &World) -> Report {
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await
}

/// What a pass wrote of releases and assets: created, updated and removed of each.
fn written(report: &Report) -> [(usize, usize, usize); 2] {
    [
        (
            report.releases_created,
            report.releases_updated,
            report.releases_removed,
        ),
        (
            report.assets_created,
            report.assets_updated,
            report.assets_removed,
        ),
    ]
}

const NOTHING: [(usize, usize, usize); 2] = [(0, 0, 0), (0, 0, 0)];

/// SCOPE-18, GIT-A4 (part), GIT-14, FJ-26, FJ-28, FJ-29, GH-A6 and GH-A12 (parts): a release is
/// created published once its tag is there, then gets its assets, whose bytes come from
/// another origin than the source's, which sees no token.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_is_created_published_after_its_tag_and_gets_its_assets() {
    let world = World::with(PUBLIC).await;
    release_v1(&world);
    let writes = note_writes(&world);

    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(report.releases_read, 1);
    assert_eq!(written(&report), [(1, 0, 0), (1, 0, 0)]);
    assert_eq!(report.widened, 1, "{report:?}");

    let copies = copies(&world);
    let [copy] = &copies[..] else {
        panic!("one release, not {copies:?}");
    };
    assert_eq!(copy.tag, "v1");
    assert_eq!(copy.name.as_deref(), Some("Widgets 1"));
    assert!(!copy.draft && !copy.prerelease);
    let body = copy.body.as_deref().unwrap();
    assert!(body.contains("The first widgets."), "{body}");
    assert!(body.contains("ada"), "{body}");
    // This forge has no label for an asset: it is on the fields line (ENG-48).
    assert!(body.contains("Linux build"), "{body}");
    let [asset] = &copy.assets[..] else {
        panic!("one asset, not {:?}", copy.assets);
    };
    assert_eq!(
        (asset.name.as_str(), asset.label.as_deref()),
        ("widgets.bin", None)
    );
    assert_eq!(world.destination.asset_content(asset.id).unwrap(), BINARY);

    // Never a draft, and the assets once it is there.
    let writes = taken(&writes);
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(writes[0].1.ends_with("/releases"), "{writes:?}");
    assert!(writes[1].1.contains("/assets"), "{writes:?}");
    assert!(
        writes
            .iter()
            .all(|(_, _, body)| !body.contains(r#""draft":true"#)),
        "{writes:?}"
    );
    let requests = world.destination.requests();
    let at = |of: &dyn Fn(&str) -> bool| {
        let mut requests = requests.iter();
        requests.position(|request| request.method == Method::POST && of(&request.path))
    };
    let pushed = at(&|path| path.contains("git-receive-pack")).unwrap();
    let created = at(&|path| path.ends_with("/releases")).unwrap();
    assert!(pushed < created);

    // The storage signs its URL, and refuses any other authorization (GH-38).
    let requests = world.source.requests();
    let stored: Vec<_> = requests
        .iter()
        .filter(|request| request.path.starts_with("/assets/"))
        .collect();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].token, None);

    // The date of a release is its tag's here: once for the scope, not per release.
    assert_eq!(degraded(&world, "release.published_at"), 1);

    let report = next(&world).await;
    assert_eq!(written(&report), NOTHING, "{report:?}");
}

/// ENG-41, ENG-48: what changes of a release and of its assets reaches the copy alone, and an
/// asset removed from it goes.
#[tokio::test(flavor = "multi_thread")]
async fn the_changes_of_a_release_and_its_assets_reach_the_copies() {
    let world = World::new().await;
    let id = release_v1(&world);
    world.clock.advance(SignedDuration::from_mins(1));
    world.source.create_release("acme", "widgets", "ada", "v2");
    let report = world.run_once().await;
    assert_eq!(written(&report), [(2, 0, 0), (1, 0, 0)], "{report:?}");
    // No name at the source: its tag's.
    assert_eq!(copies(&world)[1].name.as_deref(), Some("v2"));
    let writes = note_writes(&world);

    world.clock.advance(SignedDuration::from_mins(5));
    world.source.edit_release("acme", "widgets", id, |release| {
        release.prerelease = true;
        release.assets[0].name = "widgets-linux.bin".into();
    });
    world
        .source
        .add_asset("acme", "widgets", id, "notes.txt", b"notes\n");
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(written(&report), [(0, 1, 0), (1, 1, 0)], "{report:?}");
    let copy = &copies(&world)[0];
    assert!(copy.prerelease);
    let names: Vec<_> = copy.assets.iter().map(|asset| &asset.name[..]).collect();
    assert_eq!(names, ["widgets-linux.bin", "notes.txt"]);
    let sent = taken(&writes);
    assert!(
        sent.iter()
            .all(|(_, _, body)| !body.contains(r#""draft":true"#)),
        "{sent:?}"
    );

    world.clock.advance(SignedDuration::from_mins(5));
    world.source.edit_release("acme", "widgets", id, |release| {
        release.assets.remove(0);
    });
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(report.assets_removed, 1, "{report:?}");
    let copy = &copies(&world)[0];
    let names: Vec<_> = copy.assets.iter().map(|asset| &asset.name[..]).collect();
    assert_eq!(names, ["notes.txt"]);

    let report = next(&world).await;
    assert_eq!(written(&report), NOTHING, "{report:?}");
}

/// What a destination's titles are held to.
const TITLE_LIMIT: Option<TextLimit> = Some(TextLimit {
    max: std::num::NonZeroU64::new(16).unwrap(),
    unit: TextUnit::CodePoints,
});

fn rename(world: &World, id: u64, name: &str) {
    world.source.edit_release("acme", "widgets", id, |release| {
        release.name = Some(name.into());
    });
}

/// Has the one row of a table of the state that is a release's say rendering version 10, the last
/// that left its title as it was.
fn rendered_by_version_10(world: &World, table: &str) {
    let state = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    let change = format!("UPDATE {table} SET rendering_version = 10 WHERE kind = 'release'");
    assert_eq!(state.execute(&change, []).unwrap(), 1, "{change}");
}

/// #138, ENG-48: GitLab refuses a longer title. Strait cuts it first, and puts the whole on the
/// fields line, before the rest.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_title_past_the_destinations_limit_is_cut_and_whole_on_the_fields_line() {
    let world = World::new().await;
    world.destination.set_title_limit(TITLE_LIMIT);
    let id = release_v1(&world);
    let rename = |name: &str| rename(&world, id, name);
    rename("Widgets that no longer break");

    let report = world.run_once().await;
    assert_eq!((report.failures, report.rejected), (0, 0), "{report:?}");
    assert_eq!(written(&report), [(1, 0, 0), (1, 0, 0)], "{report:?}");
    let held = || copies(&world).remove(0);
    let copy = held();
    assert_eq!(copy.name.as_deref(), Some("Widgets that no…"));
    let body = copy.body.unwrap();
    let fields = "\nTitle: Widgets that no longer break · Assets: widgets.bin (Linux build)\n";
    assert!(body.contains(fields), "{body}");
    assert_eq!(copy.assets.len(), 1);

    // One that fits is written whole, and said once.
    world.clock.advance(SignedDuration::from_mins(5));
    rename("Widgets, at last");
    let report = next(&world).await;
    assert_eq!(written(&report), [(0, 1, 0), (0, 0, 0)], "{report:?}");
    let copy = held();
    assert_eq!(copy.name.as_deref(), Some("Widgets, at last"));
    let body = copy.body.unwrap();
    assert!(!body.contains("Title: "), "{body}");

    // Nothing is left to write.
    let report = next(&world).await;
    assert_eq!(written(&report), NOTHING, "{report:?}");
}

/// #138, ENG-39: a forge that keeps a longer title cut, as Forgejo, keeps the one Strait cut as it
/// was sent: a documented rendering, and no loss to log.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_title_strait_cut_is_no_loss_where_the_forge_cuts_them() {
    let world = World::new().await;
    world.destination.set_title_limit(TITLE_LIMIT);
    world.destination.cut_titles();
    let id = release_v1(&world);
    rename(&world, id, "Widgets that no longer break");

    let report = world.run_once().await;
    assert_eq!(written(&report), [(1, 0, 0), (1, 0, 0)], "{report:?}");
    assert_eq!(copies(&world)[0].name.as_deref(), Some("Widgets that no…"));
    assert_eq!(degraded(&world, "name"), 0);
}

/// #138, ENG-53: a title an earlier Strait had Forgejo cut itself, its end lost, is written again
/// with nothing changed at the source.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_whose_title_an_earlier_strait_let_the_forge_cut_is_written_again() {
    let world = World::new().await;
    let id = release_v1(&world);
    rename(&world, id, "Widgets that no longer break");
    let report = world.run_once().await;
    assert_eq!(written(&report), [(1, 0, 0), (1, 0, 0)], "{report:?}");
    // The whole title written, the fields line without it, and what the forge kept.
    let copy = copies(&world)[0].id;
    let cut = Some("Widgets that no…".to_string());
    world
        .destination
        .edit_release("replicas", "widgets", copy, |release| {
            release.name = cut.clone();
        });
    world.destination.set_title_limit(TITLE_LIMIT);
    let report = next(&world).await;
    assert_eq!(written(&report), NOTHING, "{report:?}");

    rendered_by_version_10(&world, "copies");
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(written(&report), [(0, 1, 0), (0, 0, 0)], "{report:?}");
    let copy = copies(&world).remove(0);
    assert_eq!(copy.name, cut);
    let body = copy.body.unwrap();
    let whole = "\nTitle: Widgets that no longer break · ";
    assert!(body.contains(whole), "{body}");
}

/// #138, ADR 0015: one GitLab refused for its title is created with its assets, with nothing
/// changed at the source.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_refused_for_its_title_is_created_once_strait_cuts_it() {
    let world = World::new().await;
    world.destination.set_title_limit(TITLE_LIMIT);
    let id = release_v1(&world);
    rename(&world, id, "Widgets that no longer break");
    world
        .destination
        .refuse_writes(422, |_, path, _| path.ends_with("/releases"));
    let report = world.run_once().await;
    assert_eq!((report.rejected, report.failures), (1, 0), "{report:?}");
    world.destination.accept_writes();
    let report = next(&world).await;
    assert_eq!(written(&report), NOTHING, "{report:?}");

    rendered_by_version_10(&world, "rejections");
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(written(&report), [(1, 0, 0), (1, 0, 0)], "{report:?}");
    let copy = copies(&world).remove(0);
    assert_eq!(copy.name.as_deref(), Some("Widgets that no…"));
    assert_eq!(copy.assets.len(), 1);
}

/// #138, ADR 0015: an edit GitLab refused whole for its title, its text with it, reaches the copy
/// too.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_refused_for_its_title_is_written_once_strait_cuts_it() {
    let world = World::new().await;
    world.destination.set_title_limit(TITLE_LIMIT);
    let id = release_v1(&world);
    let report = world.run_once().await;
    assert_eq!(written(&report), [(1, 0, 0), (1, 0, 0)], "{report:?}");
    world.clock.advance(SignedDuration::from_mins(5));
    rename(&world, id, "Widgets that no longer break");
    world.source.edit_release("acme", "widgets", id, |release| {
        release.body = Some("The last widgets.".into());
    });
    world
        .destination
        .refuse_writes(422, |_, path, _| path.contains("/releases/"));
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (1, 0), "{report:?}");
    world.destination.accept_writes();
    let report = next(&world).await;
    assert_eq!(written(&report), NOTHING, "{report:?}");
    assert_eq!(copies(&world)[0].name.as_deref(), Some("Widgets 1"));

    rendered_by_version_10(&world, "rejections");
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(written(&report), [(0, 1, 0), (0, 0, 0)], "{report:?}");
    let copy = copies(&world).remove(0);
    assert_eq!(copy.name.as_deref(), Some("Widgets that no…"));
    let body = copy.body.unwrap();
    assert!(
        body.contains("\nTitle: Widgets that no longer break · "),
        "{body}"
    );
    assert!(body.ends_with("The last widgets."), "{body}");
}

/// ENG-A17 (part), ENG-76, FJ-A5 (part): a draft never published stays at the source; a
/// release turned back into one has its copy removed with its assets, its tag kept, and gets
/// a new copy once published again.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_back_to_draft_is_removed_and_created_anew_once_published() {
    let world = World::new().await;
    world.source.set_permissions("acme", "widgets", true, false);
    let id = release_v1(&world);
    let draft = world.source.create_release("acme", "widgets", "ada", "v2");
    world
        .source
        .edit_release("acme", "widgets", draft, |release| {
            release.draft = true;
        });
    let report = world.run_once().await;
    assert_eq!(written(&report), [(1, 0, 0), (1, 0, 0)], "{report:?}");
    let first = copies(&world)[0].id;

    world.clock.advance(SignedDuration::from_mins(5));
    world.source.edit_release("acme", "widgets", id, |release| {
        release.draft = true;
    });
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(written(&report), [(0, 0, 1), (0, 0, 1)], "{report:?}");
    assert_eq!(copies(&world), []);
    assert!(refs(&world.replica()).contains_key("refs/tags/v1"));
    let report = next(&world).await;
    assert_eq!(written(&report), NOTHING, "{report:?}");

    world.clock.advance(SignedDuration::from_mins(5));
    world.source.edit_release("acme", "widgets", id, |release| {
        release.draft = false;
    });
    let report = next(&world).await;
    assert_eq!(written(&report), [(1, 0, 0), (1, 0, 0)], "{report:?}");
    let copies = copies(&world);
    assert_eq!(copies.len(), 1);
    assert_ne!(copies[0].id, first);
    assert_eq!(copies[0].assets.len(), 1);
}

/// ENG-82: a release turned back into a draft that a destination won't remove stays seen
/// there: its repository halts.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_that_cant_be_removed_halts_its_repository() {
    let world = World::new().await;
    world.source.set_permissions("acme", "widgets", true, false);
    let id = release_v1(&world);
    world.run_once().await;

    world.clock.advance(SignedDuration::from_mins(5));
    world.source.edit_release("acme", "widgets", id, |release| {
        release.draft = true;
    });
    world.destination.refuse_writes(422, |method, path, _| {
        method == Method::DELETE && path.contains("/releases/")
    });
    let report = next(&world).await;
    assert_eq!(report.failures, 1, "{report:?}");
    let halts: Vec<_> = world
        .log()
        .into_iter()
        .filter(|logged| logged.entry.kind == Kind::Halted)
        .collect();
    assert_eq!(halts.len(), 1);
    assert_eq!(halts[0].entry.field.as_deref(), Some("release.draft"));
    assert_eq!(copies(&world).len(), 1);
}

/// GIT-A8 (part), GIT-14: with the LFS allowance spent, a release waits with its tag, and
/// provisioning with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_waits_for_the_tag_the_lfs_allowance_holds_back() {
    let mut world = World::with(PUBLIC).await;
    world.config.syncs.get_mut("main").unwrap().lfs_allowance = 0;
    tag_an_lfs_commit(&world, "v3");
    world.source.create_release("acme", "widgets", "ada", "v1");
    world.clock.advance(SignedDuration::from_mins(1));
    world.source.create_release("acme", "widgets", "ada", "v3");

    let report = world.run_once().await;
    assert_eq!((report.lfs_waiting, report.widened), (1, 0), "{report:?}");
    let tags =
        |world: &World| -> Vec<String> { copies(world).into_iter().map(|copy| copy.tag).collect() };
    assert_eq!(tags(&world), ["v1"]);

    world.config.syncs.get_mut("main").unwrap().lfs_allowance = 1 << 20;
    world.clock.advance(SignedDuration::from_hours(24 * 31));
    let report = world.run_once().await;
    assert_eq!((report.lfs_waiting, report.widened), (0, 1), "{report:?}");
    assert_eq!(tags(&world), ["v1", "v3"]);
}

/// Commits a file only LFS holds and puts the tag `tag` on it, wherever that was.
fn tag_an_lfs_commit(world: &World, tag: &str) {
    let model = world.source.lfs_object("acme", "widgets", b"weights");
    std::fs::write(world.dir.join("work/model.bin"), &model).unwrap();
    world.push(&format!(
        "git checkout -q --detach main
         git add model.bin && git commit -qm model && git tag -f {tag}
         git push -q -f {widgets} {tag}
         git checkout -q main",
        widgets = world.source.path("acme", "widgets").display()
    ));
}

/// GIT-14: a release that moves with its tag to a commit whose LFS objects wait stays whole as
/// it was, its assets included, until the tag lands.
#[tokio::test(flavor = "multi_thread")]
async fn the_assets_of_a_release_wait_for_its_tag_with_it() {
    let mut world = World::new().await;
    world.config.syncs.get_mut("main").unwrap().lfs_allowance = 0;
    let id = release_v1(&world);
    world.run_once().await;
    let before = copies(&world);

    tag_an_lfs_commit(&world, "v1");
    world.clock.advance(SignedDuration::from_mins(5));
    world.source.edit_release("acme", "widgets", id, |release| {
        release.body = Some("The second widgets.".into());
        release.assets.clear();
    });
    world
        .source
        .add_asset("acme", "widgets", id, "widgets-2.bin", b"second");
    let report = next(&world).await;
    assert_eq!(report.lfs_waiting, 1, "{report:?}");
    assert_eq!(written(&report), NOTHING, "{report:?}");
    assert_eq!(copies(&world), before);

    world.config.syncs.get_mut("main").unwrap().lfs_allowance = 1 << 20;
    world.clock.advance(SignedDuration::from_hours(24 * 31));
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(written(&report), [(0, 1, 0), (1, 0, 1)], "{report:?}");
    let copy = copies(&world).remove(0);
    assert!(copy.body.unwrap().contains("The second widgets."));
    let names: Vec<_> = copy.assets.iter().map(|asset| &asset.name[..]).collect();
    assert_eq!(names, ["widgets-2.bin"]);
}

/// GIT-14: with the source's refs seen moved and not read yet, no tag Strait knows is known to
/// be the source's still: a release waits for the read, and changes with its tag.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_waits_for_the_read_of_the_refs_that_moved() {
    let world = World::new().await;
    let id = release_v1(&world);
    world.run_once().await;
    let before = copies(&world);
    let tag = |world: &World| refs(&world.replica())["refs/tags/v1"].clone();
    let old = tag(&world);

    world.clock.advance(SignedDuration::from_mins(5));
    let git = world.source.path("acme", "widgets");
    world.push(&format!(
        "git checkout -q --detach main
         echo again >> f && git commit -qam again && git tag -f v1
         git push -q -f {} v1
         git checkout -q main",
        git.display()
    ));
    world.source.edit_release("acme", "widgets", id, |release| {
        release.body = Some("The second widgets.".into());
        release.assets.clear();
    });
    let away = git.with_extension("away");
    std::fs::rename(&git, &away).unwrap();
    let report = next(&world).await;
    assert_eq!(report.releases_read, 1, "{report:?}");
    assert_eq!(written(&report), NOTHING, "{report:?}");
    assert_eq!((copies(&world), tag(&world)), (before, old.clone()));

    std::fs::rename(&away, &git).unwrap();
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(written(&report), [(0, 1, 0), (0, 0, 1)], "{report:?}");
    assert_ne!(tag(&world), old);
}

/// GIT-28, GIT-14: a release the source deletes while its tag waits is owed no more: it holds
/// back neither the end of provisioning nor the widening.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_deleted_while_its_tag_waits_holds_nothing_back() {
    let mut world = World::with(PUBLIC).await;
    world.config.syncs.get_mut("main").unwrap().lfs_allowance = 0;
    tag_an_lfs_commit(&world, "v3");
    let id = world.source.create_release("acme", "widgets", "ada", "v3");
    world
        .source
        .add_asset("acme", "widgets", id, "widgets.bin", BINARY);
    let report = world.run_once().await;
    assert_eq!((report.lfs_waiting, report.widened), (1, 0), "{report:?}");

    world.source.delete_release("acme", "widgets", id);
    world.push(&format!(
        "git push -q {widgets} :refs/tags/v3",
        widgets = world.source.path("acme", "widgets").display()
    ));
    let report = next(&world).await;
    assert_eq!((report.failures, report.widened), (0, 1), "{report:?}");
    assert_eq!(copies(&world), []);
}

/// ENG-A17 (part), ENG-73: the copy of a release deleted at the source goes with its assets,
/// whatever became of its tag, and one made anew on its tag gets another in the same pass.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_release_s_copy_is_deleted_with_its_assets() {
    let world = World::new().await;
    let first = release_v1(&world);
    world.clock.advance(SignedDuration::from_mins(1));
    let second = world.source.create_release("acme", "widgets", "ada", "v2");
    world.run_once().await;
    let held = copies(&world);
    assert_eq!(held.len(), 2);

    world.source.delete_release("acme", "widgets", first);
    release_v1(&world);
    let report = next(&world).await;
    assert_eq!((report.failures, report.rejected), (0, 0), "{report:?}");
    assert_eq!(written(&report), [(1, 0, 1), (1, 0, 1)], "{report:?}");
    let now = copies(&world);
    assert_eq!(now.len(), 2);
    assert!(now.iter().all(|copy| copy.id != held[0].id), "{now:?}");

    world.source.delete_release("acme", "widgets", second);
    world.push(&format!(
        "git push -q {widgets} :refs/tags/v2",
        widgets = world.source.path("acme", "widgets").display()
    ));
    let report = next(&world).await;
    assert_eq!((report.failures, report.rejected), (0, 0), "{report:?}");
    assert_eq!(written(&report), [(0, 0, 1), (0, 0, 0)], "{report:?}");
    assert_eq!(copies(&world).len(), 1);
    assert_eq!(written(&next(&world).await), NOTHING);
}

/// ENG-78, ENG-82: a deleted release's copy the destination won't remove stays whole, its
/// assets with it, and unlike a draft's halts nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_release_that_cant_be_removed_is_set_aside() {
    let world = World::new().await;
    let id = release_v1(&world);
    world.run_once().await;
    let held = copies(&world);
    refuse_deletions(&world);
    world.source.delete_release("acme", "widgets", id);
    let report = next(&world).await;
    assert_eq!(
        (report.failures, report.rejected, report.halted),
        (0, 1, 0),
        "{report:?}"
    );
    assert_eq!(copies(&world), held);
    assert_eq!(world.statuses("release"), ["pending-delete"]);
    assert_eq!(world.statuses("asset"), ["pending-delete"]);

    world.destination.accept_writes();
    let report = next(&world).await;
    assert_eq!(written(&report), NOTHING, "{report:?}");
    world.retry(Some("acme/widgets"), None).await.unwrap();
    let report = next(&world).await;
    assert_eq!(written(&report), [(0, 0, 1), (0, 0, 1)], "{report:?}");
    assert_eq!(copies(&world), []);
}

/// Has the destination refuse to delete anything.
fn refuse_deletions(world: &World) {
    let deletes = |method: &Method, _: &str, _: &str| *method == Method::DELETE;
    world.destination.refuse_writes(422, deletes);
}

/// ADR 0015: a release made anew on the tag of one the source deleted, whose copy the
/// destination won't remove, is blocked by that copy, not rejected: it is created once a person
/// deleted it.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_waits_for_the_copy_that_holds_its_tag() {
    let world = World::with(PUBLIC).await;
    let first = release_v1(&world);
    world.run_once().await;
    let held = copies(&world);

    world.source.delete_release("acme", "widgets", first);
    world.clock.advance(SignedDuration::from_mins(1));
    release_v1(&world);
    refuse_deletions(&world);
    for rejected in [1, 0] {
        let report = next(&world).await;
        assert_eq!((report.failures, report.rejected), (0, rejected));
        assert_eq!(written(&report), NOTHING, "{report:?}");
        assert_eq!(copies(&world), held);
    }
    world.destination.accept_writes();

    world
        .destination
        .delete_release("replicas", "widgets", held[0].id);
    let report = next(&world).await;
    assert_eq!((report.failures, report.rejected), (0, 0), "{report:?}");
    let copies = copies(&world);
    assert_eq!(copies.len(), 1, "{report:?}");
    assert_ne!(copies[0].id, held[0].id);
    assert_eq!(copies[0].assets.len(), 1);
}

/// Two releases that trade their tags each wait for no copy of the other: both old copies go,
/// then both are created anew.
#[tokio::test(flavor = "multi_thread")]
async fn releases_that_trade_their_tags_are_both_created_anew() {
    let world = World::new().await;
    let first = release_v1(&world);
    world.clock.advance(SignedDuration::from_mins(1));
    let second = world.source.create_release("acme", "widgets", "ada", "v2");
    let name = |id: u64, name: &str, tag: &str| {
        world.source.edit_release("acme", "widgets", id, |release| {
            release.name = Some(name.into());
            release.tag = tag.into();
        });
    };
    name(first, "one", "v1");
    name(second, "two", "v2");
    let on = |world: &World| -> Vec<(String, String)> {
        let copies = copies(world).into_iter();
        let mut on: Vec<_> = copies.map(|copy| (copy.tag, copy.name.unwrap())).collect();
        on.sort();
        on
    };
    let pair = |tag: &str, name: &str| (tag.to_string(), name.to_string());
    world.run_once().await;
    assert_eq!(on(&world), [pair("v1", "one"), pair("v2", "two")]);

    world.clock.advance(SignedDuration::from_mins(5));
    name(first, "one", "v2");
    name(second, "two", "v1");
    let report = next(&world).await;
    assert_eq!((report.failures, report.rejected), (0, 0), "{report:?}");
    assert_eq!(on(&world), [pair("v1", "two"), pair("v2", "one")]);
}

/// The same for a release the source moved to the tag of one it deleted and the destination
/// won't: its copy stays where it is until the tag is free.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_moved_to_a_held_tag_follows_once_its_copy_is_gone() {
    let world = World::new().await;
    let moved = release_v1(&world);
    world.clock.advance(SignedDuration::from_mins(1));
    let deleted = world.source.create_release("acme", "widgets", "ada", "v2");
    world.run_once().await;
    let held = copies(&world);
    assert_eq!(held.len(), 2);

    world.source.delete_release("acme", "widgets", deleted);
    world.clock.advance(SignedDuration::from_mins(5));
    world
        .source
        .edit_release("acme", "widgets", moved, |release| {
            release.tag = "v2".into();
        });
    refuse_deletions(&world);
    for rejected in [1, 0] {
        let report = next(&world).await;
        assert_eq!((report.failures, report.rejected), (0, rejected));
        assert_eq!(copies(&world), held);
    }
    world.destination.accept_writes();

    let holder = held.iter().find(|copy| copy.tag == "v2").unwrap().id;
    world
        .destination
        .delete_release("replicas", "widgets", holder);
    let report = next(&world).await;
    assert_eq!((report.failures, report.rejected), (0, 0), "{report:?}");
    let copies = copies(&world);
    assert_eq!(copies.len(), 1, "{report:?}");
    assert_eq!((&copies[0].tag[..], copies[0].assets.len()), ("v2", 1));
}

/// GIT-14, FJ-26: a release is never created on a tag someone deleted on the replica, which a
/// forge would make at its default branch: the tag is pushed again first.
#[tokio::test(flavor = "multi_thread")]
async fn a_tag_deleted_on_the_replica_is_pushed_again_before_its_release() {
    let world = World::new().await;
    world.run_once().await;
    let tag = refs(&world.replica())["refs/tags/v1"].clone();
    sh(&world.replica(), "git tag -d v1");
    release_v1(&world);
    let writes = note_writes(&world);
    let report = next(&world).await;
    assert_eq!((report.failures, report.rejected), (0, 0), "{report:?}");
    assert_eq!(written(&report), NOTHING, "{report:?}");
    assert_eq!(taken(&writes), []);

    let report = next(&world).await;
    assert_eq!(written(&report), [(1, 0, 0), (1, 0, 0)], "{report:?}");
    assert_eq!(refs(&world.replica())["refs/tags/v1"], tag);
}

/// GIT-14, GIT-33: a release whose tag a hook refused waits for it, and holds nothing back.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_whose_tag_was_refused_waits_for_it() {
    let world = World::new().await;
    world.run_once().await;
    let hook = |refuses: bool| {
        let script = format!(
            "printf '%s\\n' '#!/bin/sh' 'case \"$1\" in refs/tags/v9) exit {};; esac' \
             > hooks/update && chmod +x hooks/update",
            u8::from(refuses)
        );
        sh(&world.replica(), &script);
    };
    hook(true);
    world.push(&format!(
        "git tag v9 main && git push -q {widgets} v9",
        widgets = world.source.path("acme", "widgets").display()
    ));
    world.source.create_release("acme", "widgets", "ada", "v9");
    let report = next(&world).await;
    assert_eq!(report.releases_read, 1, "{report:?}");
    assert_eq!(written(&report), NOTHING, "{report:?}");
    assert_eq!(copies(&world), []);

    hook(false);
    world.retry(None, None).await.unwrap();
    let report = next(&world).await;
    assert_eq!(written(&report), [(1, 0, 0), (0, 0, 0)], "{report:?}");
    assert_eq!(copies(&world)[0].tag, "v9");
}

/// ENG-39, FJ-A5 (part): an asset over the destination's limit isn't downloaded, one of a type
/// it refuses isn't kept, each is logged once as a loss of its own, and both are tried again
/// at `strait retry`. Their release syncs without them.
#[tokio::test(flavor = "multi_thread")]
async fn an_asset_the_destination_cant_take_is_left_out_and_logged_once() {
    let world = World::with(PUBLIC).await;
    let id = world.source.create_release("acme", "widgets", "ada", "v1");
    let add = |file: &str, content: &[u8]| {
        world.source.add_asset("acme", "widgets", id, file, content);
    };
    add("big.bin", &[b'x'; 200]);
    add("setup.exe", b"MZ");
    add("notes.txt", b"notes\n");
    world.destination.set_asset_size_limit(Some(100));
    world.destination.refuse_asset_types(&[".exe"]);

    let report = world.run_once().await;
    assert_eq!((report.failures, report.rejected), (0, 0), "{report:?}");
    assert_eq!(report.assets_degraded, 2, "{report:?}");
    assert_eq!(report.widened, 1, "{report:?}");
    let names = |world: &World| -> Vec<String> {
        let assets = copies(world).remove(0).assets;
        assets.into_iter().map(|asset| asset.name).collect()
    };
    assert_eq!(names(&world), ["notes.txt"]);
    assert_eq!(
        (degraded(&world, "size"), degraded(&world, "content_type")),
        (1, 1)
    );
    assert!(
        world
            .log()
            .iter()
            .all(|logged| logged.entry.kind != Kind::Rejected)
    );
    let downloads = |world: &World| {
        let requests = world.source.requests();
        let stored = requests
            .iter()
            .filter(|request| request.path.starts_with("/assets/"));
        stored.count()
    };
    assert_eq!(downloads(&world), 2, "the big one isn't downloaded");

    let report = next(&world).await;
    assert_eq!(
        (written(&report), report.assets_degraded),
        (NOTHING, 0),
        "{report:?}"
    );
    assert_eq!(downloads(&world), 2);

    world.destination.set_asset_size_limit(None);
    world.destination.refuse_asset_types(&[]);
    world.retry(None, None).await.unwrap();
    let report = next(&world).await;
    assert_eq!(report.assets_created, 2, "{report:?}");
    assert_eq!(names(&world).len(), 3);
}

/// GH-38, ENG-14: bytes that aren't those the source says it holds are never uploaded, and the
/// asset is set aside after three attempts.
#[tokio::test(flavor = "multi_thread")]
async fn bytes_that_arent_those_the_source_says_are_never_uploaded() {
    let world = World::new().await;
    let id = release_v1(&world);
    world.source.edit_release("acme", "widgets", id, |release| {
        release.assets[0].digest = Some("0".repeat(64));
    });
    for _ in 0..2 {
        let report = next(&world).await;
        assert_eq!(
            (report.failures, report.assets_degraded),
            (1, 0),
            "{report:?}"
        );
    }
    let report = next(&world).await;
    assert_eq!(
        (report.failures, report.assets_degraded),
        (0, 1),
        "{report:?}"
    );
    assert_eq!(degraded(&world, "bytes"), 1);
    let copies = copies(&world);
    assert_eq!((copies.len(), copies[0].assets.len()), (1, 0));
    let report = next(&world).await;
    assert_eq!(
        (report.failures, report.assets_degraded),
        (0, 0),
        "{report:?}"
    );
    // Nothing of a download stays in the data directory (CLI-32).
    let kept: Vec<_> = std::fs::read_dir(world.dir.join("data/git"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(kept, ["alpha"]);
}

/// ENG-14: a storage that throttles says nothing of the asset it was asked for: however often
/// it does, the asset is tried again each cycle.
#[tokio::test(flavor = "multi_thread")]
async fn an_asset_a_throttled_storage_holds_back_is_never_set_aside() {
    let world = World::new().await;
    release_v1(&world);
    world.source.throttle_storage(true);
    for _ in 0..4 {
        let report = next(&world).await;
        assert_eq!(
            (report.failures, report.assets_degraded),
            (1, 0),
            "{report:?}"
        );
    }
    world.source.throttle_storage(false);
    let report = next(&world).await;
    assert_eq!(report.assets_created, 1, "{report:?}");
    assert_eq!(copies(&world)[0].assets.len(), 1);
}

/// FJ-27: the destination chooses its latest release itself: a loss where it differs, logged
/// once for the copy.
#[tokio::test(flavor = "multi_thread")]
async fn a_latest_release_the_destination_shows_otherwise_is_degraded_once() {
    let world = World::new().await;
    let v1 = world.source.create_release("acme", "widgets", "ada", "v1");
    world.clock.advance(SignedDuration::from_mins(1));
    let v2 = world.source.create_release("acme", "widgets", "ada", "v2");
    world.run_once().await;
    assert_eq!(degraded(&world, "latest"), 0);

    world.clock.advance(SignedDuration::from_mins(5));
    world.source.set_latest_release("acme", "widgets", Some(v1));
    for (release, name) in [(v2, "Two"), (v2, "Second")] {
        world
            .source
            .edit_release("acme", "widgets", release, |release| {
                release.name = Some(name.into());
            });
        let report = next(&world).await;
        assert_eq!(report.releases_updated, 1, "{report:?}");
        assert_eq!(degraded(&world, "latest"), 1);
    }
}

/// GL-29 to GL-31, ENG-48, SCOPE-11: a forge that dates a release and has no prerelease gets
/// the one and shows the other on the fields line; one that takes no bytes gets links to the
/// source's files, which their bytes replace once it does.
#[tokio::test(flavor = "multi_thread")]
async fn a_forge_that_takes_no_bytes_gets_links_and_the_bytes_later() {
    let mut world = World::new().await;
    world.connectors = numbering_registry;
    world.destination.set_asset_links_only(true);
    let id = release_v1(&world);
    let published = world.source.releases("acme", "widgets")[0].published_at;
    world.source.edit_release("acme", "widgets", id, |release| {
        release.prerelease = true;
    });
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    let copy = copies(&world).remove(0);
    assert_eq!(copy.published_at, published);
    let body = copy.body.as_deref().unwrap();
    assert!(body.to_lowercase().contains("pre-release"), "{body}");
    let asset = &copy.assets[0];
    let url = asset.url.as_deref().unwrap();
    assert!(url.starts_with(world.source.url().as_str()), "{url}");
    assert!(url.ends_with("/releases/download/v1/widgets.bin"), "{url}");
    assert_eq!(asset.label.as_deref(), Some("Linux build"));

    world.destination.set_asset_links_only(false);
    world.destination.set_version(Some("2.0.0"));
    world.clock.advance(SignedDuration::from_hours(25));
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    let copy = copies(&world).remove(0);
    assert_eq!(copy.assets.len(), 1);
    assert_eq!(copy.assets[0].url, None);
    let content = world.destination.asset_content(copy.assets[0].id);
    assert_eq!(content.unwrap(), BINARY);
}

/// ENG-29: a release deleted on the destination is created again at its next write, and its
/// assets with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_deleted_on_the_destination_comes_back_with_its_assets() {
    let world = World::new().await;
    let id = release_v1(&world);
    world.run_once().await;
    let first = copies(&world).remove(0).id;
    world
        .destination
        .delete_release("replicas", "widgets", first);

    world.clock.advance(SignedDuration::from_mins(5));
    world.source.edit_release("acme", "widgets", id, |release| {
        release.name = Some("Widgets one".into());
    });
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    let copy = copies(&world).remove(0);
    assert_ne!(copy.id, first);
    assert_eq!(copy.assets.len(), 1);
    assert_eq!(
        world.destination.asset_content(copy.assets[0].id).unwrap(),
        BINARY
    );
    let report = next(&world).await;
    assert_eq!(written(&report), NOTHING, "{report:?}");
}

/// ENG-29: also where all that changed at the source is an asset: its upload finds the release
/// gone, which is created again the next cycle.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_asset_finds_that_its_release_was_deleted_on_the_destination() {
    let world = World::new().await;
    let id = release_v1(&world);
    world.run_once().await;
    let first = copies(&world).remove(0).id;
    world
        .destination
        .delete_release("replicas", "widgets", first);

    world.clock.advance(SignedDuration::from_mins(5));
    world
        .source
        .add_asset("acme", "widgets", id, "notes.txt", b"notes\n");
    assert_eq!(next(&world).await.failures, 1);
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(copies(&world).remove(0).assets.len(), 2, "{report:?}");
}

/// ENG-76: a release moved to another tag gets another copy, on that tag.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_takes_another_tag_is_created_again_on_it() {
    let world = World::new().await;
    let id = release_v1(&world);
    world.run_once().await;
    world.clock.advance(SignedDuration::from_mins(5));
    world.source.edit_release("acme", "widgets", id, |release| {
        release.tag = "v2".into();
    });
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(written(&report), [(1, 0, 1), (1, 0, 1)], "{report:?}");
    let copies = copies(&world);
    let [copy] = &copies[..] else {
        panic!("one release, not {copies:?}");
    };
    assert_eq!((copy.tag.as_str(), copy.assets.len()), ("v2", 1));
}

/// ENG-29: so is an asset deleted there.
#[tokio::test(flavor = "multi_thread")]
async fn an_asset_deleted_on_the_destination_comes_back() {
    let world = World::new().await;
    let id = release_v1(&world);
    world.run_once().await;
    let copy = copies(&world).remove(0);
    world
        .destination
        .edit_release("replicas", "widgets", copy.id, |release| {
            release.assets.clear();
        });

    world.clock.advance(SignedDuration::from_mins(5));
    world.source.edit_release("acme", "widgets", id, |release| {
        release.assets[0].name = "widgets-1.bin".into();
    });
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    let copy = copies(&world).remove(0);
    assert_eq!(copy.assets.len(), 1);
    assert_eq!(copy.assets[0].name, "widgets-1.bin");
}

/// GH-15, ADR 0008: a tag created or deleted has its repository's releases listed in the same
/// cycle, since one published on an old commit may show in no count. A branch doesn't.
#[tokio::test(flavor = "multi_thread")]
async fn a_tag_created_or_deleted_has_the_releases_listed() {
    let world = World::new().await;
    release_v1(&world);
    world.run_once().await;
    let widgets = world.source.path("acme", "widgets").display().to_string();
    let listed = |report: &Report| {
        let mut passes = report.passes.iter();
        passes.any(|pass| pass.kind == "list release")
    };

    // Listed a second time: the first pass took its cursor in the second they were published.
    next(&world).await;
    world.commit_on_source("three");
    let report = next(&world).await;
    assert_eq!(report.refs_pushed, 1, "{report:?}");
    assert!(!listed(&report), "{report:?}");

    world.push(&format!("git tag v3 main && git push -q {widgets} v3"));
    assert!(listed(&next(&world).await));
    world.push(&format!("git push -q {widgets} :v3"));
    assert!(listed(&next(&world).await));
    let report = next(&world).await;
    assert!(!listed(&report), "{report:?}");
}
