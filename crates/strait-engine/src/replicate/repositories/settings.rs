// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What Strait sets on a replica it created, from its destination's protections and what
//! its connector declares it takes (ENG-67, GL-15).

use strait_sdk::model::Repository;
use strait_sdk::protocol::{
    Action, Manifest, ObjectPath, ReplicaObject, ReplicaSettings, RepositoryPath, Swept, WriteItem,
};

use strait_sdk::request::uri;

use super::copy_of;
use crate::config::Protections;
use crate::replicate::capabilities::SETTINGS;
use crate::replicate::rejections::{Sorted, Subject};
use crate::replicate::{Connected, Destination, Run, outcome_error, path_of};
use crate::store::Replica;
use crate::{ConnectorOperation, Error};

impl Run<'_> {
    /// Replica settings, computed from policy (ENG-67): every feature off, the source's URL
    /// as signposting, LFS off on a replica that takes no LFS objects (GIT-24), and what
    /// else its destination protects it with (GL-15). Written,
    /// or none to write; or what becomes of them, which wait where an archived replica
    /// couldn't be unarchived for them. Settings the destination refuses are rejected as the
    /// repository's own copy, until something changes (ENG-77, ENG-78).
    pub(super) async fn write_settings(
        &mut self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
    ) -> Result<Result<(), Sorted>, Error> {
        let origin = &swept.repository.origin;
        let Some(settings) = settings_of(source, destination, swept, replica).await? else {
            return Ok(Ok(()));
        };
        let mask = settings_mask(&settings);
        // Without Admin on the replica, its settings are not held: they are written once a
        // probe or `strait retry` lifts that (FJ-6, ENG-38).
        if self.lowered(destination, Some(&replica.key.key), SETTINGS)? {
            return Ok(Err(Sorted::Waits));
        }
        let fingerprint = self
            .own_fingerprint(source, destination, swept, replica)
            .await?;
        let item = WriteItem {
            action: Action::Update,
            replica: Some(replica.key.clone()),
            copy: None,
            parent: None,
            mask: Vec::new(),
            object: ReplicaObject::ReplicaSettings(settings),
        };
        if !self.ready(destination).await? {
            return Ok(Err(Sorted::Waits));
        }
        let subject = Subject {
            origin,
            repository: origin,
            replica,
            copy: Some(&replica.key.key),
            mask: &mask,
            source_fingerprint: &fingerprint,
            capability: SETTINGS,
            stands_in: false,
        };
        let answered = self.answers(&destination.connected);
        let written = match self.write_replica(destination, item).await? {
            Ok(written) => written,
            Err(outcome) => {
                let sorted = self.sort(destination, &subject, &outcome, answered).await?;
                return Ok(Err(sorted));
            }
        };
        let copy = copy_of(destination, replica);
        self.log_degraded(origin, destination, copy, &written.degraded)?;
        Ok(Ok(()))
    }
}

/// The settings a replica of a swept repository takes, signposted to its source's URL.
pub(super) async fn settings_of(
    source: &Connected,
    destination: &Destination,
    swept: &Swept,
    replica: &Replica,
) -> Result<Option<ReplicaSettings>, Error> {
    replica_settings(
        &destination.protections,
        destination.takes,
        replica.lfs,
        &swept.repository,
        async |path| url_of(source, path).await,
    )
    .await
}

/// The page of an object at `path` on the source.
pub(super) async fn url_of(source: &Connected, path: &ObjectPath) -> Result<url::Url, Error> {
    let url = source.connector.url_of(path).await;
    url.map_err(|outcome| outcome_error(ConnectorOperation::UrlOf, outcome))
}

/// The settings a destination takes beyond those every one does, as its connector's
/// manifest declares them (GL-15).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Takes {
    forking_off: bool,
    protected_branch: bool,
    pub(crate) issue_tracker: bool,
}

impl Takes {
    pub(crate) fn declared(manifest: &Manifest) -> Takes {
        let declares = |setting: &str| {
            let name = format!("{SETTINGS}.{setting}");
            let mut capabilities = manifest.capabilities.iter();
            capabilities.any(|declared| declared.name == name)
        };
        Takes {
            forking_off: declares("forking_off"),
            protected_branch: declares("protected_branch"),
            issue_tracker: declares("issue_tracker"),
        }
    }
}

/// The settings a destination's protections call for on `repository`'s replica, among those
/// it `takes`, with LFS off on a replica that takes no LFS objects, or none when there is
/// nothing to set (ENG-67, GL-15, GIT-24).
async fn replica_settings(
    protections: &Protections,
    takes: Takes,
    lfs: bool,
    repository: &Repository,
    url_of: impl AsyncFn(&ObjectPath) -> Result<url::Url, Error>,
) -> Result<Option<ReplicaSettings>, Error> {
    let mut settings = if protections.signposting {
        signposting(takes, &path_of(repository), url_of).await?
    } else {
        NOTHING
    };
    settings.features_off = protections.features_off;
    settings.forking_off = (takes.forking_off && protections.forking_off).then_some(true);
    settings.lfs_off = (!lfs).then_some(true);
    if takes.protected_branch && protections.branch_protection {
        settings
            .protected_branch
            .clone_from(&repository.default_branch);
    }
    Ok((settings != NOTHING).then_some(settings))
}

/// Settings that leave a replica as it is.
const NOTHING: ReplicaSettings = ReplicaSettings {
    features_off: false,
    signpost: None,
    forking_off: None,
    protected_branch: None,
    issue_tracker: None,
    lfs_off: None,
};

/// The signposting alone of a replica whose source is at `path`: its URL, and its issues as
/// the replica's tracker where the destination takes one (GL-15).
pub(super) async fn signposting(
    takes: Takes,
    path: &RepositoryPath,
    url_of: impl AsyncFn(&ObjectPath) -> Result<url::Url, Error>,
) -> Result<ReplicaSettings, Error> {
    let source = url_of(&ObjectPath::Repository {
        owner: path.owner.clone(),
        name: path.name.clone(),
    })
    .await?;
    Ok(ReplicaSettings {
        signpost: Some(uri(&source)),
        issue_tracker: if takes.issue_tracker {
            issues_page(path, url_of).await?
        } else {
            None
        },
        ..NOTHING
    })
}

/// The page of a repository's issues, which each one's own is under by its number; none on
/// a source whose issues' pages aren't.
async fn issues_page(
    path: &RepositoryPath,
    url_of: impl AsyncFn(&ObjectPath) -> Result<url::Url, Error>,
) -> Result<Option<String>, Error> {
    let first = url_of(&ObjectPath::Issue {
        repository: path.clone(),
        number: 1,
    })
    .await?;
    Ok(uri(&first).strip_suffix("/1").map(str::to_string))
}

/// The fields a write of `settings` sets, as a refusal of one names it.
fn settings_mask(settings: &ReplicaSettings) -> Vec<String> {
    [
        ("features_off", settings.features_off),
        ("signpost", settings.signpost.is_some()),
        ("forking_off", settings.forking_off.is_some()),
        ("protected_branch", settings.protected_branch.is_some()),
        ("issue_tracker", settings.issue_tracker.is_some()),
        ("lfs_off", settings.lfs_off.is_some()),
    ]
    .into_iter()
    .filter(|(_, set)| *set)
    .map(|(field, _)| field.to_string())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Takes = Takes {
        forking_off: true,
        protected_branch: true,
        issue_tracker: true,
    };

    fn widgets(default_branch: Option<&str>) -> Repository {
        serde_json::from_value(serde_json::json!({
            "origin": {"instance": "alpha", "key": "1", "kind": "repository"},
            "owner": "acme",
            "name": "widgets",
            "visibility": "public",
            "archived": false,
            "created_at": "2026-01-01T00:00:00Z",
            "default_branch": default_branch,
            "object_format": "sha1",
            "features": {"issues": true, "projects": true, "wiki": true, "discussions": false},
            "template": false,
            "topics": [],
        }))
        .unwrap()
    }

    async fn url_of(path: &ObjectPath) -> Result<url::Url, Error> {
        let page = match path {
            ObjectPath::Repository { owner, name } => format!("{owner}/{name}"),
            ObjectPath::Issue { repository, number } => {
                format!("{}/{}/issues/{number}", repository.owner, repository.name)
            }
            other => panic!("no other page is asked for: {other:?}"),
        };
        Ok(url::Url::parse(&format!("https://github.com/{page}")).unwrap())
    }

    async fn settings(
        protections: &Protections,
        takes: Takes,
        lfs: bool,
    ) -> Option<ReplicaSettings> {
        replica_settings(protections, takes, lfs, &widgets(Some("main")), url_of)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn replica_settings_follow_the_destinations_protections() {
        let on = Protections::default();
        let forgejo = ReplicaSettings {
            features_off: true,
            signpost: Some("https://github.com/acme/widgets".into()),
            forking_off: None,
            protected_branch: None,
            issue_tracker: None,
            lfs_off: None,
        };
        let everywhere = Takes::default();
        assert_eq!(settings(&on, everywhere, true).await, Some(forgejo.clone()));
        let no_signpost = Protections {
            signposting: false,
            ..Protections::default()
        };
        assert_eq!(
            settings(&no_signpost, everywhere, true).await,
            Some(ReplicaSettings {
                signpost: None,
                ..forgejo.clone()
            })
        );
        let off = Protections {
            signposting: false,
            features_off: false,
            ..Protections::default()
        };
        assert_eq!(settings(&off, everywhere, true).await, None);
        assert_eq!(
            settings(&off, everywhere, false).await,
            Some(ReplicaSettings {
                features_off: false,
                signpost: None,
                lfs_off: Some(true),
                ..forgejo.clone()
            }),
            "LFS off is written with every protection off"
        );
        let lfs_off = settings(&on, everywhere, false).await.unwrap().lfs_off;
        assert_eq!(lfs_off, Some(true));
    }

    /// GitLab's own (GL-15), each switched off by its key, and none where the connector
    /// doesn't declare it.
    #[tokio::test]
    async fn a_destination_gets_the_settings_its_connector_declares() {
        let on = Protections::default();
        let gitlab = settings(&on, ALL, true).await.unwrap();
        assert_eq!(gitlab.forking_off, Some(true));
        assert_eq!(gitlab.protected_branch.as_deref(), Some("main"));
        assert_eq!(
            gitlab.issue_tracker.as_deref(),
            Some("https://github.com/acme/widgets/issues")
        );
        assert_eq!(
            settings_mask(&gitlab),
            [
                "features_off",
                "signpost",
                "forking_off",
                "protected_branch",
                "issue_tracker"
            ]
        );
        let empty = replica_settings(&on, ALL, true, &widgets(None), url_of).await;
        assert_eq!(empty.unwrap().unwrap().protected_branch, None);

        let off = Protections {
            signposting: false,
            features_off: false,
            forking_off: false,
            branch_protection: false,
            ..Protections::default()
        };
        assert_eq!(settings(&off, ALL, true).await, None);
        let forking = Protections {
            forking_off: true,
            ..off.clone()
        };
        let forking = settings(&forking, ALL, true).await.unwrap();
        assert_eq!(settings_mask(&forking), ["forking_off"]);
        let branch = Protections {
            branch_protection: true,
            ..off
        };
        let branch = settings(&branch, ALL, true).await.unwrap();
        assert_eq!(settings_mask(&branch), ["protected_branch"]);
    }

    #[tokio::test]
    async fn issues_whose_pages_arent_under_one_by_number_have_no_tracker() {
        let elsewhere =
            async |_: &ObjectPath| Ok(url::Url::parse("https://x.example/issue?n=1").unwrap());
        let path = path_of(&widgets(None));
        assert_eq!(issues_page(&path, elsewhere).await.unwrap(), None);
    }

    /// An orphaned replica gets the signposting of where its source went and nothing else
    /// (ENG-63), GitLab's tracker with it.
    #[tokio::test]
    async fn signposting_alone_leaves_every_other_setting() {
        let moved = RepositoryPath {
            owner: "globex".into(),
            name: "gears".into(),
        };
        let gitlab = signposting(ALL, &moved, url_of).await.unwrap();
        assert_eq!(settings_mask(&gitlab), ["signpost", "issue_tracker"]);
        assert_eq!(
            gitlab.issue_tracker.as_deref(),
            Some("https://github.com/globex/gears/issues")
        );
        let forgejo = signposting(Takes::default(), &moved, url_of).await.unwrap();
        assert_eq!(settings_mask(&forgejo), ["signpost"]);
    }
}
