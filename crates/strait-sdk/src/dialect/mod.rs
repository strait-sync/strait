// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Helpers for the dialect operations, `parse` and `compose` (ADR 0007, NEU-1, NEU-2).
//!
//! Forges autolink the text nodes of the HTML they render, skipping code, `<pre>` and links.
//! [`scan`] finds those text nodes in a Markdown body as **runs**: each run's text as the
//! forge renders it, escapes and entities decoded, and the way back to the bytes of the
//! source, so a connector matches its forge's patterns on what the forge sees and splices at
//! the source's offsets (ENG-41). Nothing inside code is a run (NEU-7): code spans, code
//! blocks, raw `<code>` and `<pre>`. Text between other raw HTML tags is (NEU-7).
//!
//! The scanner reads CommonMark with GitHub's extensions, which both GitHub and Forgejo
//! render. Text inside a raw HTML block is taken as it is: entities there aren't decoded.

use std::ops::Range;

use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};

use crate::protocol::TextKind;

/// Where a run sits, which decides what can be written in its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Context {
    /// Markdown inline text, where Markdown is read.
    Markdown,
    /// Text inside a raw HTML block, where Markdown isn't read: only HTML is.
    Html,
    /// A title, which isn't Markdown.
    Title,
}

/// Whether a forge autolinks in a text node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Autolinked {
    Yes,
    /// It is in raw `<code>`, `<pre>` or a link that some renderers close before it, at the
    /// end of its Markdown block or at a tag around it: a forge may.
    Maybe,
    /// It is in a link, or in raw code.
    No,
}

/// One text node of a text as a forge renders it.
#[derive(Debug, Clone)]
pub struct Run {
    context: Context,
    autolinked: Autolinked,
    text: String,
    pieces: Vec<Piece>,
}

/// A part of a run's text and the source bytes it comes from. An exact piece is the same
/// bytes in both; any other maps whole, such as an escape or an entity.
#[derive(Debug, Clone)]
struct Piece {
    rendered: Range<usize>,
    source: Range<usize>,
    exact: bool,
}

impl Run {
    pub fn context(&self) -> Context {
        self.context
    }

    pub fn autolinked(&self) -> Autolinked {
        self.autolinked
    }

    /// The run's text, as the forge renders it.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The source bytes a range of the run's text comes from. A range that starts or ends
    /// inside an escape or an entity takes all of it.
    pub fn source(&self, rendered: Range<usize>) -> Range<usize> {
        let start = self.piece_at(rendered.start);
        let start = if start.exact {
            start.source.start + (rendered.start - start.rendered.start)
        } else {
            start.source.start
        };
        let end = self.piece_at(rendered.end.saturating_sub(1).max(rendered.start));
        let end = if end.exact {
            end.source.start + (rendered.end - end.rendered.start)
        } else {
            end.source.end
        };
        start..end.max(start)
    }

    fn piece_at(&self, offset: usize) -> &Piece {
        let index = self
            .pieces
            .partition_point(|piece| piece.rendered.end <= offset);
        &self.pieces[index.min(self.pieces.len() - 1)]
    }

    fn new(context: Context, autolinked: Autolinked) -> Self {
        Run {
            context,
            autolinked,
            text: String::new(),
            pieces: Vec::new(),
        }
    }

    fn source_end(&self) -> Option<usize> {
        self.pieces.last().map(|piece| piece.source.end)
    }

    fn push(&mut self, rendered: &str, source: Range<usize>, exact: bool) {
        if rendered.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(rendered);
        self.pieces.push(Piece {
            rendered: start..self.text.len(),
            source,
            exact,
        });
    }
}

/// What [`scan`] found in a text.
#[derive(Debug, Clone, Default)]
pub struct Scan {
    /// The text nodes the forge autolinks in, in text order.
    pub runs: Vec<Run>,
    /// The other text nodes outside Markdown's own code, in text order.
    pub others: Vec<Run>,
    /// The bytes that are code for every renderer, in text order: code spans and code
    /// blocks, their delimiters included, and what a raw HTML block holds in `<code>` or
    /// `<pre>`. Raw code in a paragraph isn't among them: a renderer reads Markdown in it.
    pub code: Vec<Range<usize>>,
    /// The URLs of `<…>` autolinks, inside their brackets: links already, so no run holds
    /// them.
    pub autolinks: Vec<Range<usize>>,
}

impl Scan {
    /// The context at a byte offset of the source: that of the run holding it, Markdown
    /// outside every run of a body.
    pub fn context_at(&self, offset: usize) -> Context {
        let holding = |runs: &[Run]| {
            let next = runs.partition_point(|run| run.source_end() <= Some(offset));
            let run = runs.get(next)?;
            let start = run.pieces.first()?.source.start;
            (start <= offset).then_some(run.context)
        };
        holding(&self.runs)
            .or_else(|| holding(&self.others))
            .unwrap_or(Context::Markdown)
    }
}

/// The Markdown options of both GitHub's and Forgejo's renderers.
fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_GFM
}

/// The runs of a text: a body is Markdown, a title is one run of plain text.
pub fn scan(text: &str, kind: TextKind) -> Scan {
    match kind {
        TextKind::Title => {
            let mut run = Run::new(Context::Title, Autolinked::Yes);
            run.push(text, 0..text.len(), true);
            Scan {
                runs: if text.is_empty() { vec![] } else { vec![run] },
                ..Scan::default()
            }
        }
        TextKind::Body => Scanner::new(text).scan(),
    }
}

/// Raw HTML elements whose content no forge autolinks: code, and links.
const SKIPPED: [&str; 6] = ["a", "code", "pre", "script", "style", "textarea"];

/// The elements no renderer moves, drops or closes early around what they hold: text in
/// [`SKIPPED`] elements among these alone is skipped for sure.
const SOUND: [&str; 22] = [
    "a",
    "b",
    "blockquote",
    "code",
    "del",
    "details",
    "div",
    "em",
    "i",
    "img",
    "ins",
    "kbd",
    "p",
    "pre",
    "s",
    "samp",
    "span",
    "strong",
    "sub",
    "summary",
    "sup",
    "tt",
];

/// The elements open in the Markdown block the scanner is in, its links among them, the
/// innermost last.
#[derive(Debug, Default)]
struct Open(Vec<String>);

impl Open {
    fn open(&mut self, name: &str) {
        // A link in a link closes the one around it.
        if name == "a" {
            self.0.retain(|open| open != "a");
        }
        self.0.push(name.to_string());
    }

    /// Closes the innermost element of that name with all it holds. A closing tag that
    /// opens nowhere here may close an element Markdown made, with all this block opened.
    fn close(&mut self, name: &str) {
        let innermost = self.0.iter().rposition(|open| open == name);
        self.0.truncate(innermost.unwrap_or(0));
    }

    fn holds(&self, names: &[&str]) -> bool {
        self.0.iter().any(|open| names.contains(&open.as_str()))
            && self.0.iter().all(|open| SOUND.contains(&open.as_str()))
    }
}

struct Scanner<'a> {
    source: &'a str,
    scan: Scan,
    current: Option<Run>,
    open: Open,
    /// How deep the scanner is in each of [`SKIPPED`].
    skipped: [usize; SKIPPED.len()],
    /// How deep in Markdown links and images.
    links: usize,
    /// How deep in images alone, whose text is an attribute.
    images: usize,
    code_block: bool,
    html: HtmlTokens,
}

impl<'a> Scanner<'a> {
    fn new(source: &'a str) -> Self {
        Scanner {
            source,
            scan: Scan::default(),
            current: None,
            open: Open::default(),
            skipped: [0; SKIPPED.len()],
            links: 0,
            images: 0,
            code_block: false,
            html: HtmlTokens::default(),
        }
    }

    fn scan(mut self) -> Scan {
        for (event, range) in Parser::new_ext(self.source, options()).into_offset_iter() {
            match event {
                Event::Text(text) if !self.code_block => self.text(&text, range),
                Event::SoftBreak => {
                    if let Some(run) = &mut self.current {
                        run.push("\n", range, false);
                    }
                }
                Event::Start(Tag::Link { link_type, .. }) => {
                    self.flush();
                    if matches!(link_type, LinkType::Autolink)
                        && self.autolinked() == Autolinked::Yes
                    {
                        self.scan.autolinks.push(range.start + 1..range.end - 1);
                    }
                    self.links += 1;
                    self.open.open("a");
                }
                Event::Start(Tag::Image { .. }) => {
                    self.flush();
                    self.links += 1;
                    self.images += 1;
                }
                Event::End(end @ (TagEnd::Link | TagEnd::Image)) => {
                    self.flush();
                    self.links = self.links.saturating_sub(1);
                    if end == TagEnd::Image {
                        self.images = self.images.saturating_sub(1);
                    } else if self.open.0.iter().any(|open| open == "a") {
                        self.open.close("a");
                    }
                }
                Event::Code(_) => {
                    self.flush();
                    self.scan.code.push(range);
                }
                Event::Start(Tag::CodeBlock(_)) => {
                    self.flush();
                    self.open = Open::default();
                    self.scan.code.push(range);
                    self.code_block = true;
                }
                Event::End(TagEnd::CodeBlock) => {
                    self.flush();
                    self.code_block = false;
                }
                Event::Start(Tag::HtmlBlock) | Event::End(TagEnd::HtmlBlock) => {
                    self.flush();
                    self.open = Open::default();
                    self.html = HtmlTokens::default();
                }
                Event::Html(_) => {
                    self.flush();
                    self.html_block(range);
                }
                Event::InlineHtml(html) => {
                    self.flush();
                    for token in HtmlTokens::default().tokens(&html, range.start) {
                        if let Token::Tag { name, closing, .. } = token {
                            self.tag(&name, closing);
                        }
                    }
                }
                Event::Start(Tag::Emphasis | Tag::Strong | Tag::Strikethrough)
                | Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough) => {
                    self.flush();
                }
                Event::Start(_) | Event::End(_) => {
                    self.flush();
                    self.open = Open::default();
                }
                _ => self.flush(),
            }
        }
        self.flush();
        self.scan
    }

    /// Whether the forge autolinks in text here, which isn't in Markdown's own code.
    fn autolinked(&self) -> Autolinked {
        if self.links == 0 && self.skipped.iter().all(|depth| *depth == 0) {
            Autolinked::Yes
        } else if self.images > 0 || self.open.holds(&SKIPPED) {
            Autolinked::No
        } else {
            Autolinked::Maybe
        }
    }

    fn tag(&mut self, name: &str, closing: Nesting) {
        match closing {
            Nesting::Open => self.open.open(name),
            Nesting::Close => self.open.close(name),
            Nesting::SelfClosing => {}
        }
        if let Some(index) = SKIPPED.iter().position(|skipped| *skipped == name) {
            match closing {
                Nesting::Open => self.skipped[index] += 1,
                Nesting::Close => self.skipped[index] = self.skipped[index].saturating_sub(1),
                Nesting::SelfClosing => {}
            }
        }
    }

    fn text(&mut self, text: &str, range: Range<usize>) {
        let autolinked = self.autolinked();
        let run = self
            .current
            .get_or_insert_with(|| Run::new(Context::Markdown, autolinked));
        // An escape's backslash is in no event: it goes with the character it escapes.
        let escaped = match run.source_end() {
            Some(end) => end < range.start,
            None => range.start > 0 && self.source.as_bytes()[range.start - 1] == b'\\',
        };
        if text == &self.source[range.clone()] {
            if escaped {
                let first = text.chars().next().map_or(0, char::len_utf8);
                let gap = run.source_end().unwrap_or(range.start - 1);
                run.push(&text[..first], gap..range.start + first, false);
                run.push(&text[first..], range.start + first..range.end, true);
            } else {
                run.push(text, range, true);
            }
        } else {
            let start = if escaped {
                run.source_end().unwrap_or(range.start - 1)
            } else {
                range.start
            };
            run.push(text, start..range.end, false);
        }
    }

    /// One line of a raw HTML block: its tags open and close elements, and its text between
    /// them is a run of its own.
    fn html_block(&mut self, range: Range<usize>) {
        let line = &self.source[range.clone()];
        let tokens = self.html.tokens(line, range.start);
        for token in tokens {
            match token {
                Token::Tag { name, closing, .. } => self.tag(&name, closing),
                Token::Text(text) if self.open.holds(&["code", "pre"]) => {
                    self.scan.code.push(text);
                }
                Token::Text(text) => {
                    let mut run = Run::new(Context::Html, self.autolinked());
                    run.push(&self.source[text.clone()], text, true);
                    self.push(run);
                }
                Token::Other => {}
            }
        }
    }

    fn flush(&mut self) {
        if let Some(run) = self.current.take()
            && !run.text.is_empty()
        {
            self.push(run);
        }
    }

    fn push(&mut self, run: Run) {
        match run.autolinked {
            Autolinked::Yes => self.scan.runs.push(run),
            Autolinked::Maybe | Autolinked::No => self.scan.others.push(run),
        }
    }
}

/// Whether a tag opens or closes its element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Nesting {
    Open,
    Close,
    SelfClosing,
}

#[derive(Debug)]
enum Token {
    /// A tag, its name lowercased.
    Tag { name: String, closing: Nesting },
    /// Text between tags, by its source range.
    Text(Range<usize>),
    /// A comment, a declaration or a processing instruction.
    Other,
}

/// A small HTML tokenizer: enough to tell tags, comments and text apart, carried across the
/// lines of one HTML block.
#[derive(Debug, Default, Clone)]
struct HtmlTokens {
    state: HtmlState,
}

#[derive(Debug, Default, Clone)]
enum HtmlState {
    #[default]
    Text,
    /// Inside a tag, with its name so far, and the quote of an attribute value if in one.
    Tag {
        name: String,
        naming: bool,
        closing: bool,
        quote: Option<u8>,
        slash: bool,
    },
    /// Inside a comment, a declaration or an instruction, until its terminator.
    Other(&'static str),
}

impl HtmlTokens {
    /// The tokens of `html`, whose first byte is at `offset` in the source.
    fn tokens(&mut self, html: &str, offset: usize) -> Vec<Token> {
        let bytes = html.as_bytes();
        let mut tokens = Vec::new();
        let mut text_start = None;
        let mut index = 0;
        while index < bytes.len() {
            match &mut self.state {
                HtmlState::Text => {
                    let rest = &bytes[index..];
                    let opener = [
                        ("<!--", "-->"),
                        ("<![CDATA[", "]]>"),
                        ("<?", "?>"),
                        ("<!", ">"),
                    ]
                    .into_iter()
                    .find(|(open, _)| rest.starts_with(open.as_bytes()));
                    let tag = bytes[index] == b'<'
                        && bytes.get(index + 1).is_some_and(|next| {
                            next.is_ascii_alphabetic()
                                || (*next == b'/'
                                    && bytes.get(index + 2).is_some_and(u8::is_ascii_alphabetic))
                        });
                    if (opener.is_some() || tag)
                        && let Some(start) = text_start.take()
                    {
                        tokens.push(Token::Text(offset + start..offset + index));
                    }
                    if let Some((open, terminator)) = opener {
                        self.state = HtmlState::Other(terminator);
                        index += open.len();
                        // `<!-->` and `<!--->` are whole comments.
                        if open == "<!--"
                            && (rest[4..].starts_with(b">") || rest[4..].starts_with(b"->"))
                        {
                            index += if rest[4..].starts_with(b">") { 1 } else { 2 };
                            self.state = HtmlState::Text;
                            tokens.push(Token::Other);
                        }
                        continue;
                    }
                    if tag {
                        let closing = bytes[index + 1] == b'/';
                        self.state = HtmlState::Tag {
                            name: String::new(),
                            naming: true,
                            closing,
                            quote: None,
                            slash: false,
                        };
                        index += if closing { 2 } else { 1 };
                        continue;
                    }
                    if text_start.is_none() && !bytes[index].is_ascii_whitespace() {
                        text_start = Some(index);
                    }
                    index += 1;
                }
                HtmlState::Tag {
                    name,
                    naming,
                    closing,
                    quote,
                    slash,
                } => {
                    let byte = bytes[index];
                    match *quote {
                        Some(open) => {
                            if byte == open {
                                *quote = None;
                            }
                        }
                        None if byte == b'>' => {
                            let closing = if *closing {
                                Nesting::Close
                            } else if *slash {
                                Nesting::SelfClosing
                            } else {
                                Nesting::Open
                            };
                            tokens.push(Token::Tag {
                                name: std::mem::take(name),
                                closing,
                            });
                            self.state = HtmlState::Text;
                        }
                        None => {
                            if *naming && (byte.is_ascii_alphanumeric() || byte == b'-') {
                                name.push(byte.to_ascii_lowercase() as char);
                            } else {
                                *naming = false;
                            }
                            if byte == b'"' || byte == b'\'' {
                                *quote = Some(byte);
                            }
                            *slash = byte == b'/';
                        }
                    }
                    index += 1;
                }
                HtmlState::Other(terminator) => {
                    if bytes[index..].starts_with(terminator.as_bytes()) {
                        index += terminator.len();
                        self.state = HtmlState::Text;
                        tokens.push(Token::Other);
                    } else {
                        index += 1;
                    }
                }
            }
        }
        if let Some(start) = text_start {
            let end = html.trim_end().len().max(start);
            tokens.push(Token::Text(offset + start..offset + end));
        }
        tokens
    }
}

/// Whether a body is closed: nothing open at its end that text appended after it would fall
/// into, an unclosed fence, HTML comment, HTML block that ends at a terminator, or
/// `<details>`, and no `</details>` without its `<details>` (ADR 0014, ENG-46). An HTML
/// block that ends at a blank line is closed by the blank line Strait writes after the text.
pub fn is_closed(text: &str) -> bool {
    let mut details = 0usize;
    let mut code = 0usize;
    let mut html_block: Option<(HtmlTokens, Option<&'static str>)> = None;
    let mut count = |name: &str, closing: Nesting, code: &mut usize| -> bool {
        if name == "code" || name == "pre" {
            match closing {
                Nesting::Open => *code += 1,
                Nesting::Close => *code = code.saturating_sub(1),
                Nesting::SelfClosing => {}
            }
        }
        if name != "details" || *code > 0 {
            return true;
        }
        match closing {
            Nesting::Open => details += 1,
            Nesting::Close if details == 0 => return false,
            Nesting::Close => details -= 1,
            Nesting::SelfClosing => {}
        }
        true
    };
    for (event, range) in Parser::new_ext(text, options()).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(pulldown_cmark::CodeBlockKind::Fenced(_))) => {
                if !fence_closed(&text[range]) {
                    return false;
                }
            }
            Event::Start(Tag::HtmlBlock) => {
                let block = &text[range.clone()];
                html_block = Some((HtmlTokens::default(), html_terminator(block)));
            }
            Event::End(TagEnd::HtmlBlock) => {
                // A block that ends at a terminator and never met it runs to the end.
                if let Some((_, Some(terminator))) = html_block.take()
                    && !terminator_seen(text, &range, terminator)
                {
                    return false;
                }
            }
            Event::Html(html) => {
                if let Some((tokens, _)) = &mut html_block {
                    for token in tokens.tokens(&html, range.start) {
                        if let Token::Tag { name, closing } = token
                            && !count(&name, closing, &mut code)
                        {
                            return false;
                        }
                    }
                }
            }
            Event::InlineHtml(html) => {
                for token in HtmlTokens::default().tokens(&html, range.start) {
                    if let Token::Tag { name, closing } = token
                        && !count(&name, closing, &mut code)
                    {
                        return false;
                    }
                }
            }
            _ => {}
        }
    }
    details == 0
}

/// Whether a fenced code block's source ends with its closing fence.
fn fence_closed(block: &str) -> bool {
    let mut lines = block.lines();
    let opening = lines
        .next()
        .unwrap_or_default()
        .trim_start_matches([' ', '>', '\t']);
    let fence_char = opening.chars().next().unwrap_or('`');
    let length = opening.chars().take_while(|c| *c == fence_char).count();
    let Some(last) = lines.next_back() else {
        return false;
    };
    let last = last.trim_start_matches([' ', '>', '\t']).trim_end();
    last.len() >= length && last.chars().all(|c| c == fence_char)
}

/// The terminator of an HTML block that ends at one rather than at a blank line: CommonMark's
/// HTML blocks of types 1 to 5.
fn html_terminator(block: &str) -> Option<&'static str> {
    let start = block
        .trim_start_matches([' ', '>', '\t'])
        .to_ascii_lowercase();
    for (name, terminator) in [
        ("<script", "</script>"),
        ("<pre", "</pre>"),
        ("<style", "</style>"),
        ("<textarea", "</textarea>"),
    ] {
        if let Some(rest) = start.strip_prefix(name)
            && rest
                .chars()
                .next()
                .is_none_or(|c| c == '>' || c.is_ascii_whitespace())
        {
            return Some(terminator);
        }
    }
    if start.starts_with("<!--") {
        Some("-->")
    } else if start.starts_with("<?") {
        Some("?>")
    } else if start.starts_with("<![cdata[") {
        Some("]]>")
    } else if start.starts_with("<!") {
        Some(">")
    } else {
        None
    }
}

/// Whether an HTML block's terminator appears after its opening.
fn terminator_seen(text: &str, block: &Range<usize>, terminator: &str) -> bool {
    let body = text[block.clone()].to_ascii_lowercase();
    let opening = body.find('<').map_or(0, |at| at + 2);
    body.get(opening..)
        .is_some_and(|rest| rest.contains(terminator))
}

/// `content` as Markdown inline code (NEU-14): a fence longer than any backtick run in it,
/// and a space inside each end when it starts or ends with a backtick, or with spaces at
/// both ends, which the forge would strip.
pub fn inline_code(content: &str) -> String {
    let mut longest = 0;
    let mut current = 0;
    for c in content.chars() {
        current = if c == '`' { current + 1 } else { 0 };
        longest = longest.max(current);
    }
    let fence = "`".repeat(longest + 1);
    let spaced =
        content.starts_with(' ') && content.ends_with(' ') && !content.chars().all(|c| c == ' ');
    let pad = if content.starts_with('`') || content.ends_with('`') || spaced {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{content}{pad}{fence}")
}

/// `content` as raw HTML inline code: for text inside an HTML block, where Markdown isn't
/// read, and wherever backticks won't do. A `|` is written `&#124;`, so it splits no table
/// cell.
pub fn html_code(content: &str) -> String {
    format!(
        "<code>{}</code>",
        escape_html(content).replace('|', "&#124;")
    )
}

/// `text` with the characters HTML gives a meaning escaped.
pub fn escape_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            c => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests;
