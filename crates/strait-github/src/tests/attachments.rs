// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GH-37, GH-A12 (part): where an attachment's bytes are, from its object's `body_html`.

use serde_json::json;
use strait_sdk::model::Origin;
use strait_sdk::protocol::{BlobRequest, BlobSource, EmbeddedIn};

use super::*;

const UUID: &str = "1f0c8a1e-6f0b-4c53-9d7e-1a2b3c4d5e6f";

fn origin(kind: ObjectKind, key: &str) -> Origin {
    Origin {
        instance: "gh".into(),
        kind,
        key: key.into(),
    }
}

/// The attachment `key`, embedded in the object `id` of the issue 3.
fn embedded(key: &str, kind: ObjectKind, id: u64) -> BlobSource {
    BlobSource {
        origin: origin(ObjectKind::Attachment, key),
        path: RepositoryPath {
            owner: "acme".into(),
            name: "widgets".into(),
        },
        embedded_in: Some(EmbeddedIn {
            origin: origin(kind, &id.to_string()),
            number: 3,
        }),
    }
}

/// What the connector answers for `key` in an issue whose HTML is `html`, and what it asked.
async fn source(key: &str, html: &str) -> (Result<BlobRequest, Outcome>, Vec<Summary>) {
    let replay = Replay::new([ok(&json!({ "id": 900003, "body_html": html }).to_string())]);
    let github = connector(&replay, "https://github.com");
    let request = github
        .blob_source(embedded(key, ObjectKind::Issue, 900003))
        .await;
    (request, replay.requests())
}

fn signed(file: &str) -> String {
    format!("https://private-user-images.githubusercontent.com/45/{file}?jwt=a.b.c&X=1")
}

#[tokio::test]
async fn an_attachment_s_signed_url_is_taken_from_its_issue_s_html() {
    let other = signed("66-00000000-6f0b-4c53-9d7e-1a2b3c4d5e6f.png");
    let wanted = signed(&format!("67-{UUID}.png"));
    let html = format!(
        r#"<p><img src="{}"><a href="x"><img src="{}" alt="s"></a></p>"#,
        other.replace('&', "&amp;"),
        wanted.replace('&', "&amp;"),
    );
    let (request, asked) = source(UUID, &html).await;
    let request = request.unwrap();
    assert_eq!(request.url, wanted);
    assert_eq!(request.name.as_deref(), Some(&*format!("{UUID}.png")));
    // Its URL is its own authorization: no token goes with it (GH-37).
    assert_eq!(request.anonymous, Some(true));
    assert_eq!(request.bucket, REST.0);

    let [(method, uri, bucket, headers)] = &asked[..] else {
        panic!("one request, not {asked:?}");
    };
    assert_eq!(method, "GET");
    assert_eq!(uri, "https://api.github.com/repos/acme/widgets/issues/3");
    assert_eq!(*bucket, Some(REST));
    assert_eq!(headers["accept"], "application/vnd.github.full+json");
}

#[tokio::test]
async fn a_comment_s_attachment_is_read_from_the_comment() {
    let wanted = signed(&format!("67-{UUID}.mp4"));
    let html = format!("<video src=\"{wanted}\"></video>");
    let replay = Replay::new([ok(&json!({ "id": 7001, "body_html": html }).to_string())]);
    let github = connector(&replay, "https://github.com");
    let request = github
        .blob_source(embedded(UUID, ObjectKind::Comment, 7001))
        .await
        .unwrap();
    assert_eq!(request.url, wanted);
    let asked = replay.requests();
    assert_eq!(
        asked[0].1,
        "https://api.github.com/repos/acme/widgets/issues/comments/7001"
    );
}

/// The older forms: one of them is signed by its own path, and what GitHub signs no URL for
/// is asked for where the body links it, with no token either.
#[tokio::test]
async fn an_attachment_with_no_signed_url_is_asked_for_where_it_is_linked() {
    let image = format!("/45/67-{UUID}.png");
    let wanted = signed(&format!("67-{UUID}.png"));
    let (request, _) = source(&image, &format!("<img src=\"{wanted}\">")).await;
    assert_eq!(request.unwrap().url, wanted);

    for (key, url, name) in [
        (
            UUID,
            format!("https://github.com/user-attachments/assets/{UUID}"),
            UUID,
        ),
        (
            "/user-attachments/files/123/a%20log.txt",
            "https://github.com/user-attachments/files/123/a%20log.txt".into(),
            "a log.txt",
        ),
        (
            "/acme/widgets/files/123/log.txt",
            "https://github.com/acme/widgets/files/123/log.txt".into(),
            "log.txt",
        ),
        (
            &*image,
            format!("https://user-images.githubusercontent.com{image}"),
            &*format!("67-{UUID}.png"),
        ),
    ] {
        let (request, _) = source(key, "<p>nothing signed</p>").await;
        let request = request.unwrap();
        assert_eq!(request.url, url);
        assert_eq!(request.name.as_deref(), Some(name));
        assert_eq!(request.anonymous, Some(true));
    }
}

/// A URL that isn't on GitHub's storage is never taken for a signed one, whatever a body holds.
#[tokio::test]
async fn a_url_elsewhere_is_never_taken_for_a_signed_one() {
    let html = format!(
        r#"<img src="https://evil.example/67-{UUID}.png?jwt=a">
           <img src="https://private-user-images.githubusercontent.com.evil.example/{UUID}.png">"#
    );
    let (request, _) = source(UUID, &html).await;
    assert_eq!(
        request.unwrap().url,
        format!("https://github.com/user-attachments/assets/{UUID}")
    );
}

#[tokio::test]
async fn an_attachment_of_another_object_isn_t_found() {
    let replay = Replay::new([
        ok(&json!({ "id": 900004, "body_html": "" }).to_string()),
        status(StatusCode::NOT_FOUND),
    ]);
    let github = connector(&replay, "https://github.com");
    for _ in 0..2 {
        let request = github
            .blob_source(embedded(UUID, ObjectKind::Issue, 900003))
            .await;
        assert_eq!(request, Err(Outcome::NotFound));
    }
    let nowhere = BlobSource {
        embedded_in: None,
        ..embedded(UUID, ObjectKind::Issue, 900003)
    };
    let refused = github.blob_source(nowhere).await;
    assert!(matches!(refused, Err(Outcome::Refused { .. })));
    // A key no text of this forge gives is no URL to ask for.
    let replay = Replay::new([ok(&json!({ "id": 900003, "body_html": "" }).to_string())]);
    let github = connector(&replay, "https://github.com");
    let odd = embedded("//evil.example/x", ObjectKind::Issue, 900003);
    assert!(github.blob_source(odd).await.is_err());
}
