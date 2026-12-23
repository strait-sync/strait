// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What GitLab would link or notify in a text node (NEU-5).

use std::ops::Range;

use strait_sdk::protocol::Syntax;

/// Text GitLab would link or notify, in a text node: a mention or a reference, or several
/// with nothing between them.
pub(super) struct Occurrence {
    pub(super) range: Range<usize>,
    pub(super) syntaxes: Vec<Syntax>,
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
pub(super) fn occurrences_between(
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

pub(super) fn syntaxes(text: &str) -> Vec<Syntax> {
    let found = occurrences(text).into_iter();
    found.flat_map(|found| found.syntaxes).collect()
}
