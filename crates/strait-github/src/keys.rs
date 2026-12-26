// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The keys of a repository's issues, in GraphQL with selected fields only, 1 point per 100
//! issues (ADR 0008): what the engine compares with the issues it knows once GitHub counts
//! fewer (ENG-20). Pull requests aren't among GraphQL's issues.

use serde::Deserialize;
use serde_json::json;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Keys, KeysFound, ObjectKey, Outcome};

use crate::client::Client;
use crate::endpoints::Endpoints;
use crate::graphql;

/// By `fullDatabaseId`, the id an issue's origin carries: `databaseId` is a 32-bit integer,
/// which issue ids have outgrown. Oldest first, so that an issue created meanwhile joins the
/// last page.
const KEYS_QUERY: &str = r#"query IssueKeys($owner: String!, $name: String!, $after: String) {
  repository(owner: $owner, name: $name) {
    databaseId
    issues(first: 100, after: $after, orderBy: {field: CREATED_AT, direction: ASC}) { pageInfo { hasNextPage endCursor } nodes { fullDatabaseId } }
  }
  rateLimit { cost limit remaining resetAt }
}"#;

/// Every issue's key. A page that doesn't answer leaves the listing `incomplete`, never
/// shorter: the engine takes an issue it leaves out for missing (GH-36).
pub(crate) async fn list(
    client: &Client,
    endpoints: &Endpoints,
    arguments: Keys,
) -> Result<KeysFound, Outcome> {
    if arguments.kind != ObjectKind::Issue {
        return Err(Outcome::refused(format!("the keys of {}", arguments.kind)));
    }
    let mut keys = Vec::new();
    let mut after = None;
    loop {
        let first = after.is_none();
        let variables = json!({
            "owner": arguments.path.owner,
            "name": arguments.path.name,
            "after": after,
        });
        let request = graphql::request(endpoints, KEYS_QUERY, variables);
        let body = graphql::execute(client, request).await?;
        let page = match graphql::data::<Data>(&body, graphql::NotFound::IsOutcome) {
            Ok(data) => data.and_then(|data| data.repository),
            Err(Outcome::NotFound) if !first => None,
            Err(outcome) => return Err(outcome),
        };
        let page = page.ok_or_else(cut_off)?;
        if page.database_id.to_string() != arguments.repository.key {
            return Err(Outcome::Incomplete {
                reason: "another repository answered at its path".into(),
                fields: vec![FIELD.into()],
            });
        }
        for issue in page.issues.nodes {
            let key = issue.ok_or_else(cut_off)?.full_database_id;
            keys.push(ObjectKey {
                key,
                updated_at: None,
            });
        }
        after = match (
            page.issues.page_info.has_next_page,
            page.issues.page_info.end_cursor,
        ) {
            (false, _) => {
                return Ok(KeysFound {
                    keys,
                    relations: Vec::new(),
                    incomplete: Vec::new(),
                });
            }
            (true, Some(cursor)) => Some(cursor),
            (true, None) => return Err(cut_off()),
        };
    }
}

const FIELD: &str = "issues";

fn cut_off() -> Outcome {
    Outcome::Incomplete {
        reason: "the listing of keys was cut off".into(),
        fields: vec![FIELD.into()],
    }
}

#[derive(Deserialize)]
struct Data {
    repository: Option<Repository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    database_id: u64,
    issues: Issues,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Issues {
    page_info: PageInfo,
    nodes: Vec<Option<Issue>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

/// An issue by its `BigInt` id, which GraphQL answers as a string.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Issue {
    full_database_id: String,
}
