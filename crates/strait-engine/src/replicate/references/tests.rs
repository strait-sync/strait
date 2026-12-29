// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Golden renders of each resolution case of ENG-43 and ENG-44 on both destinations
//! (ENG-A12): GitHub's `parse`, the state's answers, and Forgejo's and GitLab's `compose`.

use strait_sdk::Connector;
use strait_sdk::protocol::{Compose, ComposeText, TextKind};

use super::fixture::*;
use super::*;

/// The commit both repositories hold.
const SHA: &str = "8740309adacd88249d5c2b4a7f37f6857eefebb8";

/// What the source and a destination whose namespace is `namespace` hold:
///
/// - `acme/widgets`, the texts' own, at `widgets`: issue 4 is copied as 14; 5 isn't; 6 was
///   deleted before any copy; 8 was deleted since, and its stub is 18. 7 was transferred to
///   be 15 of `acme/gadgets`, 9 to be 2 of `acme/secrets`, and 10 to be 7 before that. Comment
///   1300001 on issue 4 is copied as 77.
///   Its release on `v1` is copied; the one on `v2` isn't.
/// - `acme/gadgets`, at `gizmos`: issue 15 is copied as 115.
/// - Both hold the commit [`SHA`].
/// - `acme/parts`, at `parts`: its commit [`SHA`] is fetched, and no push of it landed.
/// - `acme/secrets`, with no replica: issue 2.
fn state(namespace: &str) -> State {
    let mut state = State::empty();
    let issue = |key| origin(ObjectKind::Issue, key);
    state.repository("4242", "acme/widgets");
    state.replica("4242", namespace, "widgets");
    state.refs(
        "4242",
        SHA,
        &["refs/heads/main", "refs/heads/feature/x", "refs/tags/v1"],
    );
    for (key, number) in [("904", 4), ("905", 5), ("906", 6), ("908", 8)] {
        state.issue("4242", key, number);
    }
    state.copy(&issue("904"), "2004", Some(14));
    state.copy(&issue("908"), "2008", Some(18));
    state.deleted("906");
    state.deleted("908");
    state.issue("4242", "907", 7);
    state.moved("907", "915", ("77", "gadgets", 15));
    state.issue("4242", "909", 9);
    state.moved("909", "922", ("88", "secrets", 2));
    state.issue("4242", "910", 10);
    state.moved("910", "907", ("4242", "widgets", 7));
    state.copy(&origin(ObjectKind::Comment, "1300001"), "77", None);
    state.release("4242", "701", "refs/tags/v1");
    state.copy(&origin(ObjectKind::Release, "701"), "51", None);
    state.release("4242", "702", "refs/tags/v2");
    state.repository("77", "acme/gadgets");
    state.replica("77", namespace, "gizmos");
    state.issue("77", "915", 15);
    state.copy(&issue("915"), "2015", Some(115));
    state.refs("77", SHA, &["refs/heads/main"]);
    state.repository("99", "acme/parts");
    state.replica("99", namespace, "parts");
    for key in ["4242", "77", "99"] {
        assert_eq!(state.commit(key), SHA);
    }
    state.repository("88", "acme/secrets");
    state.issue("88", "922", 2);
    state
}

/// `text`, on an object of `acme/widgets`, as `destination` gets it.
async fn rendered(
    state: &State,
    destination: &dyn Connector,
    kind: TextKind,
    text: &str,
) -> String {
    let path = RepositoryPath {
        owner: "acme".into(),
        name: "widgets".into(),
    };
    let source = SourceText {
        kind,
        text: text.into(),
    };
    let github = github();
    let (resolved, _) = state
        .resolve(&*github, destination, &path, vec![source])
        .await;
    let texts = vec![ComposeText {
        kind,
        text: text.into(),
        spans: resolved[0].spans.clone(),
        blocks: Vec::new(),
    }];
    let compose = Compose {
        texts,
        external_tracker: None,
        command_ran: None,
        techniques: Vec::new(),
    };
    destination.compose(compose).await.unwrap().remove(0).text
}

/// Checks each text, and what it is on Forgejo and on GitLab. Around it, the text stays.
async fn golden(kind: TextKind, cases: &[(&str, &str, &str)]) {
    let (forgejo, gitlab) = (forgejo(), gitlab());
    let (on_forgejo, on_gitlab) = (state("replicas"), state("acme/replicas"));
    for (text, there, on_lab) in cases {
        let around = |text: &str| format!("See {text} now");
        let source = around(text);
        assert_eq!(
            rendered(&on_forgejo, &*forgejo, kind, &source).await,
            around(there),
            "{text} on Forgejo"
        );
        assert_eq!(
            rendered(&on_gitlab, &*gitlab, kind, &source).await,
            around(on_lab),
            "{text} on GitLab"
        );
    }
}

#[tokio::test]
async fn a_copied_issue_is_a_native_reference() {
    golden(
        TextKind::Body,
        &[
            ("#4", "#14", "#14"),
            ("GH-4", "#14", "#14"),
            ("Acme/Widgets#4", "#14", "#14"),
            // In another repository, by its replica's path.
            (
                "acme/gadgets#15",
                "replicas/gizmos#115",
                "acme/replicas/gizmos#115",
            ),
            // Deleted at the source since: its stub.
            ("#8", "#18", "#18"),
        ],
    )
    .await;
}

#[tokio::test]
async fn an_issue_with_no_copy_is_a_link_to_the_source() {
    let same = |text| (text, text);
    let cases = [
        (
            "#5",
            "[acme/widgets#5](https://github.com/acme/widgets/issues/5)",
        ),
        // A number the state has no record of, such as a pull request's.
        (
            "#99",
            "[acme/widgets#99](https://github.com/acme/widgets/issues/99)",
        ),
        (
            "acme/secrets#2",
            "[acme/secrets#2](https://github.com/acme/secrets/issues/2)",
        ),
        (
            "octo/unknown#3",
            "[octo/unknown#3](https://github.com/octo/unknown/issues/3)",
        ),
    ];
    let cases = cases.map(|(text, link)| {
        let (there, on_lab) = same(link);
        (text, there, on_lab)
    });
    golden(TextKind::Body, &cases).await;
}

#[tokio::test]
async fn an_issue_deleted_before_any_copy_is_text_with_no_link() {
    golden(
        TextKind::Body,
        &[("#6", "`acme/widgets#6`", "`acme/widgets#6`")],
    )
    .await;
}

#[tokio::test]
async fn a_transferred_issue_is_its_successor() {
    let secrets = "[acme/secrets#2](https://github.com/acme/secrets/issues/2)";
    golden(
        TextKind::Body,
        &[
            ("#7", "replicas/gizmos#115", "acme/replicas/gizmos#115"),
            ("#10", "replicas/gizmos#115", "acme/replicas/gizmos#115"),
            ("#9", secrets, secrets),
        ],
    )
    .await;
}

#[tokio::test]
async fn a_commit_keeps_its_sha_and_takes_the_replica_s_path() {
    let short = &SHA[..7];
    let gadgets = format!("acme/gadgets@{short}");
    let secrets = format!("acme/secrets@{short}");
    let fork = format!("alice@{short}");
    let link = |repository: &str| {
        format!("[{repository}@{short}](https://github.com/{repository}/commit/{short})")
    };
    golden(
        TextKind::Body,
        &[
            (SHA, SHA, SHA),
            (short, short, short),
            (
                &gadgets,
                &format!("replicas/gizmos@{short}"),
                &format!("acme/replicas/gizmos@{short}"),
            ),
            (&secrets, &link("acme/secrets"), &link("acme/secrets")),
            // The commit is in alice's fork, which has no replica.
            (&fork, &link("alice/widgets"), &link("alice/widgets")),
        ],
    )
    .await;
}

#[tokio::test]
async fn a_url_to_what_the_replica_holds_leads_there() {
    let cases = [
        (
            "widgets/issues/4",
            "widgets/issues/14",
            "widgets/-/issues/14",
        ),
        (
            "widgets/issues/8",
            "widgets/issues/18",
            "widgets/-/issues/18",
        ),
        (
            "gadgets/issues/15",
            "gizmos/issues/115",
            "gizmos/-/issues/115",
        ),
        (
            "widgets/issues/4#issuecomment-1300001",
            "widgets/issues/14#issuecomment-77",
            "widgets/-/issues/14#note_77",
        ),
        // A comment with no copy yet: its issue.
        (
            "widgets/issues/4#issuecomment-1300002",
            "widgets/issues/14",
            "widgets/-/issues/14",
        ),
        (
            "gadgets/commit/8740309",
            "gizmos/commit/8740309",
            "gizmos/-/commit/8740309",
        ),
        (
            "widgets/blob/main/src/a.rs#L3-L5",
            "widgets/src/branch/main/src/a.rs#L3-L5",
            "widgets/-/blob/main/src/a.rs?ref_type=heads#L3-5",
        ),
        (
            "widgets/blob/feature/x/a.rs",
            "widgets/src/branch/feature/x/a.rs",
            "widgets/-/blob/feature/x/a.rs?ref_type=heads",
        ),
        (
            "widgets/tree/v1/src",
            "widgets/src/tag/v1/src",
            "widgets/-/tree/v1/src?ref_type=tags",
        ),
        (
            "widgets/tree/feature/x",
            "widgets/src/branch/feature/x",
            "widgets/-/tree/feature/x?ref_type=heads",
        ),
        (
            "widgets/blob/8740309/a.rs",
            "widgets/src/commit/8740309/a.rs",
            "widgets/-/blob/8740309/a.rs",
        ),
        (
            "widgets/releases/tag/v1",
            "widgets/releases/tag/v1",
            "widgets/-/releases/v1",
        ),
        // A heading's anchor, which the replica's page has too.
        (
            "widgets/blob/main/README.md#installation",
            "widgets/src/branch/main/README.md#installation",
            "widgets/-/blob/main/README.md?ref_type=heads#installation",
        ),
        (
            "widgets/tree/main/docs#usage",
            "widgets/src/branch/main/docs#usage",
            "widgets/-/tree/main/docs?ref_type=heads#usage",
        ),
    ];
    for (source, there, on_lab) in cases {
        golden(
            TextKind::Body,
            &[(
                &format!("https://github.com/acme/{source}"),
                &format!("https://forgejo.example/replicas/{there}"),
                &format!("https://gitlab.example/acme/replicas/{on_lab}"),
            )],
        )
        .await;
    }
}

#[tokio::test]
async fn every_other_url_stays_as_it_is() {
    for url in [
        "https://github.com/acme/widgets/pull/4",
        "https://github.com/acme/widgets/issues/5",
        "https://github.com/acme/widgets/issues/6",
        "https://github.com/acme/widgets/issues/99",
        // A release with no copy, one the state doesn't know, and a file to download.
        "https://github.com/acme/widgets/releases/tag/v2",
        "https://github.com/acme/widgets/releases/tag/v3",
        "https://github.com/acme/widgets/releases/download/v1/widgets.zip",
        "https://github.com/acme/widgets",
        // No branch, no tag and no commit of the repository.
        "https://github.com/acme/widgets/blob/gone/a.rs",
        // A commit no branch or tag holds, such as a pull request's: the replica hasn't it.
        "https://github.com/acme/widgets/commit/beefbee",
        "https://github.com/acme/widgets/blob/beefbee/a.rs",
        // A branch the source has, whose push the destination refused or that waits.
        "https://github.com/acme/widgets/blob/unpushed/a.rs",
        // A commit fetched from the source, whose push waits.
        "https://github.com/acme/parts/commit/8740309",
        "https://github.com/acme/parts/blob/8740309/a.rs",
        "https://github.com/acme/secrets/issues/2",
        "https://github.com/acme/secrets/commit/8740309",
        "https://github.com/octo/unknown/blob/main/a.rs",
        "https://example.com/acme/widgets/issues/4",
    ] {
        golden(TextKind::Body, &[(url, url, url)]).await;
    }
}

#[tokio::test]
async fn a_mention_is_a_link_to_the_source_and_never_a_ping() {
    let user = "[@octocat](https://github.com/octocat)";
    let team = "[@acme/core](https://github.com/orgs/acme/teams/core)";
    golden(
        TextKind::Body,
        &[("@octocat", user, user), ("@acme/core", team, team)],
    )
    .await;
}

/// Markdown isn't read inside a block of raw HTML, where a link is an element.
#[tokio::test]
async fn a_link_in_raw_html_is_an_element() {
    let state = state("replicas");
    let text = "<p>#4 and #5 by @octocat</p>";
    for destination in [forgejo(), gitlab()] {
        assert_eq!(
            rendered(&state, &*destination, TextKind::Body, text).await,
            "<p>#14 and <a href=\"https://github.com/acme/widgets/issues/5\">acme/widgets#5</a> \
             by <a href=\"https://github.com/octocat\">@octocat</a></p>"
        );
    }
}

/// ENG-44: a title takes no link, so what has no copy is neutralised.
#[tokio::test]
async fn a_title_holds_native_references_and_no_link() {
    golden(
        TextKind::Title,
        &[
            ("#4", "#14", "#14"),
            (
                "acme/gadgets#15",
                "replicas/gizmos#115",
                "acme/replicas/gizmos#115",
            ),
            ("#8", "#18", "#18"),
            ("#5", "acme/widgets＃5", "`acme/widgets#5`"),
            ("#6", "acme/widgets＃6", "`acme/widgets#6`"),
            ("octo/unknown#3", "octo/unknown＃3", "`octo/unknown#3`"),
            ("8740309", "8740309", "8740309"),
            ("@octocat", "＠octocat", "`@octocat`"),
            (
                "https://github.com/acme/widgets/issues/4",
                "https://forgejo.example/replicas/widgets/issues/14",
                "https://gitlab.example/acme/replicas/widgets/-/issues/14",
            ),
        ],
    )
    .await;
}

/// ST-10: what a rendering read from the state, whatever it found there.
#[tokio::test]
async fn a_rendering_records_what_it_used() {
    let state = state("replicas");
    async fn used(state: &State, text: &str) -> Vec<(Dependency, Option<String>)> {
        let path = RepositoryPath {
            owner: "acme".into(),
            name: "widgets".into(),
        };
        let texts = vec![SourceText {
            kind: TextKind::Body,
            text: text.into(),
        }];
        let (github, forgejo) = (github(), forgejo());
        let (_, uses) = state.resolve(&*github, &*forgejo, &path, texts).await;
        uses.dependencies
    }
    let issue = |key| Dependency::Copy {
        origin: origin(ObjectKind::Issue, key),
    };
    let repository = |name: &str| Dependency::Repository {
        instance: "github".into(),
        name: name.into(),
    };
    let path = |key| Dependency::Path {
        repository: origin(ObjectKind::Repository, key),
    };
    assert_eq!(
        used(&state, "#4").await,
        [(issue("904"), Some("14".into()))]
    );
    assert_eq!(used(&state, "#5").await, [(issue("905"), None)]);
    assert_eq!(
        used(&state, "#6").await,
        [(issue("906"), Some("deleted".into()))]
    );
    let place = Dependency::Place {
        issue: origin(ObjectKind::Issue, "922"),
    };
    assert_eq!(
        used(&state, "#9").await,
        [
            (issue("909"), Some("moved".into())),
            (issue("922"), None),
            (place, Some("acme/secrets#2".into()))
        ]
    );
    assert_eq!(
        used(&state, "#99").await,
        [(
            Dependency::Number {
                repository: origin(ObjectKind::Repository, "4242"),
                number: 99
            },
            None
        )]
    );
    assert_eq!(
        used(&state, "Acme/Gadgets#15").await,
        [
            (repository("acme/gadgets"), Some("77 acme/gadgets".into())),
            (issue("915"), Some("115".into())),
            (path("77"), Some("replicas/gizmos".into())),
        ]
    );
    assert_eq!(
        used(&state, "octo/unknown#3").await,
        [(repository("octo/unknown"), None)]
    );
    // A URL holds the path of the text's own replica too.
    assert_eq!(
        used(&state, "https://github.com/acme/widgets/issues/4").await,
        [
            (issue("904"), Some("14".into())),
            (path("4242"), Some("replicas/widgets".into())),
        ]
    );
    // A release's page, before it has a copy: what makes one has the text rendered again.
    let release = |tag: &str| Dependency::Release {
        repository: origin(ObjectKind::Repository, "4242"),
        tag: format!("refs/tags/{tag}"),
    };
    assert_eq!(
        used(&state, "https://github.com/acme/widgets/releases/tag/v1").await,
        [
            (release("v1"), Some("51".into())),
            (path("4242"), Some("replicas/widgets".into())),
        ]
    );
    assert_eq!(
        used(&state, "https://github.com/acme/widgets/releases/tag/v2").await,
        [(release("v2"), None)]
    );
    // Neither a mention nor a URL of nothing Strait copies depends on the state.
    assert_eq!(
        used(&state, "@octocat https://example.com/x 8740309").await,
        []
    );
}

/// A forge redirects a renamed repository's old name: what a text names by it is still there.
#[tokio::test]
async fn a_repository_s_former_name_still_leads_to_it() {
    let mut state = state("replicas");
    state.repository("77", "acme/gizmos");
    state.repository("88", "acme/vault");
    for (text, there) in [
        ("acme/gadgets#15", "replicas/gizmos#115"),
        (
            "acme/secrets#2",
            "[acme/vault#2](https://github.com/acme/vault/issues/2)",
        ),
    ] {
        assert_eq!(
            rendered(&state, &*forgejo(), TextKind::Body, text).await,
            there
        );
    }
}
