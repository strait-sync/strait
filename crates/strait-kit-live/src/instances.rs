// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The file that says what to run on: `[instances]` and `[credentials]` as Strait's own
//! configuration has them, so that a credential is read as a run reads it, and what the kit
//! was set up with on each instance (KIT-6 to KIT-11), `[subjects.<name>]`.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;
use strait_engine::config::Config;

use crate::Error;

pub struct Instances {
    /// The instances and the credentials.
    pub config: Config,
    pub subjects: BTreeMap<String, Described>,
}

/// One subject: what the kit owns on an instance.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Described {
    /// The credential most cases use, which owns `namespace`; its instance is the subject's.
    pub credential: String,
    /// The role the account has in the namespace, as a probe names it.
    pub role: Option<Role>,
    /// Whether the credential was given an expiry.
    #[serde(default)]
    pub expires: bool,
    /// The kit's organization or group, by its login or path.
    pub namespace: String,
    /// Another one, which a repository may be transferred to.
    pub second: Option<String>,
    /// The credential that does what no connector does, where the main one may only read.
    pub hands: Option<String>,
    /// The connector with each other credential.
    #[serde(default)]
    pub others: Vec<Other>,
    /// The kit's user, whose personal namespace is a source or a destination too.
    pub personal: Option<Personal>,
    /// A private repository none of the credentials can read.
    pub unreadable: Option<Unreadable>,
    /// A user, an organization and a bot, by login.
    #[serde(default)]
    pub accounts: Vec<String>,
    /// A repository the kit's user collaborates on and doesn't own, as `owner/name`.
    pub collaboration: Option<String>,
}

/// Another credential for the same namespace.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Other {
    pub credential: String,
    pub role: Option<Role>,
    #[serde(default)]
    pub expires: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Personal {
    pub credential: String,
    #[serde(default)]
    pub expires: bool,
    /// The user's login.
    pub namespace: String,
    /// The connector with each other credential of theirs.
    #[serde(default)]
    pub others: Vec<Other>,
    /// How many repositories the instance lets the user create.
    pub limit: Option<usize>,
    /// As the subject's.
    pub hands: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unreadable {
    /// Its key on the forge.
    pub key: String,
    /// `owner/name`.
    pub path: String,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub enum Role {
    Owner,
    Maintainer,
    Developer,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Owner => "Owner",
            Role::Maintainer => "Maintainer",
            Role::Developer => "Developer",
        }
    }
}

impl Instances {
    /// Reads the file, and keeps the subjects named in `only`, or all for none.
    pub fn load(file: &Path, only: &[String]) -> Result<Instances, Error> {
        let text = std::fs::read_to_string(file);
        let text = text.map_err(Error::io(format!("reading {}", file.display())))?;
        Instances::parse(&text, only)
    }

    fn parse(text: &str, only: &[String]) -> Result<Instances, Error> {
        // A message of TOML's own may quote the file's text.
        let refused = |what: &str| Error::File(format!("the instances file: {what}"));
        let mut file: toml::Table = text.parse().map_err(|_| refused("it isn't TOML"))?;
        let subjects = file.remove("subjects");
        let subjects = subjects.ok_or_else(|| refused("it has no `subjects`"))?;
        let subjects = subjects
            .as_table()
            .ok_or_else(|| refused("`subjects` isn't a table"))?;
        let mut described = BTreeMap::new();
        for (name, subject) in subjects {
            if !only.is_empty() && !only.contains(name) {
                continue;
            }
            let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
            if !name.bytes().all(plain) {
                return Err(refused("a subject is named in letters, digits and `-`"));
            }
            let subject: Described =
                subject
                    .clone()
                    .try_into()
                    .map_err(|error: toml::de::Error| {
                        refused(&format!("subjects.{name}: {}", error.message()))
                    })?;
            described.insert(name.clone(), subject);
        }
        if let Some(none) = only.iter().find(|name| !described.contains_key(*name)) {
            return Err(refused(&format!("it has no subject {none:?}")));
        }
        // Reads and validates what is left as Strait does.
        let config = Config::parse(&file.to_string())?;
        Ok(Instances {
            config,
            subjects: described,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../instances.example.toml");

    #[test]
    fn the_example_reads_and_names_only_credentials_it_has() {
        let instances = Instances::parse(EXAMPLE, &[]).unwrap();
        let of = |credential: &String| instances.config.credentials.contains_key(credential);
        for (name, subject) in &instances.subjects {
            assert!(of(&subject.credential), "{name}");
            assert!(subject.hands.iter().all(of), "{name}");
            let personal = subject.personal.iter();
            assert!(personal.clone().all(|own| of(&own.credential)), "{name}");
            assert!(
                personal.flat_map(|own| &own.hands).all(of),
                "{name}: the user's hands"
            );
            let others = subject.personal.iter().flat_map(|own| &own.others);
            let mut others = subject.others.iter().chain(others);
            assert!(others.all(|other| of(&other.credential)), "{name}");
        }
        assert_eq!(instances.subjects.len(), 4);
    }

    /// KIT-C15: with none below it, that the listing is refused there is never seen.
    #[test]
    fn the_example_has_the_role_gitlab_lists_uploads_for_and_one_below() {
        let instances = Instances::parse(EXAMPLE, &[]).unwrap();
        let subject = &instances.subjects["gitlab-19"];
        let others = subject.others.iter().map(|other| other.role);
        let held = std::iter::once(subject.role).chain(others).flatten();
        let listed = strait_gitlab::pins().uploads.unwrap().listed_for.unwrap();
        let rank = |role: &str| listed.roles.iter().position(|one| *one == role).unwrap();
        let ranks: Vec<_> = held.map(|role| rank(role.name())).collect();
        let pinned = rank(listed.role);
        assert!(ranks.contains(&pinned));
        assert!(ranks.iter().any(|rank| *rank < pinned));
    }

    #[test]
    fn only_the_subjects_asked_for_are_kept() {
        let only = ["forgejo-17".to_string()];
        let instances = Instances::parse(EXAMPLE, &only).unwrap();
        assert_eq!(
            instances.subjects.keys().collect::<Vec<_>>(),
            ["forgejo-17"]
        );
        let unknown = Instances::parse(EXAMPLE, &["nobody".to_string()]);
        assert!(unknown.err().unwrap().to_string().contains("nobody"));
    }

    #[test]
    fn what_is_refused_isnt_quoted() {
        let secret = "fake-SENTINEL-token";
        for text in [
            format!("[credentials.a]\ntoken = \"{secret}\"\n[subjects.a]\n"),
            format!("[subjects.a]\ncredential = \"a\"\nnamespace = 1 # {secret}\n"),
            format!("subjects = \"{secret}\"\n"),
            format!("{secret} = \n"),
        ] {
            let refused = Instances::parse(&text, &[]).err().unwrap().to_string();
            assert!(!refused.contains(secret), "{refused}");
        }
    }
}
