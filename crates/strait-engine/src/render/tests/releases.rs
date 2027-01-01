// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A release's title and body on each destination (ENG-45, ENG-48, FJ-21, FJ-27 to FJ-29, GL-23,
//! GL-29).

use strait_sdk::model::{Asset, AssetKind, Release};

use super::*;

fn asset(key: &str, name: &str, label: Option<&str>) -> Asset {
    Asset {
        origin: Origin {
            instance: "github".into(),
            kind: ObjectKind::Asset,
            key: key.into(),
        },
        kind: AssetKind::File,
        name: name.into(),
        label: label.map(str::to_string),
        content_type: None,
        size: Some(1),
        digest: None,
        created_at: "2026-11-02T10:00:00Z".parse().unwrap(),
        url: None,
    }
}

pub(super) fn published() -> Release {
    Release {
        origin: Origin {
            instance: "github".into(),
            kind: ObjectKind::Release,
            key: "77".into(),
        },
        repository: plain("x", None).repository,
        tag: "refs/tags/v1.0".into(),
        name: Some("First".into()),
        body: Some(Markdown {
            dialect: Dialect::Gfm,
            text: "Thanks @alice.".into(),
        }),
        author: person("octocat", 583231, ActorKind::User),
        draft: false,
        prerelease: true,
        latest: false,
        published_at: Some("2026-11-02T10:30:00Z".parse().unwrap()),
        assets: vec![
            asset("1", "app-linux.tar.gz", Some("Linux build")),
            asset("2", "app.sha256", None),
            asset("3", "app.zip", Some("*Windows*\nbuild")),
        ],
    }
}

pub(super) async fn body(
    destination: &dyn Connector,
    release: &Release,
    shown: ReleaseFields,
) -> String {
    rendered(destination, release, shown).await.1
}

/// The title and the body the replica gets, as `run` makes them.
pub(super) async fn rendered(
    destination: &dyn Connector,
    release: &Release,
    shown: ReleaseFields,
) -> (String, String) {
    let github = github();
    let (resolved, _) = State::empty()
        .resolve(
            &*github,
            destination,
            &widgets(),
            release_parse_texts(release),
        )
        .await;
    let url = github
        .url_of(&ObjectPath::Release {
            repository: widgets(),
            tag: "v1.0".into(),
        })
        .await
        .unwrap();
    let source = Source {
        forge: "GitHub",
        url: &url,
    };
    let title = release.name.as_deref().unwrap_or("v1.0");
    let texts = super::super::release(release, title, &source, &resolved, shown);
    let composed = destination
        .compose(Compose {
            texts: vec![texts.body],
            external_tracker: None,
            command_ran: None,
            techniques: Vec::new(),
        })
        .await
        .unwrap();
    (texts.title, composed.into_iter().next().unwrap().text)
}

#[tokio::test]
async fn a_release_is_dated_by_its_publication_with_its_asset_labels_on_forgejo() {
    let shown = ReleaseFields {
        labels: true,
        ..ReleaseFields::default()
    };
    assert_eq!(
        body(&*forgejo(), &published(), shown).await,
        "<!-- strait:attribution -->\n\
         <!-- strait origin m5uxi2dvmi release g43q -->\n\
         octocat on GitHub · [source](https://github.com/acme/widgets/releases/tag/v1.0) \
         · 2026-11-02\n\
         Assets: app-linux.tar.gz (Linux build), app.zip (\\*Windows\\* build)\n\
         <!-- /strait -->\n\n\
         Thanks [@alice](https://github.com/alice)."
    );
}

#[tokio::test]
async fn a_prerelease_is_said_on_gitlab() {
    let shown = ReleaseFields {
        prerelease: true,
        ..ReleaseFields::default()
    };
    assert_eq!(
        body(&*gitlab(), &published(), shown).await,
        "<!-- strait:attribution -->\n\
         <!-- strait origin m5uxi2dvmi release g43q -->\n\
         octocat on GitHub · [source](https://github.com/acme/widgets/releases/tag/v1.0) \
         · 2026-11-02\n\
         Pre-release\n\
         <!-- /strait -->\n\n\
         Thanks [@alice](https://github.com/alice)."
    );
}

/// Nothing to say, no line; and no text, nothing after the block.
#[tokio::test]
async fn a_release_with_nothing_to_add_has_the_attribution_alone() {
    let release = Release {
        body: None,
        prerelease: false,
        assets: vec![asset("2", "app.sha256", None)],
        ..published()
    };
    let shown = ReleaseFields {
        prerelease: true,
        labels: true,
        ..ReleaseFields::default()
    };
    assert_eq!(
        body(&*forgejo(), &release, shown).await,
        "<!-- strait:attribution -->\n\
         <!-- strait origin m5uxi2dvmi release g43q -->\n\
         octocat on GitHub · [source](https://github.com/acme/widgets/releases/tag/v1.0) \
         · 2026-11-02\n\
         <!-- /strait -->\n"
    );
}

/// ADR 0014's order, and the title as text: its `#5` is no reference on the replica.
#[tokio::test]
async fn a_full_title_comes_first_on_the_fields_line() {
    let release = Release {
        name: Some("Fixes #5 for good".into()),
        ..published()
    };
    let shown = ReleaseFields {
        title_limit: Some(points(9)),
        prerelease: true,
        labels: true,
    };
    let (title, body) = rendered(&*gitlab(), &release, shown).await;
    assert_eq!(title, "Fixes #5…");
    let fields = body.lines().nth(3).unwrap();
    assert_eq!(
        fields,
        "Title: `Fixes #5 for good` · Pre-release · \
         Assets: app-linux.tar.gz (Linux build), app.zip (\\*Windows\\* build)"
    );
}
