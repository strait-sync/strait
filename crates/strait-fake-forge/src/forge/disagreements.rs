// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The facts of the forge a test turns round, each one its connector pins or relies on: what
//! the conformance kit must then find (KIT-3). And the headers it announces a route's end with
//! (KIT-5).

use axum::http::{HeaderName, HeaderValue};
use axum::response::Response;
use strait_sdk::pins::Template;

use super::{Forge, ForgeState};

/// One fact the forge no longer answers as its connector takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Disagreement {
    /// A label's color reads otherwise each time it is read.
    ColorsChange,
    /// An edit of a comment is answered as the others and changes nothing.
    EditsAreIgnored,
    /// A comment moves no date of its issue.
    CommentsMoveNoDate,
    /// A deletion by anyone but an owner answers `404`, not `403`.
    LesserRoleIs404,
    /// The relations of the issues a detection named are listed as none.
    RelationsUnlisted,
    /// Those are listed with the number after its own for the issue at the other end.
    RelationsMisnumbered,
    /// The keys of a repository's issues are listed each with the number after its own.
    KeysMisnumbered,
    /// The old path of a repository transferred to another owner serves it, and says nothing.
    MovesAreSilent,
    /// An object that isn't there answers `410`, not `404`.
    MissingIs410,
    /// A text with a NUL character is refused with `422`, not `500`.
    NulIs422,
    /// A line of a comment that is an HTML comment alone isn't stored.
    CommentLinesAreDropped,
    /// Two labels with a prefix before `:`, U+200B, `:` exclude each other.
    ZeroWidthScopes,
    /// A reference that an empty comment parts is linked everywhere but in the repository a
    /// connector proves its techniques in.
    LinksPastTheProof,
    /// The render endpoint wraps what it renders.
    EndpointRendersApart,
    /// A command runs inside a code span too.
    CommandsRunInCode,
    /// A repository's name may end in `.git`.
    TakesRefusedNames,
    /// Listed milestones are due a day later than they were set.
    DueDatesShift,
    /// A repository's name may not start with a dot.
    RefusesDottedNames,
    /// An issue can be put in a closed milestone, where the forge's limits say it can't.
    ClosedMilestonesTaken,
    /// A new issue fills a gap in the numbers, but one a transferred issue left.
    GapsAreFilled,
    /// A repository's attachments are listed for whoever may push to it.
    UploadsListedForAll,
    /// The link to an attachment dies with its repository's old path.
    MovesBreakUploads,
    /// A private repository's attachments are served to a token.
    PrivateUploadsServed,
    /// An owner is told they own nothing.
    OwnersAreHidden,
    /// No workflow's schedule comes round.
    SchedulesNeverRun,
    /// Workflows run with every feature off, on their schedule alone.
    SchedulesRunAnyway,
    /// Workflows run with every feature off.
    WorkflowsRunAnyway,
    /// The longest title is a character shorter.
    ShorterTitles,
    /// The longest title is counted in bytes, whatever the forge says it counts.
    TitlesInBytes,
    /// A release's title has no limit, whatever an issue's has.
    ReleaseTitlesUnlimited,
    /// The longest topic is a character shorter.
    ShorterTopics,
    /// An issue is locked without a reason.
    LocksWithoutReason,
    /// A release takes its tag's date.
    ReleasesDatedByTag,
    /// A create in a full namespace is refused with `422`, saying nothing.
    FullIs422,
    /// A text too long for its database's column is cut.
    ColumnsCut,
    /// A user's repositories list those they collaborate on.
    CollaborationsListed,
}

/// The headers of a route that is going away.
pub(super) struct Deprecated {
    route: Template,
    headers: Vec<(HeaderName, HeaderValue)>,
}

impl Forge {
    /// Turns one fact round, until the forge is gone.
    pub fn disagree(&self, disagreement: Disagreement) {
        self.state().disagreements.insert(disagreement);
    }

    /// Announces the end of `route`, a method and a path under the forge's URL, on each answer
    /// it gives: `Deprecation` and `Sunset`, each as given.
    pub fn deprecate(&self, route: Template, deprecation: &str, sunset: &str) {
        let header = |name, value: &str| {
            let value = HeaderValue::from_str(value).expect("a header's value");
            (HeaderName::from_static(name), value)
        };
        self.state().deprecations.push(Deprecated {
            route,
            headers: vec![header("deprecation", deprecation), header("sunset", sunset)],
        });
    }
}

impl ForgeState {
    pub(super) fn disagrees(&self, disagreement: Disagreement) -> bool {
        self.disagreements.contains(&disagreement)
    }

    /// Adds what the forge announces of a route to an answer of it.
    pub(super) fn announce(&self, method: &str, path: &str, response: &mut Response) {
        for deprecated in &self.deprecations {
            if deprecated.route.matches(method, path) {
                response
                    .headers_mut()
                    .extend(deprecated.headers.iter().cloned());
            }
        }
    }
}
