// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Rendering an issue for a destination, at write time; nothing rendered is stored
//! (ENG-41).
//!
//! The engine lays the body out: the header block, its opening marker, the origin marker
//! and the closing marker as block lines (ENG-45, ENG-50), the header lines between them,
//! and the source text after a blank line, its spans shifted by the header's length. Every
//! value from the source in a header line is a span the destination formats, so it is never
//! read as Markdown or as a reference there (ENG-47, ENG-51). The destination's `compose`
//! then makes one call for the title and the body together (ENG-42).
//!
//! Resolution is the interim one until references are synced (#34): a number takes the link
//! form to the source, a commit in the issue's own repository stays a bare SHA, a URL is
//! written as it is, and anything else is neutralised text.

pub(crate) mod marker;

use strait_sdk::model::{Actor, ActorKind, CloseReason, Issue, IssueState, LockReason};
use strait_sdk::protocol::{
    ByteRange, ComposeText, Composed, ObjectPath, Parsed, Rendering, RepositoryPath, ResolvedSpan,
    SourceText, Target, TextKind,
};
use url::Url;

/// The rendering version: a copy rendered by another is queued again (ST-6).
pub(crate) const RENDERING_VERSION: u64 = 1;

/// The fields of an issue copy Strait writes, which its written fingerprint covers (ST-6).
pub(crate) const ISSUE_FIELD_MASK: &str = "title,body,state";

const HEADER_OPENING: &str = "<!-- strait:attribution -->";
const BLOCK_CLOSING: &str = "<!-- /strait -->";

/// What the attribution line names of the source.
pub(crate) struct Source<'a> {
    /// The source forge's name.
    pub(crate) forge: &'a str,
    /// The source object's page, from `url_of`.
    pub(crate) url: &'a Url,
    /// The source repository, which a reference without one points into.
    pub(crate) repository: &'a RepositoryPath,
}

/// An issue's title and body, ready for the destination's `compose`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Texts {
    pub(crate) title: ComposeText,
    pub(crate) body: ComposeText,
}

/// Lays an issue out for `compose`: its title, and its body behind the header block, each
/// with the spans `parse` found in the source text resolved. `parsed` holds the title's
/// then the body's, as [`parse_texts`] asks for them. `cut` puts the full title on the
/// fields line, for a title the destination will hold cut (ENG-48).
pub(crate) fn issue(
    issue: &Issue,
    source: &Source<'_>,
    parsed: &[Parsed],
    cut: bool,
    url_of: &dyn Fn(&ObjectPath) -> Option<Url>,
) -> Texts {
    let resolve = |text: &str, parsed: Option<&Parsed>, shift: usize| -> Vec<ResolvedSpan> {
        parsed
            .into_iter()
            .flat_map(|parsed| &parsed.spans)
            .filter_map(|span| {
                let slice = text.get(span.start as usize..span.end as usize)?;
                Some(ResolvedSpan {
                    start: span.start + shift as u64,
                    end: span.end + shift as u64,
                    rendering: resolve(&span.target, slice, source.repository, url_of),
                })
            })
            .collect()
    };

    let mut body = Header::open(&marker::comment(&issue.origin));
    attribution(&mut body, issue, source);
    people(&mut body, issue);
    fields(&mut body, issue, cut);
    body.close();
    let source_text = issue.body.as_ref().map_or("", |body| body.text.as_str());
    if !source_text.is_empty() {
        body.text.push('\n');
        let shift = body.text.len();
        body.spans
            .extend(resolve(source_text, parsed.get(1), shift));
        body.text.push_str(source_text);
    }

    Texts {
        title: ComposeText {
            kind: TextKind::Title,
            text: issue.title.clone(),
            spans: resolve(&issue.title, parsed.first(), 0),
            blocks: Vec::new(),
        },
        body: ComposeText {
            kind: TextKind::Body,
            text: body.text,
            spans: body.spans,
            blocks: body.blocks,
        },
    }
}

/// An issue's title and body as the destination's `compose` makes them, the title cut to
/// the destination's `limit` (FJ-21). Whether it is cut is known only once it is composed,
/// which can lengthen it, such as a reference neutralised in the link form's text: a title
/// that fits as written and not as composed is composed once more, with its full text on the
/// fields line (ENG-48).
pub(crate) fn compose_issue<E>(
    issue: &Issue,
    source: &Source<'_>,
    parsed: &[Parsed],
    limit: Option<u64>,
    url_of: &dyn Fn(&ObjectPath) -> Option<Url>,
    compose: impl Fn(Texts) -> Result<[Composed; 2], E>,
) -> Result<[Composed; 2], E> {
    let cut = too_long(&issue.title, limit);
    let [mut title, mut body] = compose(self::issue(issue, source, parsed, cut, url_of))?;
    if !cut && too_long(&title.text, limit) {
        [title, body] = compose(self::issue(issue, source, parsed, true, url_of))?;
    }
    title.text = cut_title(title.text, limit);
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

/// The interim resolution of one span, until references are synced (#34).
fn resolve(
    target: &Target,
    slice: &str,
    repository: &RepositoryPath,
    url_of: &dyn Fn(&ObjectPath) -> Option<Url>,
) -> Rendering {
    match target {
        Target::Number {
            number,
            repository: target,
        } => match url_of(&ObjectPath::Issue {
            repository: target.clone(),
            number: *number,
        }) {
            // A target not copied, or a number Strait has no record of: the link form
            // (ENG-43).
            Some(url) => Rendering::Link {
                text: format!("{}/{}#{number}", target.owner, target.name),
                url: url.to_string(),
            },
            None => Rendering::Text {
                text: slice.to_string(),
            },
        },
        // The replica holds the same commits: a SHA stays (ENG-43).
        Target::Commit {
            repository: target,
            sha,
        } if target == repository => Rendering::Commit {
            repository: None,
            sha: sha.clone(),
        },
        Target::Url { url } => Rendering::Url { url: url.clone() },
        // A mention is never a ping (ENG-43): neutralised until it takes the profile link.
        Target::Commit { .. } | Target::Mention { .. } | Target::Team { .. } => Rendering::Text {
            text: slice.to_string(),
        },
    }
}

/// The header block as it is built: its text, the spans the destination formats, and its
/// block lines.
struct Header {
    text: String,
    spans: Vec<ResolvedSpan>,
    blocks: Vec<ByteRange>,
    /// The current header line's parts.
    line: Vec<Part>,
}

/// A piece of a header line: fixed text, or a value the destination formats.
enum Part {
    Fixed(String),
    Span(Rendering),
}

fn fixed(text: impl Into<String>) -> Part {
    Part::Fixed(text.into())
}

fn text_span(text: impl Into<String>) -> Part {
    // A header line is one line: a value from the source never breaks it.
    let text: String = text.into();
    Part::Span(Rendering::Text {
        text: text.replace(['\r', '\n'], " "),
    })
}

/// What stands in the text for a span: `compose` replaces it whole, so it is fixed, never a
/// value from the source that the destination's scan could read as Markdown.
const PLACEHOLDER: &str = "x";

impl Header {
    fn open(origin_marker: &str) -> Header {
        let mut header = Header {
            text: String::new(),
            spans: Vec::new(),
            blocks: Vec::new(),
            line: Vec::new(),
        };
        header.block_line(HEADER_OPENING);
        header.block_line(origin_marker);
        header
    }

    fn block_line(&mut self, line: &str) {
        let start = self.text.len() as u64;
        self.text.push_str(line);
        self.blocks.push(ByteRange {
            start,
            end: self.text.len() as u64,
        });
        self.text.push('\n');
    }

    /// Ends a header line made of items joined by ` · `, if it has any (ENG-45).
    fn line(&mut self, items: Vec<Vec<Part>>) {
        for (index, item) in items.into_iter().enumerate() {
            if index > 0 {
                self.line.push(fixed(" · "));
            }
            self.line.extend(item);
        }
        if self.line.is_empty() {
            return;
        }
        for part in std::mem::take(&mut self.line) {
            match part {
                Part::Fixed(text) => self.text.push_str(&text),
                Part::Span(rendering) => {
                    let start = self.text.len() as u64;
                    self.text.push_str(PLACEHOLDER);
                    self.spans.push(ResolvedSpan {
                        start,
                        end: self.text.len() as u64,
                        rendering,
                    });
                }
            }
        }
        self.text.push('\n');
    }

    fn close(&mut self) {
        self.block_line(BLOCK_CLOSING);
    }
}

/// `octocat on GitHub · source · 2024-03-01`: the author's login as text, never a profile
/// link, the source forge's name, a link to the source object, and its creation date in UTC
/// (ENG-47).
fn attribution(header: &mut Header, issue: &Issue, source: &Source<'_>) {
    let mut author = actor(&issue.author);
    author.push(fixed(format!(" on {}", source.forge)));
    header.line(vec![
        author,
        vec![Part::Span(Rendering::Link {
            text: "source".into(),
            url: source.url.to_string(),
        })],
        vec![fixed(date(issue.created_at))],
    ]);
}

/// `Assigned to alice, bob · Closed by carol on 2024-05-02` (ADR 0014).
fn people(header: &mut Header, issue: &Issue) {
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
/// and the milestone, which has no copy yet (ENG-48).
fn fields(header: &mut Header, issue: &Issue, cut: bool) {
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

fn date(at: jiff::Timestamp) -> String {
    at.strftime("%Y-%m-%d").to_string()
}

#[cfg(test)]
mod tests;
