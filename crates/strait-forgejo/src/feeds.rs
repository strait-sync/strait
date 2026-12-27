// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The activity feeds `find` reads (FJ-38): an account's, for the comments it wrote, and a
//! repository's, for who created it, which Forgejo says nowhere else.
//!
//! Read in Forgejo v17.0's source (`models/activities/action.go`, `services/feed/action.go`,
//! `routers/api/v1/user/user.go`, `routers/api/v1/repo/repo.go`):
//!
//! - A feed is newest first, an entry dated when it was written, never before what it tells of.
//! - Entries are written from a queue since v17: one may be missing for a moment, or be dated
//!   of the day after.
//! - An account's feed shows its entries on private repositories to that account alone, or to
//!   an administrator: of another of Strait's accounts, the token reads the public ones. A
//!   repository's shows every entry to whoever may read the repository, which is why who
//!   created it is asked there.
//! - An entry's own text is cut; the comment it carries is whole, as it is now.

use std::ops::ControlFlow;

use forgejo_api::structs::{Comment, Repository};
use jiff::Timestamp;
use serde::Deserialize;
use strait_sdk::protocol::{Account, Outcome, ReplicaKey};
use strait_sdk::transport::HttpService;
use time::OffsetDateTime;

use crate::endpoints::{Endpoints, Route};
use crate::{listing, missing};

/// One entry of a feed. `forgejo-api`'s own names every operation Forgejo has, and one a later
/// version adds would make a whole page unreadable.
#[derive(Deserialize)]
pub(crate) struct Entry {
    id: Option<i64>,
    op_type: Option<String>,
    act_user_id: Option<i64>,
    created: Option<Timestamp>,
    pub(crate) repo: Option<Repository>,
    pub(crate) comment: Option<Comment>,
}

/// Hands `take` what each entry of an account's feed since `since` says of a comment it wrote
/// on an issue.
pub(crate) async fn comments_by(
    at: (&HttpService, &Endpoints),
    account: &Account,
    since: Timestamp,
    mut take: impl FnMut(Repository, Comment) -> Result<(), Outcome>,
) -> Result<(), Outcome> {
    let listed = (
        Route::UserFeed(&account.login),
        &[("only-performed-by", "true")][..],
    );
    let id = |entry: &Entry| entry.id;
    listing::pages(at, listed, id, |_, entry: Entry| {
        let created = entry.created.ok_or_else(|| missing("created"))?;
        if created.as_second() < since.as_second() {
            return Ok(ControlFlow::Break(()));
        }
        // The login may be another's by now, and the comment deleted.
        let theirs = is(entry.act_user_id, account.id);
        if theirs
            && entry.op_type.as_deref() == Some("comment_issue")
            && let Some(comment) = entry.comment
        {
            take(entry.repo.ok_or_else(|| missing("repo"))?, comment)?;
        }
        Ok(ControlFlow::Continue(()))
    })
    .await
}

/// Whether one of `accounts` created a repository, by the `create_repo` entry of its own feed:
/// asked for the day it was created on, then for the next, so that a feed years long costs a
/// page or two. A day is the instance's, whose offset its dates are written in.
pub(crate) async fn created_by(
    at: (&HttpService, &Endpoints),
    replica: &ReplicaKey,
    created_at: OffsetDateTime,
    accounts: &[Account],
) -> Result<bool, Outcome> {
    let day = created_at.date();
    for day in [Some(day), day.next_day()].into_iter().flatten() {
        let (year, month) = (day.year(), u8::from(day.month()));
        let day = format!("{year:04}-{month:02}-{:02}", day.day());
        let mut creator = None;
        let listed = (
            Route::RepositoryFeed(&replica.path),
            &[("date", day.as_str())][..],
        );
        let id = |entry: &Entry| entry.id;
        listing::each_if_on(at, replica, listed, id, |_, entry: Entry| {
            if entry.op_type.as_deref() != Some("create_repo") {
                return Ok(ControlFlow::Continue(()));
            }
            creator = entry.act_user_id;
            Ok(ControlFlow::Break(()))
        })
        .await?;
        if creator.is_some() {
            return Ok(one_of(accounts, creator));
        }
    }
    Ok(false)
}

/// Whether an id Forgejo answers is one of `accounts`'.
pub(crate) fn one_of(accounts: &[Account], id: Option<i64>) -> bool {
    accounts.iter().any(|account| is(id, account.id))
}

fn is(answered: Option<i64>, id: u64) -> bool {
    answered.and_then(|answered| u64::try_from(answered).ok()) == Some(id)
}
