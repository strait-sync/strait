// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What the forge makes of a text it shows: the HTML its render endpoint answers, and an
//! issue's page. A body is CommonMark, and a title a line of words. The forge links an external tracker's `ABC-N` wherever it is a word of its own, but
//! in code and across an empty comment, as a test sets.

use axum::Json;
use axum::extract::{Path as Segments, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use serde::Deserialize;
use strait_sdk::dialect::escape_html;
use strait_sdk::techniques::SCRATCH;

use super::{Disagreement, Forge, ForgeState, authenticated};
use crate::api;
use crate::text::is_tracked;

/// How the forge renders, as a test set it.
#[derive(Clone, Copy, Default)]
pub(super) struct Rendering {
    /// Whether it has no render endpoint.
    no_endpoint: bool,
    /// Whether it shows no issue's page.
    no_pages: bool,
    /// Whether it links a reference an empty comment parts.
    links_across_comments: bool,
}

impl Rendering {
    /// A body as HTML: its Markdown, a comment showing nothing.
    fn body(&self, text: &str) -> String {
        let events = Parser::new_ext(text, Options::empty());
        let mut shown: Vec<Event<'_>> = Vec::new();
        // The text a comment parts is one text again where the forge links across it.
        let mut run = String::new();
        let mut code = false;
        for event in events {
            match event {
                Event::Text(text) if !code => run.push_str(&text),
                Event::InlineHtml(html) | Event::Html(html) if is_comment(&html) => {
                    if !self.links_across_comments {
                        run.push('\0');
                    }
                }
                other => {
                    code = match other {
                        Event::Start(Tag::CodeBlock(_)) => true,
                        Event::End(TagEnd::CodeBlock) => false,
                        _ => code,
                    };
                    shown.extend(self.flush(&mut run));
                    shown.push(other);
                }
            }
        }
        shown.extend(self.flush(&mut run));
        let mut html = String::new();
        pulldown_cmark::html::push_html(&mut html, shown.into_iter());
        html
    }

    fn flush(&self, run: &mut String) -> Option<Event<'static>> {
        let run = std::mem::take(run);
        (!run.is_empty()).then(|| Event::InlineHtml(linked(&run).into()))
    }

    /// A title as HTML: a line of words, some in code.
    fn title(&self, text: &str) -> String {
        // No text of a test holds it.
        let part = if self.links_across_comments { "" } else { "\0" };
        linked(&text.replace("<!-- -->", part))
    }
}

/// Whether a piece of HTML is a comment, whole or a line of one.
fn is_comment(html: &str) -> bool {
    let html = html.trim();
    html.starts_with("<!--") && html.ends_with("-->")
}

/// `text` as HTML, its references linked; a NUL parts a word and shows nothing.
fn linked(text: &str) -> String {
    let words = text.split_inclusive(char::is_whitespace).map(|word| {
        let (word, space) = word.split_at(word.trim_end().len());
        let code = word
            .strip_prefix('`')
            .and_then(|word| word.strip_suffix('`'));
        let shown = escape_html(code.unwrap_or(word));
        let shown = match code {
            Some(_) => format!("<code>{shown}</code>"),
            None if is_tracked(word) => {
                format!("<a href=\"https://tracker/{shown}\">{shown}</a>")
            }
            None => shown,
        };
        shown + space
    });
    words.collect::<String>().replace('\0', "")
}

impl Forge {
    /// Serves the render endpoint, or answers `404` for it, as a forge without one does.
    pub fn set_render_endpoint(&self, served: bool) {
        self.state().rendering.no_endpoint = !served;
    }

    /// Shows an issue's page, or answers `404` for it, as a forge that shows its pages to a
    /// session alone does.
    pub fn set_issue_pages(&self, shown: bool) {
        self.state().rendering.no_pages = !shown;
    }

    /// Makes the forge link a reference that an empty comment parts, where it links it nowhere
    /// by default: the comment is then no technique for it.
    pub fn set_links_across_comments(&self, links: bool) {
        self.state().rendering.links_across_comments = links;
    }
}

impl ForgeState {
    /// How the forge renders in the repositories of that name.
    fn rendering_in(&self, name: &str) -> Rendering {
        let past = name != SCRATCH && self.disagrees(Disagreement::LinksPastTheProof);
        Rendering {
            links_across_comments: self.rendering.links_across_comments || past,
            ..self.rendering
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Text {
    text: String,
}

pub(super) async fn render(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    Query(Text { text }): Query<Text>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    let state = forge.state();
    if state.rendering.no_endpoint || !state.repositories.contains_key(&(owner, name.clone())) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut html = state.rendering_in(&name).body(&text);
    if state.disagrees(Disagreement::EndpointRendersApart) {
        html = format!("<section>{html}</section>");
    }
    Json(api::Rendered { html }).into_response()
}

pub(super) async fn issue(
    State(forge): State<Forge>,
    Segments((owner, name, number)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    let state = forge.state();
    if state.rendering.no_pages {
        return StatusCode::NOT_FOUND.into_response();
    }
    let rendering = state.rendering_in(&name);
    let repository = state.repositories.get(&(owner, name));
    let issues = repository.and_then(|repository| state.issues.get(&repository.id));
    let Some(issue) = issues.and_then(|issues| issues.get(&number)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let rendered = api::RenderedIssue {
        title: rendering.title(&issue.title),
        body: rendering.body(issue.body.as_deref().unwrap_or_default()),
    };
    Json(rendered).into_response()
}
