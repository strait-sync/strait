// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Labels: listed whole from the fake forge as a source, with no cursor of their own, and
//! written to it as a destination by their copy's id, the fields in the mask only.

use http::Method;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{Label, ObjectKind, Origin, Snapshot};
use strait_sdk::protocol::{
    CopyKey, Cursor, List, Listed, Outcome, ReplicaKey, ReplicaLabel, RepositoryPath, Written,
};
use url::Url;

use crate::issues::id;
use crate::releases::{deleted, named};
use crate::{FakeForge, api, pins};

impl FakeForge {
    /// Every label of a repository.
    pub(crate) async fn list_labels(&self, arguments: List) -> Result<Listed, Outcome> {
        let labels: Vec<api::Label> = self.get(self.labels_url(&arguments.path, None)).await?;
        Ok(Listed {
            relations: Vec::new(),
            snapshots: labels
                .into_iter()
                .map(|label| {
                    Snapshot::Label(Label {
                        origin: Origin {
                            instance: self.instance.clone(),
                            kind: ObjectKind::Label,
                            key: label.id.to_string(),
                        },
                        repository: arguments.repository.clone(),
                        name: label.name,
                        color: label.color,
                        description: label.description,
                    })
                })
                .collect(),
            incomplete: Vec::new(),
            cursor: Cursor("{}".into()),
        })
    }

    /// Creates a label, then re-reads it for the result.
    pub(crate) async fn create_label(
        &self,
        replica: ReplicaKey,
        label: ReplicaLabel,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let label = self.unscoped(label);
        let create = api::CreateLabel {
            name: label.name.clone(),
            color: label.color.clone(),
            description: mask.has("description").then(|| label.description.clone()),
        };
        let url = self.labels_url(&replica.path, None);
        let created: api::Label = self.call(Method::POST, url, Some(&create)).await?;
        self.reread_label(replica, created.id, &label, mask).await
    }

    /// Edits a label by its copy's id, the fields in the mask only, then re-reads it.
    pub(crate) async fn update_label(
        &self,
        replica: ReplicaKey,
        copy: Option<CopyKey>,
        label: ReplicaLabel,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let Some(copy) = copy else {
            return Err(Outcome::ProtocolError {
                detail: "a label update names no copy".into(),
            });
        };
        let label_id = id(&copy.key)?;
        let label = self.unscoped(label);
        let edit = api::EditLabel {
            name: mask.has("name").then(|| label.name.clone()),
            color: mask.has("color").then(|| label.color.clone()),
            description: mask.has("description").then(|| label.description.clone()),
        };
        let url = self.labels_url(&replica.path, Some(label_id));
        let _: api::Label = self.call(Method::PATCH, url, Some(&edit)).await?;
        self.reread_label(replica, label_id, &label, mask).await
    }

    /// Deletes a label by its copy's id; the forge takes it off what carries it.
    pub(crate) async fn delete_label(
        &self,
        replica: ReplicaKey,
        copy: Option<CopyKey>,
    ) -> Result<Written, Outcome> {
        let url = self.labels_url(&replica.path, Some(named(copy.as_ref())?));
        self.send(Method::DELETE, url, None::<&()>).await?;
        Ok(deleted(replica))
    }

    /// A label's copy as the forge stores it, by its id.
    pub(crate) async fn read_label_copy(
        &self,
        replica: &ReplicaKey,
        copy: &CopyKey,
    ) -> Result<ReplicaLabel, Outcome> {
        let url = self.labels_url(&replica.path, Some(id(&copy.key)?));
        Ok(stored_label(self.get(url).await?))
    }

    /// A label under the name this forge takes for no scope, where its labels may have one, as
    /// GitLab's: two of a source sharing a prefix both stay on an issue (GL-39).
    fn unscoped(&self, label: ReplicaLabel) -> ReplicaLabel {
        if !self.numbering {
            return label;
        }
        let scoped = pins::SCOPED_LABELS;
        ReplicaLabel {
            name: label.name.replace(scoped.separator, scoped.written),
            ..label
        }
    }

    async fn reread_label(
        &self,
        replica: ReplicaKey,
        label_id: u64,
        sent: &ReplicaLabel,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let url = self.labels_url(&replica.path, Some(label_id));
        let written = stored_label(self.get(url).await?);
        Ok(Written {
            dropped: Vec::new(),
            unfinished: None,
            key: replica,
            degraded: mask.differing(sent, &written),
            copy: Some(CopyKey {
                key: label_id.to_string(),
                number: None,
            }),
            url: None,
            fingerprint: Some(mask.fingerprint(&written)),
            failed_escapes: Vec::new(),
        })
    }

    /// `/api/repositories/{owner}/{name}/labels`, or one label's under it.
    fn labels_url(&self, repository: &RepositoryPath, label: Option<u64>) -> Url {
        let label = label.map(|label| label.to_string());
        self.api(
            [
                "repositories",
                &repository.owner,
                &repository.name,
                "labels",
            ]
            .into_iter()
            .chain(label.as_deref()),
        )
    }
}

pub(crate) fn stored_label(stored: api::Label) -> ReplicaLabel {
    ReplicaLabel {
        name: stored.name,
        color: stored.color,
        description: stored.description.unwrap_or_default(),
    }
}
