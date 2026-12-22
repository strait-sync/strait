// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The release endpoints the `gitlab` crate lists as "Todo" (GL-1): it creates and reads
//! one, and neither updates nor deletes it. #36 writes releases through them.

#![cfg_attr(not(test), expect(dead_code, reason = "releases are written by #36"))]

use gitlab::api::common::path_escaped;
use gitlab::api::endpoint_prelude::*;
use serde::Deserialize;
use serde_json::json;

/// A release, as GitLab answers one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Release {
    pub(crate) tag_name: String,
    pub(crate) name: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) released_at: Option<jiff::Timestamp>,
}

/// `PUT /projects/:id/releases/:tag_name`: the fields given, and nothing else.
#[derive(Debug)]
pub(crate) struct EditRelease<'a> {
    pub(crate) project: u64,
    pub(crate) tag_name: &'a str,
    pub(crate) name: Option<&'a str>,
    pub(crate) description: Option<&'a str>,
    pub(crate) released_at: Option<jiff::Timestamp>,
}

impl Endpoint for EditRelease<'_> {
    fn method(&self) -> Method {
        Method::PUT
    }

    fn endpoint(&self) -> Cow<'static, str> {
        path(self.project, self.tag_name)
    }

    fn body(&self) -> Result<Option<(&'static str, Vec<u8>)>, BodyError> {
        let mut body = json!({});
        for (field, value) in [("name", self.name), ("description", self.description)] {
            if let Some(value) = value {
                body[field] = json!(value);
            }
        }
        if let Some(at) = self.released_at {
            body["released_at"] = json!(at);
        }
        JsonParams::into_body(&body)
    }
}

/// `DELETE /projects/:id/releases/:tag_name`: the release, never its tag.
#[derive(Debug)]
pub(crate) struct DeleteRelease<'a> {
    pub(crate) project: u64,
    pub(crate) tag_name: &'a str,
}

impl Endpoint for DeleteRelease<'_> {
    fn method(&self) -> Method {
        Method::DELETE
    }

    fn endpoint(&self) -> Cow<'static, str> {
        path(self.project, self.tag_name)
    }
}

/// A release's path: its tag is one segment, encoded for it (GL-3).
fn path(project: u64, tag_name: &str) -> Cow<'static, str> {
    format!("projects/{project}/releases/{}", path_escaped(tag_name)).into()
}
