// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The techniques the probe declares and what it proves them with (FJ-7, FJ-12, NEU-A5): the
//! renderings are those Forgejo 17.0.3 made of the proof's own texts.

use strait_sdk::protocol::{
    ProbeTechniques, ProbedTechniques, ScratchFailure, ScratchNamespace, ScratchProof, Syntax,
    Technique, TechniqueReason, TextKind,
};
use strait_sdk::techniques::{KitProofs, ProvenTechnique};
use strait_sdk::testing::start_here;

use super::*;
use crate::techniques::sheet;

const VERSION: &str = "17.0.3+gitea-1.22.0";
const RENDERED: &str = include_str!("../../tests/fixtures/techniques/render.html");
const PAGE: &str = include_str!("../../tests/fixtures/techniques/issue-page.html");

/// The kit's proofs of a release in which its rendering case passed on Forgejo 17.
const RENDERING: KitProofs = KitProofs {
    rendering: &["17"],
    techniques: &[],
};

/// The forms that start with their sigil (NEU-11).
const SIGILS: [Syntax; 5] = [
    Syntax::Number,
    Syntax::Pull,
    Syntax::Mention,
    Syntax::FederatedMention,
    Syntax::FederatedPull,
];

fn page(html: &str) -> Response<Bytes> {
    Response::new(Bytes::from(html.to_string()))
}

fn arguments(scratch: Option<&str>) -> ProbeTechniques {
    ProbeTechniques {
        account: Account {
            id: 7,
            login: "strait".into(),
        },
        version: Some(VERSION.into()),
        replica: Some(RepositoryPath {
            owner: "replicas".into(),
            name: "widgets".into(),
        }),
        scratch: scratch.map(|namespace| ScratchNamespace {
            namespace: namespace.into(),
            last: None,
        }),
    }
}

/// The connector of a release whose kit proved `proven`, which is no release's yet.
fn proving(replay: &Replay, proven: KitProofs) -> Arc<dyn Connector> {
    let new = move |context| Forgejo {
        proven,
        ..Forgejo::new(context)
    };
    start_here(new, context(replay))
}

async fn probe(replay: &Replay, proven: KitProofs, arguments: ProbeTechniques) -> ProbedTechniques {
    let forgejo = proving(replay, proven);
    forgejo.probe_techniques(arguments).await.unwrap()
}

fn picked(
    probed: &ProbedTechniques,
    syntax: Syntax,
    place: TextKind,
) -> (Technique, TechniqueReason) {
    let mut declared = probed.techniques.iter();
    let declared = declared.find(|declared| declared.syntax == syntax && declared.place == place);
    let declared = declared.expect("declared");
    (declared.technique, declared.reason)
}

fn sent(replay: &Replay) -> Vec<String> {
    let requests = replay.requests.lock().unwrap();
    let sent = requests.iter();
    sent.map(|request| format!("{} {}", request.method(), request.uri().path()))
        .collect()
}

/// NEU-15, NEU-18: every syntax Forgejo links, in both places, with its fallback.
#[tokio::test]
async fn a_version_the_kit_proved_nothing_on_takes_the_fallbacks_and_sends_nothing() {
    let replay = Replay::default();
    let probed = forgejo(&replay).probe_techniques(arguments(None)).await;
    let probed = probed.unwrap();
    assert_eq!(probed.techniques.len(), 20);
    for declared in &probed.techniques {
        let fallback = match declared.place {
            TextKind::Body => Technique::InlineCode,
            TextKind::Title => Technique::FullwidthSigil,
        };
        assert_eq!(
            (declared.technique, declared.reason),
            (fallback, TechniqueReason::UnprovenVersion)
        );
    }
    assert!(sent(&replay).is_empty());
}

/// NEU-16: the repository's own endpoint, in `comment` mode, proves bodies alone.
#[tokio::test]
async fn the_render_endpoint_of_a_replica_proves_the_body_techniques() {
    let replay = Replay::new([page(RENDERED)]);
    let probed = probe(&replay, RENDERING, arguments(None)).await;
    let request = replay.request(0);
    assert_eq!(
        (request.method().as_str(), request.uri().path()),
        ("POST", "/api/v1/repos/replicas/widgets/markdown")
    );
    let body: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
    let text = sheet(TextKind::Body, "strait").unwrap().text();
    assert_eq!(body, serde_json::json!({ "Text": text, "Mode": "comment" }));
    assert_eq!(sent(&replay).len(), 1);

    let endpoint = TechniqueReason::RenderEndpoint;
    for syntax in SIGILS {
        assert_eq!(
            picked(&probed, syntax, TextKind::Body),
            (Technique::EmptyComment, endpoint)
        );
    }
    // The others have inline code on every version (NEU-12).
    for syntax in [
        Syntax::CrossNumber,
        Syntax::WikiLink,
        Syntax::ExternalReference,
    ] {
        assert_eq!(
            picked(&probed, syntax, TextKind::Body),
            (Technique::InlineCode, endpoint)
        );
    }
    assert_eq!(
        picked(&probed, Syntax::Number, TextKind::Title),
        (Technique::FullwidthSigil, TechniqueReason::UnprovenVersion)
    );
}

/// Each sigil stands or falls alone (NEU-11): a Forgejo that links `!1` across the comment.
#[tokio::test]
async fn a_sigil_the_endpoint_links_all_the_same_keeps_its_fallback() {
    let linked = RENDERED.replace("zb02 !1 zb03", "zb02 <a href=\"/pulls/1\">!1</a> zb03");
    assert_ne!(linked, RENDERED);
    let probed = probe(&Replay::new([page(&linked)]), RENDERING, arguments(None)).await;
    assert_eq!(
        picked(&probed, Syntax::Pull, TextKind::Body),
        (Technique::InlineCode, TechniqueReason::UnprovenVersion)
    );
    assert_eq!(
        picked(&probed, Syntax::Number, TextKind::Body),
        (Technique::EmptyComment, TechniqueReason::RenderEndpoint)
    );
}

#[tokio::test]
async fn an_endpoint_that_isnt_there_is_said_and_one_that_failed_fails_the_probe() {
    let probed = probe(&Replay::new([not_found()]), RENDERING, arguments(None)).await;
    assert_eq!(
        picked(&probed, Syntax::Number, TextKind::Body),
        (Technique::InlineCode, TechniqueReason::NoRenderEndpoint)
    );
    assert_eq!(
        picked(&probed, Syntax::Number, TextKind::Title).1,
        TechniqueReason::UnprovenVersion
    );

    let down = proving(&Replay::default(), RENDERING);
    let answer = down.probe_techniques(arguments(None)).await;
    assert_eq!(answer.unwrap_err(), Outcome::Unavailable);
}

/// NEU-17: the table a release ships, by major.
#[tokio::test]
async fn the_table_of_a_release_proves_its_lines() {
    const TABLE: KitProofs = KitProofs {
        rendering: &[],
        techniques: &[ProvenTechnique {
            syntax: Syntax::Mention,
            place: TextKind::Title,
            technique: Technique::InlineCode,
            lines: &["17"],
        }],
    };
    for (version, proven) in [
        ("17.0.3+gitea-1.22.0", true),
        ("v17.1.0", true),
        ("18.0.0", false),
        ("1.7.0", false),
        ("latest", false),
    ] {
        let replay = Replay::default();
        let arguments = ProbeTechniques {
            version: Some(version.into()),
            ..arguments(None)
        };
        let probed = probe(&replay, TABLE, arguments).await;
        let expected = if proven {
            (Technique::InlineCode, TechniqueReason::VersionTable)
        } else {
            (Technique::FullwidthSigil, TechniqueReason::UnprovenVersion)
        };
        let title = picked(&probed, Syntax::Mention, TextKind::Title);
        assert_eq!(title, expected, "{version}");
        assert!(sent(&replay).is_empty());
    }
}

fn issue(number: u64) -> Response<Bytes> {
    respond(
        StatusCode::CREATED,
        serde_json::json!({ "id": 16, "number": number }),
    )
}

fn organization(name: &str) -> Response<Bytes> {
    respond(
        StatusCode::OK,
        serde_json::json!({ "id": 3, "name": name, "username": name }),
    )
}

/// NEU-19: a public repository of the scratch namespace, an issue there and its page, and
/// nothing written anywhere else.
#[tokio::test]
async fn the_scratch_namespace_proves_bodies_and_titles_from_an_issues_page() {
    let created = repository_json(9, "scratch", "strait-scratch");
    let replay = Replay::new([
        not_found(),
        organization("Scratch"),
        respond(StatusCode::CREATED, created),
        issue(2),
        page(PAGE),
    ]);
    let probed = probe(&replay, KitProofs::default(), arguments(Some("scratch"))).await;
    assert_eq!(
        sent(&replay),
        [
            "GET /api/v1/repos/scratch/strait-scratch",
            "GET /api/v1/orgs/scratch",
            "POST /api/v1/orgs/scratch/repos",
            "POST /api/v1/repos/scratch/strait-scratch/issues",
            "GET /scratch/strait-scratch/issues/2",
        ]
    );
    let created: serde_json::Value = serde_json::from_slice(replay.request(2).body()).unwrap();
    assert_eq!(created["private"], false);
    let issue: serde_json::Value = serde_json::from_slice(replay.request(3).body()).unwrap();
    for (field, place) in [("title", TextKind::Title), ("body", TextKind::Body)] {
        assert_eq!(issue[field], sheet(place, "strait").unwrap().text());
    }

    let proof = probed.scratch.as_ref().unwrap();
    assert_eq!((proof.version.as_str(), proof.failure), (VERSION, None));
    assert_eq!(proof.proven.len(), 20);
    for declared in &probed.techniques {
        assert_eq!(declared.reason, TechniqueReason::Scratch);
    }
    assert_eq!(
        picked(&probed, Syntax::Number, TextKind::Body).0,
        Technique::EmptyComment
    );
    assert_eq!(
        picked(&probed, Syntax::Number, TextKind::Title).0,
        Technique::InlineCode
    );
}

#[tokio::test]
async fn the_next_proof_goes_in_the_same_repository_and_one_that_stands_writes_nothing() {
    let found = respond(
        StatusCode::OK,
        repository_json(9, "Scratch", "strait-scratch"),
    );
    let replay = Replay::new([found, issue(3), page(PAGE)]);
    let probed = probe(&replay, KitProofs::default(), arguments(Some("scratch"))).await;
    assert_eq!(sent(&replay).len(), 3);

    let replay = Replay::default();
    let mut arguments = arguments(Some("scratch"));
    arguments.scratch.as_mut().unwrap().last = probed.scratch;
    let again = probe(&replay, KitProofs::default(), arguments).await;
    assert_eq!(again.techniques, probed.techniques);
    assert!(sent(&replay).is_empty());
}

/// The token's own namespace takes the route of its repositories.
#[tokio::test]
async fn the_accounts_own_namespace_may_be_the_scratch_one() {
    let replay = Replay::new([
        not_found(),
        respond(
            StatusCode::CREATED,
            repository_json(9, "strait", "strait-scratch"),
        ),
        issue(1),
        page(PAGE),
    ]);
    probe(&replay, KitProofs::default(), arguments(Some("Strait"))).await;
    assert_eq!(sent(&replay)[1], "POST /api/v1/user/repos");
}

/// Every way a proof fails leaves the fallbacks, and says which (ADR 0016).
#[tokio::test]
async fn a_failed_proof_leaves_the_fallbacks_and_says_why() {
    let forbidden = || {
        respond(
            StatusCode::FORBIDDEN,
            serde_json::json!({ "message": "forge words" }),
        )
    };
    let found = |owner| respond(StatusCode::OK, repository_json(9, owner, "strait-scratch"));
    let unlinked = PAGE.replace("<a href", "<b title").replace("</a>", "</b>");
    let cases = [
        (vec![not_found(), not_found()], ScratchFailure::NotFound, 2),
        (
            vec![not_found(), organization("scratch"), forbidden()],
            ScratchFailure::NoAccess,
            3,
        ),
        // Forgejo sends the old name of what was moved or renamed to where it is now, a
        // destination perhaps: nothing is written there.
        (vec![found("replicas")], ScratchFailure::NoAccess, 1),
        (
            vec![not_found(), organization("replicas")],
            ScratchFailure::NoAccess,
            2,
        ),
        // An instance that shows its pages to a session alone.
        (
            vec![found("scratch"), issue(1), page("<form>Sign in</form>")],
            ScratchFailure::Unreadable,
            3,
        ),
        // The issue is there by now: whatever keeps its page from being read, another probe
        // would write another one.
        (
            vec![found("scratch"), issue(1), not_found()],
            ScratchFailure::Unreadable,
            3,
        ),
        (
            vec![found("scratch"), issue(1)],
            ScratchFailure::Unreadable,
            3,
        ),
        // Nothing is linked there, so that nothing is told of the comment.
        (
            vec![found("scratch"), issue(1), page(&unlinked)],
            ScratchFailure::Unproven,
            3,
        ),
    ];
    for (answers, failure, requests) in cases {
        let replay = Replay::new(answers);
        let probed = probe(&replay, KitProofs::default(), arguments(Some("scratch"))).await;
        let proof = probed.scratch.as_ref().unwrap();
        assert_eq!(proof.failure, Some(failure));
        assert_eq!(sent(&replay).len(), requests, "{failure}");
        assert_eq!(
            picked(&probed, Syntax::Number, TextKind::Body),
            (Technique::InlineCode, TechniqueReason::UnprovenVersion),
            "{failure}"
        );
    }

    // One the forge failed to answer says nothing of the namespace.
    let down = forgejo(&Replay::default());
    let answer = down.probe_techniques(arguments(Some("scratch"))).await;
    assert_eq!(answer.unwrap_err(), Outcome::Unavailable);
}

/// A proof that stands for another version is made again.
#[tokio::test]
async fn a_new_version_is_proven_again() {
    let replay = Replay::new([not_found(), not_found()]);
    let mut arguments = arguments(Some("scratch"));
    arguments.scratch.as_mut().unwrap().last = Some(ScratchProof {
        version: "16.0.0".into(),
        proven: Vec::new(),
        failure: None,
    });
    let probed = probe(&replay, KitProofs::default(), arguments).await;
    assert_eq!(probed.scratch.unwrap().version, VERSION);
    assert_eq!(sent(&replay).len(), 2);
}

/// Forgejo refuses a title over 255 characters, and takes a login of 40.
#[test]
fn the_titles_sheet_fits_a_title_whatever_the_login() {
    let sheet = sheet(TextKind::Title, &"l".repeat(40)).unwrap();
    let limit = crate::probe::TITLE_LIMIT.get() as usize;
    assert!(sheet.text().chars().count() <= limit);
}
