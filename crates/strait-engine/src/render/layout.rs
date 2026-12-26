// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A replica body's layout: Strait's blocks around the source text (ENG-45).
//!
//! The header block comes first; then the source text after a blank line, or, for a
//! minimized comment, the collapse around it; then the reactions footer, when there is at
//! least one reaction. Each block's markers are block lines, as are the collapse's own HTML
//! and fence lines, which `compose` copies as they are (ENG-51). When `parse` reports the
//! source text isn't closed, nothing may follow it that it could swallow: the reactions line
//! moves to the end of the header block, and a minimized comment's text goes inside the
//! collapse as a fenced code block (ENG-46).

use strait_sdk::model::Reaction;
use strait_sdk::protocol::{ByteRange, ComposeText, Rendering, ResolvedSpan, TextKind};

use super::Resolved;

pub(super) const HEADER_OPENING: &str = "<!-- strait:attribution -->";
const MINIMIZED_OPENING: &str = "<!-- strait:minimized -->";
const REACTIONS_OPENING: &str = "<!-- strait:reactions -->";
pub(super) const BLOCK_CLOSING: &str = "<!-- /strait -->";

/// What stands in the text for a span: `compose` replaces it whole, so it is fixed, never a
/// value from the source that the destination's scan could read as Markdown.
const PLACEHOLDER: &str = "x";

/// A piece of a header or footer line: fixed text, or a value the destination formats.
pub(super) enum Part {
    Fixed(String),
    Span(Rendering),
}

pub(super) fn fixed(text: impl Into<String>) -> Part {
    Part::Fixed(text.into())
}

pub(super) fn text_span(text: impl Into<String>) -> Part {
    // A line of a block is one line: a value from the source never breaks it.
    let text: String = text.into();
    Part::Span(Rendering::Text {
        text: text.replace(['\r', '\n'], " "),
    })
}

/// The source text a body carries after its header block, and what goes around it.
pub(super) struct After<'a> {
    /// The source text; empty when the object has none.
    pub(super) text: &'a str,
    /// What `parse` found in it, resolved, its spans at their offsets in it.
    pub(super) resolved: Option<&'a Resolved>,
    /// A minimized comment's reason, in the model's words (ADR 0014).
    pub(super) minimized: Option<&'a str>,
    pub(super) reactions: &'a [Reaction],
}

/// A body as it is laid out: its text, the spans the destination formats, and its block
/// lines.
pub(super) struct Layout {
    text: String,
    spans: Vec<ResolvedSpan>,
    blocks: Vec<ByteRange>,
}

/// A body laid out for `compose`, and whether its collapse holds the source text as a fenced
/// code block, a loss recorded as degraded for the object (ENG-46).
pub(super) struct LaidOut {
    pub(super) body: ComposeText,
    pub(super) fenced: bool,
}

impl Layout {
    /// A body's start: the header block's opening marker and the origin marker (ENG-50).
    pub(super) fn open(origin_marker: &str) -> Layout {
        let mut layout = Layout {
            text: String::new(),
            spans: Vec::new(),
            blocks: Vec::new(),
        };
        layout.block_line(HEADER_OPENING);
        layout.block_line(origin_marker);
        layout
    }

    fn block_line(&mut self, line: &str) {
        let start = self.text.len() as u64;
        self.text.push_str(line);
        self.blocks.push(ByteRange {
            start,
            end: self.text.len() as u64,
        });
        self.text.push('\n');
    }

    /// A line made of items joined by ` · `, if it has any (ENG-45).
    pub(super) fn line(&mut self, items: Vec<Vec<Part>>) {
        if items.is_empty() {
            return;
        }
        for (index, item) in items.into_iter().enumerate() {
            if index > 0 {
                self.text.push_str(" · ");
            }
            for part in item {
                match part {
                    Part::Fixed(text) => self.text.push_str(&text),
                    Part::Span(rendering) => {
                        let start = self.text.len() as u64;
                        self.text.push_str(PLACEHOLDER);
                        self.spans.push(ResolvedSpan {
                            start,
                            end: self.text.len() as u64,
                            rendering,
                        });
                    }
                }
            }
        }
        self.text.push('\n');
    }

    /// The source text, its spans resolved and shifted to where it starts.
    fn source(&mut self, text: &str, spans: Vec<ResolvedSpan>) {
        let shift = self.text.len() as u64;
        self.spans
            .extend(spans.into_iter().map(|span| ResolvedSpan {
                start: span.start + shift,
                end: span.end + shift,
                ..span
            }));
        self.text.push_str(text);
    }

    /// Ends the line the text so far ends in, before a line that follows it.
    fn end_line(&mut self) {
        if !self.text.ends_with('\n') {
            self.text.push('\n');
        }
    }

    /// The header block's lines so far, alone: its opening marker, and no closing one.
    pub(super) fn header(self) -> ComposeText {
        ComposeText {
            kind: TextKind::Body,
            text: self.text,
            spans: self.spans,
            blocks: self.blocks,
        }
    }

    /// Closes the header block, lays out what follows it, and returns the body.
    pub(super) fn finish(mut self, after: After<'_>) -> LaidOut {
        // A text with nothing in it is closed; so is one `parse` wasn't asked about.
        let closed = after.text.is_empty() || after.resolved.is_none_or(|found| found.closed);
        let resolved = || {
            after
                .resolved
                .map_or_else(Vec::new, |found| found.spans.clone())
        };
        if !closed {
            self.line(reactions(after.reactions));
        }
        self.block_line(BLOCK_CLOSING);
        let mut fenced = false;
        match after.minimized {
            Some(reason) => {
                self.block_line(MINIMIZED_OPENING);
                self.block_line(&summary(reason));
                if !after.text.is_empty() {
                    // The blank line after `<summary>` makes the text render as Markdown.
                    self.text.push('\n');
                    if closed {
                        self.source(after.text, resolved());
                    } else {
                        // Nothing inside a fence is parsed, so the collapse holds by
                        // construction (ADR 0014).
                        let fence = fence(after.text);
                        self.block_line(&fence);
                        self.source(after.text, Vec::new());
                        self.end_line();
                        self.block_line(&fence);
                        fenced = true;
                    }
                    // A blank line ends whatever block the text ended in.
                    self.end_line();
                    self.text.push('\n');
                }
                self.block_line("</details>");
                self.block_line(BLOCK_CLOSING);
            }
            None if !after.text.is_empty() => {
                self.text.push('\n');
                self.source(after.text, resolved());
            }
            None => {}
        }
        if closed && !after.reactions.is_empty() {
            if after.minimized.is_none() && !after.text.is_empty() {
                // A blank line ends whatever block the text ended in.
                self.end_line();
                self.text.push('\n');
            }
            self.block_line(REACTIONS_OPENING);
            self.line(reactions(after.reactions));
            self.block_line(BLOCK_CLOSING);
        }
        LaidOut {
            body: ComposeText {
                kind: TextKind::Body,
                text: self.text,
                spans: self.spans,
                blocks: self.blocks,
            },
            fenced,
        }
    }
}

/// The reactions line: counts per emoji key in the source's order, `👍 3 · 🎉 1` (ENG-45).
/// An emoji key comes from the source, so it is a value the destination formats.
fn reactions(reactions: &[Reaction]) -> Vec<Vec<Part>> {
    reactions
        .iter()
        .map(|reaction| {
            vec![
                text_span(&reaction.emoji),
                fixed(format!(" {}", reaction.count)),
            ]
        })
        .collect()
}

/// The collapse's summary: "Hidden on the source as off-topic". Its line is a block line,
/// never formatted by the destination, so a reason the model doesn't know is HTML-escaped,
/// on one line; with no reason, the summary says it is hidden alone.
fn summary(reason: &str) -> String {
    let reason = match reason {
        "off_topic" => "off-topic".to_string(),
        "low_quality" => "low quality".to_string(),
        "spam" | "abuse" | "outdated" | "resolved" | "duplicate" => reason.to_string(),
        unknown => escape_html(&unknown.replace(['\r', '\n'], " ")),
    };
    if reason.is_empty() {
        "<details><summary>Hidden on the source</summary>".to_string()
    } else {
        format!("<details><summary>Hidden on the source as {reason}</summary>")
    }
}

fn escape_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            c => escaped.push(c),
        }
    }
    escaped
}

/// A code fence longer than any backtick run in the text, and at least three (ADR 0007's
/// technique): no line of the text can close it.
fn fence(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    "`".repeat((longest + 1).max(3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fence_is_longer_than_any_backtick_run_and_at_least_three() {
        assert_eq!(fence("plain"), "```");
        assert_eq!(fence("a ``` b ```` c"), "`````");
    }

    #[test]
    fn a_known_reason_reads_as_words_and_an_unknown_one_is_escaped_on_one_line() {
        assert_eq!(
            summary("off_topic"),
            "<details><summary>Hidden on the source as off-topic</summary>"
        );
        assert_eq!(
            summary("low_quality"),
            "<details><summary>Hidden on the source as low quality</summary>"
        );
        assert_eq!(
            summary("</summary>\n<!-- strait:x"),
            "<details><summary>Hidden on the source as &lt;/summary&gt; &lt;!-- strait:x\
             </summary>"
        );
        assert_eq!(
            summary(""),
            "<details><summary>Hidden on the source</summary>"
        );
    }
}
