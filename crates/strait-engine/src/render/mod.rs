// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Rendering an issue, a comment or a release for a destination, at write time; nothing rendered is
//! stored (ENG-41).
//!
//! The engine lays the body out ([`layout`]): the header block, its opening marker, the
//! origin marker and the closing marker as block lines (ENG-45, ENG-50), the header lines
//! between them, the source text, its spans shifted to where it starts, a minimized
//! comment's collapse and the reactions footer. Every value from the source in a header or
//! footer line is a span the destination formats, so it is never read as Markdown or as a
//! reference there (ENG-47, ENG-51). The destination's `compose` then makes one call for
//! the object's texts together (ENG-42).
//!
//! What a source text names is resolved before the layout (ENG-43): a text comes with its
//! spans' renderings, as [`Resolved`].

mod layout;
pub(crate) mod marker;
mod relations;
mod releases;

use jiff::Timestamp;
use strait_sdk::model::{
    Actor, ActorKind, CloseReason, Comment, Issue, IssueState, LockReason, ObjectKind, Origin,
};
use strait_sdk::protocol::{
    ComposeText, Composed, Rendering, ReplicaIssue, ResolvedSpan, SourceText, TextKind,
};
use url::Url;

use layout::{After, Layout, Part, fixed, text_span};
pub(crate) use relations::{Shown, ShownRelation};
pub(crate) use releases::{ReleaseFields, release, release_parse_texts};

/// The rendering version: a copy rendered by another is queued again (ST-6). Version 2
/// locks every copy, and fingerprints the fields of its mask alone (ENG-68, ENG-26).
/// Version 3 adds the reactions footer (ENG-45). Version 4 sets an issue's labels and
/// milestone natively, and renders a milestone on the fields line only where it has no copy
/// (FJ-23, ENG-48). Version 5 neutralises what raw HTML writes with entities (NEU-7).
/// Version 6 neutralises every syntax GitLab alone links, and an external tracker's (NEU-5).
/// Version 7 resolves references to their copies, rewrites the URLs of what a replica holds
/// and links mentions to the source (ENG-43, ENG-44), and records what each rendering used
/// (ST-10). Version 8 links the attachments a body embeds to their copies (ENG-43).
///
/// The relations line (ENG-49) needs none: no state holds a relation before the release that
/// renders it, and a copy that shows other relations than its issue has is behind by that
/// alone.
pub(crate) const RENDERING_VERSION: u64 = 8;

/// What the attribution line names of the source.
pub(crate) struct Source<'a> {
    /// The source forge's name.
    pub(crate) forge: &'a str,
    /// The source object's page, from `url_of`.
    pub(crate) url: &'a Url,
}

/// What `parse` found in a source text, each span resolved (ENG-42).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub(crate) closed: bool,
    pub(crate) spans: Vec<ResolvedSpan>,
}

/// An issue's title and body, ready for the destination's `compose`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Texts {
    pub(crate) title: ComposeText,
    pub(crate) body: ComposeText,
}

/// Lays an issue out for `compose`: its title, and its body behind the header block, each
/// with the resolved spans of its source text. `resolved` holds the title's then the body's,
/// as [`parse_texts`] asks for them, and `relations` those the issue shows. `cut` puts the
/// full title on the fields line, for a title the destination will hold cut (ENG-48).
pub(crate) fn issue(
    issue: &Issue,
    source: &Source<'_>,
    (resolved, relations): (&[Resolved], &[ShownRelation]),
    cut: bool,
) -> Texts {
    let mut body = Layout::open(&marker::comment(&issue.origin));
    attribution(&mut body, &issue.author, Some(issue.created_at), source);
    people(&mut body, issue);
    fields(&mut body, issue, cut);
    body.line(relations::items(relations));
    let laid_out = body.finish(After {
        text: issue.body.as_ref().map_or("", |body| body.text.as_str()),
        resolved: resolved.get(1),
        minimized: None,
        reactions: &issue.reactions,
    });
    Texts {
        title: ComposeText {
            kind: TextKind::Title,
            text: issue.title.clone(),
            spans: resolved
                .first()
                .map(|title| title.spans.clone())
                .unwrap_or_default(),
            blocks: Vec::new(),
        },
        body: laid_out.body,
    }
}

/// A comment's body laid out for `compose`: the header block with its attribution, the
/// source text, the collapse when it is minimized, and the reactions (ENG-45). `resolved`
/// holds its body's spans, as [`comment_parse_texts`] asks for them. Returns it with whether the
/// collapse holds the text fenced, a loss recorded as degraded (ENG-46).
pub(crate) fn comment(
    comment: &Comment,
    source: &Source<'_>,
    resolved: &[Resolved],
) -> (ComposeText, bool) {
    let mut body = Layout::open(&marker::comment(&comment.origin));
    attribution(&mut body, &comment.author, Some(comment.created_at), source);
    let laid_out = body.finish(After {
        text: comment.body.as_ref().map_or("", |body| body.text.as_str()),
        resolved: resolved.first(),
        minimized: comment.minimized.as_deref(),
        reactions: &comment.reactions,
    });
    (laid_out.body, laid_out.fenced)
}

/// The title of a stub in place of an issue deleted or transferred at the source (ENG-71,
/// ADR 0013).
pub(crate) const DELETED_TITLE: &str = "Deleted at the source";

/// The description of a label or of a milestone deleted at the source and kept on a replica for
/// the native objects that use it (ENG-74, ADR 0013).
pub(crate) fn deleted_description(kind: ObjectKind) -> String {
    format!("This {kind} was deleted at the source.")
}

/// The title of a stub in place of an issue the source still has and the destination
/// refused (ENG-81).
pub(crate) const UNAVAILABLE_TITLE: &str = "Not available on this replica";

/// The stub written in place of an issue deleted at the source: its title, one line of stub
/// text after a header block holding the origin marker alone, with no attribution and no
/// source link, closed and locked (ENG-71, ADR 0013). Nothing in it comes from the source,
/// so it needs no `compose`.
pub(crate) fn deleted_issue_stub(origin: &Origin) -> ReplicaIssue {
    issue_stub(
        origin,
        DELETED_TITLE,
        "This issue was deleted at the source.",
    )
}

/// The body of the stub written in place of an issue transferred at the source, laid out for
/// `compose`: a deleted issue's, but for its text, which points at the issue's successor
/// (ENG-69, ADR 0013).
pub(crate) fn moved_issue_text(origin: &Origin, successor: Rendering) -> ComposeText {
    const TEXT: &str = "This issue was moved to x.";
    let at = TEXT.len() - "x.".len();
    let successor = Resolved {
        closed: true,
        spans: vec![ResolvedSpan {
            start: at as u64,
            end: at as u64 + 1,
            rendering: successor,
        }],
    };
    stub_text(origin, TEXT, Some(&successor))
}

/// The stub written in place of an issue transferred at the source, with its body as the
/// destination's `compose` made it of [`moved_issue_text`].
pub(crate) fn moved_issue_stub(body: Composed) -> ReplicaIssue {
    stub(DELETED_TITLE, body.text)
}

/// The stub written in place of an issue the destination refused, which keeps its number
/// until a retry writes the issue over it (ENG-81, ADR 0015): like a deleted issue's, with
/// nothing of the source, which the destination refused.
pub(crate) fn rejected_issue_stub(origin: &Origin) -> ReplicaIssue {
    issue_stub(
        origin,
        UNAVAILABLE_TITLE,
        "This issue exists at the source, but isn't available on this replica.",
    )
}

fn issue_stub(origin: &Origin, title: &str, text: &str) -> ReplicaIssue {
    stub(title, stub_text(origin, text, None).text)
}

/// A stub's body: its text after a header block that holds the origin marker alone.
fn stub_text(origin: &Origin, text: &str, resolved: Option<&Resolved>) -> ComposeText {
    let laid_out = Layout::open(&marker::comment(origin)).finish(After {
        text,
        resolved,
        minimized: None,
        reactions: &[],
    });
    laid_out.body
}

fn stub(title: &str, body: String) -> ReplicaIssue {
    ReplicaIssue {
        labels: Vec::new(),
        milestone: None,
        title: title.to_string(),
        body,
        state: IssueState::Closed,
        locked: true,
        lock_reason: None,
        number: None,
        created_at: None,
    }
}

/// The source texts `parse` reads for a comment: its body, if it has one.
pub(crate) fn comment_parse_texts(comment: &Comment) -> Vec<SourceText> {
    comment
        .body
        .iter()
        .filter(|body| !body.text.is_empty())
        .map(|body| SourceText {
            kind: TextKind::Body,
            text: body.text.clone(),
        })
        .collect()
}

/// An issue's title and body as the destination's `compose` makes them, the title cut to
/// the destination's `limit` (FJ-21). Whether it is cut is known only once it is composed,
/// which can lengthen it, such as a reference neutralised in the link form's text: a title
/// that fits as written and not as composed is composed once more, with its full text on the
/// fields line (ENG-48).
///
/// A cut can fall inside what neutralises a mention, such as between the backticks of inline
/// code, and lay it bare: what is left is composed again, as text, and cut shorter while
/// that makes it too long.
pub(crate) fn compose_issue<E>(
    issue: &Issue,
    source: &Source<'_>,
    refers: (&[Resolved], &[ShownRelation]),
    limit: Option<u64>,
    compose: impl Fn(Texts) -> Result<[Composed; 2], E>,
) -> Result<[Composed; 2], E> {
    let cut = too_long(&issue.title, limit);
    let [mut title, mut body] = compose(self::issue(issue, source, refers, cut))?;
    if !cut && too_long(&title.text, limit) {
        [title, body] = compose(self::issue(issue, source, refers, true))?;
    }
    let whole = title.text.clone();
    for keep in (1..=limit.unwrap_or(0)).rev() {
        if !too_long(&title.text, limit) {
            break;
        }
        let text = |kind, text| ComposeText {
            kind,
            text,
            spans: Vec::new(),
            blocks: Vec::new(),
        };
        let [cut, _] = compose(Texts {
            title: text(TextKind::Title, cut_title(whole.clone(), Some(keep))),
            body: text(TextKind::Body, String::new()),
        })?;
        title.text = cut.text;
    }
    Ok([title, body])
}

/// The source texts `parse` reads for an issue: its title, then its body if it has one.
pub(crate) fn parse_texts(issue: &Issue) -> Vec<SourceText> {
    let mut texts = vec![SourceText {
        kind: TextKind::Title,
        text: issue.title.clone(),
    }];
    if let Some(body) = issue.body.as_ref().filter(|body| !body.text.is_empty()) {
        texts.push(SourceText {
            kind: TextKind::Body,
            text: body.text.clone(),
        });
    }
    texts
}

/// Whether a title is longer than the destination holds (ENG-48, FJ-21).
pub(crate) fn too_long(title: &str, limit: Option<u64>) -> bool {
    limit.is_some_and(|limit| title.chars().count() as u64 > limit)
}

/// A composed title cut to the destination's limit, with an ellipsis (FJ-21).
fn cut_title(title: String, limit: Option<u64>) -> String {
    match limit {
        Some(limit) if too_long(&title, Some(limit)) => {
            let keep = usize::try_from(limit.saturating_sub(1)).unwrap_or(usize::MAX);
            let mut cut: String = title.chars().take(keep).collect();
            cut.push('…');
            cut
        }
        _ => title,
    }
}

/// `octocat on GitHub · source · 2024-03-01`: the author's login as text, never a profile
/// link, the source forge's name, a link to the source object, and its creation date in UTC,
/// or a release's publication date (ENG-47).
fn attribution(header: &mut Layout, author: &Actor, at: Option<Timestamp>, source: &Source<'_>) {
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
fn people(header: &mut Layout, issue: &Issue) {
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

/// The fields line, in ADR 0014's order: the full title when cut, type, close reason, lock,
/// and the milestone with no copy (ENG-48).
fn fields(header: &mut Layout, issue: &Issue, cut: bool) {
    let mut items = Vec::new();
    if cut {
        items.push(vec![fixed("Title: "), text_span(&issue.title)]);
    }
    if let Some(kind) = &issue.issue_type {
        items.push(vec![fixed("Type: "), text_span(kind)]);
    }
    if issue.state == IssueState::Closed {
        match issue.close_reason {
            Some(CloseReason::NotPlanned) => items.push(vec![fixed("Closed as not planned")]),
            Some(CloseReason::Duplicate) => items.push(vec![fixed("Closed as duplicate")]),
            // A plain close: the native state says it.
            Some(CloseReason::Completed) | None => {}
        }
    }
    if issue.locked {
        items.push(vec![fixed(match issue.lock_reason {
            Some(LockReason::OffTopic) => "Locked as off-topic",
            Some(LockReason::TooHeated) => "Locked as too heated",
            Some(LockReason::Resolved) => "Locked as resolved",
            Some(LockReason::Spam) => "Locked as spam",
            None => "Locked",
        })]);
    }
    if let Some(milestone) = &issue.milestone {
        items.push(vec![fixed("Milestone: "), text_span(&milestone.title)]);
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

fn date(at: Timestamp) -> String {
    at.strftime("%Y-%m-%d").to_string()
}

#[cfg(test)]
mod tests;
