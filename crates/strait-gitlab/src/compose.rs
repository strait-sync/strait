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
//! - It drops the tags of [`FILTERED`], and keeps their text, in which `<code>` is no element:
//!   their `<` is escaped.
//! - It reads `$…$` as math, code inside it included, and links in it. After a backtick that
//!   closes no code, it takes one code span of a length for code, and no other. Near
//!   neutralised text or code, such a `$` or backtick is escaped, which reads the same.
//! - In a title, a pair of single backticks is code, and nothing else is.
//!
//! Nothing inside code is touched (NEU-7), nor inside Strait's block lines (ENG-51).

use std::collections::HashSet;
use std::ops::Range;

use strait_sdk::dialect::{self, Autolinked, Context, Run, Scan};
use strait_sdk::protocol::{
    ComposeText, Composed, Fallback, Outcome, Rendering, RepositoryPath, Syntax, Technique,
    TextKind,
};

/// The elements whose tags GitLab drops and in which it reads no other element. GitHub shows
/// the tags of all but `select` as text (GitHub Flavored Markdown, "Disallowed Raw HTML").
const FILTERED: [&str; 10] = [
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

/// What GitLab strips at the end of a text, as Ruby's `strip` does.
const STRIPPED: [char; 7] = [' ', '\t', '\n', '\u{b}', '\u{c}', '\r', '\0'];

/// What `compose` makes of one text.
pub(crate) fn compose(text: &ComposeText) -> Result<Composed, Outcome> {
    let draft = Draft::new(text)?;
    Ok(match text.kind {
        TextKind::Title => title(&draft),
        TextKind::Body => body(draft),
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

/// A text being composed: its spans and its block lines follow each change to it.
struct Draft<'a> {
    text: String,
    spans: Vec<(Range<usize>, &'a Rendering)>,
    blocks: Vec<Range<usize>>,
    degraded: Vec<(usize, Syntax)>,
}

/// The text written in place of a range.
struct Edit {
    range: Range<usize>,
    replacement: String,
}

impl<'a> Draft<'a> {
    /// The text and its ranges, checked: inside the text, on character boundaries, in order,
    /// and none overlapping another.
    fn new(text: &'a ComposeText) -> Result<Self, Outcome> {
        let source = &text.text;
        let spans = text.spans.iter().map(|span| (span.start, span.end));
        let blocks = text.blocks.iter().map(|block| (block.start, block.end));
        let (spans, blocks) = (ranges(source, spans)?, ranges(source, blocks)?);
        let inside = |span: &Range<usize>| blocks.iter().any(|block| overlaps(span, block));
        if spans.iter().any(inside) {
            return Err(malformed("a span is inside a block line"));
        }
        let renderings = text.spans.iter().map(|span| &span.rendering);
        let mut draft = Draft {
            text: source.clone(),
            spans: spans.into_iter().zip(renderings).collect(),
            blocks,
            degraded: Vec::new(),
        };
        let returns = source.match_indices('\r').map(|(at, _)| Edit {
            range: at..at + 1,
            replacement: String::new(),
        });
        draft.apply(returns.collect());
        Ok(draft)
    }

    /// Makes `edits`, which overlap none of each other. A span one of them covers is gone,
    /// its text with it.
    fn apply(&mut self, mut edits: Vec<Edit>) {
        edits.sort_by_key(|edit| edit.range.start);
        self.spans.retain(|(span, _)| {
            let next = edits.partition_point(|edit| edit.range.end <= span.start);
            let mut over = edits[next..]
                .iter()
                .take_while(|edit| edit.range.start < span.end);
            over.all(|edit| within(&edit.range, span))
        });
        let mut text = String::with_capacity(self.text.len());
        // Where each edit ends, before and after.
        let mut ends = vec![(0, 0)];
        for edit in &edits {
            let (at, _) = ends[ends.len() - 1];
            text.push_str(&self.text[at..edit.range.start]);
            text.push_str(&edit.replacement);
            ends.push((edit.range.end, text.len()));
        }
        text.push_str(&self.text[ends[ends.len() - 1].0..]);
        let moved = |offset: usize| {
            let (before, after) = ends[ends.partition_point(|(end, _)| *end <= offset) - 1];
            after + (offset - before)
        };
        let spans = self.spans.iter_mut().map(|(range, _)| range);
        for range in spans.chain(&mut self.blocks) {
            *range = moved(range.start)..moved(range.end);
        }
        for (offset, _) in &mut self.degraded {
            *offset = moved(*offset);
        }
        self.text = text;
    }

    /// The occurrences of a text node, outside its spans.
    fn occurrences(&self, run: &Run) -> Vec<Occurrence> {
        let text = run.text();
        let chars = text.char_indices().map(|(at, c)| at..at + c.len_utf8());
        let held = chars.filter(|range| self.in_span(&run.source(range.clone())));
        occurrences_between(text, held)
    }

    /// Whether a span holds some of `range`.
    fn in_span(&self, range: &Range<usize>) -> bool {
        let next = self
            .spans
            .partition_point(|(span, _)| span.end <= range.start);
        self.spans
            .get(next)
            .is_some_and(|(span, _)| overlaps(span, range))
    }

    fn in_block(&self, offset: usize) -> bool {
        self.blocks.iter().any(|block| block.contains(&offset))
    }

    fn composed(mut self) -> Composed {
        self.degraded.sort_by_key(|(at, _)| *at);
        let degraded = self.degraded.iter().map(|(_, syntax)| Fallback {
            syntax: *syntax,
            technique: Technique::InlineCode,
        });
        Composed {
            degraded: degraded.collect(),
            text: self.text,
        }
    }
}

fn malformed(detail: &str) -> Outcome {
    Outcome::ProtocolError {
        detail: detail.into(),
    }
}

fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

/// Whether `inner` leaves something of `outer` out.
fn within(inner: &Range<usize>, outer: &Range<usize>) -> bool {
    outer.start <= inner.start && inner.end <= outer.end && inner != outer
}

fn ranges(
    text: &str,
    bounds: impl Iterator<Item = (u64, u64)>,
) -> Result<Vec<Range<usize>>, Outcome> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for (start, end) in bounds {
        let range = start as usize..end as usize;
        if text.get(range.clone()).is_none() {
            return Err(malformed("a range isn't one of the text"));
        }
        if ranges.last().is_some_and(|last| last.end > range.start) {
            return Err(malformed("a range overlaps or precedes the one before"));
        }
        ranges.push(range);
    }
    Ok(ranges)
}

/// Text GitLab would link or notify, in a text node: a mention or a reference, or several
/// with nothing between them.
struct Occurrence {
    range: Range<usize>,
    syntaxes: Vec<Syntax>,
}

/// The mentions, `#N` and `!N` of a text node, whatever is before them: GitLab links `#N`
/// after a project's name, and a mention after anything but an ASCII letter, digit or `_`.
fn occurrences(text: &str) -> Vec<Occurrence> {
    let bytes = text.as_bytes();
    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let run = |from: usize, taken: &dyn Fn(u8) -> bool| {
        let rest = bytes[from..].iter();
        from + rest.take_while(|byte| taken(**byte)).count()
    };
    let mut found: Vec<Occurrence> = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        // Written as code, an occurrence leaves what follows it in a text node of its own.
        let starts = found.last().map_or(0, |last| last.range.end) == at;
        let (end, syntax) = match bytes[at] {
            b'@' if starts || !word(bytes[at - 1]) => {
                let name = |byte| word(byte) || matches!(byte, b'.' | b'-' | b'/');
                let mut end = run(at + 1, &name);
                while end > at + 1 && matches!(bytes[end - 1], b'.' | b'/') {
                    end -= 1;
                }
                (end, Syntax::Mention)
            }
            b'#' => (run(at + 1, &|byte| byte.is_ascii_digit()), Syntax::Number),
            b'!' => (run(at + 1, &|byte| byte.is_ascii_digit()), Syntax::Pull),
            _ => {
                at += 1;
                continue;
            }
        };
        if end > at + 1 {
            match found.last_mut().filter(|last| last.range.end == at) {
                Some(last) => {
                    last.range.end = end;
                    last.syntaxes.push(syntax);
                }
                None => found.push(Occurrence {
                    range: at..end,
                    syntaxes: vec![syntax],
                }),
            }
        }
        at = end;
    }
    found
}

/// The occurrences of what is left of a text node between the ranges `kept`, in order: a
/// span's link leaves what follows it in a text node of its own.
fn occurrences_between(
    text: &str,
    kept: impl IntoIterator<Item = Range<usize>>,
) -> Vec<Occurrence> {
    let mut found = Vec::new();
    let mut at = 0;
    for kept in kept
        .into_iter()
        .chain(std::iter::once(text.len()..text.len()))
    {
        for mut occurrence in occurrences(&text[at..kept.start]) {
            occurrence.range = at + occurrence.range.start..at + occurrence.range.end;
            found.push(occurrence);
        }
        at = kept.end;
    }
    found
}

fn syntaxes(text: &str) -> Vec<Syntax> {
    let found = occurrences(text).into_iter();
    found.flat_map(|found| found.syntaxes).collect()
}

/// A body: first what decides where its code is, until nothing in it changes any more, then
/// its spans and what is left to neutralise.
fn body(mut draft: Draft) -> Composed {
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

/// A title: its spans written, then what GitLab would link or notify in it as inline code
/// (NEU-9). A span the engine gave as text or as a link takes it whole.
fn title(draft: &Draft) -> Composed {
    let source = &draft.text;
    let mut text = String::with_capacity(source.len());
    let mut found: Vec<Occurrence> = Vec::new();
    let mut kept: Vec<Range<usize>> = Vec::new();
    let mut at = 0;
    for (range, rendering) in &draft.spans {
        text.push_str(&source[at..range.start]);
        let start = text.len();
        text.push_str(&native(rendering));
        at = range.end;
        let range = start..text.len();
        if let Rendering::Text { text: shown } | Rendering::Link { text: shown, .. } = rendering {
            let syntaxes = syntaxes(shown);
            if !syntaxes.is_empty() {
                let range = range.clone();
                found.push(Occurrence { range, syntaxes });
            }
        }
        kept.push(range);
    }
    text.push_str(&source[at..]);
    found.extend(occurrences_between(&text, kept));
    found.sort_by_key(|found| found.range.start);

    let (pairs, lone) = title_code(&text);
    found.retain(|found| !pairs.iter().any(|pair| overlaps(pair, &found.range)));
    let mut composed = String::with_capacity(text.len());
    let mut at = 0;
    for Occurrence { range, .. } in &found {
        // The code that the lone backtick opens comes after.
        if lone.is_some_and(|lone| lone < range.start) {
            break;
        }
        // A backslash before the backtick would escape it: it goes inside.
        let start = at + text[at..range.start].trim_end_matches('\\').len();
        composed.push_str(&text[at..start]);
        composed.push('`');
        composed.push_str(&text[start..range.end]);
        composed.push('`');
        at = range.end;
    }
    // After a backtick that pairs with none, one more makes code of all there is up to it.
    if let (Some(lone), Some(last)) = (lone, found.last())
        && lone < last.range.start
    {
        composed.push_str(&text[at..last.range.end]);
        composed.push('`');
        at = last.range.end;
    }
    composed.push_str(&text[at..]);
    Composed {
        text: title_as_stored(&composed),
        degraded: found
            .into_iter()
            .flat_map(|found| found.syntaxes)
            .map(|syntax| Fallback {
                syntax,
                technique: Technique::InlineCode,
            })
            .collect(),
    }
}

/// The code of a title as GitLab reads it, each pair of backticks with what is between, and
/// the backtick left alone. A backslash escapes a backtick that would open one.
fn title_code(text: &str) -> (Vec<Range<usize>>, Option<usize>) {
    let mut pairs = Vec::new();
    let mut at = 0;
    while let Some(found) = text[at..].find(['`', '\\']) {
        let start = at + found;
        if text[start..].starts_with('\\') {
            let escaped = text[start + 1..].chars().next();
            at = start + 1 + escaped.map_or(0, char::len_utf8);
            continue;
        }
        let Some(length) = text[start + 1..].find('`') else {
            return (pairs, Some(start));
        };
        at = start + length + 2;
        pairs.push(start..at);
    }
    (pairs, None)
}
