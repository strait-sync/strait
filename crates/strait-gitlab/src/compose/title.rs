// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A title, in which GitLab reads no Markdown but code (NEU-9).

use std::ops::Range;

use strait_sdk::protocol::{Composed, Fallback, Rendering, Technique};

use super::draft::{Draft, overlaps};
use super::syntax::{Occurrence, occurrences_between, syntaxes};
use super::{native, title_as_stored};

/// A title: its spans written, then what GitLab would link or notify in it as inline code
/// (NEU-9). A span the engine gave as text or as a link takes it whole.
pub(super) fn title(draft: &Draft) -> Composed {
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
