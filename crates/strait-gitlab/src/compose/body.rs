// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A body: what decides where GitLab reads code, then its spans and what is left to neutralise.

use std::collections::HashSet;
use std::ops::Range;

use strait_sdk::dialect::{self, Autolinked, Context, Run, Scan};
use strait_sdk::protocol::{Composed, Rendering, Syntax, TextKind};

use super::draft::{Draft, Edit, overlaps};
use super::syntax::Occurrence;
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

/// What changes a body before its commands and its spans, each looked at once those before it
/// find nothing more to change.
const PASSES: [fn(&Draft, &Scan) -> Vec<Edit>; 6] = [
    filtered_tags,
    tag_ends,
    coded_commands,
    brackets,
    destinations,
    escapes,
];

/// A body: first what decides where its code is, until nothing in it changes any more, then
/// its spans and what is left to neutralise.
pub(super) fn body(mut draft: Draft) -> Composed {
    let scan = loop {
        let scan = dialect::scan(&draft.text, TextKind::Body);
        let passes = PASSES.iter().map(|pass| pass(&draft, &scan));
        let mut edits = { passes }
            .find(|edits| !edits.is_empty())
            .unwrap_or_default();
        if edits.is_empty() && !codes_commands(&draft) {
            edits = inserted("\\", lines_starting("/", &draft, &scan));
        } else if edits.is_empty() {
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
    inserted(" ", lines_starting("/>", draft, scan))
}

/// Once GitLab ran a command, a space before each line that starts with `/` in code: what it
/// ran may be what is read as code here. The one change ever made inside code, which NEU-7
/// leaves alone otherwise (ENG-57).
fn coded_commands(draft: &Draft, scan: &Scan) -> Vec<Edit> {
    let coded = lines(draft)
        .filter(|at| draft.text[*at..].starts_with('/') && in_code(scan, *at))
        .filter(|_| draft.options.command_ran);
    inserted(" ", coded)
}

fn inserted(text: &str, at: impl Iterator<Item = usize>) -> Vec<Edit> {
    let edits = at.map(|at| Edit {
        range: at..at,
        replacement: text.into(),
    });
    edits.collect()
}

/// Where each line starts, but Strait's block lines.
fn lines(draft: &Draft) -> impl Iterator<Item = usize> {
    let ends = draft.text.match_indices('\n').map(|(at, _)| at + 1);
    let starts = std::iter::once(0).chain(ends);
    starts.filter(|at| !draft.in_block(*at))
}

fn in_code(scan: &Scan, at: usize) -> bool {
    scan.code.iter().any(|code| code.contains(&at))
}

/// Where each line that starts with `prefix` does, outside code and Strait's block lines.
fn lines_starting(prefix: &str, draft: &Draft, scan: &Scan) -> impl Iterator<Item = usize> {
    lines(draft).filter(move |at| draft.text[*at..].starts_with(prefix) && !in_code(scan, *at))
}

/// Whether a line GitLab may run is written as code, and not with a backslash before its `/`:
/// where nothing proves the backslash (NEU-10), or once one ran all the same (ENG-57).
fn codes_commands(draft: &Draft) -> bool {
    !draft.backslashes(&[Syntax::QuickAction]) || draft.options.command_ran
}

/// One bracket of each `[[` that GitLab would start a wiki link at and that isn't text to
/// neutralise whole: one of the two starts a link, or something else than text is inside.
/// Escaped, the one that is text reads the same.
fn brackets(draft: &Draft, scan: &Scan) -> Vec<Edit> {
    let text = draft.text.as_str();
    if !text.contains("[[") {
        return Vec::new();
    }
    let mut neutralised = Vec::new();
    for run in linkable(scan) {
        for found in draft.occurrences(run) {
            match backslashed(draft, run, &found) {
                Some(sigils) => {
                    neutralised.extend(sigils.iter().map(|at| run.source(*at..*at + 1)));
                }
                None => neutralised.push(run.source(found.range)),
            }
        }
    }
    // The brackets that are text, and whether each is written as it is, in text order.
    let mut read: Vec<(usize, char, bool)> = Vec::new();
    for run in scan.runs.iter().chain(&scan.others) {
        for (at, bracket) in run.text().match_indices(['[', ']']) {
            let range = run.source(at..at + 1);
            let written = run.context() == Context::Markdown && range.len() == 1;
            read.push((
                range.end - 1,
                bracket.chars().next().unwrap_or('['),
                written,
            ));
        }
    }
    read.sort_unstable();
    let is_text = |at: usize| read.binary_search_by_key(&at, |(at, ..)| *at).is_ok();
    let mut escaped = Vec::new();
    for paragraph in paragraphs(text) {
        let Some(last) = text[paragraph.clone()].rfind("]]") else {
            continue;
        };
        let closes = paragraph.start + last;
        let from = read.partition_point(|(at, ..)| *at < paragraph.start);
        for (index, (at, bracket, written)) in read.iter().enumerate().skip(from) {
            if *at >= closes {
                break;
            }
            if *bracket != '['
                || !written
                || draft.in_block(*at)
                || draft.in_span(&(*at..at + 1))
                || neutralised.iter().any(|range| range.contains(at))
            {
                continue;
            }
            if text[..*at].ends_with('[') && !is_text(at - 1) {
                // The one before starts a link, whose text keeps its brackets in pairs.
                escaped.push(*at);
                escaped.extend(closing(&read[index..]));
            } else if text[at + 1..].starts_with('[') && !in_link(scan, *at) {
                escaped.push(*at);
            }
        }
    }
    escaped.sort_unstable();
    escaped.dedup();
    inserted("\\", escaped.into_iter())
}

/// Where the bracket that `brackets` starts with closes.
fn closing(brackets: &[(usize, char, bool)]) -> Option<usize> {
    let mut depth = 0usize;
    let mut written = brackets.iter().filter(|(.., written)| *written);
    let closing = written.find(|(_, bracket, _)| {
        depth = match bracket {
            '[' => depth + 1,
            _ => depth.saturating_sub(1),
        };
        depth == 0
    });
    closing.map(|(at, ..)| *at)
}

/// Whether the text at `at` is a link's: GitLab reads no wiki link in one.
fn in_link(scan: &Scan, at: usize) -> bool {
    let mut linkable = linkable(scan);
    !linkable.any(|run| run.source(0..run.text().len()).contains(&at))
}

/// The destination of each link that GitLab would take for a reference, or for a mention, as
/// the same address written another way.
fn destinations(draft: &Draft, scan: &Scan) -> Vec<Edit> {
    let reader = draft.reader();
    let found = scan.destinations.iter();
    let found =
        found.filter(|found| !draft.in_block(found.start) && reader.is_reference(&found.url));
    let edits = found.map(|found| Edit {
        range: found.start..found.start,
        replacement: match found.url.as_bytes()[0] {
            b'#' => "?",
            b'/' => "/.",
            _ => "./",
        }
        .into(),
    });
    edits.collect()
}

/// The characters of `found` to write a backslash before, where one unlinks it: Markdown is
/// read there, and it is proven for all that is found there (NEU-8, NEU-17).
fn backslashed<'a>(draft: &Draft, run: &Run, found: &'a Occurrence) -> Option<&'a [usize]> {
    let read = run.context() == Context::Markdown;
    let sigils = found.sigils.as_deref().filter(|_| read);
    sigils.filter(|_| draft.backslashes(&found.syntaxes))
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

/// The spans formatted, and the mentions and references of the rest of the text neutralised.
fn links(draft: &mut Draft, scan: &Scan) -> Vec<Edit> {
    let text = draft.text.as_str();
    let spans = draft.spans.iter().map(|(range, _)| range.clone());
    let spans: Vec<_> = spans.collect();
    let mut edits = Vec::new();
    let mut found: Vec<(Range<usize>, Context, String, Vec<Syntax>)> = Vec::new();
    for run in linkable(scan) {
        for occurrence in draft.occurrences(run) {
            let range = run.source(occurrence.range.clone());
            if draft.blocks.iter().any(|block| overlaps(block, &range)) {
                continue;
            }
            if let Some(sigils) = backslashed(draft, run, &occurrence) {
                edits.extend(sigils.iter().map(|at| Edit {
                    range: run.source(*at..*at + 1),
                    replacement: format!("\\{}", &run.text()[*at..*at + 1]),
                }));
                continue;
            }
            let content = run.text()[occurrence.range].replace('\n', " ");
            found.push((range, run.context(), content, occurrence.syntaxes));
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
    // A backslash before a letter is text: before what is written there, it would escape it.
    let kept = |range: &Range<usize>, context: Context, written: String| {
        let before = &text[..range.start];
        let slashes = before.len() - before.trim_end_matches('\\').len();
        let escapes = context == Context::Markdown && slashes % 2 == 1;
        if escapes && written.starts_with(|c: char| c.is_ascii_punctuation()) {
            format!("\\{written}")
        } else {
            written
        }
    };
    for (range, context, content, syntaxes) in found {
        let replacement = kept(&range, context, code(&content, context, joins(&range)));
        draft
            .degraded
            .extend(syntaxes.into_iter().map(|syntax| (range.start, syntax)));
        edits.push(Edit { range, replacement });
    }
    for (range, rendering) in &draft.spans {
        let context = scan.context_at(range.start);
        // After a `!` a link would be an image, and after a `]` the address of another.
        let markdown = context == Context::Markdown && !text[..range.start].ends_with(['!', ']']);
        let (replacement, syntaxes) = format(draft, rendering, context, markdown, joins(range));
        draft
            .degraded
            .extend(syntaxes.into_iter().map(|syntax| (range.start, syntax)));
        edits.push(Edit {
            range: range.clone(),
            replacement: kept(range, context, replacement),
        });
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
    if codes_commands(draft) {
        for line in commands(draft, scan) {
            backticks[of(line.start)] = true;
        }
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
    draft: &Draft,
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
            let found = draft.reader().occurrences(text);
            let mut each = found.iter();
            let escaped = context == Context::Markdown
                && each.all(|found| draft.backslashes(&found.syntaxes));
            let sigils = found.iter().map(|found| found.sigils.clone());
            let sigils: Option<Vec<_>> = sigils.collect();
            let sigils = sigils.filter(|_| escaped || found.is_empty());
            let Some(sigils) = sigils else {
                let syntaxes = found.into_iter().flat_map(|found| found.syntaxes);
                return (code(text, context, joins), syntaxes.collect());
            };
            match context {
                Context::Html => dialect::escape_html(text),
                Context::Markdown | Context::Title => escape_markdown(text, &sigils.concat()),
            }
        }
        Rendering::Link { text, url } if markdown => {
            let target = url.replace('(', "%28").replace(')', "%29");
            format!("[{}]({target})", escape_markdown(text, &[]))
        }
        Rendering::Link { text, url } => link(text, url),
        // GitLab links no address in raw HTML, and would read a mention in this one.
        Rendering::Url { url }
            if context == Context::Html && !draft.reader().syntaxes(url).is_empty() =>
        {
            link(url, url)
        }
        plain => native(plain),
    };
    (formatted, Vec::new())
}

/// `content` as inline code (NEU-14). It is raw `<code>` where Markdown isn't read, where a
/// backtick next to it would join its fence, and where a `|` would split a table's cell. Where
/// Markdown is read, GitLab reads it in raw `<code>` too: what would start some is an entity.
fn code(content: &str, context: Context, joins: bool) -> String {
    if context == Context::Html {
        return dialect::html_code(content);
    }
    if !joins && !content.contains('|') {
        return dialect::inline_code(content);
    }
    let mut code = String::new();
    for c in dialect::html_code(content).chars() {
        match c {
            '\\' | '`' | '*' | '_' | '[' | ']' | '~' | '$' => {
                code.push_str(&format!("&#{};", u32::from(c)));
            }
            c => code.push(c),
        }
    }
    code
}

/// Text as Markdown that reads as the text, the characters at `sigils` escaped too.
fn escape_markdown(text: &str, sigils: &[usize]) -> String {
    let mut escaped = String::with_capacity(text.len());
    for (at, c) in text.char_indices() {
        if "\\`*_[]<>&!~$".contains(c) || sigils.contains(&at) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}
