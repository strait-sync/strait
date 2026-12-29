// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What a run leaves: its report, and the table recorded runs make (KIT-A2).

use super::fake::{DEPRECATED, Driven, Fake, Flavour, TOKENS};
use strait_fake_forge::Disagreement;
use strait_kit::table::tables;
use strait_kit::{CaseId, CaseResult, PREFIX, Proof, Recorded, Report, Verdict, run};
use strait_sdk::protocol::{Syntax, Technique, TextKind};

/// A run of the kit on a line, `failing` the one technique that didn't hold there.
fn recorded(line: &str, failing: Option<Syntax>) -> Recorded {
    let proof = |syntax, place, technique| Proof {
        syntax,
        place,
        technique,
        holds: failing != Some(syntax),
    };
    Recorded {
        connector: "forgejo".into(),
        line: line.into(),
        renders_as_stored: true,
        techniques: vec![
            proof(Syntax::Mention, TextKind::Body, Technique::EmptyComment),
            proof(Syntax::Number, TextKind::Body, Technique::EmptyComment),
            proof(Syntax::Number, TextKind::Title, Technique::InlineCode),
        ],
    }
}

#[test]
fn a_technique_that_failed_on_a_line_is_left_out_on_that_line_alone() {
    // As a run writes them down and the table reads them back.
    let runs = [
        recorded("16.0", Some(Syntax::Mention)),
        recorded("17.0", None),
    ];
    let runs = serde_json::to_string(&runs).unwrap();
    let runs: Vec<Recorded> = serde_json::from_str(&runs).unwrap();

    let tables = tables(&runs);

    assert_eq!(tables.len(), 1);
    let lines = |syntax, place| -> Vec<&str> {
        let mut rows = tables[0].techniques.iter();
        let row = rows.find(|row| row.syntax == syntax && row.place == place);
        let lines = row.map(|row| row.lines.iter().map(String::as_str).collect());
        lines.unwrap_or_default()
    };
    assert_eq!(lines(Syntax::Mention, TextKind::Body), ["17.0"]);
    assert_eq!(lines(Syntax::Number, TextKind::Body), ["16.0", "17.0"]);
    assert_eq!(lines(Syntax::Number, TextKind::Title), ["16.0", "17.0"]);
    let shown = tables[0].to_string();
    assert!(
        shown.contains(r#"rendering: &["16.0", "17.0"],"#),
        "{shown}"
    );
    let row = "            syntax: Syntax::Mention,\n            place: TextKind::Body,\n            \
               technique: Technique::EmptyComment,\n            lines: &[\"17.0\"],\n";
    assert!(shown.contains(row), "{shown}");
}

#[test]
fn a_line_two_runs_disagree_on_is_proven_by_neither() {
    let runs = [
        recorded("17.0", None),
        recorded("17.0", Some(Syntax::Mention)),
    ];
    let tables = tables(&runs);
    let mut rows = tables[0].techniques.iter();
    assert!(rows.all(|row| row.syntax != Syntax::Mention));
    let mut apart = recorded("17.0", None);
    apart.renders_as_stored = false;
    let tables = strait_kit::table::tables(&[recorded("17.0", None), apart]);
    assert!(tables[0].rendering.is_empty());
}

/// What the numbering connector's run records is what its table would ship.
#[tokio::test]
async fn a_run_records_what_the_table_takes() {
    let fake = Fake::new();
    let report = run(&fake.subject(Flavour::Numbering, Driven::InProcess), "a2").await;
    let recorded = report.recorded.expect("the forge reports its version");
    assert_eq!(recorded.line, "5");
    assert!(recorded.renders_as_stored);
    let of = |proof: &Proof| (proof.syntax, proof.place, proof.technique, proof.holds);
    let proofs: Vec<_> = recorded.techniques.iter().map(of).collect();
    let external = Syntax::ExternalReference;
    assert_eq!(
        proofs,
        [
            (external, TextKind::Body, Technique::EmptyComment, true),
            (external, TextKind::Title, Technique::InlineCode, true),
        ]
    );
}

/// KIT-C8's second half, on a group whose tier has no scoped labels.
#[tokio::test]
async fn a_half_that_needs_premium_is_skipped_on_free_with_its_reason() {
    for tier in [Some("free"), None] {
        let fake = Fake::new();
        fake.forge.set_tier_for_owners(tier);
        let subject = fake.subject(Flavour::Numbering, Driven::InProcess);
        let report = run(&subject, "a2").await;

        let case = report.case(CaseId::new(8)).unwrap();
        let results: Vec<_> = case.parts.iter().map(|part| &part.result).collect();
        let [Verdict::Pass, Verdict::Skipped(reason)] = results[..] else {
            panic!("{report}");
        };
        let reason = reason.to_string();
        assert!(reason.contains("tier"), "{reason}");
        let shown = report.to_string();
        assert!(
            shown.contains(&format!(
                "skipped, unproven: two labels of a scope on one issue: {reason}"
            )),
            "{shown}"
        );
    }
}

/// Nothing a report shows is what the run wrote, sent or was sent.
fn holds_nothing_of_the_run(report: &Report) {
    let json = serde_json::to_string(report).unwrap();
    for shown in [report.to_string(), json] {
        for token in TOKENS {
            assert!(!shown.contains(token), "a token: {shown}");
        }
        for text in [
            "SENTINEL",
            "Bearer",
            "?",
            "://",
            PREFIX,
            "What the kit",
            "Kit issue",
            "a2-",
        ] {
            assert!(!shown.contains(text), "{text:?}: {shown}");
        }
    }
}

#[tokio::test]
async fn a_report_lists_what_is_deprecated_and_holds_nothing_of_the_run() {
    let fake = Fake::new();
    let sunset = "Wed, 31 Dec 2031 23:59:59 GMT; see https://forge/?secret=SENTINEL";
    fake.forge.deprecate(DEPRECATED, "@1735689600", sunset);
    let report = run(&fake.subject(Flavour::Plain, Driven::InProcess), "a2").await;

    let announced: Vec<_> = report.announced.iter().collect();
    let shown: Vec<_> = announced
        .iter()
        .map(|one| (one.route.as_str(), one.header, one.value.as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            ("GET /api/limits", "deprecation", "2025-01-01"),
            ("GET /api/limits", "sunset", "no date in it"),
        ]
    );
    let line = "deprecation on GET /api/limits: 2025-01-01";
    assert!(report.to_string().contains(line), "{report}");
    holds_nothing_of_the_run(&report);
}

/// A failure tells its status and its outcome, and no more.
#[tokio::test]
async fn a_report_of_failures_holds_nothing_of_the_run_either() {
    let fake = Fake::new();
    for disagreement in [
        Disagreement::NulIs422,
        Disagreement::MissingIs410,
        Disagreement::CommandsRunInCode,
        Disagreement::TakesRefusedNames,
        Disagreement::MovesBreakUploads,
    ] {
        fake.forge.disagree(disagreement);
    }
    let report = run(&fake.subject(Flavour::Plain, Driven::InProcess), "a2").await;
    assert!(report.ended(CaseResult::Fail).len() >= 5, "{report}");
    let shown = report.to_string();
    assert!(
        shown.contains("answered 422") || shown.contains("422"),
        "{shown}"
    );
    holds_nothing_of_the_run(&report);
}
