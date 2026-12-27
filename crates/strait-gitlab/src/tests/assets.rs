// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GL-A5, the assets' half: an asset makes one upload and one link to it by the project's id,
//! with a path under its release where GitLab takes one, and its label or its file name as the
//! link's.

use strait_sdk::blob::BlobBody;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Blob, CopyKey, PendingUpload, ReadCopy, ReplicaAsset, ReplicaRelease};

use super::find::accounts;
use super::*;

const NAMES: [&str; 2] = ["name", "label"];
const UPLOAD: &str = "POST /projects/17/uploads";
const LIST: &str = "GET /projects/17/uploads?page=1&per_page=20";
const USER: &str = "GET /user";
const EVERY_UPLOAD: &str = "GET /projects/17/uploads?page=1&per_page=100";
const LINKS: &str = "GET /projects/17/releases/v1.0/assets/links?page=1&per_page=100";
const LINK: &str = "POST /projects/17/releases/v1.0/assets/links";
const GET: &str = "GET /projects/17/releases/v1.0/assets/links/3";
const PUT: &str = "PUT /projects/17/releases/v1.0/assets/links/3";
const DELETE: &str = "DELETE /projects/17/releases/v1.0/assets/links/3";
const DELETE_UPLOAD: &str = "DELETE /projects/17/uploads/5";
const SOURCE: &str = "https://github.example/acme/widgets/releases/download/v1.0/app.zip";

fn asset(name: &str, label: Option<&str>) -> ReplicaAsset {
    ReplicaAsset {
        name: name.into(),
        label: label.map(str::to_string),
        url: None,
    }
}

fn release() -> CopyKey {
    CopyKey {
        key: "17/v1.0".into(),
        number: None,
    }
}

/// An asset's copy: its link's id, and its upload's.
fn copy(upload: Option<u64>) -> CopyKey {
    CopyKey {
        key: "3".into(),
        number: upload,
    }
}

/// GitLab's answer to an upload of `file`, from 17.3 on.
fn uploaded(file: &str) -> Response<Bytes> {
    respond(
        201,
        json!({
            "id": 5,
            "alt": "app",
            "url": format!("/uploads/0123/{file}"),
            "full_path": format!("/-/project/17/uploads/0123/{file}"),
            "markdown": format!("[app](/uploads/0123/{file})"),
        }),
    )
}

/// The link as GitLab answers it: to `url`, at `path` under the release.
fn link(status: u16, name: &str, url: &str, path: Option<&str>) -> Response<Bytes> {
    let direct = path.map(|path| {
        format!("https://gitlab.example/acme/replicas/widgets/-/releases/v1.0/downloads{path}")
    });
    respond(
        status,
        json!({
            "id": 3,
            "name": name,
            "url": url,
            "direct_asset_url": direct.as_deref().unwrap_or(url),
            "link_type": "other",
        }),
    )
}

fn at(file: &str) -> String {
    format!("https://gitlab.example/-/project/17/uploads/0123/{file}")
}

fn name_taken() -> Response<Bytes> {
    respond(400, json!({ "message": ["Name has already been taken"] }))
}

async fn upload(replay: &Replay, asset: ReplicaAsset) -> Result<Written, Outcome> {
    send(replay, asset, None).await
}

async fn send(
    replay: &Replay,
    asset: ReplicaAsset,
    resume: Option<PendingUpload>,
) -> Result<Written, Outcome> {
    gitlab(replay)
        .blob_upload(BlobUpload {
            replica: widgets(),
            parent: Some(release()),
            object: ReplicaObject::Asset(asset),
            mask: NAMES.map(str::to_string).to_vec(),
            blob: Blob {
                id: "5f0c9a".into(),
                size: 31,
            },
            resume,
        })
        .await
}

fn item(action: Action, copy: Option<CopyKey>, asset: ReplicaAsset, mask: &[&str]) -> WriteItem {
    WriteItem {
        action,
        replica: Some(widgets()),
        copy,
        parent: Some(release()),
        object: ReplicaObject::Asset(asset),
        mask: mask.iter().map(|field| field.to_string()).collect(),
    }
}

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    let pairs = pairs.iter();
    pairs.map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

/// GL-30: one upload, then one link to it by the project's id, under the asset's label, at its
/// file name's path. The bytes are the engine's, and never in the request (PROTO-24).
#[tokio::test]
async fn an_asset_is_one_upload_and_one_link_to_it() {
    let url = at("app.zip");
    let answer = |status| link(status, "Linux build", &url, Some("/app.zip"));
    let replay = Replay::new([uploaded("app.zip"), answer(201), answer(200)]);
    let asset = asset("app.zip", Some("Linux build"));
    let written = upload(&replay, asset.clone()).await.unwrap();

    assert_eq!(replay.sent(), [UPLOAD, LINK, GET]);
    let request = replay.request(0);
    assert!(request.body().is_empty());
    assert_eq!(request.extensions().get::<Bucket>(), Some(&UPLOADS));
    let body = request.extensions().get::<BlobBody>().unwrap();
    assert_eq!((body.blob.id.as_str(), body.blob.size), ("5f0c9a", 31));
    let sent = [
        ("name", "Linux build"),
        ("url", url.as_str()),
        ("direct_asset_path", "/app.zip"),
        ("link_type", "other"),
    ];
    assert_eq!(replay.form(1), pairs(&sent));

    assert_eq!(written.copy, Some(copy(Some(5))));
    let fields = NAMES.map(str::to_string);
    let fingerprint = FieldMask::new(&fields).fingerprint(&asset);
    assert_eq!(written.fingerprint, Some(fingerprint));
    assert_eq!(written.degraded, Vec::<String>::new());
}

/// GL-30: with no label, the link has the file's name; and no path is sent for one GitLab
/// wouldn't take, by its length or by its characters.
#[tokio::test]
async fn a_file_name_that_fits_no_path_is_the_links_name_alone() {
    let long = format!("{}.zip", "a".repeat(130));
    for (name, file) in [(long.as_str(), long.as_str()), ("app+1.zip", "app+1.zip")] {
        let url = at(file);
        let replay = Replay::new([
            uploaded(file),
            link(201, name, &url, None),
            link(200, name, &url, None),
        ]);
        let written = upload(&replay, asset(name, None)).await.unwrap();
        let sent = [
            ("name", name),
            ("url", url.as_str()),
            ("link_type", "other"),
        ];
        assert_eq!(replay.form(1), pairs(&sent));
        assert_eq!(written.degraded, Vec::<String>::new(), "{name}");
    }
}

/// GL-30: links' names are one release's alone. On a label another has, the file name, and the
/// label is degraded.
#[tokio::test]
async fn a_label_another_link_has_gives_way_to_the_file_name() {
    let url = at("app.zip");
    let answer = |status| link(status, "app.zip", &url, Some("/app.zip"));
    let replay = Replay::new([uploaded("app.zip"), name_taken(), answer(201), answer(200)]);
    let written = upload(&replay, asset("app.zip", Some("Build")))
        .await
        .unwrap();
    assert_eq!(replay.sent(), [UPLOAD, LINK, LINK, GET]);
    assert_eq!(replay.form(1)[0].1, "Build");
    assert_eq!(replay.form(2)[0].1, "app.zip");
    assert_eq!(written.degraded, ["label"]);

    // The same on an edit.
    let replay = Replay::new([name_taken(), answer(200), answer(200)]);
    let edited = asset("app.zip", Some("Build"));
    let update = item(Action::Update, Some(copy(Some(5))), edited, &NAMES);
    let written = write_one(&replay, update).await.unwrap();
    assert_eq!(replay.sent(), [PUT, PUT, GET]);
    assert_eq!(written.degraded, ["label"]);
}

/// An upload whose link GitLab refused is named by nothing: its bytes go. One whose link got no
/// answer may have it, and stays.
#[tokio::test]
async fn bytes_whose_link_was_refused_are_deleted() {
    let replay = Replay::new([uploaded("app.zip"), name_taken(), no_content()]);
    let result = upload(&replay, asset("app.zip", None)).await;
    let name = Outcome::Validation {
        field: Some("name".into()),
    };
    assert_eq!(result, Err(name));
    assert_eq!(replay.sent(), [UPLOAD, LINK, DELETE_UPLOAD]);

    // Its release is gone, which the replica's own answer confirms (GL-41).
    let replay = Replay::new([
        uploaded("app.zip"),
        not_found(),
        no_content(),
        project(json!({})),
    ]);
    let result = upload(&replay, asset("app.zip", None)).await;
    assert_eq!(result, Err(Outcome::NotFound));

    let replay = Replay::new([uploaded("app.zip")]);
    let result = upload(&replay, asset("app.zip", None)).await;
    assert_eq!(result, Err(Outcome::Unavailable));
    assert_eq!(replay.sent(), [UPLOAD, LINK]);
}

/// GL-10, GL-31: an instance's own limit, under the one the probe states.
#[tokio::test]
async fn an_upload_over_the_instances_limit_is_refused_for_its_size() {
    let replay = Replay::new([respond(413, json!({ "message": "413 Too Large" }))]);
    let size = Outcome::Validation {
        field: Some("size".into()),
    };
    assert_eq!(upload(&replay, asset("app.zip", None)).await, Err(size));
}

/// What GitLab 17.2 answers an upload: its id only the listing has.
fn without_id() -> Response<Bytes> {
    let answer = json!({ "full_path": "/-/project/17/uploads/0123/app.zip" });
    respond(201, answer)
}

/// GL-33: GitLab 17.2 deletes an upload by an id it doesn't answer yet, which its listing
/// holds: the newest of the file that Strait's own account made. Someone else's of the same
/// name and size is never taken for it, nor deleted in its place. 17.1 has no listing, nor
/// has an account that may not read it a way to delete: the bytes stay there.
#[tokio::test]
async fn an_upload_answered_with_no_id_is_found_in_the_listing() {
    let url = at("app.zip");
    let answer = |status| link(status, "app.zip", &url, Some("/app.zip"));
    let held = |id: u64, size: u64, filename: &str, by: Value| {
        json!({
            "id": id,
            "size": size,
            "filename": filename,
            "created_at": "2026-01-02T03:04:05.678Z",
            "uploaded_by": by,
        })
    };
    let strait = || json!({ "id": 7, "name": "strait", "username": "strait" });
    let ada = || json!({ "id": 8, "name": "Ada", "username": "ada" });
    let user = || respond(200, json!({ "id": 7, "username": "strait" }));
    let others = [
        held(9, 31, "app.zip", ada()),
        held(8, 31, "app.zip", Value::Null),
        held(7, 31, "other.zip", strait()),
        held(6, 30, "app.zip", strait()),
    ];
    let mut listing = others.to_vec();
    listing.push(held(5, 31, "app.zip", strait()));
    listing.push(held(4, 31, "app.zip", strait()));
    for (listing, number) in [(listing, Some(5)), (others.to_vec(), None)] {
        let listed = respond(200, Value::Array(listing));
        let replay = Replay::new([without_id(), listed, user(), answer(201), answer(200)]);
        let written = upload(&replay, asset("app.zip", None)).await.unwrap();
        assert_eq!(replay.sent(), [UPLOAD, LIST, USER, LINK, GET]);
        assert_eq!(written.copy, Some(copy(number)));
    }
    for status in [403, 404, 405] {
        let listed = respond(status, json!({ "message": "no" }));
        let replay = Replay::new([without_id(), listed, answer(201), answer(200)]);
        let written = upload(&replay, asset("app.zip", None)).await.unwrap();
        assert_eq!(replay.sent(), [UPLOAD, LIST, LINK, GET], "{status}");
        assert_eq!(written.copy, Some(copy(None)), "{status}");
    }
}

/// GL-33, GL-A5: a release goes with the bytes of its assets, each by its upload's id, on 17.2.
/// GitLab 17.1 lists no uploads and deletes none: they stay.
#[tokio::test]
async fn a_release_s_deletion_deletes_its_uploads_where_gitlab_deletes_one() {
    let url = at("app.zip");
    let listed = respond(
        200,
        json!([{
            "id": 5,
            "size": 31,
            "filename": "app.zip",
            "created_at": "2026-01-02T03:04:05.678Z",
            "uploaded_by": { "id": 7 },
        }]),
    );
    let user = respond(200, json!({ "id": 7, "username": "strait" }));
    let unlisted = respond(404, json!({ "message": "404 Not Found" }));
    for (version, listing, deleted) in [
        ("17.2", vec![listed, user], vec![DELETE_UPLOAD]),
        ("17.1", vec![unlisted], Vec::new()),
    ] {
        let linked = [201, 200].map(|status| link(status, "app.zip", &url, Some("/app.zip")));
        let answers = [without_id()].into_iter().chain(listing).chain(linked);
        let replay = Replay::new(answers);
        let written = upload(&replay, asset("app.zip", None)).await.unwrap();

        // As the engine deletes them: the release, whose links go with it, then its assets.
        let release = WriteItem {
            object: ReplicaObject::Release(ReplicaRelease {
                tag: "v1.0".into(),
                name: String::new(),
                body: String::new(),
                prerelease: false,
                latest: None,
                published_at: None,
            }),
            parent: None,
            ..item(Action::Delete, Some(release()), asset("", None), &[])
        };
        let bytes = WriteItem {
            parent: None,
            ..item(Action::Delete, written.copy, asset("", None), &[])
        };
        let replay = Replay::new([respond(200, json!({ "tag_name": "v1.0" })), no_content()]);
        for written in gitlab(&replay).write(vec![release, bytes]).await {
            written.unwrap();
        }
        let sent = [vec!["DELETE /projects/17/releases/v1.0"], deleted].concat();
        assert_eq!(replay.sent(), sent, "{version}");
    }
}

/// GL-33, ENG-76: a listing that fails for now says nothing of what GitLab can delete. No link
/// is made to bytes Strait couldn't delete again: the asset is tried again whole.
#[tokio::test]
async fn an_upload_whose_id_isnt_known_yet_is_never_linked() {
    let throttled = || respond(429, json!({ "message": "Retry later" }));
    let held = json!([{
        "id": 5,
        "size": 31,
        "filename": "app.zip",
        "created_at": "2026-01-02T03:04:05.678Z",
        "uploaded_by": { "id": 7 },
    }]);
    let limited = Outcome::RateLimited { retry_after: None };
    let replay = Replay::new([without_id(), throttled()]);
    let written = upload(&replay, asset("app.zip", None)).await;
    assert_eq!(written, Err(limited.clone()));
    assert_eq!(replay.sent(), [UPLOAD, LIST]);

    let replay = Replay::new([without_id(), respond(200, held), throttled()]);
    let written = upload(&replay, asset("app.zip", None)).await;
    assert_eq!(written, Err(limited));
    assert_eq!(replay.sent(), [UPLOAD, LIST, USER]);
}

/// GL-30: under a relative root, which GitLab's own path holds, the URL has it once.
#[tokio::test]
async fn an_instance_under_a_path_links_its_uploads_there() {
    let replay = Replay::new([respond(
        201,
        json!({ "id": 5, "full_path": "/gitlab/-/project/17/uploads/0123/app.zip" }),
    )]);
    let gitlab = gitlab_at("https://forge.example/gitlab/", &replay);
    let upload = gitlab.blob_upload(BlobUpload {
        replica: widgets(),
        parent: Some(release()),
        object: ReplicaObject::Asset(asset("app.zip", None)),
        mask: Vec::new(),
        blob: Blob {
            id: "5f0c9a".into(),
            size: 31,
        },
        resume: None,
    });
    assert_eq!(upload.await, Err(Outcome::Unavailable));
    let url = url::form_urlencoded::parse(replay.request(1).body())
        .find(|(name, _)| name == "url")
        .map(|(_, url)| url.into_owned());
    let expected = "https://forge.example/gitlab/-/project/17/uploads/0123/app.zip";
    assert_eq!(url.as_deref(), Some(expected));
}

/// SCOPE-11: where GitLab takes no bytes, a link to the file at the source, and no upload.
#[tokio::test]
async fn an_asset_with_no_bytes_is_a_link_to_its_source() {
    let mask = ["name", "label", "url"];
    let linked = ReplicaAsset {
        url: Some(SOURCE.into()),
        ..asset("app.zip", None)
    };
    let answer = |status| link(status, "app.zip", SOURCE, Some("/app.zip"));
    let replay = Replay::new([answer(201), answer(200)]);
    let create = item(Action::Create, None, linked, &mask);
    let written = write_one(&replay, create).await.unwrap();
    assert_eq!(replay.sent(), [LINK, GET]);
    assert_eq!(written.copy, Some(copy(None)));
    assert_eq!(written.degraded, Vec::<String>::new());
}

/// A link's name and its path are edited; its upload's file keeps the name it has.
#[tokio::test]
async fn an_asset_renamed_keeps_its_bytes() {
    let url = at("app.zip");
    let answer = || link(200, "Linux build", &url, Some("/app-1.zip"));
    let replay = Replay::new([answer(), answer()]);
    let renamed = asset("app-1.zip", Some("Linux build"));
    let update = item(Action::Update, Some(copy(Some(5))), renamed, &NAMES);
    let written = write_one(&replay, update).await.unwrap();
    assert_eq!(replay.sent(), [PUT, GET]);
    let sent = [("name", "Linux build"), ("direct_asset_path", "/app-1.zip")];
    assert_eq!(replay.form(0), pairs(&sent));
    assert_eq!(written.copy, Some(copy(Some(5))));
    assert_eq!(written.degraded, Vec::<String>::new());
}

/// GL-33: the bytes first, then the link, so that a deletion stopped between the two is done
/// again whole: GitLab answers `400` for an upload that isn't there.
#[tokio::test]
async fn an_asset_is_deleted_with_its_bytes() {
    let missing = || respond(400, json!({ "message": "400 Bad request" }));
    for upload in [no_content(), missing(), not_found()] {
        let answer = link(200, "app.zip", &at("app.zip"), None);
        let replay = Replay::new([upload, answer]);
        let gone = asset("app.zip", None);
        let delete = item(Action::Delete, Some(copy(Some(5))), gone, &[]);
        write_one(&replay, delete).await.unwrap();
        assert_eq!(replay.sent(), [DELETE_UPLOAD, DELETE]);
    }

    // Its release went first: the bytes alone are left. An older GitLab gave no id of them.
    for (number, sent) in [(Some(5), vec![DELETE_UPLOAD]), (None, Vec::new())] {
        let replay = Replay::new([no_content()]);
        let delete = WriteItem {
            parent: None,
            ..item(
                Action::Delete,
                Some(copy(number)),
                asset("app.zip", None),
                &[],
            )
        };
        write_one(&replay, delete).await.unwrap();
        assert_eq!(replay.sent(), sent);
    }

    // Bytes the account can't delete keep their link, and are tried again.
    let replay = Replay::new([respond(403, json!({ "message": "403 Forbidden" }))]);
    let kept = asset("app.zip", None);
    let delete = item(Action::Delete, Some(copy(Some(5))), kept, &[]);
    let result = write_one(&replay, delete).await;
    assert_eq!(result, Err(Outcome::refused("a permission")));
    assert_eq!(replay.sent(), [DELETE_UPLOAD]);
}

/// GL-39, GL-41: an asset is read by its release's copy and its own.
#[tokio::test]
async fn an_asset_is_read_by_its_link() {
    let read = async |replay: &Replay| {
        let read = ReadCopy {
            kind: ObjectKind::Asset,
            replica: widgets(),
            copy: Some(copy(Some(5))),
            parent: Some(release()),
        };
        gitlab(replay).read_copy(read).await
    };
    let answer = link(200, "Linux build", &at("app.zip"), Some("/app.zip"));
    let expected = asset("app.zip", Some("Linux build"));
    let replay = Replay::new([answer]);
    assert_eq!(read(&replay).await, Ok(ReplicaObject::Asset(expected)));
    assert_eq!(replay.sent(), [GET]);

    let gone = Replay::new([not_found(), project(json!({}))]);
    assert_eq!(read(&gone).await, Err(Outcome::NotFound));
}

/// An upload sent before, at 03:00, whose answer never came. The engine holds another asset's
/// copy there: the link 9, to the upload 4.
fn pending() -> Option<PendingUpload> {
    let other = CopyKey {
        key: "9".into(),
        number: Some(4),
    };
    Some(PendingUpload {
        since: "2026-03-01T03:00:00Z".parse().unwrap(),
        accounts: accounts(),
        taken: vec![other],
    })
}

/// An upload as the listing holds it, by an account and at a time of that day.
fn held(id: u64, size: u64, filename: &str, by: u64, at: &str) -> Value {
    json!({
        "id": id,
        "size": size,
        "filename": filename,
        "created_at": format!("2026-03-01T{at}Z"),
        "uploaded_by": { "id": by },
    })
}

/// A listing's one page.
fn page(held: Vec<Value>) -> Response<Bytes> {
    let mut page = respond(200, Value::Array(held));
    page.headers_mut()
        .insert("x-next-page", "".parse().unwrap());
    page
}

fn links(links: &[(u64, &str, &str)]) -> Response<Bytes> {
    let links = links.iter().map(
        |(id, name, url)| json!({ "id": id, "name": name, "url": url, "direct_asset_url": url }),
    );
    page(links.collect())
}

/// GL-34, ENG-85: an asset whose link landed is completed from it, by the link's name in its
/// release, the label's or the file's; its upload's id is the one the listing holds of the same
/// file, or none where GitLab lists no uploads. Nothing is sent twice.
#[tokio::test]
async fn an_asset_whose_link_landed_is_completed_from_it() {
    let url = at("app.zip");
    let answer = |name| link(200, name, &url, Some("/app.zip"));
    for name in ["Linux build", "app.zip"] {
        let sent = asset("app.zip", Some("Linux build"));
        let replay = Replay::new([
            links(&[(8, "Notes", SOURCE), (3, name, &url)]),
            page(vec![held(5, 31, "app.zip", 7, "03:00:01")]),
            answer(name),
        ]);
        let written = send(&replay, sent.clone(), pending()).await.unwrap();
        assert_eq!(replay.sent(), [LINKS, EVERY_UPLOAD, GET]);
        assert_eq!(written.copy, Some(copy(Some(5))));
        assert_eq!(written.degraded.is_empty(), name == "Linux build");

        for status in [403, 404, 405] {
            let unlisted = respond(status, json!({ "message": "no" }));
            let replay = Replay::new([links(&[(3, name, &url)]), unlisted, answer(name)]);
            let written = send(&replay, sent.clone(), pending()).await.unwrap();
            assert_eq!(replay.sent(), [LINKS, EVERY_UPLOAD, GET], "{status}");
            assert_eq!(written.copy, Some(copy(None)), "{status}");
        }
    }
}

/// GL-34, ST-17: the token may be another account's by the time the upload is sent again: what the
/// former one uploaded is Strait's too, its bytes kept with their link, or deleted with none.
#[tokio::test]
async fn an_upload_of_a_former_account_is_strait_s() {
    let url = at("app.zip");
    let answer = |status| link(status, "app.zip", &url, Some("/app.zip"));
    let [_, former] = accounts().try_into().unwrap();
    let landed = || page(vec![held(5, 31, "app.zip", former.id, "03:00:01")]);
    let replay = Replay::new([links(&[(3, "app.zip", &url)]), landed(), answer(200)]);
    let written = send(&replay, asset("app.zip", None), pending()).await;
    assert_eq!(replay.sent(), [LINKS, EVERY_UPLOAD, GET]);
    assert_eq!(written.unwrap().copy, Some(copy(Some(5))));

    let again = uploaded("app.zip");
    let replay = Replay::new([
        links(&[]),
        landed(),
        no_content(),
        again,
        answer(201),
        answer(200),
    ]);
    let written = send(&replay, asset("app.zip", None), pending()).await;
    let delete = "DELETE /projects/17/uploads/5";
    assert_eq!(
        replay.sent(),
        [LINKS, EVERY_UPLOAD, delete, UPLOAD, LINK, GET]
    );
    assert_eq!(written.unwrap().copy, Some(copy(Some(5))));
}

/// GL-34: no listing says an upload's secret, so one that landed with no link can't be linked:
/// it is deleted, and the file uploaded again. Only what the lost upload may be goes: another's,
/// an older one, another file's and a copy's stay.
#[tokio::test]
async fn an_upload_that_landed_with_no_link_is_replaced() {
    let url = at("app.zip");
    let answer = |status| link(status, "app.zip", &url, Some("/app.zip"));
    let others = [
        held(12, 31, "app.zip", 8, "03:00:01"),
        held(11, 30, "app.zip", 7, "03:00:01"),
        held(10, 31, "other.zip", 7, "03:00:01"),
        held(4, 31, "app.zip", 7, "03:00:01"),
        held(2, 31, "app.zip", 7, "02:59:59"),
    ];
    let mut listing = others.to_vec();
    listing.insert(1, held(6, 31, "app.zip", 7, "03:00:00"));
    // Neither is the asset's: another copy's, whose name a person changed, and a person's own.
    let taken = [(9, "app.zip", url.as_str()), (8, "Linux build", SOURCE)];
    let replay = Replay::new([
        links(&taken),
        page(listing),
        no_content(),
        uploaded("app.zip"),
        answer(201),
        answer(200),
    ]);
    let sent = asset("app.zip", None);
    let written = send(&replay, sent.clone(), pending()).await.unwrap();
    let delete = "DELETE /projects/17/uploads/6";
    assert_eq!(
        replay.sent(),
        [LINKS, EVERY_UPLOAD, delete, UPLOAD, LINK, GET]
    );
    assert_eq!(written.copy, Some(copy(Some(5))));

    // Nothing landed.
    let replay = Replay::new([
        links(&[]),
        page(others[..3].to_vec()),
        uploaded("app.zip"),
        answer(201),
        answer(200),
    ]);
    send(&replay, sent.clone(), pending()).await.unwrap();
    assert_eq!(replay.sent(), [LINKS, EVERY_UPLOAD, UPLOAD, LINK, GET]);

    // GitLab 17.1 lists none: what landed stays there, which nothing can delete.
    let replay = Replay::new([
        links(&[]),
        not_found(),
        uploaded("app.zip"),
        answer(201),
        answer(200),
    ]);
    send(&replay, sent, pending()).await.unwrap();
    assert_eq!(replay.sent(), [LINKS, EVERY_UPLOAD, UPLOAD, LINK, GET]);
}

/// A link whose upload is gone, or is one of several alike, which nothing tells apart, is made
/// again with its bytes: with another's id, a deletion would take the other asset's bytes.
#[tokio::test]
async fn a_link_whose_bytes_arent_known_is_made_again() {
    let url = at("app.zip");
    let answer = |status| link(status, "app.zip", &url, Some("/app.zip"));
    for ids in [vec![], vec![6, 7]] {
        let alike = ids.iter().map(|id| held(*id, 31, "app.zip", 7, "03:00:01"));
        let mut answers = vec![links(&[(3, "app.zip", &url)]), page(alike.collect())];
        let mut sent = vec![LINKS.to_string(), EVERY_UPLOAD.to_string()];
        answers.push(answer(200));
        sent.push(DELETE.into());
        for id in &ids {
            answers.push(no_content());
            sent.push(format!("DELETE /projects/17/uploads/{id}"));
        }
        answers.extend([uploaded("app.zip"), answer(201), answer(200)]);
        sent.extend([UPLOAD, LINK, GET].map(str::to_string));
        let replay = Replay::new(answers);
        let written = send(&replay, asset("app.zip", None), pending()).await;
        assert_eq!(replay.sent(), sent);
        assert_eq!(written.unwrap().copy, Some(copy(Some(5))));
    }
}

/// Bytes are sent again only once it is known what became of the first ones.
#[tokio::test]
async fn an_upload_waits_for_what_landed_before_it_to_be_known() {
    let throttled = || respond(429, json!({ "message": "Retry later" }));
    let limited = Err(Outcome::RateLimited { retry_after: None });
    let landed = page(vec![held(6, 31, "app.zip", 7, "03:00:01")]);
    for answers in [
        vec![throttled()],
        vec![links(&[]), throttled()],
        vec![links(&[]), landed, throttled()],
    ] {
        let replay = Replay::new(answers);
        let written = send(&replay, asset("app.zip", None), pending()).await;
        assert_eq!(written, limited);
        assert!(!replay.sent().contains(&UPLOAD.to_string()));
    }
    // Its release is gone, which the replica's own answer confirms (GL-41).
    let replay = Replay::new([not_found(), project(json!({}))]);
    let written = send(&replay, asset("app.zip", None), pending()).await;
    assert_eq!(written, Err(Outcome::NotFound));
}

/// GL-34: a link to the source whose answer never came is refused when it is made again, since
/// a release has one link to a URL: it is the asset's. A name that is another link's is refused
/// still.
#[tokio::test]
async fn a_link_to_the_source_that_landed_is_completed() {
    let mask = ["name", "label", "url"];
    let linked = ReplicaAsset {
        url: Some(SOURCE.into()),
        ..asset("app.zip", Some("Linux build"))
    };
    let refused = |fields: &[&str]| {
        let taken = fields
            .iter()
            .map(|field| format!("{field} has already been taken"));
        respond(400, json!({ "message": taken.collect::<Vec<_>>() }))
    };
    let uploads = at("app.zip");
    let replay = Replay::new([
        refused(&["Url", "Name", "Filepath"]),
        refused(&["Url", "Filepath"]),
        links(&[(8, "app.zip", &uploads), (3, "Linux build", SOURCE)]),
        link(200, "Linux build", SOURCE, Some("/app.zip")),
    ]);
    let create = item(Action::Create, None, linked.clone(), &mask);
    let written = write_one(&replay, create).await.unwrap();
    assert_eq!(replay.sent(), [LINK, LINK, LINKS, GET]);
    assert_eq!(written.copy, Some(copy(None)));
    assert_eq!(written.degraded, Vec::<String>::new());

    // Another's link to the same file, which a person named.
    let replay = Replay::new([
        refused(&["Url"]),
        links(&[(8, "app.zip", &uploads), (3, "Mirror", SOURCE)]),
    ]);
    let create = item(Action::Create, None, linked.clone(), &mask);
    let url = Outcome::Validation {
        field: Some("url".into()),
    };
    assert_eq!(write_one(&replay, create).await, Err(url));

    let replay = Replay::new([
        refused(&["Name"]),
        refused(&["Name"]),
        links(&[(8, "app.zip", &uploads)]),
    ]);
    let create = item(Action::Create, None, linked, &mask);
    let name = Outcome::Validation {
        field: Some("name".into()),
    };
    assert_eq!(write_one(&replay, create).await, Err(name));
}
