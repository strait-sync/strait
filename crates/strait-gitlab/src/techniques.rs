// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The neutralisation techniques per syntax, and what proves them on an instance (GL-12, NEU-8
//! to NEU-10, NEU-15 to NEU-19): the render endpoint asked inside a replica, on a release line
//! where the kit proved that it renders as storage does; the table the kit fills; the scratch
//! namespace.
//!
//! A proof writes what `compose` does with every technique on, and reads what GitLab renders.
//! In the scratch namespace it writes one issue, in a private project it creates there, and
//! reads the HTML GitLab stored of it, by GraphQL. No endpoint renders a quick action: that
//! issue proves it alone (NEU-17), by two commands that set a due date each, of which GitLab
//! must run the first, written as it is, and not the second.
//!
//! GitLab says in what it renders that it took a character for text, which holds whether the
//! instance links something there or not: what its Enterprise Edition alone links is proven on
//! the Community Edition too.

use std::borrow::Cow;

use async_trait::async_trait;
use gitlab::api::endpoint_prelude::*;
use gitlab::api::namespaces::Namespace as GetNamespace;
use gitlab::api::projects::Project as GetProject;
use serde::Deserialize;
use serde_json::json;
use strait_sdk::model::{ObjectFormat, Visibility};
use strait_sdk::protocol::{
    ComposeText, Outcome, RepositoryPath, ScratchFailure, Syntax, Technique, TextKind,
};
use strait_sdk::techniques::{
    Candidate, Evidence, InUse, KitProofs, Prover, SCRATCH, Sample, Sheet, Shown, scratch_failure,
    unreached,
};

use crate::client::Client;
use crate::compose::{Options, compose};
use crate::instance::release_line;
use crate::issues::CreateIssue;
use crate::projects::{CreateProject, Project};
use crate::repositories::built;

/// What the kit proved, by release line, which is a GitLab major and minor (KIT-4). None of its
/// cases ran yet: a line enters from a passing run alone, never from a measure made another way.
pub(crate) const PROVEN: KitProofs = KitProofs {
    rendering: &[],
    techniques: &[],
};

/// The due date the command written as it is sets, and the one a backslash keeps from being
/// set: GitLab runs a text's commands in order, so that the second would win.
const DUE: [&str; 2] = ["2030-01-01", "2031-01-01"];

/// What a proof writes of each syntax, in the forms that take its technique, and whether
/// GitLab links it in a title (NEU-5, NEU-9), which has room for the first form alone. No
/// account has a name of one letter. A quick action isn't on a sheet.
const SYNTAXES: [(Syntax, Technique, &[&str], bool); 18] = {
    use Syntax::*;
    use Technique::{Backslash, InlineCode};
    [
        (Number, Backslash, &["#1", "[issue:1]"], true),
        (Pull, Backslash, &["!1"], true),
        (Snippet, Backslash, &["$1"], true),
        (Label, Backslash, &["~scratch"], false),
        (Milestone, Backslash, &["%scratch"], false),
        (Epic, Backslash, &["&1", "[epic:1]"], true),
        (Iteration, Backslash, &["*iteration:1", "[cadence:1]"], true),
        (Vulnerability, Backslash, &["[vulnerability:1]"], true),
        (FeatureFlag, Backslash, &["[feature_flag:1]"], true),
        (Alert, Backslash, &["^alert#1"], true),
        (Contact, Backslash, &["[contact:a]"], true),
        // A title links the first form alone.
        (WikiLink, Backslash, &["[wiki_page:a]", "[[a]]"], true),
        (Mention, Backslash, &["@a"], true),
        (QuickAction, Backslash, &[], false),
        (CrossCommit, InlineCode, &["a/b@0123456"], true),
        (CommitRange, InlineCode, &["0123456...abcdef0"], true),
        (ExternalReference, InlineCode, &["ABC-1"], true),
        (Project, InlineCode, &["a/b>"], false),
    ]
};

/// The technique of each syntax, in bodies and in the titles that link it. Inline code is the
/// fallback of each (NEU-14, NEU-18).
pub(crate) fn candidates() -> Vec<Candidate> {
    let of = |(syntax, technique, _, titled): (Syntax, Technique, _, bool)| {
        let title = titled.then_some((TextKind::Title, Technique::InlineCode));
        let places = std::iter::once((TextKind::Body, technique)).chain(title);
        places.map(move |(place, technique)| Candidate {
            syntax,
            place,
            technique,
            fallback: Technique::InlineCode,
        })
    };
    SYNTAXES.into_iter().flat_map(of).collect()
}

/// `text` as `compose` writes it with every technique on.
fn written(place: TextKind, text: &str) -> Result<String, Outcome> {
    let text = ComposeText {
        kind: place,
        text: text.to_string(),
        spans: Vec::new(),
        blocks: Vec::new(),
    };
    let options = Options {
        techniques: &InUse::every(&candidates()),
        external_tracker: true,
        command_ran: false,
    };
    Ok(compose(&text, options)?.text)
}

/// The samples of `place`: each form of each syntax but the quick action.
pub(crate) fn sheet(place: TextKind) -> Result<Sheet, Outcome> {
    let mut samples = Vec::new();
    for (syntax, technique, forms, titled) in SYNTAXES {
        let forms = match place {
            TextKind::Body => forms,
            TextKind::Title => &forms[..usize::from(titled)],
        };
        for form in forms {
            samples.push(Sample {
                syntax,
                source: form.to_string(),
                written: written(place, form)?,
                evidence: match (place, technique) {
                    // GitLab says nothing of an escaped bracket.
                    (TextKind::Body, Technique::Backslash) if form.starts_with("[[") => {
                        Evidence::Contrast
                    }
                    (TextKind::Body, Technique::Backslash) => {
                        Evidence::Within("<span data-escaped-char")
                    }
                    _ => Evidence::Within("<code"),
                },
            });
        }
    }
    Ok(Sheet::new(place, samples))
}

/// The issue of a proof: two commands, the second written as `compose` does, then the sheet.
pub(crate) fn description(sheet: &Sheet) -> Result<String, Outcome> {
    let [run, kept] = DUE.map(|date| format!("/due {date}"));
    let kept = written(TextKind::Body, &kept)?;
    Ok(format!("{run}\n{kept}\n\n{}", sheet.text()))
}

/// The proofs of one instance.
pub(crate) struct Proofs<'a>(pub(crate) &'a Client);

/// `POST /markdown`: a text as GitLab renders it inside a project. Hand-written: the `gitlab`
/// crate has no endpoint for it (GL-1).
#[derive(Debug)]
pub(crate) struct RenderMarkdown<'a> {
    pub(crate) text: &'a str,
    pub(crate) project: &'a str,
}

impl Endpoint for RenderMarkdown<'_> {
    fn method(&self) -> Method {
        Method::POST
    }

    fn endpoint(&self) -> Cow<'static, str> {
        "markdown".into()
    }

    fn body(&self) -> Result<Option<(&'static str, Vec<u8>)>, BodyError> {
        JsonParams::into_body(&json!({ "text": self.text, "project": self.project, "gfm": true }))
    }
}

#[derive(Deserialize)]
struct Rendered {
    html: String,
}

/// The namespace of a path: a group, or an account's own.
#[derive(Deserialize)]
struct Found {
    id: u64,
    full_path: String,
}

/// The issue of a proof as its create answers it, with what its commands did.
#[derive(Deserialize)]
struct Proof {
    iid: u64,
    due_date: Option<String>,
}

/// The HTML GitLab stored of an issue. REST answers none.
const STORED_QUERY: &str = "query($project: ID!, $issue: String!) { \
    project(fullPath: $project) { issue(iid: $issue) { titleHtml descriptionHtml } } }";

#[derive(Deserialize)]
struct Stored {
    project: Option<StoredProject>,
}

#[derive(Deserialize)]
struct StoredProject {
    issue: Option<StoredIssue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredIssue {
    title_html: Option<String>,
    description_html: Option<String>,
}

#[async_trait]
impl Prover for Proofs<'_> {
    fn candidates(&self) -> Vec<Candidate> {
        candidates()
    }

    fn line(&self, version: &str) -> Option<String> {
        release_line(version)
    }

    /// With the replica as its project: without one, GitLab renders another way, and proves
    /// nothing (NEU-16).
    async fn render(&self, replica: &RepositoryPath) -> Result<Option<Shown>, Outcome> {
        let sheet = sheet(TextKind::Body)?;
        let render = RenderMarkdown {
            text: &sheet.text(),
            project: &format!("{}/{}", replica.owner, replica.name),
        };
        match self.0.get::<Rendered, _>(&render).await {
            Ok(rendered) => Ok(Some(sheet.read(&rendered.html))),
            Err(refusal) => unreached(refusal.outcome),
        }
    }

    async fn scratch(&self, namespace: &str) -> Result<Result<Shown, ScratchFailure>, Outcome> {
        self.stored(namespace).await.or_else(scratch_failure)
    }
}

impl Proofs<'_> {
    /// What GitLab made of a new issue of the scratch namespace that holds both sheets.
    async fn stored(&self, namespace: &str) -> Result<Result<Shown, ScratchFailure>, Outcome> {
        let project = self.project(namespace).await?;
        let body = sheet(TextKind::Body)?;
        let title = sheet(TextKind::Title)?;
        let created: Proof = self
            .0
            .get(&CreateIssue {
                project: project.id,
                title: &title.text(),
                description: Some(&description(&body)?),
                labels: &[],
                milestone_id: None,
                discussion_locked: None,
                iid: None,
                created_at: None,
            })
            .await?;
        let variables = json!({
            "project": format!("{}/{}", project.namespace.full_path, project.path),
            "issue": created.iid.to_string(),
        });
        let stored = self.0.graphql::<Stored>(STORED_QUERY, variables).await;
        let project = stored.ok().and_then(|stored| stored.project);
        let Some(StoredIssue {
            title_html: Some(title_html),
            description_html: Some(body_html),
        }) = project.and_then(|project| project.issue)
        else {
            return Ok(Err(ScratchFailure::Unreadable));
        };
        let mut shown = body.read(&body_html);
        shown.extend(title.read(&title_html));
        // The first command ran, and the second is text.
        let [run, kept] = DUE;
        let held = created.due_date.as_deref() == Some(run) && body_html.contains(kept);
        shown.insert((Syntax::QuickAction, TextKind::Body), held);
        Ok(Ok(shown))
    }

    /// The scratch namespace's project, created the first time. One found under another
    /// namespace isn't it: GitLab answers the path of a project that was moved with where it is
    /// now, which may be a destination.
    async fn project(&self, namespace: &str) -> Result<Project, Outcome> {
        let refused = || Outcome::refused("a project of the scratch namespace");
        let path = format!("{namespace}/{SCRATCH}");
        let get = built(GetProject::builder().project(path).build())?;
        let project = match self.0.get::<Project, _>(&get).await.map_err(Outcome::from) {
            Err(Outcome::NotFound) => {
                let get = built(GetNamespace::builder().namespace(namespace).build())?;
                let found: Found = self.0.get(&get).await?;
                if !found.full_path.eq_ignore_ascii_case(namespace) {
                    return Err(refused());
                }
                self.0
                    .get(&CreateProject {
                        namespace_id: found.id,
                        path: SCRATCH,
                        visibility: Visibility::Private,
                        object_format: ObjectFormat::Sha1,
                        default_branch: None,
                        features_off: true,
                    })
                    .await?
            }
            found => found?,
        };
        let owner = &project.namespace.full_path;
        if !owner.eq_ignore_ascii_case(namespace) || project.pending_deletion() {
            return Err(refused());
        }
        Ok(project)
    }
}
