// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Milestones: listed whole from the fake forge as a source, with no cursor of their own,
//! and written to it as a destination by their copy's id, the fields in the mask only. The
//! forge stamps its own close time, so the connector's probe declares `closed_at` degraded.

use http::Method;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{Milestone, MilestoneState, ObjectKind, Origin, Snapshot};
use strait_sdk::protocol::{
    CopyKey, Cursor, List, Listed, Outcome, ReplicaKey, ReplicaMilestone, RepositoryPath, Written,
};
use url::Url;

use crate::issues::{id, unfinished};
use crate::releases::{deleted, named};
use crate::{FakeForge, api};

impl FakeForge {
    /// Every milestone of a repository, in number order.
    pub(crate) async fn list_milestones(&self, arguments: List) -> Result<Listed, Outcome> {
        let milestones: Vec<api::Milestone> =
            self.get(self.milestones_url(&arguments.path, None)).await?;
        Ok(Listed {
            relations: Vec::new(),
            snapshots: milestones
                .into_iter()
                .map(|milestone| {
                    Snapshot::Milestone(Milestone {
                        origin: Origin {
                            instance: self.instance.clone(),
                            kind: ObjectKind::Milestone,
                            key: milestone.id.to_string(),
                        },
                        repository: arguments.repository.clone(),
                        number: milestone.number,
                        title: milestone.title,
                        description: milestone.description,
                        state: milestone.state,
                        due: milestone.due,
                        created_at: milestone.created_at,
                        updated_at: milestone.updated_at,
                        closed_at: milestone
                            .closed_at
                            .filter(|_| milestone.state == MilestoneState::Closed),
                    })
                })
                .collect(),
            incomplete: Vec::new(),
            cursor: Cursor("{}".into()),
        })
    }

    /// Creates a milestone, then re-reads it for the result.
    pub(crate) async fn create_milestone(
        &self,
        replica: ReplicaKey,
        milestone: ReplicaMilestone,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let create = api::CreateMilestone {
            title: milestone.title.clone(),
            description: mask
                .has("description")
                .then(|| milestone.description.clone()),
            state: if mask.has("state") {
                milestone.state
            } else {
                MilestoneState::Open
            },
            due: milestone.due.filter(|_| mask.has("due")),
        };
        let url = self.milestones_url(&replica.path, None);
        let created: api::Milestone = self.call(Method::POST, url, Some(&create)).await?;
        let copy = CopyKey {
            key: created.id.to_string(),
            number: None,
        };
        let read = self.reread_milestone(replica.clone(), created.id, &milestone, mask);
        Ok(read
            .await
            .unwrap_or_else(|outcome| unfinished(replica, copy, outcome)))
    }

    /// Edits a milestone by its copy's id, the fields in the mask only, then re-reads it.
    pub(crate) async fn update_milestone(
        &self,
        replica: ReplicaKey,
        copy: Option<CopyKey>,
        milestone: ReplicaMilestone,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let Some(copy) = copy else {
            return Err(Outcome::ProtocolError {
                detail: "a milestone update names no copy".into(),
            });
        };
        let milestone_id = id(&copy.key)?;
        let edit = api::EditMilestone {
            title: mask.has("title").then(|| milestone.title.clone()),
            description: mask
                .has("description")
                .then(|| milestone.description.clone()),
            state: mask.has("state").then_some(milestone.state),
            due: milestone.due.filter(|_| mask.has("due")),
            clear_due: mask.has("due") && milestone.due.is_none(),
        };
        let url = self.milestones_url(&replica.path, Some(milestone_id));
        let _: api::Milestone = self.call(Method::PATCH, url, Some(&edit)).await?;
        self.reread_milestone(replica, milestone_id, &milestone, mask)
            .await
    }

    /// Deletes a milestone by its copy's id; the forge takes it off what carries it.
    pub(crate) async fn delete_milestone(
        &self,
        replica: ReplicaKey,
        copy: Option<CopyKey>,
    ) -> Result<Written, Outcome> {
        let url = self.milestones_url(&replica.path, Some(named(copy.as_ref())?));
        self.send(Method::DELETE, url, None::<&()>).await?;
        Ok(deleted(replica))
    }

    /// A milestone's copy as the forge stores it, by its id.
    pub(crate) async fn read_milestone_copy(
        &self,
        replica: &ReplicaKey,
        copy: &CopyKey,
    ) -> Result<ReplicaMilestone, Outcome> {
        let url = self.milestones_url(&replica.path, Some(id(&copy.key)?));
        Ok(stored_milestone(self.get(url).await?))
    }

    async fn reread_milestone(
        &self,
        replica: ReplicaKey,
        milestone_id: u64,
        sent: &ReplicaMilestone,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let url = self.milestones_url(&replica.path, Some(milestone_id));
        let written = stored_milestone(self.get(url).await?);
        Ok(Written {
            dropped: Vec::new(),
            unfinished: None,
            key: replica,
            degraded: mask.differing(sent, &written),
            copy: Some(CopyKey {
                key: milestone_id.to_string(),
                number: None,
            }),
            url: None,
            fingerprint: Some(mask.fingerprint(&written)),
            failed_escapes: Vec::new(),
        })
    }

    /// `/api/repositories/{owner}/{name}/milestones`, or one milestone's under it.
    fn milestones_url(&self, repository: &RepositoryPath, milestone: Option<u64>) -> Url {
        let milestone = milestone.map(|milestone| milestone.to_string());
        self.api(
            [
                "repositories",
                &repository.owner,
                &repository.name,
                "milestones",
            ]
            .into_iter()
            .chain(milestone.as_deref()),
        )
    }
}

pub(crate) fn stored_milestone(stored: api::Milestone) -> ReplicaMilestone {
    ReplicaMilestone {
        title: stored.title,
        description: stored.description.unwrap_or_default(),
        state: stored.state,
        due: stored.due,
    }
}
