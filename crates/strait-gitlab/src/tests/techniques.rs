// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The techniques the probe declares and what it proves them with (GL-12, NEU-A5): the
//! renderings are those GitLab 19.6.3 made of the proof's own texts.

use strait_sdk::protocol::{
    Account, ProbeTechniques, ProbedTechniques, ScratchFailure, ScratchNamespace, Syntax,
    Technique, TechniqueReason, TextKind,
};
use strait_sdk::techniques::{KitProofs, ProvenTechnique};
use strait_sdk::testing::start_here;

use super::*;
use crate::techniques::{description, sheet};

const RENDERED: &str = include_str!("../../tests/fixtures/techniques/render.json");
const STORED: &str = include_str!("../../tests/fixtures/techniques/stored.json");

/// The kit's proofs of a release in which its rendering case passed on GitLab 19.6.
const RENDERING: KitProofs = KitProofs {
    rendering: &["19.6"],
    techniques: &[],
};

const PROJECT: &str = "GET /projects/scratch%2Fstrait-scratch";

fn arguments(scratch: Option<&str>) -> ProbeTechniques {
    ProbeTechniques {
        account: Account {
            id: 7,
            login: "strait".into(),
        },
        version: Some("19.6.3-ee".into()),
        replica: Some(widgets().path),
        scratch: scratch.map(|namespace| ScratchNamespace {
            namespace: namespace.into(),
            last: None,
        }),
    }
}

/// The connector of a release whose kit proved `proven`, which is no release's yet.
fn proving(replay: &Replay, proven: KitProofs) -> Arc<dyn Connector> {
    let new = move |context| GitLab {
        proven,
        ..GitLab::new(context)
    };
    start_here(new, context("https://gitlab.example/", replay))
}

async fn probe(replay: &Replay, proven: KitProofs, arguments: ProbeTechniques) -> ProbedTechniques {
    let gitlab = proving(replay, proven);
    gitlab.probe_techniques(arguments).await.unwrap()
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

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

/// NEU-15, NEU-18: every syntax GitLab links, in a body and in the titles that link it.
#[tokio::test]
async fn a_version_the_kit_proved_nothing_on_takes_inline_code_and_sends_nothing() {
    let replay = Replay::default();
    let probed = gitlab(&replay).probe_techniques(arguments(None)).await;
    let probed = probed.unwrap();
    let bodies = probed.techniques.iter();
    let bodies = bodies.filter(|declared| declared.place == TextKind::Body);
    assert_eq!((bodies.count(), probed.techniques.len()), (18, 32));
    for declared in &probed.techniques {
        assert_eq!(
            (declared.technique, declared.reason),
            (Technique::InlineCode, TechniqueReason::UnprovenVersion)
        );
    }
    assert!(replay.sent().is_empty());
}

/// NEU-16, GL-12: the endpoint asked inside a replica proves the bodies, and neither the titles
/// nor the quick action.
#[tokio::test]
async fn the_render_endpoint_of_a_replica_proves_the_body_techniques() {
    let replay = Replay::new([respond(201, json_of(RENDERED))]);
    let probed = probe(&replay, RENDERING, arguments(None)).await;
    assert_eq!(replay.sent(), ["POST /markdown"]);
    // It writes nothing: a `500` to it is the instance's (PROTO-25).
    let check = replay.request(0).extensions().get::<Check>().cloned();
    assert!(check.is_none());
    assert_eq!(
        replay.body(0),
        json!({
            "text": sheet(TextKind::Body).unwrap().text(),
            "gfm": true,
            "project": "acme/replicas/widgets",
        })
    );
    for declared in &probed.techniques {
        let rendered = declared.place == TextKind::Body && declared.syntax != Syntax::QuickAction;
        let expected = if rendered {
            TechniqueReason::RenderEndpoint
        } else {
            TechniqueReason::UnprovenVersion
        };
        assert_eq!(declared.reason, expected, "{declared:?}");
    }
    assert_eq!(
        picked(&probed, Syntax::Number, TextKind::Body).0,
        Technique::Backslash
    );
    assert_eq!(
        picked(&probed, Syntax::QuickAction, TextKind::Body).0,
        Technique::InlineCode
    );
}

/// Each syntax stands or falls alone, in all its forms.
#[tokio::test]
async fn a_syntax_the_endpoint_links_all_the_same_keeps_its_fallback() {
    let linked = [
        // One form of a number out of two.
        (
            "[issue<span",
            "[<a href=\"/issues/1\">issue</a><span",
            Syntax::Number,
        ),
        // An escape GitLab says nothing of.
        (
            "<span data-escaped-char=\"\" data-sourcepos=\"1:31-1:32\">!",
            "<span>!",
            Syntax::Pull,
        ),
        // Brackets it makes nothing of, escaped or not.
        ("zb16 a zb17", "zb16 [[a]] zb17", Syntax::WikiLink),
    ];
    for (from, to, syntax) in linked {
        let mut rendered = json_of(RENDERED);
        let html = rendered["html"].as_str().unwrap().replace(from, to);
        assert_ne!(html, rendered["html"]);
        rendered["html"] = json!(html);
        let probed = probe(
            &Replay::new([respond(201, rendered)]),
            RENDERING,
            arguments(None),
        )
        .await;
        assert_eq!(
            picked(&probed, syntax, TextKind::Body),
            (Technique::InlineCode, TechniqueReason::UnprovenVersion),
            "{syntax}"
        );
        assert_eq!(
            picked(&probed, Syntax::CommitRange, TextKind::Body).1,
            TechniqueReason::RenderEndpoint
        );
    }
}

#[tokio::test]
async fn an_endpoint_that_isnt_there_is_said_and_one_that_failed_fails_the_probe() {
    let probed = probe(&Replay::new([not_found()]), RENDERING, arguments(None)).await;
    assert_eq!(
        picked(&probed, Syntax::Number, TextKind::Body),
        (Technique::InlineCode, TechniqueReason::NoRenderEndpoint)
    );
    for (syntax, place) in [
        (Syntax::Number, TextKind::Title),
        (Syntax::QuickAction, TextKind::Body),
    ] {
        let reason = picked(&probed, syntax, place).1;
        assert_eq!(reason, TechniqueReason::UnprovenVersion);
    }

    let down = proving(&Replay::default(), RENDERING);
    let answer = down.probe_techniques(arguments(None)).await;
    assert_eq!(answer.unwrap_err(), Outcome::Unavailable);
}

/// NEU-17: the table a release ships, by major and minor.
#[tokio::test]
async fn the_table_of_a_release_proves_its_lines() {
    const TABLE: KitProofs = KitProofs {
        rendering: &[],
        techniques: &[ProvenTechnique {
            syntax: Syntax::QuickAction,
            place: TextKind::Body,
            technique: Technique::Backslash,
            lines: &["19.6"],
        }],
    };
    for (version, proven) in [
        ("19.6.3-ee", true),
        ("19.6.0", true),
        ("19.7.0-pre", false),
        ("19.60.1", false),
        ("latest", false),
    ] {
        let arguments = ProbeTechniques {
            version: Some(version.into()),
            ..arguments(None)
        };
        let probed = probe(&Replay::default(), TABLE, arguments).await;
        let expected = if proven {
            (Technique::Backslash, TechniqueReason::VersionTable)
        } else {
            (Technique::InlineCode, TechniqueReason::UnprovenVersion)
        };
        let command = picked(&probed, Syntax::QuickAction, TextKind::Body);
        assert_eq!(command, expected, "{version}");
    }
}

fn namespace_found(path: &str) -> Response<Bytes> {
    respond(200, json!({ "id": 9, "kind": "group", "full_path": path }))
}

fn scratch_project(group: &str) -> Value {
    project_json(30, group, "strait-scratch")
}

fn issue(due_date: Value) -> Response<Bytes> {
    respond(201, json!({ "id": 80, "iid": 2, "due_date": due_date }))
}

/// NEU-17, NEU-19: a private project of the scratch namespace, an issue there and its stored
/// HTML, and nothing written anywhere else. It proves the titles and the quick action too.
#[tokio::test]
async fn the_scratch_namespace_proves_every_technique() {
    let replay = Replay::new([
        not_found(),
        namespace_found("Scratch"),
        respond(201, scratch_project("Scratch")),
        issue(json!("2030-01-01")),
        respond(200, json_of(STORED)),
    ]);
    let probed = probe(&replay, KitProofs::default(), arguments(Some("scratch"))).await;
    assert_eq!(
        replay.sent(),
        [
            PROJECT,
            "GET /namespaces/scratch",
            "POST /projects",
            "POST /projects/30/issues",
            "POST /api/graphql",
        ]
    );
    let created = replay.body(2);
    assert_eq!(created["namespace_id"], 9);
    assert_eq!(created["visibility"], "private");
    let body = sheet(TextKind::Body).unwrap();
    assert_eq!(
        replay.body(3),
        json!({
            "title": sheet(TextKind::Title).unwrap().text(),
            "description": description(&body).unwrap(),
        })
    );
    let variables = &replay.body(4)["variables"];
    let stored = json!({ "project": "Scratch/strait-scratch", "issue": "2" });
    assert_eq!(variables, &stored);

    let proof = probed.scratch.as_ref().unwrap();
    assert_eq!((proof.proven.len(), proof.failure), (32, None));
    for declared in &probed.techniques {
        assert_eq!(declared.reason, TechniqueReason::Scratch, "{declared:?}");
    }
    assert_eq!(
        picked(&probed, Syntax::QuickAction, TextKind::Body).0,
        Technique::Backslash
    );
}

/// The command written as it is must run, or nothing is told of the other; and the other must
/// not.
#[tokio::test]
async fn a_quick_action_is_proven_by_the_command_that_ran_and_the_one_that_didnt() {
    for due_date in [json!(null), json!("2031-01-01")] {
        let replay = Replay::new([
            respond(200, scratch_project("scratch")),
            issue(due_date),
            respond(200, json_of(STORED)),
        ]);
        let probed = probe(&replay, KitProofs::default(), arguments(Some("scratch"))).await;
        assert_eq!(replay.sent().len(), 3);
        assert_eq!(
            picked(&probed, Syntax::QuickAction, TextKind::Body),
            (Technique::InlineCode, TechniqueReason::UnprovenVersion)
        );
        assert_eq!(
            picked(&probed, Syntax::Number, TextKind::Body),
            (Technique::Backslash, TechniqueReason::Scratch)
        );
        let failure = probed.scratch.unwrap().failure;
        assert_eq!(failure, Some(ScratchFailure::Unproven));
    }
}

/// Every way a proof fails leaves the fallbacks, and says which (ADR 0016).
#[tokio::test]
async fn a_failed_proof_leaves_the_fallbacks_and_says_why() {
    let forbidden = || respond(403, json!({ "message": "403 Forbidden" }));
    let found = |group| respond(200, scratch_project(group));
    let unread = json!({ "data": { "project": { "issue": null } } });
    let cases = [
        (vec![not_found(), not_found()], ScratchFailure::NotFound, 2),
        (
            vec![not_found(), namespace_found("scratch"), forbidden()],
            ScratchFailure::NoAccess,
            3,
        ),
        // GitLab answers the old path of what was moved with where it is now, a destination
        // perhaps: nothing is written there.
        (vec![found("acme/replicas")], ScratchFailure::NoAccess, 1),
        (
            vec![not_found(), namespace_found("acme/replicas")],
            ScratchFailure::NoAccess,
            2,
        ),
        (
            vec![found("scratch"), issue(json!(null)), respond(200, unread)],
            ScratchFailure::Unreadable,
            3,
        ),
        // The issue is there by now: whatever keeps it from being read, another probe would
        // write another one.
        (
            vec![found("scratch"), issue(json!(null))],
            ScratchFailure::Unreadable,
            3,
        ),
    ];
    for (answers, failure, requests) in cases {
        let replay = Replay::new(answers);
        let probed = probe(&replay, KitProofs::default(), arguments(Some("scratch"))).await;
        assert_eq!(probed.scratch.as_ref().unwrap().failure, Some(failure));
        assert_eq!(replay.sent().len(), requests, "{failure}");
        assert_eq!(
            picked(&probed, Syntax::Number, TextKind::Body),
            (Technique::InlineCode, TechniqueReason::UnprovenVersion)
        );
    }

    // One the forge failed to answer says nothing of the namespace.
    let down = gitlab(&Replay::default());
    let answer = down.probe_techniques(arguments(Some("scratch"))).await;
    assert_eq!(answer.unwrap_err(), Outcome::Unavailable);
}

/// GitLab refuses a title over its limit, and nothing would be proven.
#[test]
fn the_titles_sheet_fits_a_title() {
    let sheet = sheet(TextKind::Title).unwrap();
    assert!(crate::probe::TITLE_LIMIT.holds(&sheet.text()));
}
