// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A text being composed, checked, with the ranges that follow each change to it.

use std::ops::Range;

use strait_sdk::dialect::Run;
use strait_sdk::protocol::{
    ComposeText, Composed, Fallback, Outcome, Rendering, Syntax, Technique, TextKind,
};

use super::Options;
use super::syntax::{Kept, Occurrence, Reader};

/// A text being composed: its spans and its block lines follow each change to it.
pub(super) struct Draft<'a> {
    pub(super) options: Options<'a>,
    kind: TextKind,
    pub(super) text: String,
    pub(super) spans: Vec<(Range<usize>, &'a Rendering)>,
    pub(super) blocks: Vec<Range<usize>>,
    pub(super) degraded: Vec<(usize, Syntax)>,
}

/// The text written in place of a range.
pub(super) struct Edit {
    pub(super) range: Range<usize>,
    pub(super) replacement: String,
}

impl<'a> Draft<'a> {
    /// The text and its ranges, checked: inside the text, on character boundaries, in order,
    /// and none overlapping another.
    pub(super) fn new(text: &'a ComposeText, options: Options<'a>) -> Result<Self, Outcome> {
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
            options,
            kind: text.kind,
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
    pub(super) fn apply(&mut self, mut edits: Vec<Edit>) {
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

    /// What looks for GitLab's syntax in it.
    pub(super) fn reader(&self) -> Reader {
        Reader {
            kind: self.kind,
            tracker: self.options.external_tracker,
        }
    }

    /// The occurrences of a text node, outside its spans.
    pub(super) fn occurrences(&self, run: &Run) -> Vec<Occurrence> {
        let text = run.text();
        let mut kept: Vec<(Range<usize>, usize)> = Vec::new();
        for (at, c) in text.char_indices() {
            let range = at..at + c.len_utf8();
            let Some(span) = self.span_over(&run.source(range.clone())) else {
                continue;
            };
            match kept.last_mut().filter(|(_, last)| *last == span) {
                Some((last, _)) => last.end = range.end,
                None => kept.push((range, span)),
            }
        }
        let kept = kept.into_iter();
        let kept = kept.map(|(range, span)| (range, Kept::of(self.spans[span].1)));
        self.reader().occurrences_between(text, kept)
    }

    /// Which span holds some of `range`.
    fn span_over(&self, range: &Range<usize>) -> Option<usize> {
        let next = self
            .spans
            .partition_point(|(span, _)| span.end <= range.start);
        let (span, _) = self.spans.get(next)?;
        overlaps(span, range).then_some(next)
    }

    /// Whether a span holds some of `range`.
    pub(super) fn in_span(&self, range: &Range<usize>) -> bool {
        self.span_over(range).is_some()
    }

    /// Whether a backslash is proven to unlink each of `syntaxes` in a body (NEU-8).
    pub(super) fn backslashes(&self, syntaxes: &[Syntax]) -> bool {
        let techniques = self.options.techniques;
        let mut syntaxes = syntaxes.iter();
        syntaxes.all(|syntax| techniques.holds(*syntax, TextKind::Body, Technique::Backslash))
    }

    pub(super) fn in_block(&self, offset: usize) -> bool {
        self.blocks.iter().any(|block| block.contains(&offset))
    }

    pub(super) fn composed(mut self) -> Composed {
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

pub(super) fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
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
