// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The header block's lines that name Actors and link the source (ENG-47).

use jiff::Timestamp;
use strait_sdk::model::{Actor, ActorKind, Issue, IssueState};
use strait_sdk::protocol::Rendering;

use super::Source;
use super::layout::{Layout, Part, fixed, text_span};

/// `octocat on GitHub · source · 2024-03-01`: the author's login as text, never a profile
/// link, the source forge's name, a link to the source object, and its creation date in UTC,
/// or a release's publication date (ENG-47).
pub(super) fn attribution(
    header: &mut Layout,
    author: &Actor,
    at: Option<Timestamp>,
    source: &Source<'_>,
) {
    let mut author = actor(author);
    author.push(fixed(format!(" on {}", source.forge)));
    let mut items = vec![
        author,
        vec![Part::Span(Rendering::Link {
            text: "source".into(),
            url: source.url.to_string(),
        })],
    ];
    items.extend(at.map(|at| vec![fixed(date(at))]));
    header.line(items);
}

/// `Assigned to alice, bob · Closed by carol on 2024-05-02` (ADR 0014).
pub(super) fn people(header: &mut Layout, issue: &Issue) {
    let mut items = Vec::new();
    if !issue.assignees.is_empty() {
        let mut item = vec![fixed("Assigned to ")];
        for (index, assignee) in issue.assignees.iter().enumerate() {
            if index > 0 {
                item.push(fixed(", "));
            }
            item.extend(actor(assignee));
        }
        items.push(item);
    }
    if issue.state == IssueState::Closed {
        let on = issue.closed_at.map(|at| format!(" on {}", date(at)));
        match (&issue.closed_by, on) {
            (Some(closer), on) => {
                let mut item = vec![fixed("Closed by ")];
                item.extend(actor(closer));
                item.extend(on.map(fixed));
                items.push(item);
            }
            (None, Some(on)) => items.push(vec![fixed(format!("Closed{on}"))]),
            (None, None) => {}
        }
    }
    header.line(items);
}

/// An Actor as a header names them: `ghost` as "a deleted user", anyone else by their login,
/// as text (ENG-47).
fn actor(actor: &Actor) -> Vec<Part> {
    match actor.kind {
        ActorKind::Ghost => vec![fixed("a deleted user")],
        ActorKind::User | ActorKind::Bot => vec![text_span(&actor.login)],
    }
}

pub(super) fn date(at: Timestamp) -> String {
    at.strftime("%Y-%m-%d").to_string()
}
