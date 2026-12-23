// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What GitLab would link or notify in a text node (NEU-5): the patterns of its reference
//! filters, read from 19.6, and those of its Enterprise Edition after its documentation.
//!
//! Each is taken a little wider than GitLab's, never narrower: what is neutralised and would
//! have been no link reads the same, and a link missed is one to the wrong object.

use std::ops::Range;

use strait_sdk::protocol::{Rendering, Syntax, TextKind};

/// The longest name read of a label, a milestone or what a bracket form names, in bytes.
/// GitLab takes none longer.
const NAME: usize = 1024;

/// The bracket forms, `[name:…]`, with what each links.
const BRACKETS: [(&str, Syntax); 8] = [
    ("[issue:", Syntax::Number),
    ("[work_item:", Syntax::Number),
    ("[epic:", Syntax::Epic),
    ("[vulnerability:", Syntax::Vulnerability),
    ("[feature_flag:", Syntax::FeatureFlag),
    ("[wiki_page:", Syntax::WikiLink),
    ("[cadence:", Syntax::Iteration),
    ("[contact:", Syntax::Contact),
];

const ITERATION: &str = "*iteration:";

/// Text GitLab would link or notify, in a text node: a mention or a reference, or several
/// with nothing between them.
pub(super) struct Occurrence {
    pub(super) range: Range<usize>,
    pub(super) syntaxes: Vec<Syntax>,
    /// The characters a backslash before unlinks it (NEU-8), or none where only code does.
    pub(super) sigils: Option<Vec<usize>>,
}

/// What a text node holds that isn't the source's text: a resolved span, as it is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kept {
    Reference,
    Commit,
    Other,
}

impl Kept {
    pub(super) fn of(rendering: &Rendering) -> Kept {
        match rendering {
            Rendering::Reference { .. } => Kept::Reference,
            Rendering::Commit { .. } => Kept::Commit,
            _ => Kept::Other,
        }
    }
}

/// Looks for what GitLab links in a body or in a title, where it links no label, milestone,
/// project or wiki link, on a project that may have an external tracker.
#[derive(Debug, Clone, Copy)]
pub(super) struct Reader {
    pub(super) kind: TextKind,
    pub(super) tracker: bool,
}

/// One syntax found: where it is, and the character to escape.
struct Token {
    range: Range<usize>,
    syntax: Syntax,
    sigil: Option<usize>,
}

impl Reader {
    pub(super) fn syntaxes(self, text: &str) -> Vec<Syntax> {
        let found = self.occurrences(text).into_iter();
        found.flat_map(|found| found.syntaxes).collect()
    }

    /// Whether GitLab takes the whole of a link's destination for a reference or a mention,
    /// after its project's path or not.
    pub(super) fn is_reference(self, url: &str) -> bool {
        let url = percent_decoded(url);
        let url = url.trim();
        // No project's path has one, nor an address on another host.
        if url.starts_with("//") || url.split('/').any(|segment| segment == ".") {
            return false;
        }
        let in_path = |before: &str| before.bytes().all(|byte| path(byte) || byte == b'/');
        self.occurrences(url).last().is_some_and(|found| {
            let after = &url[found.range.end..];
            let before = &url[..found.range.start];
            // A login follows no path.
            let alone = before.is_empty() || found.syntaxes != [Syntax::Mention];
            matches!(after, "" | "+" | "+s") && in_path(before) && alone
        })
    }

    /// The occurrences of what is left of a text node between the spans `kept`, in order: a
    /// span's link leaves what follows it in a text node of its own, but one GitLab makes of
    /// the span's text takes in what is right next to it.
    pub(super) fn occurrences_between(
        self,
        text: &str,
        kept: impl IntoIterator<Item = (Range<usize>, Kept)>,
    ) -> Vec<Occurrence> {
        let mut found = Vec::new();
        let (mut at, mut before) = (0, None);
        let end = (text.len()..text.len(), Kept::Other);
        for (kept, kind) in kept.into_iter().chain(std::iter::once(end)) {
            let between = &text[at..kept.start];
            let mut inside = self.occurrences(between);
            if let Some((range, syntax)) = joined(between, before, kind) {
                inside.retain(|found| {
                    found.range.start >= range.end || found.range.end <= range.start
                });
                inside.push(Occurrence {
                    range,
                    syntaxes: vec![syntax],
                    sigils: None,
                });
                inside.sort_by_key(|found| found.range.start);
            }
            for mut occurrence in inside {
                occurrence.range = at + occurrence.range.start..at + occurrence.range.end;
                for sigil in occurrence.sigils.iter_mut().flatten() {
                    *sigil += at;
                }
                found.push(occurrence);
            }
            (at, before) = (kept.end, Some(kind));
        }
        found
    }

    /// The occurrences of a text node. One that starts inside another, or right after it,
    /// goes with it: unlinked, the first would leave the second in a text node of its own.
    pub(super) fn occurrences(self, text: &str) -> Vec<Occurrence> {
        let mut found: Vec<Occurrence> = Vec::new();
        // Where the last wiki link of the text may end.
        let wiki = text.rfind("]]").filter(|_| self.kind == TextKind::Body);
        for (at, _) in text.char_indices() {
            let taken = found.last().map_or(0, |last| last.range.end);
            for token in self.tokens(text, at, taken, wiki).into_iter().flatten() {
                match found
                    .last_mut()
                    .filter(|last| token.range.start <= last.range.end)
                {
                    Some(last) => {
                        if token.range.end > last.range.end {
                            last.range.end = token.range.end;
                            last.syntaxes.push(token.syntax);
                        }
                        match (&mut last.sigils, token.sigil) {
                            (Some(sigils), Some(sigil)) => sigils.push(sigil),
                            (sigils, _) => *sigils = None,
                        }
                    }
                    None => found.push(Occurrence {
                        range: token.range,
                        syntaxes: vec![token.syntax],
                        sigils: token.sigil.map(|sigil| vec![sigil]),
                    }),
                }
            }
        }
        found
    }

    /// What GitLab links from `at` on: what a sigil or a bracket starts, what a word does,
    /// and a project by its path. `taken` is where the occurrence before ends.
    fn tokens(
        self,
        text: &str,
        at: usize,
        taken: usize,
        wiki: Option<usize>,
    ) -> [Option<Token>; 3] {
        let bytes = text.as_bytes();
        let rest = &text[at..];
        let before = at.checked_sub(1).map(|before| bytes[before]);
        let token = |length: usize, syntax, sigil: Option<usize>| {
            Some(Token {
                range: at..at + length,
                syntax,
                sigil: sigil.map(|sigil| at + sigil),
            })
        };
        // A sigil, then what it takes.
        let after =
            |length: usize, syntax| (length > 0).then(|| token(1 + length, syntax, Some(0)))?;
        let sigil = match bytes[at] {
            // Its commit links without the project before it, once the `@` is escaped.
            b'@' if before.is_some_and(path) && ended(&rest[1..], hex(&rest[1..])) => {
                token(1 + hex(&rest[1..]), Syntax::CrossCommit, None)
            }
            b'@' if taken == at || !before.is_some_and(word) => {
                after(login(&rest[1..]), Syntax::Mention)
            }
            b'#' => after(whole_number(&rest[1..]), Syntax::Number),
            b'!' => after(digits(&rest[1..]), Syntax::Pull),
            b'$' => after(amount(&rest[1..]), Syntax::Snippet),
            b'&' => after(digits(&rest[1..]), Syntax::Epic),
            b'^' => rest
                .strip_prefix("^alert#")
                .map(digits)
                .filter(|length| *length > 0)
                .and_then(|length| token("^alert#".len() + length, Syntax::Alert, Some(0))),
            b'~' if self.kind == TextKind::Body => after(label(&rest[1..]), Syntax::Label),
            b'%' if self.kind == TextKind::Body => after(milestone(&rest[1..]), Syntax::Milestone),
            b'[' if rest.starts_with("[[") && wiki.is_some_and(|end| end > at + 1) => {
                // Inside another, it goes with it: only its bracket is left to escape.
                let length = if at < taken {
                    Some(1)
                } else {
                    rest[2..].find("]]").map(|end| 2 + end + 2)
                };
                length.and_then(|length| token(length, Syntax::WikiLink, Some(0)))
            }
            b'[' => BRACKETS.iter().find_map(|(name, syntax)| {
                let named = bracketed(rest.strip_prefix(name)?)?;
                token(name.len() + named, *syntax, Some(name.len() - 1))
            }),
            b'*' => rest
                .strip_prefix(ITERATION)
                .map(iteration)
                .filter(|length| *length > 0)
                .and_then(|length| {
                    let colon = ITERATION.len() - 1;
                    token(ITERATION.len() + length, Syntax::Iteration, Some(colon))
                }),
            b'G' => rest
                .strip_prefix("GL-")
                .map(whole_number)
                .filter(|length| *length > 0)
                .and_then(|length| token("GL-".len() + length, Syntax::Number, None)),
            _ => None,
        };
        let starts_word =
            at == taken || !text[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_');
        let external = (self.tracker && starts_word && !rest.starts_with("GL-"))
            .then(|| external(rest))
            .flatten()
            .and_then(|length| token(length, Syntax::ExternalReference, None));
        // Two SHAs make a range in the middle of a word too.
        let starts_sha = at == taken || !before.is_some_and(|byte| byte.is_ascii_hexdigit());
        let range = starts_sha
            .then(|| commit_range(rest))
            .flatten()
            .and_then(|length| token(length, Syntax::CommitRange, None));
        let in_path = |byte| path(byte) || byte == b'/';
        let project =
            (self.kind == TextKind::Body && in_path(bytes[at]) && !before.is_some_and(in_path))
                .then(|| project(rest))
                .flatten()
                .and_then(|length| token(length, Syntax::Project, None));
        [sigil, external.or(range), project]
    }
}

/// What GitLab would make one reference of, in `between`, the text of a node from a span
/// `before` it to one `after`: the `+` right after a reference, which shows its title too,
/// and the dots between two commits.
fn joined(between: &str, before: Option<Kept>, after: Kept) -> Option<(Range<usize>, Syntax)> {
    if before == Some(Kept::Reference) && between.starts_with('+') {
        return Some((0..1, Syntax::Number));
    }
    let dots = run(between, |byte| byte == b'.');
    if before == Some(Kept::Commit) && matches!(dots, 2 | 3) {
        let rest = &between[dots..];
        if rest.is_empty() && after == Kept::Commit {
            return Some((0..dots, Syntax::CommitRange));
        }
        if hex(rest) > 0 {
            return Some((0..dots + hex(rest), Syntax::CommitRange));
        }
    }
    if after == Kept::Commit {
        let sha = between.trim_end_matches('.');
        let start = sha.len() - run_back(sha, |byte| byte.is_ascii_hexdigit());
        if matches!(between.len() - sha.len(), 2 | 3) && hex(&sha[start..]) > 0 {
            return Some((start..between.len(), Syntax::CommitRange));
        }
    }
    None
}

fn word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// A character of a project's or a group's path.
fn path(byte: u8) -> bool {
    word(byte) || matches!(byte, b'.' | b'-')
}

/// How many bytes `text` starts with that `taken` takes, all of them ASCII.
fn run(text: &str, taken: impl Fn(u8) -> bool) -> usize {
    text.bytes().take_while(|byte| taken(*byte)).count()
}

fn run_back(text: &str, taken: impl Fn(u8) -> bool) -> usize {
    text.bytes().rev().take_while(|byte| taken(*byte)).count()
}

fn digits(text: &str) -> usize {
    run(text, |byte| byte.is_ascii_digit())
}

/// Whether the first `length` bytes of `text` end a word, or are left ending one: `GL-N` is
/// neutralised in the middle of a word too.
fn ended(text: &str, length: usize) -> bool {
    let rest = &text[length..];
    length > 0 && (rest.starts_with("GL-") || !rest.bytes().next().is_some_and(word))
}

/// The digits of a number that ends a word: `#1a` is no reference.
fn whole_number(text: &str) -> usize {
    let length = digits(text);
    if ended(text, length) { length } else { 0 }
}

/// A number with its decimals and its thousands: GitLab links the digits it starts with,
/// and the rest reads as part of them.
fn amount(text: &str) -> usize {
    let mut end = digits(text);
    while end > 0 && text[end..].starts_with(['.', ',']) {
        match digits(&text[end + 1..]) {
            0 => break,
            more => end += 1 + more,
        }
    }
    end
}

/// A SHA, of 7 hexadecimal digits at least.
fn hex(text: &str) -> usize {
    let length = run(text, |byte| byte.is_ascii_hexdigit());
    if length < 7 { 0 } else { length }
}

/// The name a mention takes, a group's with its subgroups.
fn login(text: &str) -> usize {
    let name = &text[..run(text, |byte| path(byte) || byte == b'/')];
    name.trim_end_matches(['.', '/']).len()
}

/// A name between quotes, the quotes included.
fn quoted(text: &str) -> Option<usize> {
    let inside = text.strip_prefix('"')?;
    let end = inside.find('"').filter(|end| *end > 0)?;
    Some(1 + end + 1)
}

/// A label's name, its scope included, or its id. GitLab takes any first character between
/// quotes, one more quote too: `~""bug"` is `bug`.
fn label(text: &str) -> usize {
    let doubled = text.starts_with("\"\"").then(|| quoted(&text[1..]));
    if let Some(length) = doubled.flatten() {
        return 1 + length;
    }
    if let Some(length) = quoted(text) {
        return length;
    }
    let part = |text: &str| {
        run(text, |byte| {
            word(byte) || matches!(byte, b'-' | b'?' | b'.' | b'&')
        })
    };
    let mut end = part(text);
    while end > 0 {
        let colons = run(&text[end..], |byte| byte == b':');
        match (colons, part(&text[end + colons..])) {
            (1 | 2, more @ 1..) => end += colons + more,
            _ => break,
        }
    }
    text[..end].trim_end_matches(['.', '?']).len()
}

/// A milestone's title, up to the last character of its last word, or its number.
fn milestone(text: &str) -> usize {
    if let Some(length) = quoted(text) {
        return length;
    }
    let mut end = 0;
    for (at, c) in text.char_indices() {
        if c.is_whitespace() || matches!(c, '"' | '<') || at > NAME {
            break;
        }
        if c.is_alphanumeric() || c == '_' {
            end = at + c.len_utf8();
        }
    }
    end
}

/// What follows the `:` of a bracket form, its `]` included. Where its end is too far to be
/// one, only what is before it goes.
fn bracketed(text: &str) -> Option<usize> {
    if text.starts_with([']', ' ', '\t', '\n']) || text.is_empty() {
        return None;
    }
    if let Some(length) = quoted(text)
        && text[length..].starts_with(']')
    {
        return Some(length + 1);
    }
    let mut end = None;
    for (at, c) in text.char_indices() {
        if c.is_whitespace() {
            break;
        }
        if at > NAME {
            return end.or(Some(0));
        }
        if c == ']' {
            end = Some(at + 1);
        }
    }
    end
}

/// An iteration's name or number.
fn iteration(text: &str) -> usize {
    quoted(text).unwrap_or_else(|| run(text, |byte| word(byte) || byte == b'-'))
}

/// `sha...sha`.
fn commit_range(text: &str) -> Option<usize> {
    let from = Some(hex(text)).filter(|length| *length > 0)?;
    let dots = run(&text[from..], |byte| byte == b'.');
    let to = Some(hex(&text[from + dots..])).filter(|length| *length > 0)?;
    matches!(dots, 2 | 3).then_some(from + dots + to)
}

/// An external tracker's `ABC-N`.
fn external(text: &str) -> Option<usize> {
    if !text.starts_with(|c: char| c.is_ascii_uppercase()) {
        return None;
    }
    let key = run(text, |byte| {
        byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'
    });
    let number = whole_number(text[key..].strip_prefix('-')?);
    (number > 0).then_some(key + 1 + number)
}

/// `namespace/project>`. GitLab links a project by its name alone in no text.
fn project(text: &str) -> Option<usize> {
    let length = run(text, |byte| path(byte) || byte == b'/');
    let named = text[..length].trim_start_matches('/');
    (text[length..].starts_with('>') && named.contains('/') && !named.ends_with('/'))
        .then_some(length + 1)
}

/// `url` with its percent-encoded characters decoded, as GitLab reads a destination.
fn percent_decoded(url: &str) -> String {
    let bytes = url.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let code = (bytes[at] == b'%')
            .then(|| url.get(at + 1..at + 3))
            .flatten()
            .filter(|code| code.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .and_then(|code| u8::from_str_radix(code, 16).ok());
        decoded.push(code.unwrap_or(bytes[at]));
        at += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&decoded).into_owned()
}
