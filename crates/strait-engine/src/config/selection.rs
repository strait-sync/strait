// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a destination selects, and how far its replicas may open (CLI-9, CLI-10).
//!
//! A destination's `include` and `exclude` rules choose, on every sweep, which of the
//! source's repositories it replicates (ENG-58). A rule matches a repository when every
//! field it names matches; a repository is selected when it matches an `include` rule and
//! no `exclude` rule. By default every repository but forks is selected, and on Codeberg
//! public repositories only. Its `ceiling` is the loosest visibility its replicas take,
//! `private` by default, and a Codeberg destination must state `public` (ENG-60).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use strait_sdk::model::{Repository, Visibility};

use super::schema::Level;
use super::{Destination, Instance};

/// The host of Codeberg, which the defaults single out (CLI-10).
const CODEBERG: &str = "codeberg.org";

/// One `include` or `exclude` rule: the fields it names, each of which must match.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// A glob on the repository's name, case ignored: `*` stands for any run of
    /// characters, `?` for one.
    pub name: Option<String>,
    /// The repository's visibility on the source.
    #[schemars(with = "Option<Level>")]
    pub visibility: Option<Visibility>,
    /// Whether the repository is a fork.
    pub fork: Option<bool>,
    /// Whether the repository is archived.
    pub archived: Option<bool>,
    /// Whether the repository is a template.
    pub template: Option<bool>,
    /// Topics the repository has, every one of them, case ignored.
    pub topics: Option<Vec<String>>,
}

/// A destination's rules, defaults applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub include: Vec<Rule>,
    pub exclude: Vec<Rule>,
}

impl Selection {
    /// Whether the destination replicates `repository`.
    pub fn selects(&self, repository: &Repository) -> bool {
        self.include.iter().any(|rule| rule.matches(repository))
            && !self.exclude.iter().any(|rule| rule.matches(repository))
    }
}

impl Rule {
    /// Whether every field the rule names matches `repository`.
    pub fn matches(&self, repository: &Repository) -> bool {
        let has = |topic: &String| {
            repository
                .topics
                .iter()
                .any(|held| held.eq_ignore_ascii_case(topic))
        };
        self.name
            .as_ref()
            .is_none_or(|glob| glob_matches(glob, &repository.name))
            && self
                .visibility
                .is_none_or(|visibility| visibility == repository.visibility)
            && self
                .fork
                .is_none_or(|fork| fork == repository.fork_of.is_some())
            && self
                .archived
                .is_none_or(|archived| archived == repository.archived)
            && self
                .template
                .is_none_or(|template| template == repository.template)
            && self
                .topics
                .as_ref()
                .is_none_or(|topics| topics.iter().all(has))
    }
}

impl Instance {
    /// Whether the instance is Codeberg: its `url` host is `codeberg.org` (CLI-10).
    pub fn is_codeberg(&self) -> bool {
        // `Url` lowercases a host as it parses one.
        self.url.host_str() == Some(CODEBERG)
    }
}

impl Destination {
    /// The destination's rules: as configured, otherwise every repository but forks, and
    /// on Codeberg public repositories only (CLI-9). Setting one list replaces only its
    /// own default.
    pub fn selection(&self, codeberg: bool) -> Selection {
        let include = self.include.clone().unwrap_or_else(|| {
            vec![Rule {
                visibility: codeberg.then_some(Visibility::Public),
                ..Rule::default()
            }]
        });
        let exclude = self.exclude.clone().unwrap_or_else(|| {
            vec![Rule {
                fork: Some(true),
                ..Rule::default()
            }]
        });
        Selection { include, exclude }
    }

    /// The loosest visibility the destination's replicas take: `private` unless set
    /// (ENG-60). A Codeberg destination's is always set: validation refuses one without.
    pub fn ceiling(&self) -> Visibility {
        self.ceiling.unwrap_or(Visibility::Private)
    }

    /// Whether a replica is created private and widened last: unless set, on everywhere
    /// but Codeberg, where a replica is created at its final visibility, with signposting
    /// set before anything is pushed (CLI-9, GIT-30).
    pub fn create_private(&self, codeberg: bool) -> bool {
        self.protections.create_private.unwrap_or(!codeberg)
    }
}

/// Whether `name` matches `glob`, case ignored: `*` stands for any run of characters, `?`
/// for one, and every other character for itself.
fn glob_matches(glob: &str, name: &str) -> bool {
    let glob: Vec<char> = glob.chars().flat_map(char::to_lowercase).collect();
    let name: Vec<char> = name.chars().flat_map(char::to_lowercase).collect();
    // The last `*` seen and where in `name` it stands for nothing yet: a mismatch past it
    // lets it take one more character, which is all backtracking a glob needs.
    let (mut g, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        match glob.get(g) {
            Some('*') => {
                star = Some((g, n));
                g += 1;
            }
            Some(&c) if c == '?' || c == name[n] => {
                g += 1;
                n += 1;
            }
            _ => match star {
                Some((at, taken)) => {
                    g = at + 1;
                    n = taken + 1;
                    star = Some((at, taken + 1));
                }
                None => return false,
            },
        }
    }
    glob[g..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use strait_sdk::model::{Features, ObjectFormat, ObjectKind, Origin};

    use super::*;
    use crate::config::Config;

    fn repository(name: &str) -> Repository {
        Repository {
            origin: Origin {
                instance: "github".into(),
                kind: ObjectKind::Repository,
                key: "1".into(),
            },
            owner: "acme".into(),
            name: name.into(),
            visibility: Visibility::Private,
            archived: false,
            template: false,
            fork_of: None,
            topics: Vec::new(),
            description: None,
            homepage: None,
            default_branch: Some("main".into()),
            object_format: ObjectFormat::Sha1,
            created_at: Timestamp::UNIX_EPOCH,
            features: Features {
                issues: true,
                wiki: false,
                projects: false,
                discussions: false,
            },
        }
    }

    fn fork(name: &str) -> Repository {
        Repository {
            fork_of: Some(Origin {
                instance: "github".into(),
                kind: ObjectKind::Repository,
                key: "99".into(),
            }),
            ..repository(name)
        }
    }

    fn public(name: &str) -> Repository {
        Repository {
            visibility: Visibility::Public,
            ..repository(name)
        }
    }

    const FILE: &str = r#"
        [instances.github]
        kind = "github"
        url = "https://github.com"

        [instances.home]
        kind = "forgejo"
        url = "https://forgejo.example/"

        [instances.codeberg]
        kind = "forgejo"
        url = "https://codeberg.org"

        [credentials.gh]
        instance = "github"
        kind = "github-pat"
        token_file = "/run/secrets/gh"

        [credentials.fj]
        instance = "home"
        kind = "token"
        token_env = "FORGEJO_TOKEN"

        [credentials.cb]
        instance = "codeberg"
        kind = "token"
        token_env = "CODEBERG_TOKEN"

        [syncs.main]
        source = { credential = "gh", org = "acme" }
    "#;

    /// A file whose `main` sync has the destination `lines` describes.
    fn with_destination(lines: &str) -> Result<Config, crate::Error> {
        Config::parse(&format!(
            "{FILE}\n[syncs.main.destinations.there]\n{lines}\n"
        ))
    }

    fn parsed(lines: &str) -> (Destination, bool) {
        let config = with_destination(lines).unwrap();
        let destination = config.syncs["main"].destinations["there"].clone();
        let codeberg = config.instance_of(&destination.credential).1.is_codeberg();
        (destination, codeberg)
    }

    #[test]
    fn by_default_every_repository_but_forks_is_selected() {
        let (destination, codeberg) = parsed("credential = \"fj\"\norg = \"replicas\"");
        assert!(!codeberg);
        let selection = destination.selection(codeberg);
        let archived = Repository {
            archived: true,
            ..repository("old")
        };
        let template = Repository {
            template: true,
            ..repository("starter")
        };
        for selected in [repository("widgets"), public("site"), archived, template] {
            assert!(selection.selects(&selected), "{}", selected.name);
        }
        assert!(!selection.selects(&fork("upstream")));
        assert_eq!(destination.ceiling(), Visibility::Private);
        assert!(destination.create_private(codeberg));
    }

    #[test]
    fn a_rule_matches_when_every_field_it_names_does() {
        let selection = parsed(
            r#"credential = "fj"
            org = "replicas"
            include = [{ visibility = "public" }]
            exclude = [{ name = "tmp-*" }]"#,
        )
        .0
        .selection(false);
        assert!(selection.selects(&public("widgets")));
        assert!(!selection.selects(&repository("widgets")), "private");
        assert!(!selection.selects(&public("tmp-scratch")), "excluded");
        assert!(!selection.selects(&public("TMP-Scratch")), "case ignored");
        assert!(
            selection.selects(&public("my-tmp-scratch")),
            "a glob is whole"
        );
        // Setting `exclude` replaced its default: forks are no longer left out.
        assert!(selection.selects(&Repository {
            visibility: Visibility::Public,
            ..fork("upstream")
        }));

        let selection = parsed(
            r#"credential = "fj"
            org = "replicas"
            include = [{ archived = false, template = false, topics = ["mirror", "Rust"] }]"#,
        )
        .0
        .selection(false);
        let tagged = Repository {
            topics: vec!["rust".into(), "mirror".into(), "cli".into()],
            ..repository("widgets")
        };
        assert!(selection.selects(&tagged));
        let half = Repository {
            topics: vec!["mirror".into()],
            ..repository("widgets")
        };
        assert!(!selection.selects(&half), "every topic named");
        let archived = Repository {
            archived: true,
            ..tagged.clone()
        };
        assert!(!selection.selects(&archived));
        // Setting `include` replaced its default only: forks are still left out.
        let forked = Repository {
            fork_of: fork("x").fork_of,
            ..tagged
        };
        assert!(!selection.selects(&forked));
    }

    #[test]
    fn no_include_rule_selects_nothing_and_an_empty_rule_matches_everything() {
        let (none, _) = parsed("credential = \"fj\"\norg = \"replicas\"\ninclude = []");
        assert!(!none.selection(false).selects(&public("widgets")));
        let (all, _) = parsed("credential = \"fj\"\norg = \"replicas\"\nexclude = [{}]");
        assert!(!all.selection(false).selects(&public("widgets")));
        let (all, _) = parsed("credential = \"fj\"\norg = \"replicas\"\nexclude = []");
        assert!(all.selection(false).selects(&fork("upstream")));
    }

    #[test]
    fn globs_take_stars_and_question_marks_and_nothing_else() {
        assert!(glob_matches("tmp-*", "tmp-"));
        assert!(glob_matches("tmp-*", "tmp-a-b"));
        assert!(glob_matches("*-old", "x-old"));
        assert!(glob_matches("a*b*c", "aXXbYYc"));
        assert!(!glob_matches("a*b*c", "aXXbYY"));
        assert!(glob_matches("v?", "v2"));
        assert!(!glob_matches("v?", "v"));
        assert!(!glob_matches("v?", "v10"));
        assert!(glob_matches("[x]", "[X]"), "a bracket is itself");
        assert!(glob_matches("*", ""));
        assert!(!glob_matches("", "a"));
        assert!(glob_matches("Wid*", "widgets"), "case ignored");
    }

    #[test]
    fn codeberg_is_recognised_by_host_and_takes_public_repositories_only() {
        let (destination, codeberg) =
            parsed("credential = \"cb\"\norg = \"replicas\"\nceiling = \"public\"");
        assert!(codeberg);
        let selection = destination.selection(codeberg);
        assert!(selection.selects(&public("widgets")));
        assert!(!selection.selects(&repository("widgets")));
        assert!(!selection.selects(&Repository {
            visibility: Visibility::Internal,
            ..repository("widgets")
        }));
        assert!(!selection.selects(&Repository {
            visibility: Visibility::Public,
            ..fork("upstream")
        }));
        assert_eq!(destination.ceiling(), Visibility::Public);
        assert!(!destination.create_private(codeberg));

        let (destination, codeberg) = parsed(
            "credential = \"cb\"\norg = \"replicas\"\nceiling = \"public\"\n\
             [syncs.main.destinations.there.protections]\ncreate_private = true",
        );
        assert!(destination.create_private(codeberg));

        // Another host on the same kind is not Codeberg, nor is a lookalike.
        for url in ["https://forgejo.example/", "https://codeberg.org.example/"] {
            let instance: Instance =
                toml::from_str(&format!("kind = \"forgejo\"\nurl = \"{url}\"")).unwrap();
            assert!(!instance.is_codeberg(), "{url}");
        }
        let instance: Instance =
            toml::from_str("kind = \"forgejo\"\nurl = \"https://CODEBERG.org/\"").unwrap();
        assert!(instance.is_codeberg(), "a host is case-insensitive");
    }

    #[test]
    fn a_codeberg_destination_must_set_its_ceiling_to_public() {
        for refused in ["", "ceiling = \"private\"", "ceiling = \"internal\""] {
            let error = with_destination(&format!(
                "credential = \"cb\"\norg = \"replicas\"\n{refused}"
            ))
            .unwrap_err()
            .to_string();
            assert!(
                error.contains("syncs.main.destinations.there") && error.contains("ceiling"),
                "{refused}: {error}"
            );
        }
        // Anywhere else, any ceiling loads.
        for ceiling in ["private", "internal", "public"] {
            let (destination, _) = parsed(&format!(
                "credential = \"fj\"\norg = \"replicas\"\nceiling = \"{ceiling}\""
            ));
            assert_eq!(destination.ceiling().to_string(), ceiling);
        }
        let error = with_destination("credential = \"fj\"\norg = \"replicas\"\nceiling = \"open\"")
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown variant `open`"), "{error}");
        let error = with_destination(
            "credential = \"fj\"\norg = \"replicas\"\ninclude = [{ owner = \"ada\" }]",
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("unknown field `owner`"), "{error}");
    }

    #[test]
    fn auto_join_is_on_unless_switched_off() {
        let (destination, _) = parsed("credential = \"fj\"\norg = \"replicas\"");
        assert!(destination.auto_join);
        let (destination, _) = parsed("credential = \"fj\"\norg = \"replicas\"\nauto_join = false");
        assert!(!destination.auto_join);
    }
}
