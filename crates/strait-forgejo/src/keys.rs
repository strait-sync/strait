// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The keys of what a replica holds, native objects among them (FJ-39). Forgejo's REST lists
//! full objects and nothing less (FJ-11): only their ids and update stamps are kept.

use forgejo_api::structs::{Comment, Issue, Label, Milestone, Release};
use jiff::Timestamp;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{KeysFound, KeysIn, ObjectKey, Outcome};
use strait_sdk::transport::HttpService;
use time::OffsetDateTime;

use crate::endpoints::{Endpoints, Route};
use crate::listing;

/// The key of every object of one kind, with when it was last updated where Forgejo says so: of
/// labels and releases, it doesn't.
pub(crate) async fn list(
    transport: &HttpService,
    endpoints: &Endpoints,
    arguments: KeysIn,
) -> Result<KeysFound, Outcome> {
    let KeysIn { kind, replica } = arguments;
    let (at, path) = ((transport, endpoints), &replica.path);
    let mut keys = Vec::new();
    let mut keep = |key: u64, updated_at: Option<OffsetDateTime>| {
        keys.push(ObjectKey {
            key: key.to_string(),
            updated_at: updated_at.and_then(instant),
            number: None,
        });
        Ok(())
    };
    match kind {
        ObjectKind::Issue => {
            // The oldest first, so that one created meanwhile moves none to a page already read.
            let query = [("state", "all"), ("type", "issues"), ("sort", "oldest")];
            let listed = (Route::Issues(path), &query[..]);
            listing::each(
                at,
                &replica,
                listed,
                id_of_issue,
                |key, issue: Issue| match issue.pull_request {
                    Some(_) => Ok(()),
                    None => keep(key, issue.updated_at),
                },
            )
            .await?;
        }
        ObjectKind::Comment => {
            let listed = (Route::Comments(path), &[][..]);
            let id = |comment: &Comment| comment.id;
            listing::each(
                at,
                &replica,
                listed,
                id,
                |key, comment: Comment| match comment.pull_request_url {
                    Some(_) => Ok(()),
                    None => keep(key, comment.updated_at),
                },
            )
            .await?;
        }
        ObjectKind::Label => {
            let listed = (Route::Labels(path), &[][..]);
            let id = |label: &Label| label.id;
            listing::each(at, &replica, listed, id, |key, _| keep(key, None)).await?;
        }
        ObjectKind::Milestone => {
            let listed = (Route::Milestones(path), &[("state", "all")][..]);
            let id = |milestone: &Milestone| milestone.id;
            listing::each(at, &replica, listed, id, |key, milestone: Milestone| {
                keep(key, milestone.updated_at)
            })
            .await?;
        }
        ObjectKind::Release => {
            let listed = (Route::Releases(path), &[][..]);
            let id = |release: &Release| release.id;
            listing::each(at, &replica, listed, id, |key, _| keep(key, None)).await?;
        }
        kind => return Err(Outcome::refused(format!("the keys of {kind}"))),
    }
    Ok(KeysFound {
        keys,
        relations: Vec::new(),
        incomplete: Vec::new(),
    })
}

fn id_of_issue(issue: &Issue) -> Option<i64> {
    issue.id
}

/// An instant as the protocol gives one (FJ-1).
fn instant(at: OffsetDateTime) -> Option<Timestamp> {
    Timestamp::new(at.unix_timestamp(), at.nanosecond() as i32).ok()
}
