// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! How a command names a repository (CLI-23): by its source full name, resolved against the
//! state's last-known source name, or by `id:<n>`, its source id. A name two repositories
//! share, such as a repository recreated under the name of one the source deleted, is
//! refused with both listed. And how it names an object, by its origin:
//! `<instance>:<kind>:<key>`.

use strait_sdk::model::{ObjectKind, Origin};

use crate::Error;
use crate::store::{Lookup, Store};

/// A repository the state knows, by its origin and its last-known source full name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    pub origin: Origin,
    pub name: String,
}

/// Why an address names no single repository: a usage error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AddressError {
    #[error("no repository is known as {0}")]
    Unknown(String),
    #[error(
        "{address} names {} repositories: {}; name one with id:<n>",
        candidates.len(),
        list(candidates)
    )]
    Ambiguous {
        address: String,
        candidates: Vec<Repository>,
    },
}

fn list(candidates: &[Repository]) -> String {
    candidates
        .iter()
        .map(|candidate| {
            format!(
                "id:{} ({} on {})",
                candidate.origin.key, candidate.name, candidate.origin.instance
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The one repository `address` names.
pub(crate) fn resolve(store: &impl Store, address: &str) -> Result<Repository, Error> {
    let lookup = match address.strip_prefix("id:") {
        Some(id) => Lookup::Id(id),
        None => Lookup::Name(address),
    };
    let mut candidates = store.repositories(lookup)?;
    match candidates.len() {
        0 => Err(AddressError::Unknown(address.to_string()).into()),
        1 => Ok(candidates.remove(0)),
        _ => Err(AddressError::Ambiguous {
            address: address.to_string(),
            candidates,
        }
        .into()),
    }
}

/// An origin as a command names it, `<instance>:<kind>:<key>`.
pub(crate) fn name_of(origin: &Origin) -> String {
    format!("{}:{}:{}", origin.instance, origin.kind, origin.key)
}

/// The origin `address` names, in the form [`name_of`] writes. An instance's id may hold a
/// colon: the first part between two that is a kind is the kind.
pub(crate) fn object(address: &str) -> Result<Origin, Error> {
    let colons = || address.match_indices(':').map(|(at, _)| at);
    colons()
        .zip(colons().skip(1))
        .find_map(|(first, second)| {
            let kind = ObjectKind::parse(&address[first + 1..second])?;
            let (instance, key) = (&address[..first], &address[second + 1..]);
            (!instance.is_empty() && !key.is_empty()).then(|| Origin {
                instance: instance.to_string(),
                kind,
                key: key.to_string(),
            })
        })
        .ok_or_else(|| {
            Error::Usage(format!(
                "{address} names no object: name one by its origin, <instance>:<kind>:<key>, \
                 such as github:issue:4242"
            ))
        })
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use strait_sdk::model::Visibility;

    use super::*;
    use crate::store::{RepositoryStore, Sqlite};

    fn origin(key: &str) -> Origin {
        Origin {
            instance: "alpha".into(),
            kind: ObjectKind::Repository,
            key: key.into(),
        }
    }

    #[test]
    fn a_name_resolves_against_the_last_known_one_and_an_id_always() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Sqlite::open(&dir.path().join("state.sqlite")).unwrap();
        let at = Timestamp::from_second(1_000).unwrap();
        store
            .record_repository(&origin("3"), "acme/api", Visibility::Private, at)
            .unwrap();
        store
            .record_repository(&origin("5"), "acme/web", Visibility::Private, at)
            .unwrap();

        let found = resolve(&store, "Acme/API").unwrap();
        assert_eq!(found.origin, origin("3"));
        assert_eq!(resolve(&store, "id:5").unwrap().name, "acme/web");

        // Renamed at the source: the new name resolves, the old one names nothing.
        store
            .record_repository(&origin("3"), "acme/core", Visibility::Private, at)
            .unwrap();
        assert_eq!(resolve(&store, "acme/core").unwrap().origin, origin("3"));
        let error = resolve(&store, "acme/api").unwrap_err();
        assert!(
            matches!(&error, Error::Address(AddressError::Unknown(name)) if name == "acme/api"),
            "{error}"
        );
        assert!(matches!(
            resolve(&store, "id:9"),
            Err(Error::Address(AddressError::Unknown(_)))
        ));
    }

    #[test]
    fn an_object_is_named_by_its_origin() {
        let issue = Origin {
            instance: "my:forge".into(),
            kind: ObjectKind::Issue,
            key: "42:7".into(),
        };
        assert_eq!(name_of(&issue), "my:forge:issue:42:7");
        assert_eq!(object("my:forge:issue:42:7").unwrap(), issue);
        for wrong in [
            "",
            "issue:42",
            ":issue:42",
            "alpha:issue:",
            "alpha:thing:42",
        ] {
            assert!(matches!(object(wrong), Err(Error::Usage(_))), "{wrong}");
        }
    }

    #[test]
    fn a_shared_name_is_refused_with_its_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Sqlite::open(&dir.path().join("state.sqlite")).unwrap();
        let at = Timestamp::from_second(1_000).unwrap();
        store
            .record_repository(&origin("3"), "acme/api", Visibility::Private, at)
            .unwrap();
        store
            .record_repository(&origin("8"), "acme/api", Visibility::Private, at)
            .unwrap();

        let error = resolve(&store, "acme/api").unwrap_err();
        assert_eq!(
            error.to_string(),
            "acme/api names 2 repositories: id:3 (acme/api on alpha), id:8 (acme/api on \
             alpha); name one with id:<n>"
        );
        assert_eq!(resolve(&store, "id:3").unwrap().origin, origin("3"));
        assert_eq!(resolve(&store, "id:8").unwrap().origin, origin("8"));
    }
}
