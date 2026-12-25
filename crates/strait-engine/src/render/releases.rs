// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A release's body: the header block with its attribution, dated by its publication, and the
//! fields the destination has no place for, then the source text (ENG-45, ENG-47, ENG-48).

use strait_sdk::model::Release;
use strait_sdk::protocol::{ComposeText, SourceText, TextKind};

use super::layout::{After, Layout, Part, fixed, text_span};
use super::{Resolved, Source, attribution, marker};

/// The fields of a release that the fields line holds, where the destination doesn't.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ReleaseFields {
    /// That it is a prerelease, which GitLab has no field for (ADR 0014).
    pub(crate) prerelease: bool,
    /// The labels of its assets, which Forgejo has no field for (FJ-29).
    pub(crate) labels: bool,
}

/// Lays a release's body out for `compose`. `resolved` holds its body's spans, as
/// [`release_parse_texts`] asks for them.
pub(crate) fn release(
    release: &Release,
    source: &Source<'_>,
    resolved: &[Resolved],
    shown: ReleaseFields,
) -> ComposeText {
    let mut body = Layout::open(&marker::comment(&release.origin));
    attribution(&mut body, &release.author, release.published_at, source);
    body.line(fields(release, shown));
    let laid_out = body.finish(After {
        text: release.body.as_ref().map_or("", |body| body.text.as_str()),
        resolved: resolved.first(),
        minimized: None,
        reactions: &[],
    });
    laid_out.body
}

/// `Pre-release · Assets: app-linux.tar.gz (Linux build), app.zip (Windows build)` (ADR 0014).
fn fields(release: &Release, shown: ReleaseFields) -> Vec<Vec<Part>> {
    let mut items = Vec::new();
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
