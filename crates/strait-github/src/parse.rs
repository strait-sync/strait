// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `parse`: the spans GitHub autolinks in a text, and whether the text is closed (NEU-1,
//! GH-39).
//!
//! GitHub autolinks the text nodes of its rendered Markdown, outside code and links. The
//! forms are `#N`, `GH-N`, `owner/repo#N`, `owner/repo@SHA`, `user@SHA`, bare SHAs, URLs,
//! `@user` and `@org/team`. GitHub links a SHA, an issue number or a login only if it
//! exists; offline, every form is a span, and the engine resolves it (ENG-43). A bare SHA is
//! 7 to 40 lowercase hexadecimal digits with at least one digit and one letter, so a word
//! such as `defaced` or a number such as `2024123` isn't one.
//!
//! An attachment is a span too, its URL alone, wherever Markdown names it: also as the
//! destination of a link or of an image. What a raw HTML attribute names is none: those are
//! never rewritten (ADR 0007, ENG-41).

use std::ops::Range;

use strait_sdk::dialect::{self, Run, Scan};
use strait_sdk::protocol::{Parsed, RepositoryPath, SourceText, Span, Target, TextKind};
use strait_sdk::request::uri;
use url::Url;

use crate::endpoints::Endpoints;
use crate::{attachments, pages};

/// What `parse` reports for one text of an object in `repository`. `endpoints` tell the URLs
/// that are the page of an object, or an attachment.
pub(crate) fn parse(
    text: &SourceText,
    repository: &RepositoryPath,
    endpoints: &Endpoints,
) -> Parsed {
    let scan = dialect::scan(&text.text, text.kind);
    let mut spans: Vec<Span> = scan
        .runs
        .iter()
        .flat_map(|run| run_spans(run, repository, &endpoints.web))
        .collect();
    for autolink in &scan.autolinks {
        if let Ok(url) = Url::parse(&text.text[autolink.clone()]) {
            spans.push(span(autolink.clone(), page(url, &endpoints.web)));
        }
    }
    if text.kind == TextKind::Body {
        attached(&mut spans, &scan, &text.text, endpoints);
    }
    spans.sort_by_key(|span| span.start);
    Parsed {
        spans,
        closed: match text.kind {
            TextKind::Title => true,
            TextKind::Body => dialect::is_closed(&text.text),
        },
    }
}

fn span(range: Range<usize>, target: Target) -> Span {
    Span {
        start: range.start as u64,
        end: range.end as u64,
        target,
    }
}

/// Adds the attachments that links and images name, and tells those `spans` already holds as
/// URLs of their own.
fn attached(spans: &mut Vec<Span>, scan: &Scan, text: &str, endpoints: &Endpoints) {
    let attachment = |url: &Url, range: Range<usize>| {
        attachments::key(url, endpoints).map(|key| Target::Attachment {
            key,
            url: text[range].to_string(),
        })
    };
    for span in spans.iter_mut() {
        if let Target::Url { url, object: None } = &span.target
            && let Ok(url) = Url::parse(url)
            && let Some(target) = attachment(&url, span.start as usize..span.end as usize)
        {
            span.target = target;
        }
    }
    for found in scan.destinations.iter().chain(&scan.images) {
        let range = found.start..found.end;
        if let Ok(url) = Url::parse(&found.url)
            && let Some(target) = attachment(&url, range.clone())
        {
            spans.push(span(range, target));
        }
    }
}

/// A URL, with the object it is the page of.
fn page(url: Url, web: &Url) -> Target {
    Target::Url {
        object: pages::object(&url, web),
        url: uri(&url),
    }
}

fn run_spans(run: &Run, repository: &RepositoryPath, web: &Url) -> Vec<Span> {
    let text = run.text();
    let urls = urls(text);
    let mut spans = Vec::new();
    let mut urls_left = urls.iter().peekable();
    let mut index = 0;
    while index < text.len() {
        if let Some((range, url)) = urls_left.peek()
            && range.start == index
        {
            spans.push(span(run.source(range.clone()), page(url.clone(), web)));
            index = range.end;
            urls_left.next();
            continue;
        }
        let limit = urls_left
            .peek()
            .map_or(text.len(), |(range, _)| range.start);
        if let Some((end, target)) = reference(&text[..limit], index, repository) {
            spans.push(span(run.source(index..end), target));
            index = end;
        } else {
            index += text[index..].chars().next().map_or(1, char::len_utf8);
        }
    }
    spans
}

/// A letter, a digit or `_`: what `\w` matches.
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether a reference may end before `rest`: at the end, or before a character that isn't
/// part of a word.
fn ends(rest: &str) -> bool {
    rest.chars().next().is_none_or(|c| !is_word(c))
}

/// The longest prefix of `text` whose characters all satisfy `accept`, at most `max` of them.
fn take(text: &str, max: usize, accept: impl Fn(char) -> bool) -> usize {
    text.char_indices()
        .take(max)
        .take_while(|(_, c)| accept(*c))
        .last()
        .map_or(0, |(at, c)| at + c.len_utf8())
}

fn login_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-'
}

fn repository_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
}

fn hex(c: char) -> bool {
    matches!(c, '0'..='9' | 'a'..='f')
}

/// A login at the start of `text`: a letter or digit, then letters, digits and hyphens, 39 at
/// most.
fn login(text: &str) -> usize {
    if !text.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return 0;
    }
    take(text, 39, login_char)
}

/// A SHA at the start of `text`, 7 to 40 hexadecimal digits ending a word.
fn sha(text: &str) -> Option<usize> {
    let length = take(text, 41, hex);
    ((7..=40).contains(&length) && ends(&text[length..])).then_some(length)
}

/// Digits at the start of `text`, ending a word, as a number.
fn digits(text: &str) -> Option<(usize, u64)> {
    let length = take(text, 20, |c| c.is_ascii_digit());
    if length == 0 || !ends(&text[length..]) {
        return None;
    }
    Some((length, text[..length].parse().ok()?))
}

/// The reference starting at `index` of `text`, if one does: where it ends and its target.
fn reference(text: &str, index: usize, here: &RepositoryPath) -> Option<(usize, Target)> {
    let before = text[..index].chars().next_back();
    let rest = &text[index..];
    let first = rest.chars().next()?;
    let in_repository = |owner: &str, name: &str| RepositoryPath {
        owner: owner.to_string(),
        name: name.to_string(),
    };
    match first {
        '#' => {
            if before.is_some_and(|c| is_word(c) || matches!(c, '/' | '#' | '@')) {
                return None;
            }
            let (length, number) = digits(&rest[1..])?;
            Some((
                index + 1 + length,
                Target::Number {
                    repository: here.clone(),
                    number,
                },
            ))
        }
        '@' => {
            if before.is_some_and(|c| is_word(c) || matches!(c, '/' | '@' | '`')) {
                return None;
            }
            let length = login(&rest[1..]);
            if length == 0 {
                return None;
            }
            let name = &rest[1..1 + length];
            let after = &rest[1 + length..];
            if let Some(slug) = after.strip_prefix('/')
                && slug.starts_with(|c: char| c.is_ascii_alphanumeric())
            {
                let team = take(slug, 100, |c| {
                    c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
                });
                if ends(&slug[team..]) && !slug[team..].starts_with('@') {
                    return Some((
                        index + 2 + length + team,
                        Target::Team {
                            organization: name.to_string(),
                            team: slug[..team].to_string(),
                        },
                    ));
                }
            }
            // `@user@host` is no mention on GitHub.
            if !ends(after) || after.starts_with('@') {
                return None;
            }
            Some((
                index + 1 + length,
                Target::Mention {
                    login: name.to_string(),
                },
            ))
        }
        c if c.is_ascii_alphanumeric() => {
            if before.is_some_and(|c| is_word(c) || matches!(c, '/' | '.' | '-' | '@' | '#')) {
                return None;
            }
            let owner = login(rest);
            let after_owner = &rest[owner..];
            // `owner/repo#N` and `owner/repo@SHA`.
            if let Some(path) = after_owner.strip_prefix('/') {
                let name = take(path, 100, repository_char);
                let after_name = &path[name..];
                let repository = in_repository(&rest[..owner], &path[..name]);
                let consumed = index + owner + 1 + name;
                if name > 0 {
                    if let Some(number) = after_name.strip_prefix('#')
                        && let Some((length, number)) = digits(number)
                    {
                        return Some((
                            consumed + 1 + length,
                            Target::Number { repository, number },
                        ));
                    }
                    if let Some(commit) = after_name.strip_prefix('@')
                        && let Some(length) = sha(commit)
                    {
                        let sha = commit[..length].to_string();
                        return Some((consumed + 1 + length, Target::Commit { repository, sha }));
                    }
                }
            }
            // `user@SHA`: the commit in the user's repository of the same name.
            if let Some(commit) = after_owner.strip_prefix('@')
                && owner > 0
                && let Some(length) = sha(commit)
            {
                return Some((
                    index + owner + 1 + length,
                    Target::Commit {
                        repository: in_repository(&rest[..owner], &here.name),
                        sha: commit[..length].to_string(),
                    },
                ));
            }
            // `GH-N`, in any case.
            if starts_with_ignore_case(rest, "gh-") {
                let (length, number) = digits(&rest[3..])?;
                return Some((
                    index + 3 + length,
                    Target::Number {
                        repository: here.clone(),
                        number,
                    },
                ));
            }
            let length = sha(rest)?;
            let candidate = &rest[..length];
            let mixed = candidate.contains(|c: char| c.is_ascii_digit())
                && candidate.contains(|c: char| c.is_ascii_lowercase());
            if !mixed || rest[length..].starts_with('@') {
                return None;
            }
            Some((
                index + length,
                Target::Commit {
                    repository: here.clone(),
                    sha: candidate.to_string(),
                },
            ))
        }
        _ => None,
    }
}

/// Whether `text` starts with `prefix`, ASCII case ignored.
fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

/// The URLs GitHub's extended autolinks find in `text`: `http://`, `https://` and `www.`
/// after the start, a space or `*`, `_`, `~`, `(`, with a domain holding a period, trailing
/// punctuation and an unbalanced `)` left out. Each with its URL, a `www.` one on `http`.
fn urls(text: &str) -> Vec<(Range<usize>, Url)> {
    let mut found = Vec::new();
    let mut index = 0;
    while index < text.len() {
        let before = text[..index].chars().next_back();
        let rest = &text[index..];
        let opens = before.is_none_or(|c| c.is_whitespace() || matches!(c, '*' | '_' | '~' | '('));
        let scheme = ["https://", "http://", "www."]
            .into_iter()
            .find(|scheme| starts_with_ignore_case(rest, scheme));
        if opens
            && let Some(scheme) = scheme
            && let Some(length) = url_length(rest, scheme.len())
        {
            let matched = &rest[..length];
            let url = if scheme == "www." {
                format!("http://{matched}")
            } else {
                matched.to_string()
            };
            if let Ok(url) = Url::parse(&url) {
                found.push((index..index + length, url));
                index += length;
                continue;
            }
        }
        index += rest.chars().next().map_or(1, char::len_utf8);
    }
    found
}

/// How long the URL starting `text` is, its scheme `scheme_length` long, if it is one.
fn url_length(text: &str, scheme_length: usize) -> Option<usize> {
    let domain = take(&text[scheme_length..], usize::MAX, |c| {
        c.is_alphanumeric() || matches!(c, '.' | '-' | '_')
    });
    let domain_text = text[scheme_length..scheme_length + domain].trim_end_matches('.');
    let labels: Vec<&str> = domain_text.split('.').collect();
    if labels.len() < 2
        || labels.iter().any(|label| label.is_empty())
        || labels.iter().rev().take(2).any(|label| label.contains('_'))
    {
        return None;
    }
    let mut end = scheme_length
        + take(&text[scheme_length..], usize::MAX, |c| {
            !c.is_whitespace() && c != '<'
        });
    loop {
        let url = &text[..end];
        let last = url.chars().next_back()?;
        let punctuation = matches!(
            last,
            '?' | '!' | '.' | ',' | ':' | '*' | '_' | '~' | '\'' | '"'
        );
        let unbalanced = last == ')' && url.matches(')').count() > url.matches('(').count();
        if punctuation || unbalanced {
            end -= 1;
        } else if last == ';'
            && let Some(amp) = url.rfind('&')
            && url[amp + 1..end - 1]
                .chars()
                .all(|c| c.is_ascii_alphanumeric())
            && end - 1 > amp + 1
        {
            end = amp;
        } else {
            break;
        }
    }
    (end >= scheme_length + domain_text.len()).then_some(end)
}
