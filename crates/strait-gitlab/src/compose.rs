// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `compose`: a text in GitLab's dialect, its resolved spans formatted, and what GitLab would
//! link, notify or run in the rest of it neutralised (NEU-2, NEU-3).
//!
//! For a syntax whose technique nothing proves, it writes only what works by construction, each
//! recorded as degraded (NEU-18): inline code for a mention and a reference, in bodies (NEU-14)
//! and in titles (NEU-9), and for a whole line that starts with `/`, which GitLab may run
//! (NEU-10). For one whose technique the probe proved, it writes a backslash in bodies: before
//! the sigil, before the `:` of a bracket form, and before the `/` (NEU-8). Titles, and the
//! forms a backslash doesn't unlink (`GL-N`, `ABC-N`, `ns/project>`, `project@sha`,
//! `sha...sha`), are inline code on both; a proven title's isn't degraded.
//!
//! What GitLab reads differently from CommonMark, measured on 19.6, decides how:
//!
//! - It takes every `\r` out of a body, then the spaces at its end, and those at both ends of
//!   a title, before anything else: so does this, or a copy would never read back as written.
//! - It runs a command in a paragraph whatever Markdown makes of the line, inside a link, a
//!   tag or raw `<code>`. Only Markdown's own code keeps one from running.
//! - It drops the tags of [`body::FILTERED`], and keeps their text, in which `<code>` is no element:
//!   their `<` is escaped.
//! - It reads `$…$` as math, code inside it included, and links in it. After a backtick that
//!   closes no code, it takes one code span of a length for code, and no other. Near
//!   neutralised text or code, such a `$` or backtick is escaped, which reads the same.
//! - In a title, a pair of single backticks is code, and nothing else is.
//! - It reads `[[` as a wiki link before it reads any link, `[[1]](url)` included.
//! - It takes a link's whole destination for a reference where it reads as one, a mention
//!   included: `[x](@name)` notifies.
//!
//! Nothing inside code is touched (NEU-7), nor inside Strait's block lines (ENG-51); but for a
//! restore, in which a line of code that starts with `/` gets a space before it (ENG-57).

mod body;
mod draft;
mod syntax;
mod title;

use strait_sdk::protocol::{ComposeText, Composed, Outcome, Rendering, RepositoryPath, TextKind};
use strait_sdk::techniques::InUse;

use draft::Draft;

/// What GitLab strips at the end of a text, as Ruby's `strip` does.
const STRIPPED: [char; 7] = [' ', '\t', '\n', '\u{b}', '\u{c}', '\r', '\0'];

/// What decides how a text is composed, beside the text.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Options<'a> {
    /// The techniques proven on the instance (NEU-20).
    pub(crate) techniques: &'a InUse,
    /// Whether the project has an external tracker, whose `ABC-N` GitLab links (GL-45).
    pub(crate) external_tracker: bool,
    /// Whether GitLab ran a command in the text before (ENG-57): what kept its lines from
    /// running failed, so that none may start with `/`, in what is read as code included.
    pub(crate) command_ran: bool,
}

/// What `compose` makes of one text.
pub(crate) fn compose(text: &ComposeText, options: Options<'_>) -> Result<Composed, Outcome> {
    let draft = Draft::new(text, options)?;
    Ok(match text.kind {
        TextKind::Title => title::title(&draft),
        TextKind::Body => body::body(draft),
    })
}

/// A body as GitLab stores it.
pub(crate) fn as_stored(text: &str) -> String {
    let text = text.replace('\r', "");
    text.trim_end_matches(STRIPPED).to_string()
}

/// A title as GitLab stores it.
pub(crate) fn title_as_stored(title: &str) -> String {
    title.trim_matches(STRIPPED).to_string()
}

/// A reference GitLab links by itself, or an address, as they are.
fn native(rendering: &Rendering) -> String {
    let path = |path: &Option<RepositoryPath>| {
        path.as_ref()
            .map_or_else(String::new, |path| format!("{}/{}", path.owner, path.name))
    };
    match rendering {
        Rendering::Reference { repository, number } => format!("{}#{number}", path(repository)),
        Rendering::Commit { repository, sha } if repository.is_some() => {
            format!("{}@{sha}", path(repository))
        }
        Rendering::Commit { sha, .. } => sha.clone(),
        Rendering::Url { url } => url.replace('`', "%60"),
        Rendering::Link { text, .. } | Rendering::Text { text } => text.clone(),
    }
}
