// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The project milestone endpoints the `gitlab` crate lists as "Todo" (GL-1): it only
//! creates one. #33 writes milestones through them.

#![cfg_attr(not(test), expect(dead_code, reason = "milestones are written by #33"))]

use gitlab::api::endpoint_prelude::*;
use serde::Deserialize;
use serde_json::json;

/// A project milestone, as GitLab answers one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Milestone {
    pub(crate) id: u64,
    pub(crate) title: String,
    pub(crate) description: Option<String>,
    pub(crate) state: MilestoneState,
    /// `YYYY-MM-DD`.
    pub(crate) due_date: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MilestoneState {
    Active,
    Closed,
}

/// What an edit does to a milestone's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StateEvent {
    Close,
    Activate,
}

/// `GET /projects/:id/milestones`, one page.
#[derive(Debug)]
pub(crate) struct ListMilestones {
    pub(crate) project: u64,
    pub(crate) page: u64,
    pub(crate) per_page: u64,
}

impl Endpoint for ListMilestones {
    fn method(&self) -> Method {
        Method::GET
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}/milestones", self.project).into()
    }

    fn parameters(&self) -> QueryParams<'_> {
        let mut parameters = QueryParams::default();
        parameters
            .push("page", self.page)
            .push("per_page", self.per_page);
        parameters
    }
}

/// `GET /projects/:id/milestones/:milestone_id`.
#[derive(Debug)]
pub(crate) struct GetMilestone {
    pub(crate) project: u64,
    pub(crate) milestone: u64,
}

impl Endpoint for GetMilestone {
    fn method(&self) -> Method {
        Method::GET
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}/milestones/{}", self.project, self.milestone).into()
    }
}

/// `PUT /projects/:id/milestones/:milestone_id`: the fields given, and nothing else.
#[derive(Debug)]
pub(crate) struct EditMilestone<'a> {
    pub(crate) project: u64,
    pub(crate) milestone: u64,
    pub(crate) title: Option<&'a str>,
    pub(crate) description: Option<&'a str>,
    /// `YYYY-MM-DD`; empty clears it.
    pub(crate) due_date: Option<&'a str>,
    pub(crate) state_event: Option<StateEvent>,
}

impl Endpoint for EditMilestone<'_> {
    fn method(&self) -> Method {
        Method::PUT
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}/milestones/{}", self.project, self.milestone).into()
    }

    fn body(&self) -> Result<Option<(&'static str, Vec<u8>)>, BodyError> {
        let mut body = json!({});
        for (field, value) in [
            ("title", self.title),
            ("description", self.description),
            ("due_date", self.due_date),
        ] {
            if let Some(value) = value {
                body[field] = json!(value);
            }
        }
        if let Some(event) = self.state_event {
            body["state_event"] = json!(match event {
                StateEvent::Close => "close",
                StateEvent::Activate => "activate",
            });
        }
        JsonParams::into_body(&body)
    }
}

/// `DELETE /projects/:id/milestones/:milestone_id`.
#[derive(Debug)]
pub(crate) struct DeleteMilestone {
    pub(crate) project: u64,
    pub(crate) milestone: u64,
}

impl Endpoint for DeleteMilestone {
    fn method(&self) -> Method {
        Method::DELETE
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}/milestones/{}", self.project, self.milestone).into()
    }
}
