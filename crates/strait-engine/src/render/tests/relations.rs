// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Golden renders of the relations line (ENG-49, ENG-A12): each kind, on both ends, on both
//! destinations, a target with a copy as a native reference and any other in the link form.

use strait_sdk::model::{Relation, RelationKind};
use strait_sdk::protocol::RelationEnd;

use super::*;
use crate::replicate::references::fixture::origin;

/// The issue rendered: `acme/widgets#3`.
const ISSUE: &str = "900003";

/// What the source and a destination whose namespace is `namespace` hold:
///
/// - `acme/widgets`, at `widgets`: issue 4 is copied as 14, 7 as 17 and 10 as 110; 5 isn't.
/// - `acme/gadgets`, at `gizmos`: issue 15 is copied as 115.
fn state(namespace: &str) -> State {
    let mut state = State::empty();
    let issue = |key| origin(ObjectKind::Issue, key);
    state.repository("4242", "acme/widgets");
    state.replica("4242", namespace, "widgets");
    for (key, number) in [(ISSUE, 3), ("904", 4), ("905", 5), ("907", 7), ("910", 10)] {
        state.issue("4242", key, number);
    }
    for (key, number) in [("904", 14), ("907", 17), ("910", 110)] {
        state.copy(&issue(key), key, Some(number));
    }
    state.repository("77", "acme/gadgets");
    state.replica("77", namespace, "gizmos");
    state.issue("77", "915", 15);
    state.copy(&issue("915"), "2015", Some(115));
    state
}

fn relation(kind: RelationKind, from: &str, to: &str) -> Relation {
    let issue = |key| origin(ObjectKind::Issue, key);
    Relation::between(kind, issue(from), issue(to))
}

/// Records `relations` as the reads of the issues whose side they are on do, naming
/// `acme/secrets#2`, which the state doesn't hold, wherever one does.
fn record(state: &mut State, relations: &[Relation]) {
    let secret = RelationEnd {
        origin: origin(ObjectKind::Issue, "922"),
        repository: origin(ObjectKind::Repository, "88"),
        path: RepositoryPath {
            owner: "acme".into(),
            name: "secrets".into(),
        },
        number: 2,
    };
    let side = |relation: &Relation| match relation.kind {
        RelationKind::Blocks => relation.to.key.clone(),
        _ => relation.from.key.clone(),
    };
    let sides: std::collections::BTreeSet<String> = relations.iter().map(side).collect();
    for issue in sides {
        let own: Vec<Relation> = relations
            .iter()
            .filter(|relation| side(relation) == issue)
            .cloned()
            .collect();
        state.relations(&issue, &own, std::slice::from_ref(&secret));
    }
}

/// The lines between the attribution line and the block's end, on Forgejo and on GitLab.
async fn lines(relations: &[Relation], issue: &Issue) -> [String; 2] {
    let destinations = [("replicas", forgejo()), ("acme/replicas", gitlab())];
    let mut found = Vec::new();
    for (namespace, destination) in destinations {
        let mut state = state(namespace);
        record(&mut state, relations);
        let (_, body) = render_from(&state, &*destination, issue, None).await;
        let header = body.split_once("\n<!-- /strait -->").unwrap().0;
        let lines: Vec<&str> = header.lines().skip(3).collect();
        found.push(lines.join("\n"));
    }
    found.try_into().unwrap()
}

/// Checks the line of the relations given, the same on both destinations.
async fn golden(relations: &[Relation], expected: &str) {
    let [on_forgejo, on_gitlab] = lines(relations, &plain("T", Some("Text."))).await;
    assert_eq!(on_forgejo, expected, "on Forgejo");
    assert_eq!(on_gitlab, expected, "on GitLab");
}

#[tokio::test]
async fn each_kind_reads_from_each_end() {
    use RelationKind::*;
    for (kind, from, to) in [
        (Parent, "Sub-issue of", "Sub-issues:"),
        (Blocks, "Blocks", "Blocked by"),
        (DuplicateOf, "Duplicate of", ""),
        (RelatesTo, "Relates to", "Relates to"),
    ] {
        golden(&[relation(kind, ISSUE, "907")], &format!("{from} #17")).await;
        // An original doesn't show what duplicates it.
        let reverse = if to.is_empty() {
            String::new()
        } else {
            format!("{to} #17")
        };
        golden(&[relation(kind, "907", ISSUE)], &reverse).await;
    }
}

#[tokio::test]
async fn a_target_with_no_copy_takes_the_link_form_from_each_end() {
    use RelationKind::*;
    // One the state holds, and one no sync reads: the relation says where it is.
    for (target, link) in [
        (
            "905",
            "[acme/widgets#5](https://github.com/acme/widgets/issues/5)",
        ),
        (
            "922",
            "[acme/secrets#2](https://github.com/acme/secrets/issues/2)",
        ),
    ] {
        for (kind, from, to) in [
            (Parent, "Sub-issue of", "Sub-issues:"),
            (Blocks, "Blocks", "Blocked by"),
            (RelatesTo, "Relates to", "Relates to"),
        ] {
            golden(&[relation(kind, ISSUE, target)], &format!("{from} {link}")).await;
            // Only the issue's own side says where one the state doesn't hold is.
            if target == "905" {
                golden(&[relation(kind, target, ISSUE)], &format!("{to} {link}")).await;
            }
        }
        golden(
            &[relation(DuplicateOf, ISSUE, target)],
            &format!("Duplicate of {link}"),
        )
        .await;
    }
}

#[tokio::test]
async fn a_target_in_another_repository_is_a_reference_by_its_replica_s_path() {
    let relations = [relation(RelationKind::Blocks, "915", ISSUE)];
    assert_eq!(
        lines(&relations, &plain("T", None)).await,
        [
            "Blocked by replicas/gizmos#115",
            "Blocked by acme/replicas/gizmos#115"
        ]
    );
}

/// One line for all, by kind; an item's targets by their number on the source, those of the
/// issue's own repository first.
#[tokio::test]
async fn the_line_holds_every_relation_in_one_order() {
    use RelationKind::*;
    let relations = [
        relation(RelatesTo, "904", ISSUE),
        relation(DuplicateOf, ISSUE, "905"),
        relation(Blocks, "904", ISSUE),
        relation(Blocks, ISSUE, "907"),
        relation(Parent, "915", ISSUE),
        relation(Parent, "910", ISSUE),
        relation(Parent, "907", ISSUE),
        relation(Parent, ISSUE, "904"),
    ];
    let line = |gadgets: &str| {
        format!(
            "Sub-issue of #14 · Sub-issues: #17, #110, {gadgets}#115 · Blocks #17 · \
             Blocked by #14 · \
             Duplicate of [acme/widgets#5](https://github.com/acme/widgets/issues/5) · \
             Relates to #14"
        )
    };
    assert_eq!(
        lines(&relations, &plain("T", None)).await,
        [line("replicas/gizmos"), line("acme/replicas/gizmos")]
    );
}

/// ADR 0014: it is the header block's fourth line, after the fields; and the reactions line
/// follows it where the text would swallow a footer.
#[tokio::test]
async fn the_line_comes_after_the_fields_and_before_the_reactions_moved_up() {
    let mut issue = plain("T", Some("```\nopen"));
    issue.assignees = vec![person("alice", 1, ActorKind::User)];
    issue.issue_type = Some("Bug".into());
    issue.reactions = vec![reaction("👍", 3)];
    let expected = "Assigned to alice\nType: Bug\nBlocks #17\n👍 3";
    assert_eq!(
        lines(&[relation(RelationKind::Blocks, ISSUE, "907")], &issue).await,
        [expected, expected]
    );
}

/// ST-10, ENG-54: what each target's form came from is what the copy depends on.
#[tokio::test]
async fn a_rendering_records_its_relations_and_what_each_target_came_to() {
    use crate::store::Dependency;
    let mut state = state("replicas");
    let blocks = relation(RelationKind::Blocks, ISSUE, "907");
    let related = relation(RelationKind::RelatesTo, ISSUE, "922");
    let original = relation(RelationKind::DuplicateOf, "910", ISSUE);
    record(&mut state, &[blocks.clone(), related.clone(), original]);
    let issue = plain("T", None).origin;
    let (_, uses) = state
        .shown(&*github(), &*forgejo(), &widgets(), &issue)
        .await;
    // The original shows nothing of its duplicate, and depends on nothing of it.
    assert_eq!(uses.relations, [blocks, related]);
    let copy = |key| Dependency::Copy {
        origin: origin(ObjectKind::Issue, key),
    };
    let place = Dependency::Place {
        issue: origin(ObjectKind::Issue, "922"),
    };
    assert_eq!(
        uses.dependencies,
        [
            (copy("907"), Some("17".into())),
            (copy("922"), None),
            (place, Some("acme/secrets#2".into())),
        ]
    );
}
