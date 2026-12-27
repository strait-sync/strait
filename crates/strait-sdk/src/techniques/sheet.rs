// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! A sheet of samples: a text a forge renders, and what its rendering proves.
//!
//! The samples stand between markers, words found nowhere else, so that a rendering is read by
//! them alone, whatever page is around it. A text a page holds more than once, such as the
//! source beside its rendering, counts wherever it is: no copy of a sample may be linked, and
//! one must read as the source does.

use super::Shown;
use crate::protocol::{Syntax, TextKind};

/// The longest rendering of one sample, in bytes: what is longer between two markers isn't
/// one's rendering.
const LONGEST: usize = 4096;

/// What shows that a technique holds, beside a rendering with no link in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// The forge makes something of the source's own text next to it: a link, or a text that
    /// reads otherwise.
    Contrast,
    /// The rendering holds this tag, written up to its name or an attribute of it, inside which
    /// the forge links nothing, whether the source's own text names something there or not.
    Within(&'static str),
}

/// A syntax, as the source has it and as `compose` writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    pub syntax: Syntax,
    /// The source's text, which the rendering must show.
    pub source: String,
    /// What `compose` makes of it.
    pub written: String,
    pub evidence: Evidence,
}

/// The samples of one text, a body or a title.
#[derive(Debug, Clone)]
pub struct Sheet {
    place: TextKind,
    samples: Vec<Sample>,
}

impl Sheet {
    pub fn new(place: TextKind, samples: Vec<Sample>) -> Sheet {
        Sheet { place, samples }
    }

    /// The text to render: one line, as a title is.
    pub fn text(&self) -> String {
        let mut text = marker(self.place, 0);
        for (index, piece) in self.pieces().enumerate() {
            text.push_str(&format!(" {piece} {}", marker(self.place, index + 1)));
        }
        text
    }

    /// Whether `page` holds the text at all, rendered or not.
    pub fn is_on(&self, page: &str) -> bool {
        page.contains(&marker(self.place, 0))
    }

    /// What `html`, a rendering of the text, shows of each syntax: whether every sample of it
    /// holds.
    pub fn read(&self, html: &str) -> Shown {
        let mut shown = Shown::new();
        let mut index = 0;
        for sample in &self.samples {
            let rendered = renderings(html, self.place, index);
            index += 1;
            let reads = |rendered: &str| {
                let evident = match sample.evidence {
                    Evidence::Contrast => true,
                    Evidence::Within(tag) => rendered.contains(tag),
                };
                evident && text_of(rendered) == sample.source
            };
            let mut held = rendered.iter().any(|rendered| reads(rendered))
                && !rendered.iter().any(|rendered| is_linked(rendered));
            if sample.evidence == Evidence::Contrast {
                held &= renderings(html, self.place, index)
                    .into_iter()
                    .any(|rendered| is_linked(rendered) || text_of(rendered) != sample.source);
                index += 1;
            }
            *shown.entry((sample.syntax, self.place)).or_insert(true) &= held;
        }
        shown
    }

    /// What stands between the markers, in order: each sample as written, then the source's own
    /// text where it is needed.
    fn pieces(&self) -> impl Iterator<Item = &str> {
        self.samples.iter().flat_map(|sample| {
            let contrast = (sample.evidence == Evidence::Contrast).then_some(&*sample.source);
            std::iter::once(&*sample.written).chain(contrast)
        })
    }
}

/// The word before the piece `index` of a text in `place`: an issue's page holds both its title
/// and its body. It takes little of a title's length.
fn marker(place: TextKind, index: usize) -> String {
    match place {
        TextKind::Body => format!("zb{index:02}"),
        TextKind::Title => format!("zt{index:02}"),
    }
}

/// What `html` holds of the piece `index` of a text in `place`, each time it does.
fn renderings(html: &str, place: TextKind, index: usize) -> Vec<&str> {
    let (before, after) = (marker(place, index), marker(place, index + 1));
    html.split(&before)
        .skip(1)
        .filter_map(|rest| rest.split_once(&after))
        .map(|(rendered, _)| rendered)
        .filter(|rendered| rendered.len() <= LONGEST)
        .collect()
}

/// Whether a rendering holds a link, which a mention is too.
fn is_linked(html: &str) -> bool {
    html.split('<').skip(1).any(|tag| {
        let mut bytes = tag.bytes();
        let link = bytes
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case(&b'a'));
        link && bytes
            .next()
            .is_none_or(|next| next.is_ascii_whitespace() || next == b'>')
    })
}

/// The text a rendering shows: its tags and comments dropped, its entities decoded.
fn text_of(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        text.push_str(&rest[..at]);
        let end = if rest[at..].starts_with("<!--") {
            rest[at..].find("-->").map(|end| at + end + 3)
        } else {
            rest[at..].find('>').map(|end| at + end + 1)
        };
        rest = end.map_or("", |end| &rest[end..]);
    }
    text.push_str(rest);
    decoded(&text).trim().to_string()
}

/// `text` with the entities a forge writes for what HTML escapes decoded.
fn decoded(text: &str) -> String {
    let mut decoded = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        decoded.push_str(&rest[..at]);
        rest = &rest[at..];
        let entity = rest
            .find(';')
            .and_then(|end| Some((entity(&rest[1..end])?, end + 1)));
        let (character, length) = entity.unwrap_or(('&', 1));
        decoded.push(character);
        rest = &rest[length..];
    }
    decoded.push_str(rest);
    decoded
}

fn entity(name: &str) -> Option<char> {
    let number = |digits: &str, radix| char::from_u32(u32::from_str_radix(digits, radix).ok()?);
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => match name.strip_prefix('#')? {
            hex if hex.starts_with(['x', 'X']) => number(&hex[1..], 16),
            digits => number(digits, 10),
        },
    }
}
