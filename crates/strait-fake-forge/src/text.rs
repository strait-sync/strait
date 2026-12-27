// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The fake forge's text: what it links, and what it runs.

use strait_sdk::dialect::inline_code;
use strait_sdk::protocol::{
    Compose, Composed, Fallback, Outcome, Parse, Parsed, Rendering, RepositoryPath, Span, Syntax,
    Target, Technique, TextKind,
};
use strait_sdk::techniques::InUse;
use url::Url;

use crate::attachments;

/// The fake forge links an issue's `#N` and `owner/name#N`, and embeds an attachment by its URL
/// on `web`, wherever a text holds one, and nothing else. Every text is closed.
pub(crate) fn parse(arguments: &Parse, web: &Url) -> Vec<Parsed> {
    let here = &arguments.repository;
    arguments
        .texts
        .iter()
        .map(|text| Parsed {
            closed: true,
            spans: {
                let mut spans = references(&text.text, here);
                spans.extend(embedded(&text.text, web));
                spans.sort_by_key(|span| span.start);
                spans
            },
        })
        .collect()
}

/// Each span takes its rendering as plain Markdown, a link in a title its text alone, and the
/// rest of the text is kept byte for byte, lines the forge may run as commands included, until
/// it ran one: each is inline code then (ENG-57). An external tracker's `ABC-N`, once the
/// replica has one, is inline code too, degraded in a title until that is proven (NEU-13), and
/// in a body until the comment is, which it takes then (NEU-11).
pub(crate) fn compose(arguments: Compose) -> Result<Vec<Composed>, Outcome> {
    let techniques = InUse::proven(&arguments.techniques);
    compose_with(arguments, &techniques)
}

/// [`compose`] with these techniques in use, whatever the arguments say of them.
pub(crate) fn compose_with(
    arguments: Compose,
    techniques: &InUse,
) -> Result<Vec<Composed>, Outcome> {
    let command_ran = arguments.command_ran.unwrap_or(false);
    let external_tracker = arguments.external_tracker.unwrap_or(false);
    arguments
        .texts
        .into_iter()
        .map(|text| {
            let mut composed = String::with_capacity(text.text.len());
            let mut at = 0;
            for span in &text.spans {
                let (start, end) = (span.start as usize, span.end as usize);
                let Some(before) = text.text.get(at..start) else {
                    return Err(Outcome::refused("spans in order, on character boundaries"));
                };
                composed.push_str(before);
                composed.push_str(&match &span.rendering {
                    Rendering::Reference {
                        repository: Some(repository),
                        number,
                    } => format!("{}/{}#{number}", repository.owner, repository.name),
                    Rendering::Reference { number, .. } => format!("#{number}"),
                    Rendering::Commit { sha, .. } => sha.clone(),
                    Rendering::Link { text: label, .. } if text.kind == TextKind::Title => {
                        label.clone()
                    }
                    Rendering::Link { text, url } => format!("[{text}]({url})"),
                    Rendering::Text { text } => text.clone(),
                    Rendering::Url { url } => url.clone(),
                });
                at = end;
            }
            composed.push_str(text.text.get(at..).unwrap_or_default());
            let mut degraded = Vec::new();
            let mut code = |syntax, text: &str| {
                degraded.push(Fallback {
                    syntax,
                    technique: Technique::InlineCode,
                });
                inline_code(text)
            };
            let commands = command_ran && text.kind == TextKind::Body;
            let lines = composed.split('\n').map(|line| {
                if commands && line.starts_with('/') {
                    return code(Syntax::QuickAction, line);
                }
                let words = line.split_inclusive(char::is_whitespace).map(|word| {
                    let reference = word.trim_end();
                    if !external_tracker || !is_tracked(reference) {
                        return word.to_string();
                    }
                    let proven = |technique| {
                        techniques.holds(Syntax::ExternalReference, text.kind, technique)
                    };
                    let unlinked = if proven(Technique::EmptyComment) {
                        reference.replacen('-', "-<!-- -->", 1)
                    } else if proven(Technique::InlineCode) {
                        inline_code(reference)
                    } else {
                        code(Syntax::ExternalReference, reference)
                    };
                    unlinked + &word[reference.len()..]
                });
                words.collect()
            });
            let composed = lines.collect::<Vec<String>>().join("\n");
            Ok(Composed {
                text: composed,
                degraded,
            })
        })
        .collect()
}

/// The issues a text of `here` names, `#N` or `owner/name#N`, each a word up to what isn't
/// part of its number. None starts inside the one before it.
fn references(text: &str, here: &RepositoryPath) -> Vec<Span> {
    let in_path = |c: char| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.');
    let mut end = 0;
    text.match_indices('#')
        .filter_map(|(sigil, _)| {
            let after = &text[sigil + 1..];
            let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            let number = after[..digits].parse().ok()?;
            let path = &text[text[..sigil].trim_end_matches(in_path).len()..sigil];
            let repository = match path.split_once('/') {
                Some((owner, name)) if !name.contains('/') => RepositoryPath {
                    owner: owner.to_string(),
                    name: name.to_string(),
                },
                None if path.is_empty() => here.clone(),
                _ => return None,
            };
            let start = sigil - path.len();
            if start < end {
                return None;
            }
            end = sigil + 1 + digits;
            Some(Span {
                start: start as u64,
                end: end as u64,
                target: Target::Number { repository, number },
            })
        })
        .collect()
}

/// The attachments a text embeds, each by its URL up to what isn't part of its id.
fn embedded(text: &str, web: &Url) -> Vec<Span> {
    let starts = text.match_indices(web.as_str()).map(|(at, _)| at);
    let found = starts.filter_map(|at| {
        let after = &text[at + web.as_str().len()..];
        let rest = after.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '/');
        let end = text.len() - rest.len();
        let url = &text[at..end];
        Some(Span {
            start: at as u64,
            end: end as u64,
            target: Target::Attachment {
                key: attachments::key(url, web)?.to_string(),
                url: url.to_string(),
            },
        })
    });
    found.collect()
}

/// Whether `word` is an external tracker's `ABC-N`.
pub(crate) fn is_tracked(word: &str) -> bool {
    word.split_once('-').is_some_and(|(key, number)| {
        !key.is_empty()
            && !number.is_empty()
            && key.bytes().all(|byte| byte.is_ascii_uppercase())
            && number.bytes().all(|byte| byte.is_ascii_digit())
    })
}
