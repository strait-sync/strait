// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a source text names, resolved for one destination between `parse` and `compose`: a
//! number to its issue, then to its copy there (ENG-42 to ENG-44). Everything a resolution
//! read from the state is a render dependency of the copy it goes into (ST-10).
//!
//! A title takes the same resolution: `compose` writes a link there as its text alone,
//! neutralised (ENG-44).

use strait_sdk::Connector;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{
    ObjectPath, Parse, Rendering, RepositoryPath, ResolvedSpan, RevisionKind, SourceText, Target,
};

use super::{Connected, Destination, Run, outcome_error};
use crate::render::Resolved;
use crate::store::{
    DELETED, Dependency, DestinationId, ObjectStore, RecordedCopy, RefStore, ReferenceStore,
    RepositoryStore, Sqlite, Uses,
};
use crate::{ConnectorOperation, Error};

/// Resolves what the texts of one object name, and keeps what it used.
pub(super) struct Resolver<'a> {
    store: &'a Sqlite,
    source: &'a dyn Connector,
    destination: &'a dyn Connector,
    id: &'a DestinationId,
    /// The object's own repository, which a reference without one points into, and where it
    /// is on the source.
    repository: &'a Origin,
    path: &'a RepositoryPath,
    pub(super) uses: Uses,
}

/// A repository a text names.
struct Named {
    origin: Origin,
    /// Its path on the source now.
    path: RepositoryPath,
    /// Whether it is the object's own.
    own: bool,
}

/// What an issue a text names comes to on the destination.
enum Issue {
    /// It has a copy, or a stub in its place, at this number of the repository's replica.
    Copied { repository: Named, number: u64 },
    /// The source deleted it, and nothing on the destination holds its place.
    Deleted,
    /// It isn't on the destination, or the state has no record of it: where its repository
    /// is on the source.
    Elsewhere(RepositoryPath),
}

impl Run<'_> {
    /// A resolver for an object of `repository`, at `path` on the source, whose rendering
    /// holds that path.
    pub(super) fn resolver<'a>(
        &'a self,
        source: &'a Connected,
        destination: &'a Destination,
        (repository, path): (&'a Origin, &'a RepositoryPath),
    ) -> Resolver<'a> {
        Resolver {
            store: &self.store,
            source: &*source.connector,
            destination: &*destination.connected.connector,
            id: &destination.id,
            repository,
            path,
            uses: Uses {
                source_name: Some(format!("{}/{}", path.owner, path.name)),
                ..Uses::default()
            },
        }
    }
}

impl Resolver<'_> {
    /// What `parse` finds in an object's texts, in one call, each span resolved (ENG-42).
    pub(super) fn texts(&mut self, texts: Vec<SourceText>) -> Result<Vec<Resolved>, Error> {
        let parsed = self
            .source
            .parse(Parse {
                repository: self.path.clone(),
                texts,
            })
            .map_err(|outcome| outcome_error(ConnectorOperation::Parse, outcome))?;
        let mut resolved = Vec::with_capacity(parsed.len());
        for parsed in parsed {
            let mut spans = Vec::with_capacity(parsed.spans.len());
            for span in parsed.spans {
                spans.push(ResolvedSpan {
                    start: span.start,
                    end: span.end,
                    rendering: self.resolve(&span.target)?,
                });
            }
            resolved.push(Resolved {
                closed: parsed.closed,
                spans,
            });
        }
        Ok(resolved)
    }

    /// An object's copy on the destination, such as a label's an issue carries.
    pub(super) fn copy(&mut self, origin: &Origin) -> Result<Option<RecordedCopy>, Error> {
        self.used(Dependency::Copy {
            origin: origin.clone(),
        })?;
        Ok(self.store.copy(origin, self.id)?)
    }

    /// Resolves what one span points at (ENG-43).
    fn resolve(&mut self, target: &Target) -> Result<Rendering, Error> {
        Ok(match target {
            Target::Number { repository, number } => match self.issue(repository, *number)? {
                Issue::Copied { repository, number } => Rendering::Reference {
                    repository: self.elsewhere(&repository)?,
                    number,
                },
                Issue::Deleted => Rendering::Text {
                    text: format!("{}/{}#{number}", repository.owner, repository.name),
                },
                Issue::Elsewhere(repository) => {
                    let text = format!("{}/{}#{number}", repository.owner, repository.name);
                    let number = *number;
                    self.link(text, &ObjectPath::Issue { repository, number })
                }
            },
            Target::Commit { repository, sha } => match self.replicated(repository)? {
                Ok(repository) => Rendering::Commit {
                    repository: self.elsewhere(&repository)?,
                    sha: sha.clone(),
                },
                Err(repository) => {
                    let text = format!("{}/{}@{sha}", repository.owner, repository.name);
                    let sha = sha.clone();
                    self.link(text, &ObjectPath::Commit { repository, sha })
                }
            },
            Target::Url { url, object } => {
                let rewritten = match object {
                    Some(object) => self.on_replica(object)?,
                    None => None,
                };
                // The replica's page, or the URL as it is.
                let rewritten = rewritten.and_then(|page| self.destination.url_of(&page).ok());
                Rendering::Url {
                    url: rewritten.map_or_else(|| url.clone(), String::from),
                }
            }
            Target::Mention { login } => self.link(
                format!("@{login}"),
                &ObjectPath::Account {
                    login: login.clone(),
                },
            ),
            Target::Team { organization, team } => self.link(
                format!("@{organization}/{team}"),
                &ObjectPath::Team {
                    organization: organization.clone(),
                    team: team.clone(),
                },
            ),
        })
    }

    /// A link to an object's page on the source, or its text alone where the source has no
    /// page for it.
    fn link(&self, text: String, object: &ObjectPath) -> Rendering {
        match self.source.url_of(object) {
            Ok(url) => Rendering::Link {
                text,
                url: url.into(),
            },
            Err(_) => Rendering::Text { text },
        }
    }

    /// Where an object of the source is on the destination, when a replica there holds it.
    fn on_replica(&mut self, object: &ObjectPath) -> Result<Option<ObjectPath>, Error> {
        Ok(match object {
            ObjectPath::Issue { repository, number } => match self.issue(repository, *number)? {
                Issue::Copied { repository, number } => self
                    .replica(&repository.origin)?
                    .map(|repository| ObjectPath::Issue { repository, number }),
                Issue::Deleted | Issue::Elsewhere(_) => None,
            },
            ObjectPath::Comment {
                repository,
                number,
                key,
            } => {
                let issue = ObjectPath::Issue {
                    repository: repository.clone(),
                    number: *number,
                };
                let Some(ObjectPath::Issue { repository, number }) = self.on_replica(&issue)?
                else {
                    return Ok(None);
                };
                let comment = Origin {
                    instance: self.repository.instance.clone(),
                    kind: ObjectKind::Comment,
                    key: key.clone(),
                };
                // The issue's own page until the comment has a copy.
                Some(match self.copy(&comment)? {
                    Some(copy) => ObjectPath::Comment {
                        repository,
                        number,
                        key: copy.key.key,
                    },
                    None => ObjectPath::Issue { repository, number },
                })
            }
            ObjectPath::Commit { repository, sha } => match self.replicated(repository)? {
                Ok(repository) => {
                    self.replica(&repository.origin)?
                        .map(|repository| ObjectPath::Commit {
                            repository,
                            sha: sha.clone(),
                        })
                }
                Err(_) => None,
            },
            ObjectPath::Blob {
                repository,
                path,
                first_line,
                last_line,
                ..
            } => self
                .revision(repository, path)?
                .map(|(repository, revision)| ObjectPath::Blob {
                    repository,
                    path: path.clone(),
                    revision: Some(revision),
                    first_line: *first_line,
                    last_line: *last_line,
                }),
            ObjectPath::Tree {
                repository, path, ..
            } => self
                .revision(repository, path)?
                .map(|(repository, revision)| ObjectPath::Tree {
                    repository,
                    path: path.clone(),
                    revision: Some(revision),
                }),
            // An account isn't Strait's to copy, and a repository's own URL stays as it is.
            ObjectPath::Repository { .. }
            | ObjectPath::Account { .. }
            | ObjectPath::Team { .. } => None,
        })
    }

    /// The replica of the repository a text names, and what kind of revision `path` starts
    /// with: a branch or a tag the source has, or else a commit. None where the repository
    /// has no replica, or the source no such revision.
    fn revision(
        &mut self,
        repository: &RepositoryPath,
        path: &str,
    ) -> Result<Option<(RepositoryPath, RevisionKind)>, Error> {
        let Ok(repository) = self.replicated(repository)? else {
            return Ok(None);
        };
        let mut found = None;
        // A ref's name may hold a `/`, and no ref's name starts with another's and a `/`.
        let ends = path.match_indices('/').map(|(at, _)| at);
        for end in ends.chain([path.len()]) {
            let name = &path[..end];
            for (namespace, kind) in [
                ("refs/heads", RevisionKind::Branch),
                ("refs/tags", RevisionKind::Tag),
            ] {
                let name = format!("{namespace}/{name}");
                if found.is_none() && self.store.has_source_ref(&repository.origin, &name)? {
                    found = Some(kind);
                }
            }
            if found.is_some() {
                break;
            }
        }
        let first = path.split('/').next().unwrap_or_default();
        let is_commit =
            (7..=64).contains(&first.len()) && first.bytes().all(|byte| byte.is_ascii_hexdigit());
        let Some(kind) = found.or(is_commit.then_some(RevisionKind::Commit)) else {
            return Ok(None);
        };
        Ok(self.replica(&repository.origin)?.map(|path| (path, kind)))
    }

    /// Resolves an issue a text names by its number.
    fn issue(&mut self, repository: &RepositoryPath, number: u64) -> Result<Issue, Error> {
        let Some(named) = self.named(repository)? else {
            return Ok(Issue::Elsewhere(repository.clone()));
        };
        let Some(origin) = self.store.issue_numbered(&named.origin, number)? else {
            self.used(Dependency::Number {
                repository: named.origin,
                number,
            })?;
            return Ok(Issue::Elsewhere(named.path));
        };
        let deleted = self.used(Dependency::Copy {
            origin: origin.clone(),
        })? == Some(DELETED.to_string());
        let copy = self.store.copy(&origin, self.id)?;
        Ok(match copy.and_then(|copy| copy.key.number) {
            Some(number) => Issue::Copied {
                repository: named,
                number,
            },
            None if deleted => Issue::Deleted,
            None => Issue::Elsewhere(named.path),
        })
    }

    /// The repository a text names, when it has a replica on the destination; where it is on
    /// the source otherwise.
    fn replicated(
        &mut self,
        repository: &RepositoryPath,
    ) -> Result<Result<Named, RepositoryPath>, Error> {
        let Some(named) = self.named(repository)? else {
            return Ok(Err(repository.clone()));
        };
        // The object's own is where the object goes.
        if named.own || self.replica(&named.origin)?.is_some() {
            return Ok(Ok(named));
        }
        Ok(Err(named.path))
    }

    /// The repository a text names, if the state knows it.
    fn named(&mut self, repository: &RepositoryPath) -> Result<Option<Named>, Error> {
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        if same(&repository.owner, &self.path.owner) && same(&repository.name, &self.path.name) {
            return Ok(Some(Named {
                origin: self.repository.clone(),
                path: self.path.clone(),
                own: true,
            }));
        }
        let instance = &self.repository.instance;
        let name = format!("{}/{}", repository.owner, repository.name).to_ascii_lowercase();
        let found = self.store.repository_named(instance, &name)?;
        self.used(Dependency::Repository {
            instance: instance.clone(),
            name,
        })?;
        Ok(found.and_then(|found| {
            let (owner, name) = found.name.rsplit_once('/')?;
            Some(Named {
                own: found.origin == *self.repository,
                path: RepositoryPath {
                    owner: owner.to_string(),
                    name: name.to_string(),
                },
                origin: found.origin,
            })
        }))
    }

    /// The path a native reference into a repository's replica takes: none in its own.
    fn elsewhere(&mut self, repository: &Named) -> Result<Option<RepositoryPath>, Error> {
        if repository.own {
            return Ok(None);
        }
        self.replica(&repository.origin)
    }

    /// The path of a repository's replica on the destination.
    fn replica(&mut self, repository: &Origin) -> Result<Option<RepositoryPath>, Error> {
        self.used(Dependency::Path {
            repository: repository.clone(),
        })?;
        let replica = self.store.replica(repository, self.id)?;
        Ok(replica.map(|replica| replica.key.path))
    }

    /// Records that the rendering uses `dependency`, and says what it comes to.
    fn used(&mut self, dependency: Dependency) -> Result<Option<String>, Error> {
        let current = self.store.current(&dependency, self.id)?;
        self.uses.dependencies.push((dependency, current.clone()));
        Ok(current)
    }
}

#[cfg(test)]
pub(crate) mod fixture;
#[cfg(test)]
mod tests;
