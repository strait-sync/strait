// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The keys of a repository's issues, in GraphQL with selected fields only, and never their
//! content (GH-24). Pull requests aren't among GraphQL's issues.
//!
//! The fast path, which the engine asks for once GitHub counts fewer issues than it knows
//! (ENG-20), lists ids alone, 1 point per 100 issues. The reconciliation pass lists each issue
//! with its update stamp, its number, which a read of it takes, and its relations, about 2
//! points per 100 (ADR 0008).

use jiff::Timestamp;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{IncompleteObject, Keys, KeysFound, ObjectKey, Outcome};

use crate::client::Client;
use crate::endpoints::Endpoints;
use crate::graphql;
use crate::issues::origin;
use crate::page::{self, PageSize};
use crate::relations::{self, IssueNode, Reading, relation_fields};

/// Issues per call: a call that times out is asked again for half (ADR 0008).
const PAGE: u32 = 100;

/// A listing of a repository's issues that asks for `$fields` of each. Oldest first, so that
/// an issue created meanwhile joins the last page.
macro_rules! listing {
    ($name:literal, $($fields:expr),+) => {
        concat!(
            "query ", $name, "($owner: String!, $name: String!, $first: Int!, $after: String) {\n",
            "  repository(owner: $owner, name: $name) {\n    databaseId\n",
            "    issues(first: $first, after: $after, orderBy: {field: CREATED_AT, direction: ASC}) {",
            " pageInfo { hasNextPage endCursor } nodes {", $(" ", $fields),+, " } }\n",
            "  }\n  rateLimit { cost limit remaining resetAt }\n}"
        )
    };
}

/// By `fullDatabaseId`, the id an issue's origin carries: `databaseId` is a 32-bit integer,
/// which issue ids have outgrown.
const KEYS_QUERY: &str = listing!("IssueKeys", "fullDatabaseId");

const RECONCILING_QUERY: &str = listing!(
    "IssueKeysAndRelations",
    "id number updatedAt",
    relation_fields!()
);

/// Every issue's key, with its stamp, its number and its relations for the reconciliation pass.
/// An issue whose relations weren't read whole is listed and `incomplete`.
pub(crate) async fn list(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    arguments: Keys,
) -> Result<KeysFound, Outcome> {
    if arguments.kind != ObjectKind::Issue {
        return Err(Outcome::refused(format!("the keys of {}", arguments.kind)));
    }
    let mut found = KeysFound {
        keys: Vec::new(),
        relations: Vec::new(),
        incomplete: Vec::new(),
    };
    if !arguments.reconciling.unwrap_or(false) {
        let issues = issues::<Issue>(client, endpoints, &arguments, KEYS_QUERY).await?;
        found.keys.extend(issues.into_iter().map(|issue| ObjectKey {
            key: issue.node.full_database_id,
            updated_at: None,
            number: None,
        }));
        return Ok(found);
    }
    let issues = issues::<Stamped>(client, endpoints, &arguments, RECONCILING_QUERY).await?;
    for Listed { node, incomplete } in issues {
        let issue = origin(instance, node.relations.full_database_id);
        found.keys.push(ObjectKey {
            key: issue.key.clone(),
            updated_at: Some(node.updated_at),
            number: Some(node.number),
        });
        let reason = if incomplete {
            relations::UNREAD.to_string()
        } else {
            match relations::whole(client, endpoints, instance, &node.id, node.relations).await? {
                Reading::Whole(relations) => {
                    found.relations.push(relations);
                    continue;
                }
                Reading::Partial { reason, .. } => reason,
                Reading::Unread | Reading::Gone => relations::UNREAD.to_string(),
            }
        };
        found.incomplete.push(IncompleteObject {
            origin: issue,
            fields: vec![relations::FIELD.into()],
            reason,
        });
    }
    Ok(found)
}

/// An issue as a page lists it.
struct Listed<T> {
    node: T,
    /// Whether GitHub answered an error for one of its fields.
    incomplete: bool,
}

/// Every issue of a repository, as `query` lists them. A page that doesn't answer leaves the
/// listing `incomplete`, never shorter: the engine takes an issue it leaves out for missing
/// (GH-36).
async fn issues<T: DeserializeOwned>(
    client: &Client,
    endpoints: &Endpoints,
    arguments: &Keys,
    query: &str,
) -> Result<Vec<Listed<T>>, Outcome> {
    let mut listed = Vec::new();
    let mut size = PageSize::full(PAGE);
    let mut after: Option<String> = None;
    loop {
        let (body, _) = page::sized(client, &mut size, |first| {
            let variables = json!({
                "owner": arguments.path.owner,
                "name": arguments.path.name,
                "first": first,
                "after": after,
            });
            graphql::request(endpoints, query, variables)
        })
        .await?;
        let (data, incomplete) =
            graphql::nodes_at::<Data<T>>(&body, &["repository", "issues", "nodes"])?;
        let Some(page) = data.repository else {
            return Err(match after {
                None => Outcome::NotFound,
                Some(_) => cut_off(),
            });
        };
        if page.database_id.to_string() != arguments.repository.key {
            return Err(Outcome::Incomplete {
                reason: "another repository answered at its path".into(),
                fields: vec![FIELD.into()],
            });
        }
        for (place, node) in page.issues.nodes.into_iter().enumerate() {
            listed.push(Listed {
                node: node.ok_or_else(cut_off)?,
                incomplete: incomplete.contains(&place),
            });
        }
        after = match (
            page.issues.page_info.has_next_page,
            page.issues.page_info.end_cursor,
        ) {
            (false, _) => return Ok(listed),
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
struct Data<T> {
    repository: Option<Repository<T>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository<T> {
    database_id: u64,
    issues: Issues<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Issues<T> {
    page_info: PageInfo,
    nodes: Vec<Option<T>>,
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

/// An issue of the reconciliation pass, by its node id, which its relations are paged by.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stamped {
    id: String,
    number: u64,
    updated_at: Timestamp,
    #[serde(flatten)]
    relations: IssueNode,
}
