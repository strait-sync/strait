// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Releases and their assets: detection from the collection listing (GH-15), their listing
//! and their snapshots (GH-21, GH-28, GH-33, GH-34), and an asset's download (GH-38),
//! against recorded responses.

use serde_json::json;
use strait_sdk::model::{ActorKind, AssetKind, Origin, Release, Snapshot};
use strait_sdk::protocol::{BlobSource, Detection, List, Listed, ObjectPath};

use super::*;

const RELEASES: &str = include_str!("../../tests/fixtures/releases-page.json");
const OLD: &str = "2024-03-04T09:00:00Z";

/// The collection listing of widgets, holding `count` releases, the first of them last
/// updated at `first`, with more past them when `more`; gadgets holds none.
fn listing(count: u64, first: &[&str], more: bool) -> Response<Bytes> {
    let none = json!({ "hasNextPage": false, "endCursor": null });
    let nodes: Vec<_> = first.iter().map(|at| json!({ "updatedAt": at })).collect();
    let repository = |id: u64, releases: serde_json::Value| {
        json!({
            "databaseId": id,
            "labels": { "pageInfo": none, "nodes": [] },
            "releases": releases,
        })
    };
    let widgets = json!({
        "totalCount": count,
        "pageInfo": { "hasNextPage": more, "endCursor": more.then_some("Y3Vyc29yOjEwMA==") },
        "nodes": nodes,
    });
    let gadgets = json!({ "totalCount": 0, "pageInfo": none, "nodes": [] });
    ok(&json!({
        "data": { "nodes": [repository(4242, widgets), repository(4343, gadgets)] }
    })
    .to_string())
}

/// A page of releases past the first 100, last updated at `edited`.
fn beyond(edited: &str) -> Response<Bytes> {
    ok(&json!({
        "data": {
            "node": {
                "releases": {
                    "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": [ { "updatedAt": edited } ],
                }
            }
        }
    })
    .to_string())
}

/// A sweep that answers `after` its two pages, against `cursor`.
async fn detect(
    after: Vec<Response<Bytes>>,
    cursor: Option<&Cursor>,
    due: bool,
) -> (Detection, Replay) {
    let replay = Replay::new([ok(PAGE_1), ok(PAGE_2)].into_iter().chain(after));
    let known = Known {
        counts: Vec::new(),
        collections_due: Some(due),
        relations_due: None,
    };
    let detection = connector(&replay, "https://github.com")
        .detect(&org("acme"), cursor, &known)
        .await
        .unwrap();
    (detection, replay)
}

/// The repositories a detection flagged for a release listing.
fn flagged(detection: &Detection) -> Vec<&str> {
    detection
        .changed
        .iter()
        .filter(|changed| changed.kind == ObjectKind::Release)
        .map(|changed| changed.repository.as_str())
        .collect()
}

/// GH-A5 (part): a release published on an old commit sorts behind the newest, and leaves
/// the first 100 as they were: the count flags it. So does a deletion; an edit moves an
/// update time; a quiet sweep flags nothing, and neither does a repository with no release.
#[tokio::test]
async fn a_release_published_on_an_old_commit_is_flagged() {
    let (first, _) = detect(vec![listing(2, &[OLD], false)], None, false).await;
    assert_eq!(flagged(&first), ["4242"]);
    let (quiet, _) = detect(vec![listing(2, &[OLD], false)], Some(&first.cursor), false).await;
    assert!(flagged(&quiet).is_empty(), "{:?}", quiet.changed);

    for (count, updated) in [(3, OLD), (1, OLD), (2, "2026-11-30T08:00:00Z")] {
        let (detection, _) = detect(
            vec![listing(count, &[updated], false)],
            Some(&quiet.cursor),
            false,
        )
        .await;
        assert_eq!(flagged(&detection), ["4242"], "{count} releases, {updated}");
    }
}

/// GH-15: releases past the first 100 are read when the engine says the listing is due, and
/// only then; an edit to one is flagged by that listing, once.
#[tokio::test]
async fn a_release_edited_past_the_first_100_is_flagged_at_the_listing_cadence() {
    let hundred = [OLD; 100];
    let (first, replay) = detect(vec![listing(101, &hundred, true), beyond(OLD)], None, true).await;
    assert_eq!(flagged(&first), ["4242"]);
    let page: serde_json::Value = {
        let requests = replay.requests.lock().unwrap();
        serde_json::from_slice(requests[3].0.body()).unwrap()
    };
    let query = page["query"].as_str().unwrap();
    assert!(query.starts_with("query ReleasePage"), "{query}");
    assert_eq!(page["variables"]["after"], "Y3Vyc29yOjEwMA==");

    // Not due: the page past the first isn't read.
    let (idle, replay) = detect(
        vec![listing(101, &hundred, true)],
        Some(&first.cursor),
        false,
    )
    .await;
    assert!(flagged(&idle).is_empty());
    assert_eq!(replay.requests().len(), 3);

    let edited = || vec![listing(101, &hundred, true), beyond("2026-11-30T08:00:00Z")];
    let (due, _) = detect(edited(), Some(&idle.cursor), true).await;
    assert_eq!(flagged(&due), ["4242"]);
    let (again, _) = detect(edited(), Some(&due.cursor), true).await;
    assert!(flagged(&again).is_empty(), "{:?}", again.changed);
}

/// A cursor written before releases were read kept their count and stamp, and never had
/// them listed: they are, once.
#[tokio::test]
async fn a_cursor_from_before_releases_were_read_flags_the_repositories_holding_some() {
    let (first, _) = detect(vec![listing(2, &[OLD], false)], None, false).await;
    let mut old: serde_json::Value = serde_json::from_str(&first.cursor.0).unwrap();
    let marks = old["repositories"]["4242"].as_object_mut().unwrap();
    for (now, then) in [
        ("releases_counted", "release_count"),
        ("releases_edited", "releases"),
    ] {
        let value = marks.remove(now).unwrap();
        marks.insert(then.into(), value);
    }
    let old = Cursor(old.to_string());
    let (upgraded, _) = detect(vec![listing(2, &[OLD], false)], Some(&old), false).await;
    assert_eq!(flagged(&upgraded), ["4242"]);
}

fn repository() -> Origin {
    Origin {
        instance: "gh".into(),
        kind: ObjectKind::Repository,
        key: "4242".into(),
    }
}

fn path() -> RepositoryPath {
    RepositoryPath {
        owner: "acme".into(),
        name: "widgets".into(),
    }
}

async fn list(responses: Vec<Response<Bytes>>) -> (Result<Listed, Outcome>, Replay) {
    let replay = Replay::new(responses);
    let listed = connector(&replay, "https://github.com")
        .list(List {
            kind: ObjectKind::Release,
            repository: repository(),
            path: path(),
            cursor: None,
            issues: Vec::new(),
        })
        .await;
    (listed, replay)
}

fn releases(listed: &Listed) -> Vec<&Release> {
    listed
        .snapshots
        .iter()
        .map(|snapshot| match snapshot {
            Snapshot::Release(release) => release,
            other => panic!("not a release: {other:?}"),
        })
        .collect()
}

/// GH-21, GH-28, GH-33, GH-34, GH-A6 (part): read through REST, each release with its
/// assets and their labels, keyed by `id`; a draft has no publication date, whatever REST
/// keeps of its last one.
#[tokio::test]
async fn a_release_is_read_with_its_assets_and_their_labels() {
    let (listed, replay) = list(vec![ok(RELEASES), ok(r#"{ "id": 7002 }"#)]).await;
    let listed = listed.unwrap();
    assert!(listed.incomplete.is_empty(), "{:?}", listed.incomplete);
    let requests: Vec<_> = replay
        .requests()
        .into_iter()
        .map(|(method, uri, bucket, _)| (method, uri, bucket))
        .collect();
    let releases_url = "https://api.github.com/repos/acme/widgets/releases";
    assert_eq!(
        requests,
        [
            (
                "GET".into(),
                format!("{releases_url}?per_page=100"),
                Some(REST)
            ),
            ("GET".into(), format!("{releases_url}/latest"), Some(REST)),
        ]
    );

    let [draft, newest, first] = releases(&listed)[..] else {
        panic!("three releases");
    };
    assert_eq!(draft.origin.key, "7003");
    assert_eq!(draft.origin.kind, ObjectKind::Release);
    assert!(draft.draft && draft.prerelease && !draft.latest);
    assert_eq!(draft.published_at, None);
    assert_eq!((&draft.name, &draft.body), (&None, &None));

    assert_eq!(newest.tag, "refs/tags/release/1.1");
    assert_eq!(newest.repository, repository());
    assert_eq!(newest.name.as_deref(), Some("Widgets 1.1"));
    assert_eq!(
        newest.body.as_ref().unwrap().text,
        "Fixes #3, thanks @octocat."
    );
    assert_eq!(newest.author.kind, ActorKind::Bot);
    assert!(newest.latest && !newest.draft && !newest.prerelease);
    assert_eq!(
        newest.published_at.unwrap().to_string(),
        "2026-12-01T10:00:00Z"
    );
    // One whose upload never ended has no bytes, and isn't an asset yet.
    let [app, checksums] = &newest.assets[..] else {
        panic!("two assets: {:?}", newest.assets);
    };
    assert_eq!(app.origin.key, "9001");
    assert_eq!(app.origin.kind, ObjectKind::Asset);
    assert_eq!(app.kind, AssetKind::File);
    assert_eq!(app.name, "app-linux.tar.gz");
    assert_eq!(app.label.as_deref(), Some("Linux build"));
    assert_eq!(app.content_type.as_deref(), Some("application/gzip"));
    assert_eq!(app.size, Some(1_048_576));
    assert_eq!(
        app.digest.as_deref(),
        Some("26a34e75d326c6e0466dc6680784ab787a509e70bb8b2c7b5c48c2a9c6cebb30")
    );
    // GitHub answers no label as an empty one, and no digest for an old upload.
    assert_eq!((&checksums.label, &checksums.digest), (&None, &None));

    assert!(!first.latest);
    assert_eq!((&first.name, &first.body), (&None, &None));
}

/// The latest release is asked for only where there may be one, and a repository without one
/// answers `404`.
#[tokio::test]
async fn a_repository_may_have_no_latest_release() {
    let (listed, _) = list(vec![ok(RELEASES), status(StatusCode::NOT_FOUND)]).await;
    let listed = listed.unwrap();
    assert!(releases(&listed).iter().all(|release| !release.latest));

    let mut drafts: Vec<serde_json::Value> = serde_json::from_str(RELEASES).unwrap();
    drafts.truncate(1);
    let (listed, replay) = list(vec![ok(&json!(drafts).to_string())]).await;
    assert_eq!(listed.unwrap().snapshots.len(), 1);
    assert_eq!(replay.requests().len(), 1);
}

/// GH-36: a published release GitHub answered without its date or its author is incomplete,
/// and the others are read all the same; a latest that can't be read fails the listing,
/// which would call none of them the latest.
#[tokio::test]
async fn a_release_read_in_part_is_incomplete_never_emptied() {
    let mut page: Vec<serde_json::Value> = serde_json::from_str(RELEASES).unwrap();
    page[1]["published_at"] = json!(null);
    page[1]["author"] = json!(null);
    let (listed, _) = list(vec![ok(&json!(page).to_string()), ok(r#"{ "id": 7001 }"#)]).await;
    let listed = listed.unwrap();
    assert_eq!(listed.snapshots.len(), 2);
    assert_eq!(listed.incomplete[0].origin.key, "7002");
    assert_eq!(listed.incomplete[0].fields, ["author", "published_at"]);

    let (failed, _) = list(vec![ok(RELEASES), status(StatusCode::BAD_GATEWAY)]).await;
    assert_eq!(failed.unwrap_err(), Outcome::Unavailable);
}

/// GH-38, PROTO-24: an asset's bytes are the engine's to download: the connector says where,
/// and sends nothing.
#[tokio::test]
async fn an_asset_s_download_is_described_never_sent() {
    let replay = Replay::new([]);
    let github = connector(&replay, "https://github.com");
    let source = |kind, key: &str| BlobSource {
        origin: Origin {
            instance: "gh".into(),
            kind,
            key: key.into(),
        },
        path: path(),
        embedded_in: None,
    };
    let request = github
        .blob_source(source(ObjectKind::Asset, "9001"))
        .await
        .unwrap();
    assert_eq!(
        request.url,
        "https://api.github.com/repos/acme/widgets/releases/assets/9001"
    );
    assert_eq!(request.bucket, REST.0);
    let headers: Vec<_> = request
        .headers
        .iter()
        .map(|header| (header.name.as_str(), header.value.as_str()))
        .collect();
    assert_eq!(headers, [("accept", "application/octet-stream")]);
    let refused = github.blob_source(source(ObjectKind::Issue, "1")).await;
    assert!(matches!(refused, Err(Outcome::Refused { .. })));
    assert!(replay.requests().is_empty());
}

/// GH-39, ENG-43: a release's page, by its tag, reads back as the release, a `/` in the tag
/// included. An asset's download is no page, and neither is the list or the latest.
#[tokio::test]
async fn a_release_s_page_is_named_by_its_tag() {
    let github = connector(&Replay::new([]), "https://github.com");
    let web = Url::parse("https://github.com/").unwrap();
    for (tag, page) in [
        ("v1.0", "https://github.com/acme/widgets/releases/tag/v1.0"),
        (
            "release/1.1 #2",
            "https://github.com/acme/widgets/releases/tag/release/1.1%20%232",
        ),
    ] {
        let release = ObjectPath::Release {
            repository: path(),
            tag: tag.into(),
        };
        let url = github.url_of(&release).await.unwrap();
        assert_eq!(url.as_str(), page);
        assert_eq!(crate::pages::object(&url, &web), Some(release));
    }
    let asset = github
        .url_of(&ObjectPath::Asset {
            repository: path(),
            tag: "release/1.1".into(),
            name: "app-linux.tar.gz".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        asset.as_str(),
        "https://github.com/acme/widgets/releases/download/release/1.1/app-linux.tar.gz"
    );
    for other in ["releases", "releases/latest", "releases/tag"] {
        let url = Url::parse(&format!("https://github.com/acme/widgets/{other}")).unwrap();
        assert_eq!(crate::pages::object(&url, &web), None, "{other}");
    }
    assert_eq!(crate::pages::object(&asset, &web), None);
}
