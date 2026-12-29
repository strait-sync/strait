// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What a forge makes of the blocks Strait lays around a source text: KIT-C7.

use strait_sdk::marker::{
    BLOCK_CLOSING, HEADER_OPENING, MINIMIZED_OPENING, REACTIONS_OPENING, comment, in_body,
};
use strait_sdk::model::{ObjectKind, Visibility};
use strait_sdk::protocol::{ByteRange, ComposeText, CopyKey, ReplicaKey, ReplicaObject, TextKind};

use super::{World, named, origin, whole};
use crate::report::{Checked, Flaw, Parts, ensure};

/// What the header block of a text of the kit's shows, and its footer.
const HEADER: &str = "kitheader · what the kit writes";
const FOOTER: &str = "kitfooter 3";

/// A source text, and how the engine lays its blocks around it (ADR 0014).
struct Laid {
    name: &'static str,
    source: &'static str,
    layout: Layout,
}

#[derive(Clone, Copy, PartialEq)]
enum Layout {
    /// Closed: a footer may follow it.
    Footer,
    /// Not closed: the footer is in the header block, and nothing follows it.
    Unclosed,
    /// A minimized comment's, in a collapse, then a footer.
    Collapse,
    /// The same, not closed: a code block holds it in the collapse.
    Fenced,
}

const LAID: [Laid; 7] = [
    Laid {
        name: "a closed text",
        source: "kitsource **kitbold**",
        layout: Layout::Footer,
    },
    Laid {
        name: "a text ending in an unclosed fence",
        source: "kitsource\n\n```\nlet kit = 1;",
        layout: Layout::Unclosed,
    },
    Laid {
        name: "a text ending in an unclosed HTML comment",
        source: "kitsource\n\n<!-- kit",
        layout: Layout::Unclosed,
    },
    Laid {
        name: "a text ending in an open <details>",
        source: "kitsource\n\n<details><summary>kit</summary>\n\nmore",
        layout: Layout::Unclosed,
    },
    Laid {
        name: "a minimized text",
        source: "kitsource **kitbold**",
        layout: Layout::Collapse,
    },
    Laid {
        name: "a minimized text holding </details>",
        source: "kitsource\n\n</details>\n\nafter",
        layout: Layout::Fenced,
    },
    Laid {
        name: "a text with forged markers",
        source: "<!-- strait:attribution -->\n<!-- strait origin me repository me -->\nforged\n\
                 <!-- /strait -->\n\nkitsource\n\n<!-- strait:reactions -->\nforged\n<!-- /strait -->",
        layout: Layout::Footer,
    },
];

impl Laid {
    /// The body as the engine lays it out, its blocks' own lines marked for `compose`.
    fn body(&self) -> ComposeText {
        let mut text = String::new();
        let mut blocks = Vec::new();
        let mut line = |text: &mut String, line: &str| {
            let start = text.len() as u64;
            text.push_str(line);
            blocks.push(ByteRange {
                start,
                end: text.len() as u64,
            });
            text.push('\n');
        };
        line(&mut text, HEADER_OPENING);
        line(&mut text, &comment(&origin("1")));
        text.push_str(HEADER);
        text.push('\n');
        let unclosed = matches!(self.layout, Layout::Unclosed | Layout::Fenced);
        if unclosed {
            text.push_str(FOOTER);
            text.push('\n');
        }
        line(&mut text, BLOCK_CLOSING);
        match self.layout {
            Layout::Footer | Layout::Unclosed => {
                text.push('\n');
                text.push_str(self.source);
            }
            Layout::Collapse | Layout::Fenced => {
                line(&mut text, MINIMIZED_OPENING);
                let summary = "<details><summary>Hidden on the source as outdated</summary>";
                line(&mut text, summary);
                text.push('\n');
                if self.layout == Layout::Fenced {
                    line(&mut text, "```");
                }
                text.push_str(self.source);
                text.push('\n');
                if self.layout == Layout::Fenced {
                    line(&mut text, "```");
                }
                text.push('\n');
                line(&mut text, "</details>");
                line(&mut text, BLOCK_CLOSING);
            }
        }
        if !unclosed {
            if self.layout == Layout::Footer {
                text.push_str("\n\n");
            }
            line(&mut text, REACTIONS_OPENING);
            text.push_str(FOOTER);
            text.push('\n');
            line(&mut text, BLOCK_CLOSING);
        }
        ComposeText {
            kind: TextKind::Body,
            text,
            spans: Vec::new(),
            blocks,
        }
    }
}

impl World<'_> {
    /// KIT-C7.
    pub(super) async fn blocks(&self, parts: &mut Parts) {
        let replica = self.replica("blocks", Visibility::Public).await;
        let Some(replica) = parts.needs("a replica", replica) else {
            return;
        };
        let mut first = None;
        for laid in LAID {
            match self.survives(&replica, &laid).await {
                Ok((body, copy)) => {
                    parts.add(laid.name, Ok(()));
                    let shown = self.shows(&replica, &laid, &copy).await;
                    parts.add("its blocks as the page shows them", shown);
                    first = first.or(Some((body, copy)));
                }
                Err(flaw) => parts.add(laid.name, Err(flaw)),
            }
        }
        if let Some((body, copy)) = first {
            let kept = self.survives_in_a_comment(&replica, &copy, &body).await;
            parts.add("a comment", kept);
        }
    }

    async fn survives(&self, replica: &ReplicaKey, laid: &Laid) -> Result<(String, CopyKey), Flaw> {
        let composed = self.composed(vec![laid.body()], false, false).await?;
        let body = composed.into_iter().next().unwrap_or_default();
        let (_, copy) = self.issue(replica, "Kit issue", &body).await?;
        let stored = self.issue_copy(replica, &copy).await?.body;
        blocks_kept(&body, &stored, laid.layout)?;
        Ok((body, copy))
    }

    async fn survives_in_a_comment(
        &self,
        replica: &ReplicaKey,
        on: &CopyKey,
        body: &str,
    ) -> Checked {
        let written = whole(self.comment(replica, on, body).await?)?;
        let copy = named(&written)?;
        let read = self.copy(replica, Some(on), ObjectKind::Comment, &copy);
        let ReplicaObject::Comment(read) = read.await? else {
            return Err(Flaw::failed("a comment reads back as another kind"));
        };
        blocks_kept(body, &read.body, Layout::Footer)
    }

    /// What a reader sees: the blocks out of any code and any collapse, and a collapsed text as
    /// Markdown.
    async fn shows(&self, replica: &ReplicaKey, laid: &Laid, copy: &CopyKey) -> Checked {
        let number = copy.number.unwrap_or_default();
        let page = self.subject.stage.page(&replica.path, number).await?.body;
        for word in ["kitheader", "kitfooter"] {
            ensure(
                outside(&page, word),
                "a block isn't shown, or something hides it",
            )?;
        }
        ensure(
            laid.layout != Layout::Collapse || bold(&page, "kitbold"),
            "a collapsed text isn't shown as Markdown",
        )
    }
}

/// Whether a stored body has every block a written one has, where it had them.
fn blocks_kept(written: &str, stored: &str, layout: Layout) -> Checked {
    // A forge may store the lines' ends otherwise, and nothing more.
    let stored = stored.replace("\r\n", "\n");
    ensure(
        in_body(&stored) == Some(origin("1")),
        "the header block's markers don't survive",
    )?;
    ensure(
        layout == Layout::Unclosed || stored.trim_end().ends_with(BLOCK_CLOSING),
        "the last block's marker doesn't survive",
    )?;
    ensure(
        stored.trim_end() == written.trim_end(),
        "the body isn't stored as it was written",
    )
}

/// Whether a page shows `word` in bold, whatever attributes the forge gives the element.
fn bold(page: &str, word: &str) -> bool {
    page.match_indices(&format!(">{word}</strong>"))
        .any(|(at, _)| {
            let opened = page[..at].rfind('<').map(|start| &page[start..at]);
            opened.is_some_and(|opened| opened.split(' ').next() == Some("<strong"))
        })
}

/// Whether a page shows `word` where no code and no collapse is around it.
fn outside(page: &str, word: &str) -> bool {
    page.match_indices(word).any(|(at, _)| {
        let before = &page[..at];
        ["pre", "code", "details"].iter().all(|element| {
            let opened = before.matches(&format!("<{element}")).count();
            opened == before.matches(&format!("</{element}>")).count()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bold_is_the_element_with_or_without_attributes() {
        assert!(bold("<p>a <strong>kit</strong></p>", "kit"));
        assert!(bold(
            "<p>a <strong data-sourcepos=\"5:5-5:15\">kit</strong></p>",
            "kit"
        ));
        assert!(!bold("<p>a **kit**</p>", "kit"));
        assert!(!bold("<pre>**kit**</pre><strong>x</strong>", "kit"));
    }

    #[test]
    fn a_word_in_a_collapse_or_in_code_isnt_outside() {
        assert!(outside("<p>kit</p>", "kit"));
        assert!(outside("<details>more</details><p>kit</p>", "kit"));
        assert!(!outside("<details><p>kit</p></details>", "kit"));
        assert!(!outside("<pre><code>kit</code></pre>", "kit"));
        assert!(!outside("<p>nothing</p>", "kit"));
    }
}
