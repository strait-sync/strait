// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The core connectors, started for the subjects of a run with the engine's own transport:
//! what the kit proves of one is what a run of Strait does.

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use strait_engine::Registry;
use strait_engine::clock::SystemClock;
use strait_engine::pacing::Pacing;
use strait_engine::standalone::{Standalone, Starter};
use strait_kit::{Party, Subject, Traffic};
use strait_sdk::pins::Pins;
use strait_sdk::protocol::{Handshake, Namespace, NamespaceKind, ReplicaKey, Role};
use strait_sdk::request::url_with_segments;
use strait_sdk::transport::HttpService;
use strait_sdk::wire::Session;
use tokio::process::{Child, Command};
use url::Url;

use crate::Error;
use crate::instances::{Described, Instances, Other};
use crate::stage::{self, Hand, Hands, repository};

/// How long after its start a run still waits for a forge that asks it to (KIT-14): past a limit
/// that resets every hour, and short of the job's own end.
const PATIENCE: SignedDuration = SignedDuration::from_mins(90);

/// The core connectors, and nothing else: no plugin is ever run here (KIT-15).
pub struct Connectors {
    registry: Registry,
    pacing: Pacing,
    /// What a request would have to wait for past this isn't waited for.
    patient_until: Timestamp,
    /// The processes that serve them over the wire, which end with this.
    _served: Vec<Child>,
}

impl Connectors {
    /// Each in this process, or over the wire where `served_by` names the binary that serves
    /// them (KIT-1).
    pub async fn new(served_by: Option<&Path>) -> Result<Connectors, Error> {
        let mut served = Vec::new();
        let registry = match served_by {
            None => Registry::new()
                .with(strait_github::manifest, |context| {
                    Arc::new(strait_github::GitHub::new(context))
                })
                .with(strait_forgejo::manifest, |context| {
                    Arc::new(strait_forgejo::Forgejo::new(context))
                })
                .with(strait_gitlab::manifest, |context| {
                    Arc::new(strait_gitlab::GitLab::new(context))
                }),
            Some(binary) => {
                let mut registry = Registry::new();
                for kind in [
                    strait_github::KIND,
                    strait_forgejo::KIND,
                    strait_gitlab::KIND,
                ] {
                    let (session, process) = serve(binary, kind).await?;
                    registry = registry.with_session(session);
                    served.push(process);
                }
                registry
            }
        };
        Ok(Connectors {
            registry,
            pacing: Pacing::new(Arc::new(SystemClock)),
            patient_until: Timestamp::now() + PATIENCE,
            _served: served,
        })
    }

    /// What the kit runs on, by the subjects' names.
    pub fn subjects(&self, instances: &Instances) -> Result<Vec<(String, Subject)>, Error> {
        let starter = Starter::new(&instances.config, &self.registry, &self.pacing);
        let subjects = instances.subjects.iter();
        subjects
            .map(|(name, described)| {
                let subject = Starting {
                    starter: &starter,
                    patient_until: self.patient_until,
                    instances,
                    name,
                }
                .subject(described)?;
                Ok((name.clone(), subject))
            })
            .collect()
    }
}

/// A session with the connector `binary` serves, in a process that inherits nothing of this
/// one's environment, where the tokens are.
async fn serve(binary: &Path, kind: &'static str) -> Result<(Session, Child), Error> {
    let mut command = Command::new(binary);
    command.args(["connector", "serve", kind]).env_clear();
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    let process = command.kill_on_drop(true).spawn();
    let mut process = process.map_err(Error::io(format!("running {}", binary.display())))?;
    let streams = process.stdout.take().zip(process.stdin.take());
    let (input, output) = streams.expect("both are piped");
    let session = Session::connect(input, output, Handshake::current()).await;
    let session = session.map_err(|source| Error::Session { kind, source })?;
    Ok((session, process))
}

/// What a connector pins, and where its requests are, by the kind of its instance.
fn pinned(kind: &str, url: &Url) -> Option<(Pins, Vec<Url>)> {
    let under = |segments: &[&str]| url_with_segments(url, segments.iter().copied());
    Some(match kind {
        strait_forgejo::KIND => (
            strait_forgejo::pins(),
            vec![under(&["api", "v1"]), under(&[])],
        ),
        strait_gitlab::KIND => (strait_gitlab::pins(), vec![under(&[])]),
        strait_github::KIND => {
            let elsewhere = ["https://api.github.com", "https://uploads.github.com"];
            let elsewhere = elsewhere.map(|root| Url::parse(root).expect("a valid URL"));
            let roots = match url.host_str() {
                Some("github.com") => elsewhere.into_iter().chain([under(&[])]).collect(),
                _ => vec![under(&["api", "v3"]), under(&["api"]), under(&[])],
            };
            (strait_github::pins(), roots)
        }
        _ => return None,
    })
}

struct Starting<'a> {
    starter: &'a Starter<'a>,
    patient_until: Timestamp,
    instances: &'a Instances,
    name: &'a str,
}

impl Starting<'_> {
    fn subject(&self, described: &Described) -> Result<Subject, Error> {
        let known = self.instances.config.credentials.get(&described.credential);
        known.ok_or_else(|| self.refused("its `credential` is none of the file's"))?;
        let (_, instance, _) = self.instances.config.instance_of(&described.credential);
        let kind = &instance.kind;
        let (pins, roots) = pinned(kind, &instance.url)
            .ok_or_else(|| self.refused("no core connector is of its instance's kind"))?;
        let manifest = self
            .starter
            .manifest(kind)
            .expect("every one is registered");
        let traffic = || Traffic::new(pins.routes, roots.iter().cloned());

        let (main, started) = self.party(&described.credential, traffic())?;
        let main = with(
            main,
            described.role.map(|role| role.name()),
            described.expires,
        );
        let others = |others: &[Other]| {
            let started = others.iter().map(|other| {
                let (party, _) = self.party(&other.credential, traffic())?;
                let role = other.role.map(|role| role.name());
                Ok(with(party, role, other.expires))
            });
            started.collect::<Result<Vec<_>, Error>>()
        };
        let personal = described.personal.as_ref().map(|personal| {
            let (party, started) = self.party(&personal.credential, traffic())?;
            let hand = self.hand(personal.hands.as_deref(), started, &instance.url)?;
            let theirs = strait_kit::Personal {
                party: with(party, None, personal.expires),
                others: others(&personal.others)?,
                namespace: namespace(NamespaceKind::User, &personal.namespace),
                limit: personal.limit,
            };
            Ok::<_, Error>((theirs, hand))
        });
        let (personal, theirs) = personal.transpose()?.unzip();
        let hands = Hands {
            main: self.hand(described.hands.as_deref(), started, &instance.url)?,
            personal: described
                .personal
                .as_ref()
                .map(|personal| personal.namespace.clone())
                .zip(theirs),
        };
        let unreadable = described.unreadable.as_ref().map(|held| {
            Ok::<_, Error>(ReplicaKey {
                key: held.key.clone(),
                path: repository(&held.path)
                    .ok_or_else(|| self.refused("`unreadable.path` isn't `owner/name`"))?,
            })
        });
        let collaboration = described.collaboration.as_deref().map(|path| {
            repository(path).ok_or_else(|| self.refused("`collaboration` isn't `owner/name`"))
        });
        let known = stage::Known {
            accounts: described.accounts.clone(),
            collaboration: collaboration.transpose()?,
        };
        Ok(Subject {
            pins,
            source: manifest.roles.contains(&Role::Source),
            destination: manifest.roles.contains(&Role::Destination),
            main,
            namespace: organization(&described.namespace),
            second: described.second.as_deref().map(organization),
            scratch: instance.scratch_namespace.clone(),
            others: others(&described.others)?,
            personal,
            unreadable: unreadable.transpose()?,
            stage: stage::of(kind, hands, known),
        })
    }

    /// The connector with a credential, its requests recorded.
    fn party(&self, credential: &str, traffic: Traffic) -> Result<(Party, Standalone), Error> {
        let started = self.start(credential, |transport| traffic.record(transport))?;
        Ok((Party::new(started.connector(), traffic), started))
    }

    fn start(
        &self,
        credential: &str,
        around: impl FnOnce(HttpService) -> HttpService,
    ) -> Result<Standalone, Error> {
        let started = self.starter.start(credential, around)?;
        started.wait_until(self.patient_until);
        Ok(started)
    }

    /// What acts as a person does: the credential `named`, or the one already started.
    fn hand(&self, named: Option<&str>, started: Standalone, url: &Url) -> Result<Hand, Error> {
        let started = match named {
            Some(named) => self.start(named, |transport| transport)?,
            None => started,
        };
        Ok(Hand::new(started, url))
    }

    fn refused(&self, what: &str) -> Error {
        Error::File(format!(
            "the instances file: subjects.{}: {what}",
            self.name
        ))
    }
}

fn with(party: Party, role: Option<&'static str>, expires: bool) -> Party {
    let party = match role {
        Some(role) => party.with_role(role),
        None => party,
    };
    if expires { party.expiring() } else { party }
}

fn organization(login: &str) -> Namespace {
    namespace(NamespaceKind::Organization, login)
}

fn namespace(kind: NamespaceKind, login: &str) -> Namespace {
    Namespace {
        kind,
        login: login.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use strait_kit::StageError;
    use strait_sdk::protocol::Outcome;

    use super::*;
    use crate::local;

    /// As GitLab answers a user who created the projects a day allows. The connector's request
    /// and the stage's own each start the wait on a forge of their own.
    #[tokio::test]
    async fn a_wait_past_the_runs_end_fails_at_once() {
        let day = |_: &str| Some("429 Too Many Requests\r\nretry-after: 86400");
        let (one, other) = (local::forge(day).await, local::forge(day).await);
        let forges = [("one", "gitlab", &*one), ("other", "gitlab", &*other)];
        let (_dir, file) = local::instances(&forges);
        let instances = Instances::load(&file, &[]).unwrap();
        let connectors = Connectors::new(None).await.unwrap();
        let subjects = connectors.subjects(&instances).unwrap();
        let (one, other) = (&subjects[0].1, &subjects[1].1);

        let at_once = Duration::from_secs(20);
        let listed = tokio::time::timeout(at_once, other.stage.repositories("kit"));
        let listed = listed.await.expect("the stage doesn't wait");
        assert!(
            matches!(listed, Err(StageError::Failed(_, 429))),
            "{listed:?}"
        );
        for _ in 0..2 {
            let probed = one.main.connector.probe(&one.namespace);
            let probed = tokio::time::timeout(at_once, probed).await;
            let probed = probed.expect("the connector doesn't wait");
            assert!(
                matches!(probed, Err(Outcome::RateLimited { .. })),
                "{probed:?}"
            );
        }
    }
}
