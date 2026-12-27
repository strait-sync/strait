// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `compose`: a text in Forgejo's dialect, its resolved spans formatted and the syntax only
//! Forgejo links neutralised (NEU-2, NEU-6, FJ-40).
//!
//! A syntax takes its technique where the probe proved it, as the engine recorded it: in a body,
//! an empty HTML comment after each sigil of a form that starts with one (NEU-11), which shows
//! nothing and whose removal gives the source back; in a title, inline code (NEU-13). Any other
//! takes the fallback that works by construction, recorded as degraded (NEU-18): inline code in
//! bodies (NEU-14), `<code>` inside a raw HTML block, where Markdown isn't read, and the
//! fullwidth sigil in titles (NEU-13).
//!
//! Forgejo reads a title's references before its code (measured on 17.0.3): one between spaces
//! in code the source has is found all the same, and noted on the issue it names. Such a title
//! takes the fullwidth sigil on every version.
//!
//! The patterns are Forgejo's: a reference starts after the start of a text node, a space,
//! `(`, `[`, `'` or `"`, and ends before its end, a space, `)`, `]`, `'`, `"`, or a `:`, `;`,
//! `,`, `.`, `?` or `!` followed by a space or the end. Nothing inside code, a link or a
//! comment is touched (NEU-7), nor inside Strait's block lines (ENG-51). Text outside the
//! spans and the neutralised syntax is copied byte for byte (ENG-41).

use std::ops::Range;

use strait_sdk::dialect::{self, Context};
use strait_sdk::protocol::{
    ComposeText, Composed, Fallback, Outcome, Rendering, RepositoryPath, ResolvedSpan, Syntax,
    Technique, TextKind,
};
use strait_sdk::techniques::InUse;

/// The empty comment after a sigil: Forgejo reads no reference across it, and shows nothing
/// (NEU-11).
const COMMENT: &str = "<!-- -->";

/// What decides how a text is composed, beside the text.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Options<'a> {
    /// Whether the replica links an external tracker's `ABC-N`.
    pub(crate) external_tracker: bool,
    /// The techniques proven on the instance (NEU-20).
    pub(crate) techniques: &'a InUse,
}

/// What `compose` makes of one text.
pub(crate) fn compose(text: &ComposeText, options: Options<'_>) -> Result<Composed, Outcome> {
    let source = text.text.as_str();
    let spans = ranges(source, &text.spans, |span| (span.start, span.end), "span")?;
    let blocks = ranges(
        source,
        &text.blocks,
        |block| (block.start, block.end),
        "block",
    )?;
    if let Some(span) = spans
        .iter()
        .find(|span| blocks.iter().any(|block| overlaps(span, block)))
    {
        return Err(refused(format!(
            "the span at {} is inside a block line",
            span.start
        )));
    }

    let external_tracker = options.external_tracker;
    // Next to a backtick of the title's own, inline code would end another, or start one.
    let has_code = text.kind == TextKind::Title && source.contains('`');
    let neutraliser = Neutraliser {
        techniques: options.techniques,
        external_tracker,
        has_code,
    };
    let scan = dialect::scan(source, text.kind);
    let mut edits: Vec<Edit> = Vec::new();
    for (span, range) in text.spans.iter().zip(&spans) {
        let context = scan.context_at(range.start);
        let around = Around::of(source, range);
        edits.push(format_span(
            span,
            range.clone(),
            context,
            around,
            neutraliser,
        ));
    }
    let taken: Vec<Range<usize>> = spans.iter().chain(&blocks).cloned().collect();
    for run in &scan.runs {
        for found in occurrences(run.text(), external_tracker, Boundaries::Forgejo) {
            let range = run.source(found.range.clone());
            if taken.iter().any(|taken| overlaps(&range, taken)) {
                continue;
            }
            if neutraliser.comments(run.text(), run.context(), std::slice::from_ref(&found)) {
                // The source as it is, its escapes and entities included.
                edits.extend(found.sigils(run.text()).map(|sigil| {
                    let end = run.source(sigil).end;
                    Edit {
                        range: end..end,
                        replacement: COMMENT.to_string(),
                        degraded: vec![],
                    }
                }));
                continue;
            }
            let rendered = &run.text()[found.range.clone()];
            let around = Around::of(source, &range);
            let found = Occurrence {
                range: 0..rendered.len(),
                ..found
            };
            let (replacement, degraded) =
                neutraliser.neutralise(rendered, &[found], run.context(), around);
            edits.push(Edit {
                range,
                replacement,
                degraded,
            });
        }
    }
    edits.sort_by_key(|edit| edit.range.start);

    let mut composed = String::with_capacity(source.len());
    let mut degraded = Vec::new();
    let mut at = 0;
    for edit in edits {
        composed.push_str(&source[at..edit.range.start]);
        composed.push_str(&edit.replacement);
        degraded.extend(edit.degraded);
        at = edit.range.end;
    }
    composed.push_str(&source[at..]);
    Ok(Composed {
        text: composed,
        degraded,
    })
}

/// A replacement of a range of the source.
struct Edit {
    range: Range<usize>,
    replacement: String,
    degraded: Vec<Fallback>,
}

/// The characters of the source on either side of a range, which decide what may be
/// written in it without joining them.
#[derive(Debug, Clone, Copy)]
struct Around {
    before: Option<char>,
    after: Option<char>,
}

impl Around {
    fn of(source: &str, range: &Range<usize>) -> Self {
        Around {
            before: source[..range.start].chars().next_back(),
            after: source[range.end..].chars().next(),
        }
    }
}

fn refused(detail: String) -> Outcome {
    Outcome::ProtocolError { detail }
}

fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

/// The ranges of `items`, checked: inside the text, on character boundaries, in order and
/// none overlapping another.
fn ranges<T>(
    text: &str,
    items: &[T],
    bounds: impl Fn(&T) -> (u64, u64),
    what: &str,
) -> Result<Vec<Range<usize>>, Outcome> {
    let mut ranges: Vec<Range<usize>> = Vec::with_capacity(items.len());
    for item in items {
        let (start, end) = bounds(item);
        let (start, end) = (start as usize, end as usize);
        if start > end
            || end > text.len()
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(end)
        {
            return Err(refused(format!(
                "the {what} at {start}..{end} isn't a range of the text"
            )));
        }
        if ranges.last().is_some_and(|last| last.end > start) {
            return Err(refused(format!(
                "the {what} at {start} overlaps or precedes the one before"
            )));
        }
        ranges.push(start..end);
    }
    Ok(ranges)
}

/// How a resolved span is written, in its context.
fn format_span(
    span: &ResolvedSpan,
    range: Range<usize>,
    context: Context,
    around: Around,
    neutraliser: Neutraliser<'_>,
) -> Edit {
    let plain = |replacement: String| Edit {
        range: range.clone(),
        replacement,
        degraded: vec![],
    };
    match &span.rendering {
        Rendering::Reference { repository, number } => {
            plain(format!("{}#{number}", prefix(repository.as_ref())))
        }
        Rendering::Commit { repository, sha } => plain(match repository {
            Some(repository) => format!("{}/{}@{sha}", repository.owner, repository.name),
            None => sha.clone(),
        }),
        Rendering::Url { url } => plain(url.clone()),
        Rendering::Link { text, url } => match context {
            Context::Title => neutralised_text(text, range, context, around, neutraliser),
            // After a `!`, a Markdown link would be an image.
            Context::Markdown if around.before != Some('!') => {
                plain(format!("[{}]({})", escape_markdown(text), link_target(url)))
            }
            Context::Markdown | Context::Html => plain(format!(
                "<a href=\"{}\">{}</a>",
                dialect::escape_html(url),
                dialect::escape_html(text)
            )),
        },
        Rendering::Text { text } => neutralised_text(text, range, context, around, neutraliser),
    }
}

/// `owner/name`, or nothing for the text's own repository.
fn prefix(repository: Option<&RepositoryPath>) -> String {
    repository.map_or_else(String::new, |repository| {
        format!("{}/{}", repository.owner, repository.name)
    })
}

/// Text the engine asks for in place of a span, which is a reference by nature: wherever a
/// syntax Forgejo links appears in it, whatever is around it, it is neutralised. In a body the
/// whole span becomes inline code (ADR 0007), unless every syntax in it takes the comment; in a
/// title it is inline code where that is proven, and otherwise each sigil becomes fullwidth.
fn neutralised_text(
    text: &str,
    range: Range<usize>,
    context: Context,
    around: Around,
    neutraliser: Neutraliser<'_>,
) -> Edit {
    let escaped = |text: &str| match context {
        Context::Title => text.to_string(),
        Context::Markdown => escape_markdown(text),
        Context::Html => dialect::escape_html(text),
    };
    let found = occurrences(text, neutraliser.external_tracker, Boundaries::Anywhere);
    if found.is_empty() || neutraliser.comments(text, context, &found) {
        let mut replacement = String::with_capacity(text.len());
        let mut at = 0;
        for sigil in found.iter().flat_map(|found| found.sigils(text)) {
            replacement.push_str(&escaped(&text[at..sigil.end]));
            replacement.push_str(COMMENT);
            at = sigil.end;
        }
        replacement.push_str(&escaped(&text[at..]));
        return Edit {
            range,
            replacement,
            degraded: vec![],
        };
    }
    let (replacement, degraded) = neutraliser.neutralise(text, &found, context, around);
    Edit {
        range,
        replacement,
        degraded,
    }
}

/// How the text Forgejo would link is written.
#[derive(Debug, Clone, Copy)]
struct Neutraliser<'a> {
    techniques: &'a InUse,
    /// Whether the replica links an external tracker's `ABC-N`.
    external_tracker: bool,
    /// Whether the text is a title that holds a backtick of its own.
    has_code: bool,
}

impl Neutraliser<'_> {
    fn holds(&self, found: &[Occurrence], place: TextKind, technique: Technique) -> bool {
        let mut syntaxes = found.iter().map(|found| found.syntax);
        syntaxes.all(|syntax| self.techniques.holds(syntax, place, technique))
    }

    /// Whether everything `found` in `text` takes the comment, which leaves the text as it is:
    /// not a name that Forgejo links once its sigil is parted from it, as in `@ABC-1`.
    fn comments(&self, text: &str, context: Context, found: &[Occurrence]) -> bool {
        let names = |sigil: Range<usize>| {
            let name = occurrence(
                &text[sigil.end..],
                0,
                self.external_tracker,
                Boundaries::Anywhere,
            );
            name.is_some_and(|name| name.syntax == Syntax::ExternalReference)
        };
        context != Context::Title
            && self.holds(found, TextKind::Body, Technique::EmptyComment)
            && !found.iter().flat_map(|found| found.sigils(text)).any(names)
    }

    /// `text` holding the syntax `found`, neutralised where the comment isn't proven, and what
    /// is recorded of it: `text` is what the forge shows. In a title, inline code where it is
    /// proven, and otherwise each sigil becomes fullwidth; elsewhere the whole text becomes
    /// inline code, which is a fallback there on every version (NEU-14).
    fn neutralise(
        &self,
        text: &str,
        found: &[Occurrence],
        context: Context,
        around: Around,
    ) -> (String, Vec<Fallback>) {
        let recorded = |found: &[Occurrence], technique| {
            let syntaxes = found.iter().map(|found| found.syntax);
            let fallbacks = syntaxes.map(|syntax| Fallback { syntax, technique });
            fallbacks.collect()
        };
        if context != Context::Title {
            let recorded = recorded(found, Technique::InlineCode);
            return (code(text, context, around), recorded);
        }
        let hidden = hidden(text, found, self.external_tracker);
        let code = !self.has_code && hidden.is_empty();
        if code && self.holds(found, TextKind::Title, Technique::InlineCode) {
            return (dialect::inline_code(text), vec![]);
        }
        let mut found = [found, &hidden].concat();
        found.sort_by_key(|found| found.range.start);
        let recorded = recorded(&found, Technique::FullwidthSigil);
        let mut replaced = text.to_string();
        // From the end, so earlier offsets hold.
        for found in found.iter().rev() {
            let sigil = found.range.start + found.sigil;
            let width = text[sigil..].chars().next().map_or(1, char::len_utf8);
            let sigil = sigil..sigil + width;
            replaced.replace_range(sigil.clone(), fullwidth(&text[sigil]));
        }
        (replaced, recorded)
    }
}

/// What the wiki links of `found` hold of the other syntaxes, as in `[[Page #1 notes]]`: in a
/// title, a reference between spaces makes a cross-reference even in code (NEU-13).
fn hidden(text: &str, found: &[Occurrence], tracker: bool) -> Vec<Occurrence> {
    let links = found
        .iter()
        .filter(|found| found.syntax == Syntax::WikiLink);
    let held = links.flat_map(|link| {
        let start = link.range.start + "[[".len();
        let inside = occurrences(&text[start..link.range.end], tracker, Boundaries::Anywhere);
        inside.into_iter().map(move |found| Occurrence {
            range: found.range.start + start..found.range.end + start,
            ..found
        })
    });
    held.collect()
}

/// `text` as inline code (NEU-14). Inside a raw HTML block, where Markdown isn't read, and
/// where backticks would join a backtick next to it or a `|` would split a table cell, the
/// code is raw `<code>`, which no forge links inside either.
fn code(text: &str, context: Context, around: Around) -> String {
    let joins = around.before == Some('`') || around.after == Some('`');
    if context == Context::Html || joins || text.contains('|') {
        dialect::html_code(text)
    } else {
        dialect::inline_code(text)
    }
}

/// The fullwidth form of a sigil (NEU-13): `＃`, `！`, `＠`, and for the forms with no sigil,
/// `［` for a wiki link's bracket and `－` for an external reference's hyphen.
fn fullwidth(sigil: &str) -> &str {
    match sigil {
        "#" => "＃",
        "!" => "！",
        "@" => "＠",
        "[" => "［",
        "-" => "－",
        other => other,
    }
}

/// Text as Markdown that reads as the text: the characters that would start Markdown
/// escaped.
fn escape_markdown(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(
            c,
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '&' | '!'
        ) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// A URL as a Markdown link target: its parentheses encoded, so none ends the link.
fn link_target(url: &str) -> String {
    url.replace('(', "%28").replace(')', "%29")
}

/// One occurrence of a syntax Forgejo links, in a run's text.
#[derive(Debug, Clone)]
struct Occurrence {
    range: Range<usize>,
    syntax: Syntax,
    /// Where its sigil is, from the occurrence's start.
    sigil: usize,
}

impl Occurrence {
    /// Where the sigils to part from what follows them are in `text`: its own, and the `@`
    /// before a host, which leaves a mail address Forgejo links otherwise.
    fn sigils(&self, text: &str) -> impl Iterator<Item = Range<usize>> + use<> {
        let own = self.range.start + self.sigil;
        let federated = matches!(
            self.syntax,
            Syntax::FederatedMention | Syntax::FederatedPull
        );
        let host = federated.then(|| text[self.range.clone()].rfind('@'));
        let host = host.flatten().map(|at| self.range.start + at);
        std::iter::once(own).chain(host).map(|at| at..at + 1)
    }
}

/// Whether an occurrence must stand where Forgejo would find it, or anywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Boundaries {
    Forgejo,
    Anywhere,
}

impl Boundaries {
    fn starts(self, before: Option<char>) -> bool {
        self == Boundaries::Anywhere
            || before.is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '[' | '\'' | '"'))
    }

    fn ends(self, rest: &str) -> bool {
        if self == Boundaries::Anywhere {
            return true;
        }
        let mut chars = rest.chars();
        match chars.next() {
            None => true,
            Some(c) if c.is_whitespace() || matches!(c, ')' | ']' | '\'' | '"') => true,
            Some(':' | ';' | ',' | '.' | '?' | '!') => chars.next().is_none_or(char::is_whitespace),
            Some(_) => false,
        }
    }
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn take(text: &str, accept: impl Fn(char) -> bool) -> usize {
    text.char_indices()
        .take_while(|(_, c)| accept(*c))
        .last()
        .map_or(0, |(at, c)| at + c.len_utf8())
}

fn name_char(c: char) -> bool {
    word(c) || matches!(c, '.' | '-')
}

/// The syntax Forgejo links in `text` (NEU-6), and mentions, in order.
fn occurrences(text: &str, tracker: bool, boundaries: Boundaries) -> Vec<Occurrence> {
    let mut found = Vec::new();
    let mut index = 0;
    while index < text.len() {
        match occurrence(text, index, tracker, boundaries) {
            Some(occurrence) => {
                index = occurrence.range.end;
                found.push(occurrence);
            }
            None => index += text[index..].chars().next().map_or(1, char::len_utf8),
        }
    }
    found
}

fn occurrence(
    text: &str,
    index: usize,
    tracker: bool,
    boundaries: Boundaries,
) -> Option<Occurrence> {
    let before = text[..index].chars().next_back();
    let rest = &text[index..];
    let at = |length: usize, syntax: Syntax, sigil: usize| {
        Some(Occurrence {
            range: index..index + length,
            syntax,
            sigil,
        })
    };
    let first = rest.chars().next()?;

    // `[[…]]`, anywhere: Forgejo's wiki links have no boundary.
    if let Some(inside) = rest.strip_prefix("[[") {
        let end = inside.find("]]")?;
        let content = &inside[..end];
        if content.is_empty() || content.contains('\n') {
            return None;
        }
        return at(2 + end + 2, Syntax::WikiLink, 0);
    }
    if !boundaries.starts(before) {
        return None;
    }
    match first {
        '#' | '!' => {
            let digits = take(&rest[1..], |c| c.is_ascii_digit());
            if digits > 0 && boundaries.ends(&rest[1 + digits..]) {
                let syntax = if first == '#' {
                    Syntax::Number
                } else {
                    Syntax::Pull
                };
                return at(1 + digits, syntax, 0);
            }
            // `!user@host`.
            if first == '!'
                && let Some(length) = federated(&rest[1..])
                && boundaries.ends(&rest[1 + length..])
            {
                return at(1 + length, Syntax::FederatedPull, 0);
            }
            None
        }
        '@' => {
            if let Some(length) = federated(&rest[1..])
                && boundaries.ends(&rest[1 + length..])
            {
                return at(1 + length, Syntax::FederatedMention, 0);
            }
            if !rest[1..].starts_with(|c: char| word(c) || c == '-') {
                return None;
            }
            let length = rest[1..1 + take(&rest[1..], name_char)]
                .trim_end_matches('.')
                .len();
            boundaries
                .ends(&rest[1 + length..])
                .then_some(())
                .and_then(|()| at(1 + length, Syntax::Mention, 0))
        }
        c if name_char(c) => {
            // `owner/repo#N`, `owner/repo!N` and `owner/repo@sha`.
            let owner = take(rest, name_char);
            if let Some(path) = rest[owner..].strip_prefix('/') {
                let name = take(path, name_char);
                let consumed = owner + 1 + name;
                if name > 0 {
                    let after = &path[name..];
                    let sigil = after.chars().next();
                    if matches!(sigil, Some('#' | '!')) {
                        let digits = take(&after[1..], |c| c.is_ascii_digit());
                        if digits > 0 && boundaries.ends(&after[1 + digits..]) {
                            let syntax = if sigil == Some('#') {
                                Syntax::CrossNumber
                            } else {
                                Syntax::CrossPull
                            };
                            return at(consumed + 1 + digits, syntax, consumed);
                        }
                    }
                    if sigil == Some('@') {
                        let hex = take(&after[1..], |c| matches!(c, '0'..='9' | 'a'..='f'));
                        if (7..=64).contains(&hex) && boundaries.ends(&after[1 + hex..]) {
                            return at(consumed + 1 + hex, Syntax::CrossCommit, consumed);
                        }
                    }
                }
            }
            // An external tracker's `ABC-N`.
            if tracker {
                let letters = take(rest, |c| c.is_ascii_uppercase());
                if (1..=10).contains(&letters)
                    && let Some(number) = rest[letters..].strip_prefix('-')
                    && number.starts_with(|c: char| ('1'..='9').contains(&c))
                {
                    let digits = take(number, |c| c.is_ascii_digit());
                    if boundaries.ends(&number[digits..]) {
                        return at(letters + 1 + digits, Syntax::ExternalReference, letters);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// `user@host` at the start of `text`, a host holding a period: its length.
fn federated(text: &str) -> Option<usize> {
    let user = take(text, name_char);
    if user == 0 {
        return None;
    }
    let host_text = text[user..].strip_prefix('@')?;
    let host = host_text[..take(host_text, name_char)].trim_end_matches('.');
    let labels: Vec<&str> = host.split('.').collect();
    (labels.len() >= 2 && labels.iter().all(|label| !label.is_empty()))
        .then_some(user + 1 + host.len())
}
