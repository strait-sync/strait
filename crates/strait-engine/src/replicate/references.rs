// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a source text names, resolved for one destination between `parse` and `compose`: a
//! number to its issue, then to its copy there (ENG-42 to ENG-44). Everything a resolution
//! read from the state is a render dependency of the copy it goes into (ST-10).
//!
//! A title takes the same resolution: `compose` writes a link there as its text alone,
//! neutralised (ENG-44).

use std::collections::BTreeSet;
use std::path::Path;

use strait_sdk::Connector;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{
    ObjectPath, Parse, Parsed, Rendering, RepositoryPath, ResolvedSpan, RevisionKind, SourceText,
    Target,
};
use strait_sdk::request::uri;
use url::Url;

use super::closed_milestones::Takes;
use super::releases::tags;
use super::{Connected, Destination, Run, cache_of, outcome_error};
use crate::git::Git;
use crate::render::Resolved;
use crate::store::{
    DELETED, Dependency, DestinationId, MOVED, ObjectStore, Place, RecordedCopy, RefStore,
    ReferenceStore, RepositoryStore, Sqlite, Tombstone, TombstoneStore, Uses, WAITING,
};
use crate::{ConnectorOperation, Error};

/// Resolves what the texts of one object name, and keeps what it used.
pub(super) struct Resolver<'a> {
    store: &'a Sqlite,
    git: &'a Git,
    /// Where the Git cache is, which holds what the source's branches and tags hold.
    cache_root: &'a Path,
    source: &'a dyn Connector,
    destination: &'a dyn Connector,
    id: &'a DestinationId,
    /// The object, and the attachments its texts embed that are still to be uploaded, by their
    /// keys.
    object: &'a Origin,
    pub(super) waiting: BTreeSet<String>,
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
enum NamedIssue {
    /// It has a copy, or a stub in its place, at this number of the repository's replica.
    Copied { repository: Named, number: u64 },
    /// The source deleted it, and nothing on the destination holds its place.
    Deleted,
    /// It isn't on the destination, or the state has no record of it: where it is on the
    /// source.
    Elsewhere {
        repository: RepositoryPath,
        number: u64,
    },
}

/// What a repository a text names comes to on the destination.
enum Replicated {
    /// It has a replica there.
    Here(Named),
    /// It has none: where it is on the source.
    Elsewhere(RepositoryPath),
}

impl Run<'_> {
    /// A resolver for `object`, of `repository`, at `path` on the source, whose rendering holds
    /// that path.
    pub(super) fn resolver<'a>(
        &'a self,
        source: &'a Connected,
        destination: &'a Destination,
        object: &'a Origin,
        (repository, path): (&'a Origin, &'a RepositoryPath),
    ) -> Resolver<'a> {
        Resolver {
            store: &self.store,
            git: &self.git,
            cache_root: &self.cache_root,
            source: &*source.connector,
            destination: &*destination.connected.connector,
            id: &destination.id,
            object,
            waiting: BTreeSet::new(),
            repository,
            path,
            uses: Uses {
                source_name: Some(format!("{}/{}", path.owner, path.name)),
                ..Uses::default()
            },
        }
    }
}

/// What `parse` finds in the texts of one object of the repository at `path` on `source`, in
/// one call (ENG-42).
pub(super) async fn parse(
    source: &dyn Connector,
    path: &RepositoryPath,
    texts: Vec<SourceText>,
) -> Result<Vec<Parsed>, Error> {
    source
        .parse(Parse {
            repository: path.clone(),
            texts,
        })
        .await
        .map_err(|outcome| outcome_error(ConnectorOperation::Parse, outcome))
}

impl Resolver<'_> {
    /// What an object's texts name, as [`parse`] found it, each span resolved.
    pub(super) async fn texts(&mut self, parsed: Vec<Parsed>) -> Result<Vec<Resolved>, Error> {
        let mut resolved = Vec::with_capacity(parsed.len());
        for parsed in parsed {
            let mut spans = Vec::with_capacity(parsed.spans.len());
            for span in parsed.spans {
                spans.push(ResolvedSpan {
                    start: span.start,
                    end: span.end,
                    rendering: self.resolve(&span.target).await?,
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

    /// The key of the copy of a milestone the issue is to be put in, where it has one and `takes`
    /// lets it in. An issue kept out of a closed one is rendered again once it is open.
    pub(super) fn milestone(
        &mut self,
        origin: &Origin,
        takes: &Takes,
    ) -> Result<Option<String>, Error> {
        let copy = self.store.copy(origin, self.id)?;
        if let (Takes::Open { held }, Some(copy)) = (takes, &copy)
            && copy.closed != Some(false)
            && held.as_ref() != Some(&copy.key.key)
        {
            self.used(Dependency::OpenMilestone {
                origin: origin.clone(),
            })?;
            return Ok(None);
        }
        let copy = self.copy(origin)?.map(|copy| copy.key.key);
        Ok(copy.filter(|_| *takes != Takes::None))
    }

    /// Resolves what one span points at (ENG-43).
    async fn resolve(&mut self, target: &Target) -> Result<Rendering, Error> {
        Ok(match target {
            Target::Number { repository, number } => {
                let named = self.issue(repository, *number)?;
                self.reference(named, (repository, *number)).await?
            }
            Target::Commit { repository, sha } => match self.replicated(repository)? {
                Replicated::Here(repository) => Rendering::Commit {
                    repository: self.elsewhere(&repository)?,
                    sha: sha.clone(),
                },
                Replicated::Elsewhere(repository) => {
                    let text = format!("{}/{}@{sha}", repository.owner, repository.name);
                    let sha = sha.clone();
                    self.link(text, &ObjectPath::Commit { repository, sha })
                        .await
                }
            },
            Target::Url { url, object } => {
                let page = match object {
                    Some(object) => self.on_replica(object).await?,
                    None => None,
                };
                // The replica's page, or the URL as it is.
                let page = match page {
                    Some(page) => self.replica_page(&page, url).await,
                    None => None,
                };
                Rendering::Url {
                    url: page.map_or_else(|| url.clone(), |page| uri(&page)),
                }
            }
            Target::Attachment { key, url } => Rendering::Url {
                url: self.attachment(key)?.unwrap_or_else(|| url.clone()),
            },
            Target::Mention { login } => {
                self.link(
                    format!("@{login}"),
                    &ObjectPath::Account {
                        login: login.clone(),
                    },
                )
                .await
            }
            Target::Team { organization, team } => {
                self.link(
                    format!("@{organization}/{team}"),
                    &ObjectPath::Team {
                        organization: organization.clone(),
                        team: team.clone(),
                    },
                )
                .await
            }
        })
    }

    /// The URL of the copy of an attachment the object embeds. One still to be uploaded leaves
    /// the object behind.
    fn attachment(&mut self, key: &str) -> Result<Option<String>, Error> {
        let embedded = Dependency::Attachment {
            origin: Origin {
                instance: self.repository.instance.clone(),
                kind: ObjectKind::Attachment,
                key: key.to_string(),
            },
        };
        let copied = self.store.current(&embedded, self.object, self.id)?;
        let waits = copied.is_none() && self.waiting.contains(key);
        let seen = if waits {
            Some(WAITING.to_string())
        } else {
            copied.clone()
        };
        self.uses.dependencies.push((embedded, seen));
        Ok(copied)
    }

    /// The URL of `page` on the destination, in place of the source's `url`; none where the
    /// destination has no page for it.
    async fn replica_page(&self, page: &ObjectPath, url: &str) -> Option<Url> {
        let mut to = self.destination.url_of(page).await.ok()?;
        if heading(page) {
            // The replica renders the same file, with the same anchors.
            to.set_fragment(Url::parse(url).ok()?.fragment());
        }
        Some(to)
    }

    /// A link to an object's page on the source, or its text alone where the source has no
    /// page for it.
    async fn link(&self, text: String, object: &ObjectPath) -> Rendering {
        match self.source.url_of(object).await {
            Ok(url) => Rendering::Link {
                text,
                url: uri(&url),
            },
            Err(_) => Rendering::Text { text },
        }
    }

    /// Where an object of the source is on the destination, when a replica there holds it.
    async fn on_replica(&mut self, object: &ObjectPath) -> Result<Option<ObjectPath>, Error> {
        Ok(match object {
            ObjectPath::Issue { repository, number } => self
                .issue_page(repository, *number)?
                .map(|(repository, number)| ObjectPath::Issue { repository, number }),
            ObjectPath::Comment {
                repository,
                number,
                key,
            } => {
                let Some((repository, number)) = self.issue_page(repository, *number)? else {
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
            ObjectPath::Commit { repository, sha } => {
                let Replicated::Here(named) = self.replicated(repository)? else {
                    return Ok(None);
                };
                if !self.is_held(&named.origin, sha).await? {
                    return Ok(None);
                }
                let sha = sha.clone();
                self.replica(&named.origin)?
                    .map(|repository| ObjectPath::Commit { repository, sha })
            }
            ObjectPath::Blob {
                repository,
                path,
                first_line,
                last_line,
                ..
            } => self
                .revision(repository, path)
                .await?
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
                .revision(repository, path)
                .await?
                .map(|(repository, revision)| ObjectPath::Tree {
                    repository,
                    path: path.clone(),
                    revision: Some(revision),
                }),
            ObjectPath::Release { repository, tag } => {
                self.release_page(repository, tag)?
                    .map(|repository| ObjectPath::Release {
                        repository,
                        tag: tag.clone(),
                    })
            }
            // An account isn't Strait's to copy, and a repository's own URL stays as it is, as
            // does an asset's, which is a download and no page.
            ObjectPath::Asset { .. }
            | ObjectPath::Repository { .. }
            | ObjectPath::Account { .. }
            | ObjectPath::Team { .. } => None,
        })
    }

    /// The replica and the number of the copy of an issue a URL leads to, if it has one.
    fn issue_page(
        &mut self,
        repository: &RepositoryPath,
        number: u64,
    ) -> Result<Option<(RepositoryPath, u64)>, Error> {
        let NamedIssue::Copied { repository, number } = self.issue(repository, number)? else {
            return Ok(None);
        };
        let replica = self.replica(&repository.origin)?;
        Ok(replica.map(|replica| (replica, number)))
    }

    /// The replica that holds a copy of the release on `tag`, which its page shows.
    fn release_page(
        &mut self,
        repository: &RepositoryPath,
        tag: &str,
    ) -> Result<Option<RepositoryPath>, Error> {
        let Some(named) = self.named(repository)? else {
            return Ok(None);
        };
        let copied = self.used(Dependency::Release {
            repository: named.origin.clone(),
            tag: tags::full_name(tag),
        })?;
        match copied {
            Some(_) => self.replica(&named.origin),
            None => Ok(None),
        }
    }

    /// Whether `sha`, whole or abbreviated, is a commit the repository's replica holds: one a
    /// branch or a tag pushed there reaches. A pull request's own commits aren't, nor is one
    /// whose push waits or was refused.
    async fn is_held(&self, repository: &Origin, sha: &str) -> Result<bool, Error> {
        let cache = cache_of(self.cache_root, repository);
        let Some(commit) = self.git.resolve_commit(&cache, sha).await? else {
            return Ok(false);
        };
        let pushed = self.store.pushed_refs(repository, self.id)?;
        // The cache is what the source's refs reach: no need to walk it once all are pushed.
        if let Some(source) = self.store.source_refs(repository)?
            && source
                .refs
                .iter()
                .all(|(name, tip)| pushed.get(name) == Some(tip))
        {
            return Ok(true);
        }
        let tips: Vec<&str> = pushed.values().map(String::as_str).collect();
        self.git.is_reached(&cache, &commit, &tips).await
    }

    /// The replica of the repository a text names, and what kind of revision `path` starts
    /// with: a branch or a tag the replica holds, or else a commit. None where the repository
    /// has no replica, or the replica no such revision.
    async fn revision(
        &mut self,
        repository: &RepositoryPath,
        path: &str,
    ) -> Result<Option<(RepositoryPath, RevisionKind)>, Error> {
        let Replicated::Here(named) = self.replicated(repository)? else {
            return Ok(None);
        };
        let origin = &named.origin;
        let kind = match self.pushed(origin, path)? {
            Some(kind) => kind,
            None => {
                let first = path.split('/').next().unwrap_or_default();
                let is_sha = (7..=64).contains(&first.len())
                    && first.bytes().all(|byte| byte.is_ascii_hexdigit());
                if !is_sha || !self.is_held(origin, first).await? {
                    return Ok(None);
                }
                RevisionKind::Commit
            }
        };
        Ok(self.replica(origin)?.map(|path| (path, kind)))
    }

    /// The kind of the branch or the tag `path` starts with, of those the replica of
    /// `repository` holds. A ref's name may hold a `/`, and none starts with another's and
    /// a `/`.
    fn pushed(&self, repository: &Origin, path: &str) -> Result<Option<RevisionKind>, Error> {
        let ends = path.match_indices('/').map(|(at, _)| at);
        for end in ends.chain([path.len()]) {
            for (namespace, kind) in [
                ("refs/heads", RevisionKind::Branch),
                ("refs/tags", RevisionKind::Tag),
            ] {
                let name = format!("{namespace}/{}", &path[..end]);
                if self.store.is_pushed(repository, self.id, &name)? {
                    return Ok(Some(kind));
                }
            }
        }
        Ok(None)
    }

    /// Resolves an issue a text names by its number.
    fn issue(&mut self, repository: &RepositoryPath, number: u64) -> Result<NamedIssue, Error> {
        let Some(named) = self.named(repository)? else {
            return Ok(NamedIssue::Elsewhere {
                repository: repository.clone(),
                number,
            });
        };
        let Some(origin) = self.store.issue_numbered(&named.origin, number)? else {
            self.used(Dependency::Number {
                repository: named.origin,
                number,
            })?;
            return Ok(NamedIssue::Elsewhere {
                repository: named.path,
                number,
            });
        };
        self.issue_of((named, number), &origin)
    }

    /// What an issue of a repository the state knows, and its number there, comes to on the
    /// destination: a transferred one is its successor (ENG-42).
    fn issue_of(
        &mut self,
        (mut repository, mut number): (Named, u64),
        issue: &Origin,
    ) -> Result<NamedIssue, Error> {
        let mut issue = issue.clone();
        let mut followed = BTreeSet::new();
        let current = loop {
            let origin = issue.clone();
            let current = self.used(Dependency::Copy { origin })?;
            // A successor may have been transferred since, and never comes back to itself.
            if current.as_deref() != Some(MOVED) || !followed.insert(issue.key.clone()) {
                break current;
            }
            let Some(Tombstone::Moved(successor, place)) = self.store.tombstone(&issue)? else {
                break current;
            };
            (number, issue) = (place.number, successor);
            repository = self.at(place);
        };
        if current.as_deref() == Some(DELETED) {
            return Ok(NamedIssue::Deleted);
        }
        let copy = self.store.copy(&issue, self.id)?;
        if let Some(number) = copy.and_then(|copy| copy.key.number) {
            return Ok(NamedIssue::Copied { repository, number });
        }
        if !followed.is_empty() {
            self.used(Dependency::Place { issue })?;
        }
        Ok(NamedIssue::Elsewhere {
            repository: repository.path,
            number,
        })
    }

    /// The repository an issue's place is in.
    fn at(&self, place: Place) -> Named {
        Named {
            own: place.repository == *self.repository,
            origin: place.repository,
            path: place.path,
        }
    }

    /// What `named`, the issue `number` of `repository` on the source, is in a copy: a native
    /// reference to its copy, its name as text once deleted, or the link form.
    async fn reference(
        &mut self,
        named: NamedIssue,
        (repository, number): (&RepositoryPath, u64),
    ) -> Result<Rendering, Error> {
        Ok(match named {
            NamedIssue::Copied { repository, number } => Rendering::Reference {
                repository: self.elsewhere(&repository)?,
                number,
            },
            NamedIssue::Deleted => Rendering::Text {
                text: format!("{}/{}#{number}", repository.owner, repository.name),
            },
            NamedIssue::Elsewhere { repository, number } => {
                let text = format!("{}/{}#{number}", repository.owner, repository.name);
                self.link(text, &ObjectPath::Issue { repository, number })
                    .await
            }
        })
    }

    /// The repository a text names, when it has a replica on the destination; where it is on
    /// the source otherwise.
    fn replicated(&mut self, repository: &RepositoryPath) -> Result<Replicated, Error> {
        let Some(named) = self.named(repository)? else {
            return Ok(Replicated::Elsewhere(repository.clone()));
        };
        // The object's own is where the object goes.
        if named.own || self.replica(&named.origin)?.is_some() {
            return Ok(Replicated::Here(named));
        }
        Ok(Replicated::Elsewhere(named.path))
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
        let current = self.store.current(&dependency, self.object, self.id)?;
        self.uses.dependencies.push((dependency, current.clone()));
        Ok(current)
    }
}

/// Whether a URL to `page` may name a heading of the file it shows, or of a folder's README.
fn heading(page: &ObjectPath) -> bool {
    matches!(
        page,
        ObjectPath::Blob {
            first_line: None,
            ..
        } | ObjectPath::Tree { .. }
    )
}

mod relations;

#[cfg(test)]
pub(crate) mod fixture;
#[cfg(test)]
mod tests;
