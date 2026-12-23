// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `compose`: a text in GitLab's dialect, its resolved spans formatted, and what GitLab would
//! link, notify or run in the rest of it neutralised (NEU-2, NEU-3).
//!
//! It writes only the fallbacks that work by construction, each recorded as degraded
//! (NEU-18): inline code for a mention and a reference, in bodies (NEU-14) and in titles
//! (NEU-9), and for a whole line that starts with `/`, which GitLab may run (NEU-10). The
//! syntax it takes is `@name`, `#N` and `!N`, with whatever is before them, and quick actions.
//! The rest of NEU-5, and the techniques a version is proven for, come with #32.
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
//!
//! Nothing inside code is touched (NEU-7), nor inside Strait's block lines (ENG-51).

mod body;
mod draft;
mod syntax;
mod title;

use strait_sdk::protocol::{ComposeText, Composed, Outcome, Rendering, RepositoryPath, TextKind};

use draft::Draft;

/// What GitLab strips at the end of a text, as Ruby's `strip` does.
const STRIPPED: [char; 7] = [' ', '\t', '\n', '\u{b}', '\u{c}', '\r', '\0'];

/// What `compose` makes of one text.
pub(crate) fn compose(text: &ComposeText) -> Result<Composed, Outcome> {
    let draft = Draft::new(text)?;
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
