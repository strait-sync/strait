// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What carries a label's or a milestone's copy: issues and change requests, in every state,
//! which the forge lists in one request.

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Carrier, CarrierKind, Carriers, CarriersFound, CopyKey, Outcome};

use crate::{FakeForge, api};

impl FakeForge {
    /// Every issue and change request that carries a label or a milestone.
    pub(crate) async fn list_carriers(
        &self,
        arguments: Carriers,
    ) -> Result<CarriersFound, Outcome> {
        let list = match arguments.kind {
            ObjectKind::Label => "labels",
            ObjectKind::Milestone => "milestones",
            kind => return Err(Outcome::refused(format!("what carries a {kind}"))),
        };
        let path = &arguments.replica.path;
        let key = arguments.copy.key.as_str();
        let segments = [
            "repositories",
            &path.owner,
            &path.name,
            list,
            key,
            "carriers",
        ];
        let carriers: Vec<api::Carrier> = self.get(self.api(segments)).await?;
        let carriers = carriers.into_iter().map(|carrier| Carrier {
            kind: match carrier.change_request {
                true => CarrierKind::ChangeRequest,
                false => CarrierKind::Issue,
            },
            object: CopyKey {
                key: carrier.id.to_string(),
                number: Some(carrier.number),
            },
        });
        Ok(CarriersFound {
            carriers: carriers.collect(),
        })
    }
}
