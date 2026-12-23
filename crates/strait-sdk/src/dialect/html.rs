// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Raw HTML in a Markdown body, as far as telling its tags, its comments and its text apart.

use std::ops::Range;

use pulldown_cmark::{Event, Parser};

/// The text of raw HTML as an HTML parser reads it, its entities decoded: each part with the
/// bytes of `html` it comes from.
pub(super) fn decoded(html: &str) -> Vec<(String, Range<usize>)> {
    let mut parts = Vec::new();
    let mut start = 0;
    for (at, _) in html.match_indices('&') {
        if let Some((character, length)) = entity(&html[at..]) {
            if start < at {
                parts.push((html[start..at].to_string(), start..at));
            }
            start = at + length;
            parts.push((character, at..start));
        }
    }
    if start < html.len() {
        parts.push((html[start..].to_string(), start..html.len()));
    }
    parts
}

/// The entity `text` starts with: what it stands for, and its length. An HTML parser takes a
/// numeric one without its semicolon, and so it does the names older than HTML 5.
fn entity(text: &str) -> Option<(String, usize)> {
    let rest = text.strip_prefix('&')?;
    let (character, end, optional) = if let Some(number) = rest.strip_prefix('#') {
        let (digits, radix) = match number.strip_prefix(['x', 'X']) {
            Some(digits) => (digits, 16),
            None => (number, 10),
        };
        let length = digits.chars().take_while(|c| c.is_digit(radix)).count();
        if length == 0 {
            return None;
        }
        let code = u32::from_str_radix(&digits[..length], radix).ok();
        let character = code.filter(|code| *code != 0).and_then(char::from_u32);
        let character = character.unwrap_or(char::REPLACEMENT_CHARACTER);
        let end = text.len() - digits.len() + length;
        (character.to_string(), end, true)
    } else {
        let name = rest.chars().take_while(char::is_ascii_alphanumeric).count();
        let character = named(&rest[..name])?;
        // Those names stand for the characters of Latin-1 and of HTML itself. A few newer
        // ones do too: taking them without a semicolon only neutralises more.
        let old = character
            .chars()
            .all(|c| matches!(c, '\u{a0}'..='\u{ff}' | '&' | '<' | '>' | '"'));
        (character, 1 + name, old)
    };
    let closed = text[end..].starts_with(';');
    (closed || optional).then_some((character, end + usize::from(closed)))
}

/// What a named entity stands for, from the Markdown parser's table: HTML's names are
/// Markdown's.
fn named(name: &str) -> Option<String> {
    // The longest name HTML has is of 31 characters.
    if name.is_empty() || name.len() > 31 {
        return None;
    }
    let entity = format!("&{name};");
    let texts = Parser::new(&entity).filter_map(|event| match event {
        Event::Text(text) => Some(text.into_string()),
        _ => None,
    });
    let character: String = texts.collect();
    (!character.is_empty() && character != entity).then_some(character)
}

/// Whether a tag opens or closes its element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Nesting {
    Open,
    Close,
    SelfClosing,
}

#[derive(Debug)]
pub(super) enum Token {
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
pub(super) struct HtmlTokens {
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
    pub(super) fn tokens(&mut self, html: &str, offset: usize) -> Vec<Token> {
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
