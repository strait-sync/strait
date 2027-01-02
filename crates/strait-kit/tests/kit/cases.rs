// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The kit on the example connector, with no network (KIT-2, KIT-A1).

use std::sync::Arc;

use super::fake::{DEPRECATED, Driven, Fake, Flavour, TOKENS};
use async_trait::async_trait;
use jiff::SignedDuration;
use strait_fake_forge::Disagreement::*;
use strait_fake_forge::Forge;
use strait_kit::{CaseId, CaseResult, Report, Stage, Staged, run};
use strait_sdk::pins::Routes;
use strait_sdk::protocol::{RepositoryPath, TextLimit, TextUnit};

const FLAVOURS: [Flavour; 2] = [Flavour::Plain, Flavour::Numbering];

/// When the forge says its route ends, as RFC 9745 and RFC 8594 write it.
fn announcing(fake: &Fake) {
    fake.forge
        .deprecate(DEPRECATED, "@1735689600", "Wed, 31 Dec 2031 23:59:59 GMT");
}

async fn runs(driven: Driven) -> Vec<Report> {
    let mut reports = Vec::new();
    for flavour in FLAVOURS {
        let fake = Fake::new();
        announcing(&fake);
        reports.push(run(&fake.subject(flavour, driven), "a1").await);
    }
    reports
}

/// No case fails, and each passes whole, none of its parts skipped, on one of the two at least.
fn every_case_passes(reports: &[Report]) {
    for report in reports {
        assert!(report.passed(), "{report}");
        let cases: Vec<_> = report.cases.iter().map(|case| case.case).collect();
        let all: Vec<_> = (1..=25).map(CaseId::new).collect();
        assert_eq!(cases, all, "KIT-C1 to KIT-C25, once each");
    }
    for case in CaseId::ALL {
        let mut held = reports.iter().filter_map(|report| report.case(case));
        let whole = held.any(|case| case.parts.iter().all(|part| part.passed()));
        assert!(whole, "no run passes all of {case}");
    }
}

#[tokio::test]
async fn every_case_passes_in_process() {
    every_case_passes(&runs(Driven::InProcess).await);
}

#[tokio::test]
async fn every_case_passes_over_the_wire() {
    every_case_passes(&runs(Driven::OverTheWire).await);
}

/// KIT-C1: a forge that ignores a closed milestone put on an issue, and says so, as GitLab.
#[tokio::test]
async fn every_case_passes_where_a_closed_milestone_takes_no_issue() {
    for driven in [Driven::InProcess, Driven::OverTheWire] {
        let fake = Fake::new();
        announcing(&fake);
        fake.forge.set_closed_milestones_ignored(true);
        let report = run(&fake.subject(Flavour::Numbering, driven), "a1").await;
        assert!(report.passed(), "{report}");
        let writes = report.case(CaseId::new(1)).unwrap();
        assert!(writes.parts.iter().all(|part| part.passed()), "{report}");
    }
}

/// KIT-C11: a command that fails a new issue, as GitLab's `/create_merge_request` does with a
/// `500`, made nothing there: the comment still shows it caught.
#[tokio::test]
async fn a_quick_action_that_fails_a_new_issue_is_still_caught_in_a_comment() {
    for driven in [Driven::InProcess, Driven::OverTheWire] {
        let fake = Fake::new();
        announcing(&fake);
        fake.forge.set_failing_command("/label");
        let report = run(&fake.subject(Flavour::Plain, driven), "a1").await;
        let commands = report.case(CaseId::new(11)).unwrap();
        assert!(commands.parts.iter().all(|part| part.passed()), "{report}");
    }
}

/// KIT-C13: a forge whose listing holds a milestone only a moment after its create, as GitHub's.
#[tokio::test]
async fn milestones_a_forge_lists_late_are_waited_for() {
    let fake = Fake::new();
    announcing(&fake);
    fake.forge
        .set_milestones_listed_after(SignedDuration::from_secs(2));
    let report = run(&fake.subject(Flavour::Plain, Driven::InProcess), "a1").await;
    let dates = report.case(CaseId::new(13)).unwrap();
    assert!(dates.parts.iter().all(|part| part.passed()), "{report}");
}

/// KIT-A6: a forge that answers for a moment that what it just made isn't there, as GitLab.com.
#[tokio::test]
async fn what_a_forge_shows_late_is_waited_for() {
    for driven in [Driven::InProcess, Driven::OverTheWire] {
        let fake = Fake::new();
        announcing(&fake);
        fake.show_late(1);
        let mut subject = fake.subject(Flavour::Numbering, driven);
        subject.source = false;
        let report = run(&subject, "a1").await;
        assert!(report.passed(), "{report}");
        assert!(fake.waits() > 0);
    }
}

/// KIT-A6: what never shows fails its case, and a case that expects something missing takes the
/// forge's first answer for it.
#[tokio::test]
async fn what_a_forge_never_shows_still_fails() {
    let fake = Fake::new();
    announcing(&fake);
    fake.show_late(u32::MAX);
    let mut subject = fake.subject(Flavour::Numbering, Driven::InProcess);
    subject.source = false;
    let report = run(&subject, "a1").await;
    let writes = report.case(CaseId::new(1)).unwrap();
    assert!(!writes.parts.iter().all(|part| part.passed()), "{report}");

    let prompt = Fake::new();
    announcing(&prompt);
    let report = run(&prompt.subject(Flavour::Plain, Driven::InProcess), "a1").await;
    assert!(report.passed(), "{report}");
    assert_eq!(
        prompt.waits(),
        0,
        "nothing was missing that a case doesn't expect"
    );
}

/// KIT-A6: an object left unfinished is finished by another write only where the stage has the
/// kit wait. Elsewhere it is the failure it was.
#[tokio::test]
async fn what_a_forge_isnt_said_to_show_late_fails_at_once() {
    let fake = Fake::new();
    announcing(&fake);
    fake.show_late_untold(1);
    let mut subject = fake.subject(Flavour::Numbering, Driven::InProcess);
    subject.source = false;
    let report = run(&subject, "a1").await;
    let unfinished = "a write was left unfinished: outcome not_found";
    assert!(report.to_string().contains(unfinished), "{report}");
}

fn fails_alone(case: u8, report: &Report) {
    let failed = report.ended(CaseResult::Fail);
    assert_eq!(failed, [CaseId::new(case)], "{report}");
}

/// KIT-A1: a forge that no longer answers as pinned fails the case that pins it, and no other.
macro_rules! disagreeing {
    ($($test:ident: $case:literal, $flavour:ident, $change:expr;)*) => {$(
        #[tokio::test]
        async fn $test() {
            let fake = Fake::new();
            announcing(&fake);
            let change: fn(&Forge) = $change;
            change(&fake.forge);
            let subject = fake.subject(Flavour::$flavour, Driven::InProcess);
            fails_alone($case, &run(&subject, "a1").await);
        }
    )*};
}

disagreeing! {
    colors_that_change: 1, Plain, |forge| forge.disagree(ColorsChange);
    edits_that_change_nothing: 1, Plain, |forge| forge.disagree(EditsAreIgnored);
    closed_milestones_ignored: 1, Plain, |forge| forge.set_closed_milestones_ignored(true);
    closed_milestones_taken: 1, Numbering, |forge| {
        forge.set_closed_milestones_ignored(true);
        forge.disagree(ClosedMilestonesTaken);
    };
    comments_that_move_no_date: 2, Plain, |forge| forge.disagree(CommentsMoveNoDate);
    relations_left_out_of_their_listing: 2, Plain, |forge| forge.disagree(RelationsUnlisted);
    relations_listed_to_another_number: 2, Plain, |forge| forge.disagree(RelationsMisnumbered);
    issues_listed_by_key_to_another_number: 2, Plain, |forge| forge.disagree(KeysMisnumbered);
    a_lesser_role_answered_404: 3, Plain, |forge| forge.disagree(LesserRoleIs404);
    a_missing_object_answered_410: 4, Plain, |forge| forge.disagree(MissingIs410);
    moves_that_say_nothing: 4, Plain, |forge| forge.disagree(MovesAreSilent);
    a_nul_character_answered_422: 5, Plain, |forge| forge.disagree(NulIs422);
    a_long_text_cut: 5, Plain, |forge| forge.disagree(ColumnsCut);
    comment_lines_dropped: 7, Plain, |forge| forge.disagree(CommentLinesAreDropped);
    scopes_across_a_zero_width_space: 8, Numbering, |forge| forge.disagree(ZeroWidthScopes);
    links_across_comments: 9, Numbering, |forge| forge.set_links_across_comments(true);
    links_past_the_connectors_own_proof: 9, Numbering, |forge| forge.disagree(LinksPastTheProof);
    an_endpoint_that_renders_apart: 10, Plain, |forge| forge.disagree(EndpointRendersApart);
    commands_run_in_code: 11, Plain, |forge| forge.disagree(CommandsRunInCode);
    refused_names_taken: 12, Plain, |forge| forge.disagree(TakesRefusedNames);
    a_name_refused_that_none_pins: 12, Plain, |forge| forge.disagree(RefusesDottedNames);
    due_dates_that_shift: 13, Plain, |forge| forge.disagree(DueDatesShift);
    gaps_that_are_filled: 14, Numbering, |forge| forge.disagree(GapsAreFilled);
    uploads_listed_for_all: 15, Numbering, |forge| forge.disagree(UploadsListedForAll);
    moves_that_break_uploads: 16, Plain, |forge| forge.disagree(MovesBreakUploads);
    private_uploads_served: 17, Plain, |forge| forge.disagree(PrivateUploadsServed);
    owners_hidden: 18, Plain, |forge| forge.disagree(OwnersAreHidden);
    workflows_run_anyway: 19, Plain, |forge| forge.disagree(WorkflowsRunAnyway);
    schedules_run_anyway: 19, Plain, |forge| forge.disagree(SchedulesRunAnyway);
    shorter_titles: 20, Plain, |forge| forge.disagree(ShorterTitles);
    titles_counted_in_bytes: 20, Plain, |forge| forge.disagree(TitlesInBytes);
    release_titles_of_any_length: 20, Plain, |forge| forge.disagree(ReleaseTitlesUnlimited);
    shorter_topics: 20, Plain, |forge| forge.disagree(ShorterTopics);
    locks_without_a_reason: 21, Plain, |forge| forge.disagree(LocksWithoutReason);
    releases_dated_by_their_tag: 22, Plain, |forge| forge.disagree(ReleasesDatedByTag);
    a_full_namespace_answered_422: 24, Plain, |forge| forge.disagree(FullIs422);
    collaborations_listed: 25, Plain, |forge| forge.disagree(CollaborationsListed);
}

/// KIT-C12: a forge that takes no more creates that day says nothing of its names.
#[tokio::test]
async fn a_forge_that_limits_creates_isnt_said_to_answer_otherwise_than_pinned() {
    let fake = Fake::new();
    announcing(&fake);
    let names = |_: &_, _: &str, body: &str| body.contains("strait-kit-a1-name");
    fake.forge.refuse_writes(429, names);
    let report = run(&fake.subject(Flavour::Plain, Driven::InProcess), "a1").await;
    fails_alone(12, &report);
    let told = report.to_string();
    assert!(
        told.contains(
            "a name the forge refuses: an operation the case makes failed: outcome rate_limited"
        ),
        "{told}"
    );
    assert!(!told.contains("no longer answers as pinned"), "{told}");
}

/// KIT-C20: a connector that pins bytes, of a forge that counts code points, would cut titles the
/// forge keeps.
#[tokio::test]
async fn a_limit_pinned_in_another_unit_than_the_forges_fails_its_case_alone() {
    let fake = Fake::new();
    announcing(&fake);
    let mut pins = strait_fake_forge::pins::pins();
    pins.title_limit = pins.title_limit.map(|limit| TextLimit {
        unit: TextUnit::Bytes,
        ..limit
    });
    let subject = fake.pinned(pins, Flavour::Plain, Driven::InProcess);
    fails_alone(20, &run(&subject, "a1").await);
}

/// KIT-C20: a forge that keeps a longer title cut, as Forgejo, holds to its limit as one that
/// refuses it.
#[tokio::test]
async fn a_forge_that_cuts_longer_titles_holds_to_its_limit() {
    let fake = Fake::new();
    announcing(&fake);
    fake.forge.cut_titles();
    let report = run(&fake.subject(Flavour::Plain, Driven::InProcess), "a1").await;
    assert!(report.passed(), "{report}");
}

/// KIT-C6: the forge stops announcing what it was to announce.
#[tokio::test]
async fn a_route_whose_end_is_no_longer_announced_fails_its_case_alone() {
    let fake = Fake::new();
    let subject = fake.subject(Flavour::Plain, Driven::InProcess);
    fails_alone(6, &run(&subject, "a1").await);
}

/// KIT-C19: without a runner's sign of life for each of the three, that none ran proves nothing.
#[tokio::test]
async fn a_schedule_that_never_comes_round_fails_its_case_alone() {
    let fake = Fake::new();
    announcing(&fake);
    fake.forge.disagree(SchedulesNeverRun);
    let subject = fake.subject(Flavour::Plain, Driven::InProcess);
    let report = run(&subject, "a1").await;
    fails_alone(19, &report);
    assert!(report.to_string().contains("on a schedule"), "{report}");
}

/// A stage that only deletes what a run made, as a plugin's first one may.
struct CleansAlone(Fake);

#[async_trait]
impl Stage for CleansAlone {
    async fn repositories(&self, namespace: &str) -> Staged<Vec<String>> {
        self.0.repositories(namespace).await
    }

    async fn delete_repository(&self, repository: &RepositoryPath) -> Staged<()> {
        self.0.delete_repository(repository).await
    }

    async fn delete_issues(&self, repository: &RepositoryPath) -> Staged<()> {
        self.0.delete_issues(repository).await
    }
}

/// KIT-4, KIT-C9: what a connector says of its own techniques is no proof until the kit has read
/// an issue's page too.
#[tokio::test]
async fn techniques_the_kit_saw_on_no_page_stay_out_of_the_table() {
    let fake = Fake::new();
    let mut subject = fake.subject(Flavour::Numbering, Driven::InProcess);
    let recorded = run(&subject, "a1").await.recorded;
    let proven = recorded.map(|recorded| recorded.techniques.len());
    assert_eq!(proven, Some(2), "with every page at hand");

    subject.stage = Arc::new(CleansAlone(fake));
    let report = run(&subject, "a2").await;
    assert_eq!(report.recorded, None, "{report}");
}

/// KIT-C23, KIT-5: what every credential asks for counts, a user's second one's included.
#[tokio::test]
async fn a_request_of_a_users_other_credential_is_one_of_the_run() {
    let fake = Fake::new();
    announcing(&fake);
    let mut subject = fake.subject(Flavour::Plain, Driven::InProcess);
    let none = Routes::Closed(&[]);
    let other = fake.party(TOKENS[3], none, Flavour::Plain, Driven::InProcess);
    subject.personal.as_mut().unwrap().others = vec![other];
    fails_alone(23, &run(&subject, "a1").await);
}

/// KIT-C23: a connector whose list lacks a request it builds.
#[tokio::test]
async fn a_request_off_the_closed_list_fails_its_case_alone() {
    let fake = Fake::new();
    announcing(&fake);
    let mut pins = strait_fake_forge::pins::pins();
    let Routes::Closed(routes) = pins.routes else {
        panic!("the fake forge's list is closed");
    };
    // Without the first request every probe makes.
    pins.routes = Routes::Closed(&routes[1..]);
    let subject = fake.pinned(pins, Flavour::Plain, Driven::InProcess);
    fails_alone(23, &run(&subject, "a1").await);
}
