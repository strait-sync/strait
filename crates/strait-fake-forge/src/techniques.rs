// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The neutralisation techniques, and what proves them on an instance (NEU-15 to NEU-20): the
//! fake forge links one syntax, an external tracker's `ABC-N`, on the connector that declares
//! one (see [`FakeForge::numbering`]). The other declares no technique.
//!
//! A connector says what it has with [`Prover::candidates`], asks its forge's render endpoint in
//! [`Prover::render`], which writes nothing, and writes in the scratch namespace alone, in
//! [`Prover::scratch`]; the SDK picks for each syntax.

use async_trait::async_trait;
use http::Method;
use strait_sdk::model::{IssueState, ObjectFormat};
use strait_sdk::protocol::{
    Compose, ComposeText, Outcome, RepositoryPath, ScratchFailure, Syntax, Technique, TextKind,
};
use strait_sdk::techniques::{
    Candidate, Evidence, InUse, KitProofs, ProvenTechnique, Prover, SCRATCH, Sample, Sheet, Shown,
    scratch_failure, unreached,
};

use crate::{FakeForge, api, text};

/// What the kit proved, by major version, which a release of a connector ships (NEU-16, NEU-17).
/// The fake forge's are given: 3 renders as it stores, and 4 is in the table.
pub(crate) const PROVEN: KitProofs = KitProofs {
    rendering: &["3"],
    techniques: &[
        ProvenTechnique {
            syntax: Syntax::ExternalReference,
            place: TextKind::Body,
            technique: Technique::EmptyComment,
            lines: &["4"],
        },
        ProvenTechnique {
            syntax: Syntax::ExternalReference,
            place: TextKind::Title,
            technique: Technique::InlineCode,
            lines: &["4"],
        },
    ],
};

#[async_trait]
impl Prover for FakeForge {
    fn candidates(&self) -> Vec<Candidate> {
        let of = |place, technique| Candidate {
            syntax: Syntax::ExternalReference,
            place,
            technique,
            fallback: Technique::InlineCode,
        };
        if !self.numbering {
            return Vec::new();
        }
        vec![
            of(TextKind::Body, Technique::EmptyComment),
            of(TextKind::Title, Technique::InlineCode),
        ]
    }

    fn line(&self, version: &str) -> Option<String> {
        version.split('.').next().map(str::to_string)
    }

    async fn render(&self, replica: &RepositoryPath) -> Result<Option<Shown>, Outcome> {
        let sheet = self.sheet(TextKind::Body)?;
        let mut url = self.api(["repositories", &replica.owner, &replica.name, "rendered"]);
        url.query_pairs_mut().append_pair("text", &sheet.text());
        match self.get::<api::Rendered>(url).await {
            Ok(rendered) => Ok(Some(sheet.read(&rendered.html))),
            Err(outcome) => unreached(outcome),
        }
    }

    async fn scratch(&self, namespace: &str) -> Result<Result<Shown, ScratchFailure>, Outcome> {
        self.stored(namespace).await.or_else(scratch_failure)
    }
}

impl FakeForge {
    /// The one sample of `place`, written as `compose` does with every technique on.
    fn sheet(&self, place: TextKind) -> Result<Sheet, Outcome> {
        let candidates = self.candidates();
        let source = "ABC-1";
        let arguments = Compose {
            texts: vec![ComposeText {
                kind: place,
                text: source.to_string(),
                spans: Vec::new(),
                blocks: Vec::new(),
            }],
            external_tracker: Some(true),
            command_ran: None,
            techniques: Vec::new(),
        };
        let composed = text::compose_with(arguments, &InUse::every(&candidates))?;
        let samples = composed.into_iter().map(|composed| Sample {
            syntax: Syntax::ExternalReference,
            source: source.to_string(),
            written: composed.text,
            evidence: match place {
                TextKind::Body => Evidence::Contrast,
                TextKind::Title => Evidence::Within("<code"),
            },
        });
        Ok(Sheet::new(place, samples.collect()))
    }

    /// What a new issue of the scratch namespace shows of both sheets.
    async fn stored(&self, namespace: &str) -> Result<Result<Shown, ScratchFailure>, Outcome> {
        let (title, body) = (self.sheet(TextKind::Title)?, self.sheet(TextKind::Body)?);
        let repository = self.scratch_repository(namespace).await?;
        let issues = [
            "repositories",
            &repository.owner,
            &repository.name,
            "issues",
        ];
        let create = api::CreateIssue {
            title: title.text(),
            body: Some(body.text()),
            state: IssueState::Open,
            labels: Vec::new(),
            milestone: None,
            number: None,
            created_at: None,
        };
        let issue: api::Issue = self
            .call(Method::POST, self.api(issues), Some(&create))
            .await?;
        let number = issue.number.to_string();
        let page = issues.into_iter().chain([number.as_str(), "rendered"]);
        let Ok(rendered) = self.get::<api::RenderedIssue>(self.api(page)).await else {
            return Ok(Err(ScratchFailure::Unreadable));
        };
        let mut shown = body.read(&rendered.body);
        shown.extend(title.read(&rendered.title));
        Ok(Ok(shown))
    }

    /// The scratch namespace's repository, created the first time. One found under another
    /// namespace was moved there, a destination perhaps: nothing is written in it.
    async fn scratch_repository(&self, namespace: &str) -> Result<api::Repository, Outcome> {
        let url = self.api(["repositories", namespace, SCRATCH]);
        let repository = match self.get::<api::Repository>(url).await {
            Err(Outcome::NotFound) => {
                let create = api::CreateRepository {
                    name: SCRATCH.to_string(),
                    private: true,
                    object_format: ObjectFormat::Sha1,
                    default_branch: None,
                };
                let url = self.api(["namespaces", namespace, "repositories"]);
                self.call(Method::POST, url, Some(&create)).await?
            }
            found => found?,
        };
        if !repository.owner.eq_ignore_ascii_case(namespace) {
            return Err(Outcome::refused("a repository of the scratch namespace"));
        }
        Ok(repository)
    }
}
