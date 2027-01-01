// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A release's title, cut to what the destination keeps (FJ-21, GL-23), and its body: the header
//! block with its attribution, dated by its publication, and the fields the destination has no
//! place for, then the source text (ENG-45, ENG-47, ENG-48).

use strait_sdk::model::Release;
use strait_sdk::protocol::{ComposeText, SourceText, TextKind, TextLimit};

use super::layout::{After, Layout, Part, fixed, text_span};
use super::{Resolved, Source, attribution, cut_title, full_title, marker, too_long};

/// What of a release the destination doesn't hold, or not whole, and its fields line holds
/// instead (ENG-48).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ReleaseFields {
    /// The longest title it keeps whole, which a longer one is cut to (FJ-21, GL-23).
    pub(crate) title_limit: Option<TextLimit>,
    /// That it is a prerelease, which GitLab has no field for (ADR 0014).
    pub(crate) prerelease: bool,
    /// The labels of its assets, which Forgejo has no field for (FJ-29).
    pub(crate) labels: bool,
}

/// A release's title as the destination gets it, which is native and needs no `compose` (ADR
/// 0014), and its body, ready for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReleaseTexts {
    pub(crate) title: String,
    pub(crate) body: ComposeText,
}

/// Cuts a release's title to what the destination keeps, and lays its body out for `compose`.
/// `title` is the one its copy has: its name, or its tag's where the source gives it none.
/// `resolved` holds its body's spans, as [`release_parse_texts`] asks for them.
pub(crate) fn release(
    release: &Release,
    title: &str,
    source: &Source<'_>,
    resolved: &[Resolved],
    shown: ReleaseFields,
) -> ReleaseTexts {
    let mut body = Layout::open(&marker::comment(&release.origin));
    attribution(&mut body, &release.author, release.published_at, source);
    body.line(fields(release, title, shown));
    let laid_out = body.finish(After {
        text: release.body.as_ref().map_or("", |body| body.text.as_str()),
        resolved: resolved.first(),
        minimized: None,
        reactions: &[],
    });
    ReleaseTexts {
        title: shown
            .title_limit
            .map_or_else(|| title.to_string(), |limit| cut_title(title, limit)),
        body: laid_out.body,
    }
}

/// The fields line, in ADR 0014's order: the full title when cut, then `Pre-release · Assets:
/// app-linux.tar.gz (Linux build), app.zip (Windows build)` (ENG-48).
fn fields(release: &Release, title: &str, shown: ReleaseFields) -> Vec<Vec<Part>> {
    let mut items = Vec::new();
    if too_long(title, shown.title_limit) {
        items.push(full_title(title));
    }
    if shown.prerelease && release.prerelease {
        items.push(vec![fixed("Pre-release")]);
    }
    let mut assets = Vec::new();
    for asset in &release.assets {
        let label = asset.label.as_deref().filter(|label| !label.is_empty());
        if let Some(label) = label.filter(|_| shown.labels) {
            assets.push(fixed(if assets.is_empty() { "Assets: " } else { ", " }));
            assets.extend([
                text_span(&asset.name),
                fixed(" ("),
                text_span(label),
                fixed(")"),
            ]);
        }
    }
    if !assets.is_empty() {
        items.push(assets);
    }
    items
}

/// The source texts `parse` reads for a release: its body, if it has one.
pub(crate) fn release_parse_texts(release: &Release) -> Vec<SourceText> {
    release
        .body
        .iter()
        .filter(|body| !body.text.is_empty())
        .map(|body| SourceText {
            kind: TextKind::Body,
            text: body.text.clone(),
        })
        .collect()
}
