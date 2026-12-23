// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GL-A1: the endpoints written by hand, the buckets requests draw on, the costs answers
//! report, and the header a credential goes in.

use jiff::Timestamp;

use super::*;
use crate::milestones::{
    DeleteMilestone, EditMilestone, GetMilestone, ListMilestones, Milestone, MilestoneState,
    StateEvent,
};
use crate::releases::{DeleteRelease, EditRelease, Release};
use crate::uploads::{DeleteUpload, ListUploads, ListedUpload, Upload, upload};

fn milestone_json() -> Value {
    json!({
        "id": 12,
        "iid": 3,
        "project_id": 17,
        "title": "v1.0",
        "description": "First release",
        "state": "active",
        "created_at": "2026-01-02T03:04:05.678Z",
        "updated_at": "2026-01-02T03:04:05.678Z",
        "due_date": "2026-06-30",
        "start_date": null,
        "expired": false,
        "web_url": "https://gitlab.example/acme/replicas/widgets/-/milestones/3",
    })
}

#[tokio::test]
async fn milestones_are_listed_read_edited_and_deleted() {
    let replay = Replay::new([
        respond(200, json!([milestone_json()])),
        respond(200, milestone_json()),
        respond(200, {
            let mut closed = milestone_json();
            closed["state"] = "closed".into();
            closed
        }),
        no_content(),
    ]);
    let client = gitlab(&replay).client;
    let listed: Vec<Milestone> = client
        .get(&ListMilestones {
            project: 17,
            page: 2,
            per_page: 100,
        })
        .await
        .unwrap();
    let read: Milestone = client
        .get(&GetMilestone {
            project: 17,
            milestone: 12,
        })
        .await
        .unwrap();
    assert_eq!(listed, std::slice::from_ref(&read));
    assert_eq!(
        read,
        Milestone {
            id: 12,
            title: "v1.0".into(),
            description: Some("First release".into()),
            state: MilestoneState::Active,
            due_date: Some(jiff::civil::Date::constant(2026, 6, 30)),
        }
    );
    let edit = EditMilestone {
        project: 17,
        milestone: 12,
        title: Some("v1.0 & more"),
        description: None,
        due_date: Some(""),
        state_event: Some(StateEvent::Close),
    };
    let closed: Milestone = client.get(&edit).await.unwrap();
    assert_eq!(closed.state, MilestoneState::Closed);
    client
        .call(&DeleteMilestone {
            project: 17,
            milestone: 12,
        })
        .await
        .unwrap();

    assert_eq!(
        replay.sent(),
        [
            "GET /projects/17/milestones?page=2&per_page=100",
            "GET /projects/17/milestones/12",
            "PUT /projects/17/milestones/12",
            "DELETE /projects/17/milestones/12",
        ]
    );
    // The fields given, and no other.
    assert_eq!(
        replay.body(2),
        json!({ "title": "v1.0 & more", "due_date": "", "state_event": "close" })
    );
}

#[tokio::test]
async fn a_release_is_edited_and_deleted_by_its_tag_encoded_in_one_segment() {
    let answer = json!({
        "tag_name": "release/1.0 #1",
        "name": "One",
        "description": "Notes",
        "created_at": "2026-01-02T03:04:05.678Z",
        "released_at": "2026-01-01T00:00:00.000Z",
    });
    let replay = Replay::new([respond(200, answer.clone()), respond(200, answer)]);
    let client = gitlab(&replay).client;
    let released_at: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
    let edit = EditRelease {
        project: 17,
        tag_name: "release/1.0 #1",
        name: Some("One"),
        description: Some("Notes"),
        released_at: Some(released_at),
    };
    let edited: Release = client.get(&edit).await.unwrap();
    assert_eq!(
        edited,
        Release {
            tag_name: "release/1.0 #1".into(),
            name: Some("One".into()),
            description: Some("Notes".into()),
            released_at: Some(released_at),
        }
    );
    client
        .call(&DeleteRelease {
            project: 17,
            tag_name: "release/1.0 #1",
        })
        .await
        .unwrap();
    assert_eq!(
        replay.sent(),
        [
            "PUT /projects/17/releases/release%2F1.0%20%231",
            "DELETE /projects/17/releases/release%2F1.0%20%231",
        ]
    );
    assert_eq!(
        replay.body(0),
        json!({ "name": "One", "description": "Notes", "released_at": "2026-01-01T00:00:00Z" })
    );
}

/// GL-5: an upload draws on `uploads`; the listing and the deletion of uploads don't.
#[tokio::test]
async fn an_upload_is_one_file_part_and_draws_on_its_own_bucket() {
    let replay = Replay::new([
        respond(
            201,
            json!({
                "id": 5,
                "alt": "notes",
                "url": "/uploads/0123/notes.txt",
                "full_path": "/-/project/17/uploads/0123/notes.txt",
                "markdown": "[notes](/uploads/0123/notes.txt)",
            }),
        ),
        respond(
            200,
            json!([{
                "id": 5,
                "size": 11,
                "filename": "notes.txt",
                "created_at": "2026-01-02T03:04:05.678Z",
                "uploaded_by": { "id": 7, "name": "strait", "username": "strait" },
            }]),
        ),
        no_content(),
    ]);
    let client = gitlab(&replay).client;
    let content = b"--strait-upload-0000000000000000\r\n";
    let uploaded = upload(&client, 17, "no\"tes\r\n.txt", content)
        .await
        .unwrap();
    assert_eq!(
        uploaded,
        Upload {
            id: Some(5),
            full_path: Some("/-/project/17/uploads/0123/notes.txt".into()),
        }
    );
    let listed: Vec<ListedUpload> = client
        .get(&ListUploads {
            project: 17,
            page: 1,
            per_page: 100,
        })
        .await
        .unwrap();
    assert_eq!((listed[0].id, listed[0].size), (5, 11));
    assert_eq!(listed[0].filename, "notes.txt");
    assert_eq!(listed[0].created_at.as_second(), 1_767_323_045);
    client
        .call(&DeleteUpload {
            project: 17,
            upload: 5,
        })
        .await
        .unwrap();

    assert_eq!(
        replay.sent(),
        [
            "POST /projects/17/uploads",
            "GET /projects/17/uploads?page=1&per_page=100",
            "DELETE /projects/17/uploads/5",
        ]
    );
    let bucket = |index| replay.request(index).extensions().get::<Bucket>().copied();
    assert_eq!(
        [bucket(0), bucket(1), bucket(2)],
        [Some(UPLOADS), Some(API), Some(API)]
    );

    // The boundary is one the content doesn't hold, and the name stays in its quotes.
    let request = replay.request(0);
    let kind = request.headers()["content-type"].to_str().unwrap();
    assert_eq!(
        kind,
        "multipart/form-data; boundary=strait-upload-0000000000000001"
    );
    let body = std::str::from_utf8(request.body()).unwrap();
    assert_eq!(
        body,
        "--strait-upload-0000000000000001\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"no%22tes%0D%0A.txt\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n\
         --strait-upload-0000000000000000\r\n\
         \r\n--strait-upload-0000000000000001--\r\n"
    );
}

/// A release's answer with GitLab's rate-limit headers, as GitLab.com sends them.
fn limited(throttle: Option<&str>) -> Response<Bytes> {
    let mut response = respond(200, widgets_json(json!({})));
    let headers = response.headers_mut();
    for (name, value) in [
        ("ratelimit-limit", "2000"),
        ("ratelimit-observed", "23"),
        ("ratelimit-remaining", "1977"),
        ("ratelimit-reset", "1797938895"),
    ] {
        headers.insert(name, value.parse().unwrap());
    }
    if let Some(throttle) = throttle {
        headers.insert("ratelimit-name", throttle.parse().unwrap());
    }
    response
}

/// GL-5: the headers of the API's own throttle fill the `api` window; another's don't, nor
/// do an upload's, which GitLab counts as an API request too.
#[tokio::test]
async fn recorded_rate_limit_headers_fill_the_api_window() {
    let replay = Replay::new([
        limited(Some("throttle_authenticated_api")),
        limited(None),
        limited(Some("throttle_authenticated_files_api")),
        respond(200, widgets_json(json!({}))),
        limited(Some("throttle_authenticated_api")),
    ]);
    let client = gitlab(&replay).client;
    for _ in 0..4 {
        crate::repositories::get(&client, 17).await.unwrap();
    }
    let _ = upload(&client, 17, "a", b"b").await;
    let reported = Cost {
        spent: None,
        limit: Some(2000),
        remaining: Some(1977),
        reset: Some(Timestamp::from_second(1_797_938_895).unwrap()),
        secondary_limit: false,
    };
    let costs = replay.costs.lock().unwrap();
    assert_eq!(
        costs.iter().filter(|cost| !cost.is_empty()).count(),
        2,
        "{costs:?}"
    );
    assert!(
        costs
            .iter()
            .all(|cost| cost.is_empty() || *cost == reported)
    );
}

/// GL-4: every kind of token is one credential kind, in one header; the connector itself
/// never holds one.
#[tokio::test]
async fn a_token_goes_in_private_token_and_a_push_on_git() {
    let manifest = manifest();
    let [kind] = &manifest.credential_kinds[..] else {
        panic!("one credential kind: {:?}", manifest.credential_kinds);
    };
    assert_eq!(kind.name, "token");
    assert_eq!(
        kind.presentation,
        Presentation::Header {
            name: "PRIVATE-TOKEN".into()
        }
    );
    assert_eq!(manifest.buckets, ["api", "git", "uploads"]);
    assert_eq!(manifest.roles, [Role::Destination]);

    let replay = Replay::new([project(json!({}))]);
    let client = gitlab(&replay).client;
    crate::repositories::get(&client, 17).await.unwrap();
    let request = replay.request(0);
    assert!(!request.headers().contains_key("private-token"));
    assert!(!request.headers().contains_key("authorization"));

    let remote = gitlab(&replay)
        .git_remote(&widgets().path, Side::Destination)
        .unwrap();
    assert_eq!(
        remote.url,
        "https://gitlab.example/acme/replicas/widgets.git"
    );
    assert!(matches!(remote.presentation, Presentation::Basic { .. }));
}

#[tokio::test]
async fn an_instance_under_a_relative_root_keeps_it() {
    let replay = Replay::new([project(json!({}))]);
    let connector = gitlab_at("https://example.org/gitlab/", &replay);
    crate::repositories::get(&connector.client, 17)
        .await
        .unwrap();
    assert_eq!(
        replay.request(0).uri(),
        "https://example.org/gitlab/api/v4/projects/17"
    );
    let remote = connector
        .git_remote(&widgets().path, Side::Destination)
        .unwrap();
    assert_eq!(
        remote.url,
        "https://example.org/gitlab/acme/replicas/widgets.git"
    );
}

/// GL-3: a value stays in its own segment, and one no segment holds is never sent.
#[tokio::test]
async fn a_value_never_leaves_its_segment() {
    let replay = Replay::new([respond(200, json!({}))]);
    let client = gitlab(&replay).client;
    let delete = |tag_name| DeleteRelease {
        project: 17,
        tag_name,
    };
    client.call(&delete("a/../b?c#d%2F")).await.unwrap();
    assert_eq!(
        replay.sent(),
        ["DELETE /projects/17/releases/a%2F..%2Fb%3Fc%23d%252F"]
    );
    let refused = client.call(&delete("..")).await.unwrap_err();
    assert!(
        matches!(refused.outcome, Outcome::ProtocolError { .. }),
        "{refused}"
    );
    assert_eq!(replay.sent().len(), 1, "nothing was sent");
}

/// A body the connector can't read is named by its place, never by its values.
#[tokio::test]
async fn an_unreadable_answer_quotes_nothing_of_it() {
    let replay = Replay::new([respond(200, json!({ "id": "SENTINEL" }))]);
    let client = gitlab(&replay).client;
    let outcome = crate::repositories::get(&client, 17).await.unwrap_err();
    assert!(
        matches!(
            outcome,
            Outcome::UnreadableResponse {
                unreadable: Unreadable::Body { .. }
            }
        ),
        "{outcome}"
    );
    assert!(!format!("{outcome:?}").contains("SENTINEL"));
}
