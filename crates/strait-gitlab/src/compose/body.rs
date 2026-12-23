// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A body: what decides where GitLab reads code, then its spans and what is left to neutralise.

use std::collections::HashSet;
use std::ops::Range;

use strait_sdk::dialect::{self, Autolinked, Context, Run, Scan};
use strait_sdk::protocol::{Composed, Rendering, Syntax, TextKind};

use super::draft::{Draft, Edit, overlaps};
use super::syntax::syntaxes;
use super::{STRIPPED, as_stored, native};

/// The elements whose tags GitLab drops and in which it reads no other element. GitHub shows
/// the tags of all but `select` as text (GitHub Flavored Markdown, "Disallowed Raw HTML").
pub(super) const FILTERED: [&str; 10] = [
    "iframe",
    "noembed",
    "noframes",
    "plaintext",
    "script",
    "select",
    "style",
    "textarea",
    "title",
    "xmp",
];

/// A body: first what decides where its code is, until nothing in it changes any more, then
/// its spans and what is left to neutralise.
pub(super) fn body(mut draft: Draft) -> Composed {
    let scan = loop {
        let scan = dialect::scan(&draft.text, TextKind::Body);
        let mut edits = filtered_tags(&draft, &scan);
        if edits.is_empty() {
            edits = tag_ends(&draft, &scan);
        }
        if edits.is_empty() {
            edits = escapes(&draft, &scan);
        }
        if edits.is_empty() {
            edits = command_lines(&draft, &scan);
            let lines = edits.iter().map(|edit| edit.range.start);
            let lines = lines.map(|at| (at, Syntax::QuickAction));
            draft.degraded.extend(lines);
        }
        if edits.is_empty() {
            break scan;
        }
        draft.apply(edits);
    };
    let edits = links(&mut draft, &scan);
    draft.spans.clear();
    draft.apply(edits);
    draft.text = as_stored(&draft.text);
    draft.composed()
}

/// The `<` of each tag of [`FILTERED`], escaped, as GitHub shows them.
fn filtered_tags(draft: &Draft, scan: &Scan) -> Vec<Edit> {
    let text = &draft.text;
    let tags = text.match_indices('<').map(|(at, _)| at).filter(|at| {
        let rest = &text[at + 1..];
        let rest = rest.strip_prefix('/').unwrap_or(rest);
        let name = rest
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .next();
        name.is_some_and(|name| FILTERED.iter().any(|tag| tag.eq_ignore_ascii_case(name)))
            && !scan.code.iter().any(|code| code.contains(at))
            && !draft.in_block(*at)
    });
    let escaped = tags.map(|at| Edit {
        range: at..at + 1,
        replacement: "&lt;".into(),
    });
    escaped.collect()
}

/// A space before each `/>` that starts a line outside code: it ends a tag begun on another
/// line, which code would break, and no line may start with `/` (ADR 0011).
fn tag_ends(draft: &Draft, scan: &Scan) -> Vec<Edit> {
    let spaced = lines_starting("/>", draft, scan).map(|at| Edit {
        range: at..at,
        replacement: " ".into(),
    });
    spaced.collect()
}

/// Where each line that starts with `prefix` does, outside code and Strait's block lines.
fn lines_starting<'a>(
    prefix: &'a str,
    draft: &'a Draft,
    scan: &'a Scan,
) -> impl Iterator<Item = usize> + 'a {
    let ends = draft.text.match_indices('\n').map(|(at, _)| at + 1);
    std::iter::once(0).chain(ends).filter(move |at| {
        draft.text[*at..].starts_with(prefix)
            && !draft.in_block(*at)
            && !scan.code.iter().any(|code| code.contains(at))
    })
}

/// Whether the `:` or the `~` at `at` starts a definition on GitLab: a space after it, and
/// nothing before it on its line but the quotes and the lists it is in.
fn starts_definition(text: &str, at: usize) -> bool {
    let line = text[..at].rfind('\n').map_or(0, |end| end + 1);
    text[at + 1..].starts_with([' ', '\t'])
        && text[line..at]
            .bytes()
            .all(|byte| matches!(byte, b' ' | b'\t' | b'>'))
}

/// The lines that start with `/`, outside code. A code span that starts in one goes with it.
fn commands(draft: &Draft, scan: &Scan) -> Vec<Range<usize>> {
    let mut commands: Vec<Range<usize>> = Vec::new();
    for start in lines_starting("/", draft, scan) {
        if commands.last().is_some_and(|last| last.end > start) {
            continue;
        }
        let line = draft.text[start..].split('\n').next().unwrap_or_default();
        let end = start + line.trim_end_matches(STRIPPED).len();
        let opened = scan.code.iter().filter(|code| code.start < end);
        let end = opened.fold(end, |end, code| end.max(code.end));
        commands.push(start..end);
    }
    commands
}

/// Each of those lines as inline code (NEU-10), on one line, as code reads anyway.
fn command_lines(draft: &Draft, scan: &Scan) -> Vec<Edit> {
    let text = &draft.text;
    let lines = commands(draft, scan).into_iter().map(|range| {
        let content = text[range.clone()].replace('\n', " ");
        let joins = text[range.end..].starts_with('`');
        Edit {
            replacement: code(&content, scan.context_at(range.start), joins),
            range,
        }
    });
    lines.collect()
}

/// The spans formatted, and the mentions and references of the rest of the text as code.
fn links(draft: &mut Draft, scan: &Scan) -> Vec<Edit> {
    let text = draft.text.as_str();
    let spans = draft.spans.iter().map(|(range, _)| range.clone());
    let spans: Vec<_> = spans.collect();
    let mut found: Vec<(Range<usize>, Context, String, Vec<Syntax>)> = Vec::new();
    for run in linkable(scan) {
        for occurrence in draft.occurrences(run) {
            let range = run.source(occurrence.range.clone());
            if !draft.blocks.iter().any(|block| overlaps(block, &range)) {
                let content = run.text()[occurrence.range].to_string();
                found.push((range, run.context(), content, occurrence.syntaxes));
            }
        }
    }
    // Where the text on either side of an edit is, or will be, a backtick.
    let edited = found.iter().map(|(range, ..)| range).chain(&spans);
    let (starts, ends): (HashSet<_>, HashSet<_>) =
        edited.map(|range| (range.start, range.end)).unzip();
    let joins = |range: &Range<usize>| {
        text[..range.start].ends_with('`')
            || text[range.end..].starts_with('`')
            || ends.contains(&range.start)
            || starts.contains(&range.end)
    };
    let mut edits = Vec::new();
    for (range, context, content, syntaxes) in found {
        let replacement = code(&content, context, joins(&range));
        draft
            .degraded
            .extend(syntaxes.into_iter().map(|syntax| (range.start, syntax)));
        edits.push(Edit { range, replacement });
    }
    for (range, rendering) in &draft.spans {
        let context = scan.context_at(range.start);
        // After a `!` a link would be an image, and after a `]` the address of another.
        let markdown = context == Context::Markdown && !text[..range.start].ends_with(['!', ']']);
        let (replacement, syntaxes) = format(rendering, context, markdown, joins(range));
        draft
            .degraded
            .extend(syntaxes.into_iter().map(|syntax| (range.start, syntax)));
        let range = range.clone();
        edits.push(Edit { range, replacement });
    }
    edits
}

/// The text nodes GitLab may link in.
fn linkable(scan: &Scan) -> impl Iterator<Item = &Run> {
    let maybe = scan.others.iter();
    let maybe = maybe.filter(|run| run.autolinked() == Autolinked::Maybe);
    scan.runs.iter().chain(maybe)
}

/// The `:` and `~` that start a definition on GitLab, to escape: GitHub has none, and shows
/// the line as it is written. In a definition, a tag starts raw HTML, where a backtick makes no
/// code. Then the backticks that close no code and the `$`, each in a paragraph with something
/// to neutralise, or with code: a backtick would keep code from being read as code, and math
/// would hold what is neutralised, or start before code and end inside it, which leaves out
/// of code what comes after it.
fn escapes(draft: &Draft, scan: &Scan) -> Vec<Edit> {
    let text = draft.text.as_str();
    let paragraphs = paragraphs(text);
    let of = |at: usize| paragraphs.partition_point(|paragraph| paragraph.end <= at);
    let mut backticks = vec![false; paragraphs.len() + 1];
    let mut dollars = backticks.clone();
    for (span, _) in &draft.spans {
        backticks[of(span.start)] = true;
    }
    for line in commands(draft, scan) {
        backticks[of(line.start)] = true;
    }
    for run in linkable(scan) {
        for found in draft.occurrences(run) {
            backticks[of(run.source(found.range).start)] = true;
        }
    }
    dollars.copy_from_slice(&backticks);
    for code in &scan.code {
        let last = of(code.end.saturating_sub(1));
        backticks[of(code.start)..=last].fill(true);
        if text[code.clone()].contains('$') {
            dollars[of(code.start)..=last].fill(true);
        }
    }
    for (paragraph, dollars) in paragraphs.iter().zip(&mut dollars) {
        // Math takes two.
        *dollars &= text[paragraph.clone()].matches('$').nth(1).is_some();
    }
    let mut edits = Vec::new();
    let runs = scan.runs.iter().chain(&scan.others);
    for run in runs.filter(|run| run.context() == Context::Markdown) {
        for (at, found) in run.text().match_indices(['$', '`', ':', '~']) {
            let range = run.source(at..at + found.len());
            let escaped = match found {
                "$" => dollars[of(range.start)],
                "`" => backticks[of(range.start)],
                _ => starts_definition(text, range.start) && !draft.in_block(range.start),
            };
            // One written as an escape or an entity already isn't read as one.
            if escaped && text[range.clone()] == *found && !draft.in_span(&range) {
                let replacement = format!("\\{found}");
                edits.push(Edit { range, replacement });
            }
        }
    }
    edits
}

/// The parts of a text between its blank lines, which nothing inline crosses.
fn paragraphs(text: &str) -> Vec<Range<usize>> {
    let mut paragraphs = Vec::new();
    let (mut start, mut at) = (0, 0);
    for line in text.split_inclusive('\n') {
        if line.trim().is_empty() {
            paragraphs.push(start..at);
            start = at + line.len();
        }
        at += line.len();
    }
    paragraphs.push(start..at);
    paragraphs.retain(|paragraph| !paragraph.is_empty());
    paragraphs
}

/// How a resolved span is written, and the syntax neutralised in it. `markdown` says whether
/// a Markdown link can be, and `joins` whether a fence would join what is next to it.
fn format(
    rendering: &Rendering,
    context: Context,
    markdown: bool,
    joins: bool,
) -> (String, Vec<Syntax>) {
    let link = |shown: &str, url: &str| {
        let (url, shown) = (dialect::escape_html(url), dialect::escape_html(shown));
        format!("<a href=\"{url}\">{shown}</a>")
    };
    let formatted = match rendering {
        Rendering::Text { text } => {
            let found = syntaxes(text);
            if !found.is_empty() {
                return (code(text, context, joins), found);
            }
            match context {
                Context::Html => dialect::escape_html(text),
                Context::Markdown | Context::Title => escape_markdown(text),
            }
        }
        Rendering::Link { text, url } if markdown => {
            let target = url.replace('(', "%28").replace(')', "%29");
            format!("[{}]({target})", escape_markdown(text))
        }
        Rendering::Link { text, url } => link(text, url),
        // GitLab links no address in raw HTML, and would read a mention in this one.
        Rendering::Url { url } if context == Context::Html && !syntaxes(url).is_empty() => {
            link(url, url)
        }
        plain => native(plain),
    };
    (formatted, Vec::new())
}

/// `content` as inline code (NEU-14). It is raw `<code>` where Markdown isn't read, where a
/// backtick next to it would join its fence, and where a `|` would split a table's cell.
fn code(content: &str, context: Context, joins: bool) -> String {
    if context == Context::Html || joins || content.contains('|') {
        dialect::html_code(content)
    } else {
        dialect::inline_code(content)
    }
}

/// Text as Markdown that reads as the text.
fn escape_markdown(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if "\\`*_[]<>&!~$".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}
