// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The keys the state knows (CLI-12, ST-20, ADR 0010). An instance's key is its id, which
//! every origin marker names, and a destination's or a sync's key is what its replicas are
//! recorded under: renaming one, or pointing it at another namespace, would leave them
//! behind. Every load refuses it, before it records or stops anything.
//!
//! The state knows a key once a probe accepted the namespace it names, or, for an instance,
//! one on it: before that, nothing was written under it, and a typo can still be corrected.
//!
//! Removing a destination or a sync is allowed, and stops its replicas (ENG-59). A renamed key
//! is a known one that is gone while a new one takes up its namespace.

use strait_sdk::protocol::{Namespace, NamespaceKind};

use crate::config::Config;
use crate::store::{ConfigKeys, ConfigStore, DestinationId};
use crate::{ConfigError, ConfigRule, Error};

/// The keys a configuration names.
pub(crate) fn keys_of(config: &Config) -> ConfigKeys {
    let mut keys = ConfigKeys {
        instances: config
            .instances
            .iter()
            .map(|(id, instance)| (id.clone(), instance.kind.clone()))
            .collect(),
        ..Default::default()
    };
    for (key, sync) in &config.syncs {
        let (instance, _, _) = config.instance_of(&sync.source.credential);
        keys.syncs
            .push((key.clone(), instance.to_string(), sync.source.namespace()));
        for (name, destination) in &sync.destinations {
            let (instance, _, _) = config.instance_of(&destination.credential);
            keys.destinations.push((
                DestinationId {
                    sync: key.clone(),
                    destination: name.clone(),
                },
                instance.to_string(),
                destination.namespace(),
            ));
        }
    }
    keys
}

/// Refuses a configuration that changes a key `store` knows.
pub(crate) fn check(store: &impl ConfigStore, configured: &ConfigKeys) -> Result<(), Error> {
    match refusals(configured, &store.known_config_keys()?)
        .into_iter()
        .next()
    {
        Some(refusal) => Err(Error::Config(refusal)),
        None => Ok(()),
    }
}

/// Everything `configured` changes of the keys `known` that a load refuses.
pub(crate) fn refusals(configured: &ConfigKeys, known: &ConfigKeys) -> Vec<ConfigError> {
    let mut refusals = Vec::new();
    for (id, _) in &known.instances {
        if !configured.instances.iter().any(|(of, _)| of == id) {
            let key = format!("instances.{id}");
            refusals.push(ConfigError::key(key, ConfigRule::KnownInstance));
        }
    }
    for (key, instance, namespace) in &known.syncs {
        let place = Place(instance, namespace);
        match configured.syncs.iter().find(|(of, ..)| of == key) {
            Some((_, instance, namespace)) if Place(instance, namespace) != place => {
                refusals.push(moved(format!("syncs.{key}.source"), &place));
            }
            Some(_) => {}
            None => {
                if let Some(to) = renamed_sync(key, &place, configured, known) {
                    refusals.push(renamed(format!("syncs.{key}"), format!("syncs.{to}")));
                }
            }
        }
    }
    for (id, instance, namespace) in &known.destinations {
        let place = Place(instance, namespace);
        match configured.destinations.iter().find(|(of, ..)| of == id) {
            Some((_, instance, namespace)) if Place(instance, namespace) != place => {
                refusals.push(moved(path(id), &place));
            }
            Some(_) => {}
            None => {
                let to = configured.destinations.iter().find(|(to, at, namespace)| {
                    to.sync == id.sync
                        && Place(at, namespace) == place
                        && !known.destinations.iter().any(|(of, ..)| of == to)
                });
                if let Some((to, ..)) = to {
                    refusals.push(renamed(path(id), path(to)));
                }
            }
        }
    }
    refusals
}

/// The new key of the known sync `key`, which is gone: one the state doesn't know that reads
/// the same source into a namespace `key` wrote to. One that writes elsewhere is another sync.
fn renamed_sync<'a>(
    key: &str,
    source: &Place<'_>,
    configured: &'a ConfigKeys,
    known: &ConfigKeys,
) -> Option<&'a str> {
    let written: Vec<Place<'_>> = known
        .destinations
        .iter()
        .filter(|(of, ..)| of.sync == key)
        .map(|(_, instance, namespace)| Place(instance, namespace))
        .collect();
    let takes_up = |to: &str| {
        configured
            .destinations
            .iter()
            .any(|(of, at, namespace)| of.sync == to && written.contains(&Place(at, namespace)))
    };
    configured
        .syncs
        .iter()
        .find(|(to, at, namespace)| {
            Place(at, namespace) == *source
                && !known.syncs.iter().any(|(of, ..)| of == to)
                && takes_up(to)
        })
        .map(|(to, ..)| to.as_str())
}

/// A namespace on an instance. No forge tells two logins apart by their case.
struct Place<'a>(&'a str, &'a Namespace);

impl PartialEq for Place<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
            && self.1.kind == other.1.kind
            && self.1.login.eq_ignore_ascii_case(&other.1.login)
    }
}

/// The place as an error names it: never by a user's login, which identifies a person
/// (ADR 0016).
impl std::fmt::Display for Place<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Place(instance, namespace) = self;
        match namespace.kind {
            NamespaceKind::Organization => {
                write!(f, "org {:?} on instances.{instance}", namespace.login)
            }
            NamespaceKind::User => write!(f, "a user on instances.{instance}"),
        }
    }
}

fn path(id: &DestinationId) -> String {
    format!("syncs.{}.destinations.{}", id.sync, id.destination)
}

fn moved(key: String, known: &Place<'_>) -> ConfigError {
    ConfigError::key(key, ConfigRule::KnownNamespace(known.to_string()))
}

fn renamed(key: String, to: String) -> ConfigError {
    ConfigError::key(key, ConfigRule::KnownKey(to))
}
