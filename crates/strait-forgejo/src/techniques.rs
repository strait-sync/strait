// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The neutralisation techniques per syntax, and what proves them on an instance (FJ-7, FJ-12,
//! NEU-11 to NEU-19): the render endpoint of a replica, on a release line where the kit proved
//! that it renders as storage does; the table the kit fills; the scratch namespace.
//!
//! A proof writes what `compose` does with every technique on, and reads what Forgejo renders.
//! In the scratch namespace it writes one issue, in a repository it creates there, and reads the
//! issue's page: no route of the API answers a stored text as rendered. Forgejo shows a private
//! repository's pages to a session alone, never to a token, so that one is public.

use async_trait::async_trait;
use bytes::Bytes;
use forgejo_api::structs::{Issue, Organization, Repository};
use http::Request;
use serde_json::json;
use strait_sdk::model::{ObjectFormat, Visibility};
use strait_sdk::protocol::{
    ComposeText, Namespace, NamespaceKind, Outcome, ReplicaRepository, RepositoryPath,
    ScratchFailure, Syntax, Technique, TextKind,
};
use strait_sdk::techniques::{
    Candidate, Evidence, InUse, KitProofs, Prover, SCRATCH, Sample, Sheet, Shown, scratch_failure,
    unreached,
};
use strait_sdk::transport::HttpService;

use crate::compose::{Options, compose};
use crate::endpoints::{Endpoints, Route};
use crate::repositories::create_repository_request;
use crate::write::json_request;
use crate::{call, decode, missing};

/// What the kit proved, by release line, which is a Forgejo major (KIT-4). None of its cases ran
/// yet: a line enters from a passing run alone, never from a measure made another way.
pub(crate) const PROVEN: KitProofs = KitProofs {
    rendering: &[],
    techniques: &[],
};

/// What Forgejo links (NEU-6), whether it starts with its sigil, and what a proof writes of it:
/// the comment is for those that do (NEU-11), and inline code for the others (NEU-12). Forgejo
/// links a mention of an account it has alone, for which the token's own stands.
const SYNTAXES: [(Syntax, bool, &str); 10] = [
    (Syntax::Number, true, "#1"),
    (Syntax::Pull, true, "!1"),
    (Syntax::CrossNumber, false, "strait/scratch#1"),
    (Syntax::CrossPull, false, "strait/scratch!1"),
    (Syntax::CrossCommit, false, "strait/scratch@0123456"),
    (Syntax::WikiLink, false, "[[Scratch]]"),
    (Syntax::Mention, true, "@{login}"),
    (Syntax::FederatedMention, true, "@strait@example.org"),
    (Syntax::FederatedPull, true, "!strait@example.org"),
    (Syntax::ExternalReference, false, "ABC-1"),
];

/// The technique of each syntax, in bodies and in titles, with its fallback (NEU-18).
pub(crate) fn candidates() -> Vec<Candidate> {
    let of = |(syntax, sigil, _): (Syntax, bool, &str)| {
        let body = if sigil {
            Technique::EmptyComment
        } else {
            Technique::InlineCode
        };
        [
            (TextKind::Body, body, Technique::InlineCode),
            (
                TextKind::Title,
                Technique::InlineCode,
                Technique::FullwidthSigil,
            ),
        ]
        .map(|(place, technique, fallback)| Candidate {
            syntax,
            place,
            technique,
            fallback,
        })
    };
    SYNTAXES.into_iter().flat_map(of).collect()
}

/// The release line of a version Forgejo reports, such as `17.0.3+gitea-1.22.0`: its major.
pub(crate) fn line(version: &str) -> Option<String> {
    let major = version
        .trim_start_matches('v')
        .split(['.', '+', '-'])
        .next();
    let major: u64 = major?.parse().ok()?;
    Some(major.to_string())
}

/// What a proof takes: the instance, and the account whose own name a sample mentions, since
/// Forgejo links an account that exists alone.
pub(crate) struct Proofs<'a> {
    pub(crate) transport: &'a HttpService,
    pub(crate) endpoints: &'a Endpoints,
    pub(crate) login: &'a str,
}

/// The samples of `place`, each written as `compose` does with every technique on.
pub(crate) fn sheet(place: TextKind, login: &str) -> Result<Sheet, Outcome> {
    let candidates = candidates();
    let techniques = InUse::every(&candidates);
    let samples = candidates
        .iter()
        .filter(|candidate| candidate.place == place)
        .zip(SYNTAXES)
        .map(|(candidate, (_, _, source))| {
            let source = source.replace("{login}", login);
            let text = ComposeText {
                kind: place,
                text: source.clone(),
                spans: Vec::new(),
                blocks: Vec::new(),
            };
            let options = Options {
                external_tracker: true,
                techniques: &techniques,
            };
            Ok(Sample {
                syntax: candidate.syntax,
                source,
                written: compose(&text, options)?.text,
                evidence: match candidate.technique {
                    // Forgejo links each of those whether it names something or not.
                    Technique::EmptyComment => Evidence::Contrast,
                    _ => Evidence::Within("<code"),
                },
            })
        });
    Ok(Sheet::new(place, samples.collect::<Result<_, Outcome>>()?))
}

#[async_trait]
impl Prover for Proofs<'_> {
    fn candidates(&self) -> Vec<Candidate> {
        candidates()
    }

    fn line(&self, version: &str) -> Option<String> {
        line(version)
    }

    /// `comment` mode, inside the replica: the top-level endpoint has no repository, and proves
    /// nothing (NEU-16).
    async fn render(&self, replica: &RepositoryPath) -> Result<Option<Shown>, Outcome> {
        let sheet = sheet(TextKind::Body, self.login)?;
        let body = json!({ "Text": sheet.text(), "Mode": "comment" });
        let request = json_request(self.endpoints, &Route::Render(replica), &body);
        match call(self.transport, request).await {
            Ok(html) => Ok(Some(sheet.read(&String::from_utf8_lossy(&html)))),
            Err(outcome) => unreached(outcome),
        }
    }

    async fn scratch(&self, namespace: &str) -> Result<Result<Shown, ScratchFailure>, Outcome> {
        let (body, title) = (
            sheet(TextKind::Body, self.login)?,
            sheet(TextKind::Title, self.login)?,
        );
        let page = match self.stored(namespace, &body, &title).await {
            Ok(page) => call(self.transport, page).await,
            Err(outcome) => return scratch_failure(outcome),
        };
        let page = page.unwrap_or_default();
        let page = String::from_utf8_lossy(&page);
        if !body.is_on(&page) {
            return Ok(Err(ScratchFailure::Unreadable));
        }
        let mut shown = body.read(&page);
        shown.extend(title.read(&page));
        Ok(Ok(shown))
    }
}

impl Proofs<'_> {
    /// Stores a new issue of the scratch namespace that holds both sheets: the request of its
    /// page.
    async fn stored(
        &self,
        namespace: &str,
        body: &Sheet,
        title: &Sheet,
    ) -> Result<Request<Bytes>, Outcome> {
        let repository = self.repository(namespace).await?;
        let issue = json!({ "title": title.text(), "body": body.text() });
        let request = json_request(self.endpoints, &Route::CreateIssue(&repository), &issue);
        let issue: Issue = decode(call(self.transport, request).await?)?;
        let number = issue.number.and_then(|number| u64::try_from(number).ok());
        let number = number.ok_or_else(|| missing("number"))?;
        let page = Route::IssuePage(&repository, number);
        Ok(self.endpoints.request(&page, None))
    }

    /// The scratch namespace's repository, created the first time. Forgejo sends the old name of
    /// a repository that was moved, or of an organization that was renamed, to where it is now,
    /// which may be a destination: nothing is written under another name than the configured one.
    async fn repository(&self, namespace: &str) -> Result<RepositoryPath, Outcome> {
        let refused = || Outcome::refused("a repository of the scratch namespace");
        let path = RepositoryPath {
            owner: namespace.to_string(),
            name: SCRATCH.to_string(),
        };
        let get = self.endpoints.request(&Route::Repository(&path), None);
        let found = match call(self.transport, get).await {
            Err(Outcome::NotFound) => {
                let kind = if namespace.eq_ignore_ascii_case(self.login) {
                    NamespaceKind::User
                } else {
                    let get = self
                        .endpoints
                        .request(&Route::Organization(namespace), None);
                    let found: Organization = decode(call(self.transport, get).await?)?;
                    let name = found.name.ok_or_else(|| missing("name"))?;
                    if !name.eq_ignore_ascii_case(namespace) {
                        return Err(refused());
                    }
                    NamespaceKind::Organization
                };
                let repository = ReplicaRepository {
                    path: None,
                    namespace: Some(Namespace {
                        kind,
                        login: namespace.to_string(),
                    }),
                    name: SCRATCH.to_string(),
                    visibility: Visibility::Public,
                    archived: None,
                    object_format: Some(ObjectFormat::Sha1),
                    default_branch: None,
                    features_off: None,
                    description: None,
                    topics: Vec::new(),
                };
                let create = create_repository_request(self.endpoints, &repository)?;
                call(self.transport, create).await?
            }
            found => found?,
        };
        let found: Repository = decode(found)?;
        let full_name = found.full_name.ok_or_else(|| missing("full_name"))?;
        if !full_name.eq_ignore_ascii_case(&format!("{namespace}/{SCRATCH}")) {
            return Err(refused());
        }
        Ok(path)
    }
}
