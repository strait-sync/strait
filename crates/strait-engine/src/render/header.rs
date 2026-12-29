// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The header block's lines that name Actors and link the source (ENG-47), laid out for a whole
//! body, and written again alone in the body of a copy: a changed login, or a repository renamed
//! at the source, takes no read of the source (ENG-55).

use jiff::Timestamp;
use strait_sdk::marker::{BLOCK_CLOSING, HEADER_OPENING};
use strait_sdk::model::{Actor, ActorKind, Issue, IssueState, Origin};
use strait_sdk::protocol::{ComposeText, Composed, Rendering};
use strait_sdk::request::uri;

use super::layout::{Layout, Part, fixed, text_span};
use super::{Source, marker};
use crate::store::{Named, People};

/// An Actor, by what a header names them from.
#[derive(Clone, Copy)]
pub(super) struct Name<'a> {
    login: &'a str,
    kind: ActorKind,
}

impl<'a> From<&'a Actor> for Name<'a> {
    fn from(actor: &'a Actor) -> Self {
        Name {
            login: &actor.login,
            kind: actor.kind,
        }
    }
}

impl<'a> From<&'a Named> for Name<'a> {
    fn from(actor: &'a Named) -> Self {
        Name {
            login: &actor.login,
            kind: actor.kind,
        }
    }
}

/// `octocat on GitHub · source · 2024-03-01`: the author's login as text, never a profile
/// link, the source forge's name, a link to the source object, and its creation date in UTC,
/// or a release's publication date (ENG-47).
pub(super) fn attribution(
    header: &mut Layout,
    author: &Actor,
    at: Option<Timestamp>,
    source: &Source<'_>,
) {
    attributed(header, author.into(), at.map(date).as_deref(), source);
}

fn attributed(header: &mut Layout, author: Name<'_>, at: Option<&str>, source: &Source<'_>) {
    let mut author = actor(author);
    author.push(fixed(format!(" on {}", source.forge)));
    let mut items = vec![
        author,
        vec![Part::Span(Rendering::Link {
            text: "source".into(),
            url: uri(source.url),
        })],
    ];
    items.extend(at.map(|at| vec![fixed(at)]));
    header.line(items);
}

/// `Assigned to alice, bob · Closed by carol on 2024-05-02` (ADR 0014).
pub(super) fn people(header: &mut Layout, issue: &Issue) {
    let assignees: Vec<Name<'_>> = issue.assignees.iter().map(Name::from).collect();
    let closed = (issue.state == IssueState::Closed).then(|| Closed {
        by: issue.closed_by.as_ref().map(Name::from),
        on: issue.closed_at.map(date),
    });
    header.line(people_items(&assignees, closed.as_ref()));
}

/// How an issue was closed, as its header says it.
struct Closed<'a> {
    by: Option<Name<'a>>,
    on: Option<String>,
}

/// What an issue's header says of its people: whom it is assigned to, then who closed it.
fn people_items(assignees: &[Name<'_>], closed: Option<&Closed<'_>>) -> Vec<Vec<Part>> {
    let mut items = Vec::new();
    if !assignees.is_empty() {
        let mut item = vec![fixed(ASSIGNED)];
        for (index, assignee) in assignees.iter().enumerate() {
            if index > 0 {
                item.push(fixed(", "));
            }
            item.extend(actor(*assignee));
        }
        items.push(item);
    }
    if let Some(closed) = closed {
        let on = closed.on.as_ref().map(|on| format!("{ON}{on}"));
        match (closed.by, on) {
            (Some(closer), on) => {
                let mut item = vec![fixed(CLOSED_BY)];
                item.extend(actor(closer));
                item.extend(on.map(fixed));
                items.push(item);
            }
            (None, Some(on)) => items.push(vec![fixed(format!("Closed{on}"))]),
            (None, None) => {}
        }
    }
    items
}

const ASSIGNED: &str = "Assigned to ";
const CLOSED_BY: &str = "Closed by ";
const ON: &str = " on ";

/// An Actor as a header names them: `ghost` as "a deleted user", anyone else by their login,
/// as text (ENG-47).
fn actor(actor: Name<'_>) -> Vec<Part> {
    match actor.kind {
        ActorKind::Ghost => vec![fixed("a deleted user")],
        ActorKind::User | ActorKind::Bot => vec![text_span(actor.login)],
    }
}

pub(super) fn date(at: Timestamp) -> String {
    at.strftime("%Y-%m-%d").to_string()
}

/// Whom and what a copy's header is written again from.
pub(crate) struct Header<'a> {
    pub(crate) origin: &'a Origin,
    pub(crate) people: &'a People,
    pub(crate) source: Source<'a>,
    /// Whether the copy is of a closed issue, whose header says who closed it.
    pub(crate) closed: bool,
    /// The full name of its repository that the body holds, where the source has another now.
    pub(crate) former_name: Option<&'a str>,
}

/// The body of a copy with the lines of its header block that name Actors and link the source
/// written again, and every other line as it is: what is around the names on those lines, such
/// as a date, is read from the body itself. `compose` is the destination's, over those lines
/// alone. None where the body isn't laid out as this version lays one out, or where another line
/// holds the repository's former name: that copy is to be rendered again whole.
pub(crate) async fn header_again<E>(
    body: &str,
    header: &Header<'_>,
    compose: impl AsyncFnOnce(ComposeText) -> Result<Composed, E>,
) -> Result<Option<Composed>, E> {
    let Some((lines, rest)) = laid_out_again(body, header) else {
        return Ok(None);
    };
    let count = lines.text.lines().count();
    let mut composed = compose(lines).await?;
    let text = composed.text.trim_end_matches('\n');
    if text.lines().count() != count || after_markers(text, header.origin).is_none() {
        return Ok(None);
    }
    composed.text = format!("{text}\n{rest}");
    Ok(Some(composed))
}

/// The lines to write again, laid out for `compose`, and what follows them in the body.
fn laid_out_again<'b>(body: &'b str, header: &Header<'_>) -> Option<(ComposeText, &'b str)> {
    let (line, mut rest) = after_markers(body, header.origin)?.split_once('\n')?;
    let on_forge = format!("{ON}{} · ", header.source.forge);
    let (_, linked) = line.rsplit_once(&on_forge)?;
    let at = match linked.split_once(" · ") {
        Some((_, at)) => Some(dated(at)?),
        None => None,
    };
    let people = header.people;
    let assignees: Vec<Name<'_>> = people.assignees.iter().map(Name::from).collect();
    let closer = people.closed_by.as_ref().filter(|_| header.closed);
    let mut lines = Layout::open(&marker::comment(header.origin));
    attributed(&mut lines, (&people.author).into(), at, &header.source);
    if !assignees.is_empty() || closer.is_some() {
        let (line, after) = rest.split_once('\n')?;
        let closed = closed(line, !assignees.is_empty(), closer)?;
        lines.line(people_items(&assignees, closed.as_ref()));
        rest = after;
    }
    // Whatever follows is the header block's end, or its lines that name no one.
    let whole = rest.lines().any(|line| line == BLOCK_CLOSING);
    let renamed = header.former_name.is_some_and(|name| {
        let (rest, name) = (rest.to_ascii_lowercase(), name.to_ascii_lowercase());
        rest.contains(&name)
    });
    (whole && !renamed).then(|| (lines.header(), rest))
}

/// What follows the header block's opening marker and the origin marker of `origin`.
fn after_markers<'b>(body: &'b str, origin: &Origin) -> Option<&'b str> {
    let rest = body.strip_prefix(HEADER_OPENING)?.strip_prefix('\n')?;
    rest.strip_prefix(marker::comment(origin).as_str())?
        .strip_prefix('\n')
}

/// How `line`, the one that names an issue's assignees and who closed it, says it was closed: none
/// inside where it says nothing of it, and none at all where it isn't that line.
fn closed<'a>(line: &str, assigned: bool, closer: Option<&'a Named>) -> Option<Option<Closed<'a>>> {
    let line = match assigned {
        true => line.strip_prefix(ASSIGNED)?,
        false => line,
    };
    let on = line.rsplit_once(ON).and_then(|(_, on)| dated(on));
    let on = on.map(str::to_string);
    let Some(closer) = closer else {
        let by = None;
        let says = line.contains(" · Closed on ");
        return Some(on.filter(|_| says).map(|on| Closed { by, on: Some(on) }));
    };
    let says = match assigned {
        true => line.contains(&format!(" · {CLOSED_BY}")),
        false => line.starts_with(CLOSED_BY),
    };
    let by = Some(closer.into());
    says.then_some(Some(Closed { by, on }))
}

/// `text`, if it is a date as a header writes one: `2024-03-01`.
fn dated(text: &str) -> Option<&str> {
    let digits =
        |part: &str, count| part.len() == count && part.bytes().all(|b| b.is_ascii_digit());
    let mut parts = text.split('-');
    let whole = digits(parts.next()?, 4) && digits(parts.next()?, 2) && digits(parts.next()?, 2);
    (whole && parts.next().is_none()).then_some(text)
}
