// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The facts of a forge its connector relies on and nothing in the forge's API says: a status,
//! a limit, a rule, a list (KIT-3).
//!
//! A connector holds them in its own code, as the constants it works with, and gathers them in
//! one [`Pins`] for the conformance kit, whose cases assert that a live forge still answers so.
//! Nothing pinned changes at run time: a fact that no longer holds fails a run of the kit, and
//! a person changes the connector.
//!
//! A fact left out is one the connector doesn't rely on: the kit skips its case, and says so.

use http::StatusCode;

use crate::protocol::TextLimit;

/// Every fact a connector pins.
#[derive(Debug, Clone, Copy, Default)]
pub struct Pins {
    /// The requests it builds, which are also how a report names one.
    pub routes: Routes,
    /// The release line of a version the instance reports, as
    /// [`KitProofs`](crate::techniques::KitProofs) names it: none for a forge without lines.
    pub line: Option<fn(&str) -> Option<String>>,
    /// The statuses it classifies, each by what provokes it.
    pub answers: &'static [Answer],
    /// The longest title the forge keeps whole, an issue's or a release's, in the unit it counts.
    pub title_limit: Option<TextLimit>,
    /// The longest topic the forge keeps, in characters.
    pub topic_limit: Option<usize>,
    /// The longest milestone title, label name and label description, in characters, that the
    /// forge holds on every database it runs on. A longer one is held whole on some, and fails
    /// alone on the others: a `500`, from a forge that answers the read after it (PROTO-25).
    pub column_limit: Option<usize>,
    /// Whether the forge refuses to lock an issue without a reason.
    pub lock_needs_reason: bool,
    /// The lines the forge runs as commands in a body, each as one starts: `/close`.
    pub quick_actions: &'static [&'static str],
    /// The names the forge refuses a repository, for each of which `derive_path` gives another.
    pub refused_names: &'static [RefusedName],
    /// The labels the forge treats as exclusive, and how the connector writes one.
    pub scoped_labels: Option<ScopedLabels>,
    /// Whether an owner's create sets an issue's number, one below the highest included, and
    /// the forge never fills a gap.
    pub issue_numbers: bool,
    /// How the forge serves what is uploaded to it.
    pub uploads: Option<Uploads>,
    /// The token scopes the connector's documentation lists for an organization, no fewer and no
    /// more.
    pub token_scopes: &'static [&'static str],
    /// Those it lists for a user's own namespace, where it writes to one.
    pub personal_token_scopes: &'static [&'static str],
    /// Whether a replica created with its features off runs no workflow.
    pub features_off_stop_workflows: bool,
    /// Where a release's date comes from, on a forge that takes none.
    pub release_dates: Option<ReleaseDates>,
}

/// The requests a connector builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Routes {
    /// Every one of them, a closed list: a request that isn't on it is a defect (FJ-41).
    Closed(&'static [Template]),
    /// The fixed words of their paths, for a connector with no closed list: any other segment
    /// is a value, which no report shows.
    Words(&'static [&'static str]),
}

impl Default for Routes {
    fn default() -> Self {
        Routes::Words(&[])
    }
}

/// A route template: a method and a path under the instance's URL, `{name}` standing for one
/// segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Template {
    pub method: &'static str,
    pub path: &'static str,
}

impl Template {
    pub const fn new(method: &'static str, path: &'static str) -> Template {
        Template { method, path }
    }

    /// Whether a request's method and path are of this template.
    pub fn matches(&self, method: &str, path: &str) -> bool {
        let segments = path.trim_start_matches('/').split('/');
        let mut pattern = self.path.trim_start_matches('/').split('/');
        self.method == method
            && segments
                .map(Some)
                .chain([None])
                .all(|segment| match (pattern.next(), segment) {
                    (None, None) => true,
                    (Some(word), Some(segment)) if word.starts_with('{') => !segment.is_empty(),
                    (word, segment) => word == segment,
                })
    }
}

/// The first of `routes` that a request's method and path match: one with a fixed word where
/// another has a value goes before it.
pub fn template_of(routes: &[Template], method: &str, path: &str) -> Option<Template> {
    routes
        .iter()
        .copied()
        .find(|route| route.matches(method, path))
}

/// A status the forge answers, and what the connector makes of it (PROTO-27).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answer {
    pub to: Provocation,
    /// A `5xx` whose outcome is `validation` is one the forge answers for a body it refuses,
    /// which the connector takes nothing else for. A `500` with another is one the connector
    /// tells by the read after it (PROTO-25).
    pub status: u16,
    /// The outcome's name, as [`Outcome::name`](crate::protocol::Outcome::name) gives it.
    pub outcome: &'static str,
}

impl Answer {
    pub const fn new(to: Provocation, status: StatusCode, outcome: &'static str) -> Answer {
        Answer {
            to,
            status: status.as_u16(),
            outcome,
        }
    }
}

/// What the kit does to have the forge answer an error: a closed list, each something any
/// connector's operations can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Provocation {
    /// A read of an object that isn't there, in a repository that is.
    MissingObject,
    /// A read of an object in a repository the credential can't read.
    UnreadableRepository,
    /// A repository created at a path another holds.
    TakenPath,
    /// A repository created under a name of [`Pins::refused_names`].
    RefusedName,
    /// A comment written on an issue of an archived repository.
    ArchivedRepository,
    /// A repository created in a namespace that holds as many as it may.
    FullNamespace,
    /// A comment whose text holds a NUL character.
    NulCharacter,
    /// A repository deleted by a credential whose role is below the one that takes.
    LesserRole,
}

/// A name the forge refuses a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusedName {
    /// Any name that ends so, whatever is before it: `.git`, or a run of special characters.
    Ending(&'static str),
    /// This one alone, a reserved word or one that starts as no name may: `.github`.
    Whole(&'static str),
}

/// Labels that exclude each other on one issue, by the prefix before a separator, on some tiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopedLabels {
    /// What parts a prefix from the rest of a label's name: `::`.
    pub separator: &'static str,
    /// What the connector writes in its place, which the forge takes for no scope on any tier.
    pub written: &'static str,
    /// The tiers, as a probe names them, on which the forge would otherwise keep one label of a
    /// prefix.
    pub tiers: &'static [&'static str],
}

/// How the forge serves what is uploaded to a repository.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Uploads {
    /// The least role a repository's uploads are listed for and deleted by id with. None where
    /// the forge has no such listing.
    pub listed_for: Option<ListedFor>,
    /// Whether a link to one still serves it once its repository was renamed and transferred.
    pub follow_moves: bool,
    /// Whether a private repository's are refused to the very token that uploaded them.
    pub private_refused_to_tokens: bool,
}

/// The least role a listing answers for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListedFor {
    /// As a probe names it, one of `roles`.
    pub role: &'static str,
    /// Every role, from the least to the most.
    pub roles: &'static [&'static str],
    /// The listing's route.
    pub listing: Template,
}

/// Where a release's date comes from, on a forge whose API takes none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseDates {
    /// Its tag: the tagger's date, or the commit's for a lightweight one.
    FromTag,
    /// Its creation.
    FromCreation,
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISSUES: Template = Template::new("GET", "/repos/{owner}/{repo}/issues");
    const SEARCH: Template = Template::new("GET", "/repos/issues/search");
    const REPOSITORY: Template = Template::new("GET", "/repos/{owner}/{repo}");

    #[test]
    fn a_template_matches_its_method_and_a_value_for_each_name() {
        assert!(ISSUES.matches("GET", "/repos/acme/widgets/issues"));
        assert!(!ISSUES.matches("POST", "/repos/acme/widgets/issues"));
        assert!(!ISSUES.matches("GET", "/repos/acme/widgets"));
        assert!(!ISSUES.matches("GET", "/repos/acme/widgets/issues/1"));
        assert!(!ISSUES.matches("GET", "/repos//widgets/issues"));
    }

    #[test]
    fn the_first_template_that_matches_names_a_request() {
        let routes = [SEARCH, REPOSITORY, ISSUES];
        let of = |path| template_of(&routes, "GET", path);
        assert_eq!(of("/repos/issues/search"), Some(SEARCH));
        assert_eq!(of("/repos/acme/widgets"), Some(REPOSITORY));
        assert_eq!(of("/user/keys"), None);
    }
}
