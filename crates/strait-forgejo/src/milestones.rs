// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Milestones (FJ-33): addressed by id, never by title; `title`, `description`, `state` and
//! `due` native, re-read for the result (FJ-35).
//!
//! Forgejo keeps a milestone's due date as an instant, and stands for "no date" with one in
//! the year 9999, which its API answers as absent. An edit with no due date leaves the one
//! stored, so a cleared date is written as 9999-12-31, and read back, as either, as cleared.
//! A date is written as its last second in UTC, as Forgejo itself stores one, and read back
//! as its date in UTC, whatever offset the instance answers in. `closed_at` isn't written:
//! Forgejo records when Strait closes the milestone, a capability's loss the probe declares
//! (FJ-33).

use bytes::Bytes;
use forgejo_api::structs::{
    CreateMilestoneOption, CreateMilestoneOptionState, EditMilestoneOption, Milestone, StateType,
};
use http::Request;
use jiff::civil::Date;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::MilestoneState;
use strait_sdk::protocol::{
    CopyKey, Outcome, ReplicaKey, ReplicaMilestone, RepositoryPath, Written,
};
use strait_sdk::transport::HttpService;
use time::OffsetDateTime;

use crate::endpoints::{Endpoints, Route};
use crate::outcome::PERMISSION;
use crate::write::{answer, index, json_request, named, unfinished};
use crate::{call, decode, missing};

/// The year Forgejo's "no date" falls in.
const NO_DATE_YEAR: i16 = 9999;

/// Creates a milestone, then re-reads it. A milestone created open that the source has
/// closed is closed by an edit. From the create on, a call that fails leaves the item
/// unfinished, never failed, so that it is never created again (ENG-83).
pub(crate) async fn create(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    milestone: ReplicaMilestone,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    if !mask.has("title") {
        // Forgejo creates no milestone without one.
        return Err(Outcome::Validation {
            field: Some("title".into()),
        });
    }
    let request = create_request(endpoints, &replica.path, &milestone, mask);
    let sent = call(transport, request).await;
    let created: Milestone = decode(sent.map_err(|outcome| dated(outcome, &milestone, mask))?)?;
    let id = index(created.id, "id")?;
    let copy = CopyKey {
        key: id.to_string(),
        number: None,
    };
    let finished = async {
        let closed = matches!(created.state, Some(StateType::Closed));
        if mask.has("state") && (milestone.state == MilestoneState::Closed) != closed {
            let state_only = ["state".to_string()];
            let request = edit_request(
                endpoints,
                &replica.path,
                id,
                &milestone,
                FieldMask::new(&state_only),
            );
            let _: Milestone = decode(call(transport, request).await?)?;
        }
        reread(transport, endpoints, replica.clone(), id, &milestone, mask).await
    };
    Ok(finished
        .await
        .unwrap_or_else(|outcome| unfinished(replica, copy, outcome)))
}

/// Edits a milestone's fields in the mask by its copy's id, then re-reads it.
pub(crate) async fn update(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
    milestone: ReplicaMilestone,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let Some(id) = copy.and_then(|copy| copy.key.parse::<u64>().ok()) else {
        return Err(Outcome::ProtocolError {
            detail: "a milestone update names no copy id".into(),
        });
    };
    let request = edit_request(endpoints, &replica.path, id, &milestone, mask);
    let sent = call(transport, request).await;
    let _: Milestone = decode(sent.map_err(|outcome| dated(outcome, &milestone, mask))?)?;
    reread(transport, endpoints, replica, id, &milestone, mask).await
}

/// Deletes a milestone by its copy's id, once the engine looked at what belongs to it (FJ-34).
pub(crate) async fn delete(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
) -> Result<Written, Outcome> {
    let id = named(copy.as_ref())?;
    let request = endpoints.request(&Route::DeleteMilestone(&replica.path, id), None);
    call(transport, request).await?;
    Ok(answer(replica))
}

/// The outcome of a refused milestone write. Forgejo answers a `403` for a date out of its
/// range, which is the date's `validation`, not lost access (FJ-5). A `403` naming a token
/// scope is about the token, and one on a write with no due date about something else.
fn dated(outcome: Outcome, milestone: &ReplicaMilestone, mask: FieldMask<'_>) -> Outcome {
    match outcome {
        Outcome::Refused {
            ref lacking,
            ref token_scopes,
        } if lacking == PERMISSION
            && token_scopes.is_empty()
            && mask.has("due")
            && milestone.due.is_some() =>
        {
            Outcome::Validation {
                field: Some("due".into()),
            }
        }
        outcome => outcome,
    }
}

/// A milestone's create: its title, and its description, state and due date when the mask
/// holds them, a cleared date as Forgejo's "no date".
pub(crate) fn create_request(
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    milestone: &ReplicaMilestone,
    mask: FieldMask<'_>,
) -> Request<Bytes> {
    let option = CreateMilestoneOption {
        description: mask
            .has("description")
            .then(|| milestone.description.clone()),
        due_on: mask.has("due").then(|| due_on(milestone.due)),
        state: mask.has("state").then_some(match milestone.state {
            MilestoneState::Open => CreateMilestoneOptionState::Open,
            MilestoneState::Closed => CreateMilestoneOptionState::Closed,
        }),
        title: Some(milestone.title.clone()),
    };
    json_request(endpoints, &Route::CreateMilestone(replica), &option)
}

/// A milestone's edit: the fields in the mask, and nothing else; a cleared due date as
/// Forgejo's "no date", since an edit without one leaves the stored date (FJ-33).
pub(crate) fn edit_request(
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    id: u64,
    milestone: &ReplicaMilestone,
    mask: FieldMask<'_>,
) -> Request<Bytes> {
    let option = EditMilestoneOption {
        description: mask
            .has("description")
            .then(|| milestone.description.clone()),
        due_on: mask.has("due").then(|| due_on(milestone.due)),
        state: mask.has("state").then(|| milestone.state.to_string()),
        title: mask.has("title").then(|| milestone.title.clone()),
    };
    json_request(endpoints, &Route::EditMilestone(replica, id), &option)
}

/// The instant Forgejo takes for a due date: its last second in UTC, or 9999-12-31's for
/// none. Built in `time`, which forgejo-api writes: jiff holds no instant that late.
pub(crate) fn due_on(due: Option<Date>) -> OffsetDateTime {
    let date = due.unwrap_or_else(|| Date::constant(NO_DATE_YEAR, 12, 31));
    let month = time::Month::try_from(date.month() as u8).expect("a date's month is a month");
    time::Date::from_calendar_date(i32::from(date.year()), month, date.day() as u8)
        .and_then(|day| day.with_hms(23, 59, 59))
        .expect("a date the model holds is a date in `time`")
        .assume_utc()
}

/// A due date as Forgejo answers it: its date in UTC, none for no answer or "no date".
pub(crate) fn due_date(due_on: Option<OffsetDateTime>) -> Option<Date> {
    let utc = due_on?.to_offset(time::UtcOffset::UTC);
    if utc.year() >= i32::from(NO_DATE_YEAR) {
        return None;
    }
    Date::new(
        i16::try_from(utc.year()).ok()?,
        u8::from(utc.month()) as i8,
        utc.day() as i8,
    )
    .ok()
}

/// The written result from a re-read, never the write's response (FJ-35).
async fn reread(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    id: u64,
    sent: &ReplicaMilestone,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let request = endpoints.request(&Route::Milestone(&replica.path, id), None);
    let (copy, written) = stored_milestone(decode(call(transport, request).await?)?)?;
    Ok(Written {
        dropped: Vec::new(),
        unfinished: None,
        key: replica,
        degraded: mask.differing(sent, &written),
        copy: Some(copy),
        url: None,
        fingerprint: Some(mask.fingerprint(&written)),
        failed_escapes: Vec::new(),
    })
}

/// A milestone as Forgejo stores it, with its copy's key: the replica milestone a written
/// fingerprint and a read before write take, its "no date" read as none (FJ-33, FJ-35).
pub(crate) fn stored_milestone(stored: Milestone) -> Result<(CopyKey, ReplicaMilestone), Outcome> {
    let copy = CopyKey {
        key: index(stored.id, "id")?.to_string(),
        number: None,
    };
    let state = match stored.state.ok_or_else(|| missing("state"))? {
        StateType::Open => MilestoneState::Open,
        StateType::Closed => MilestoneState::Closed,
    };
    let milestone = ReplicaMilestone {
        title: stored.title.ok_or_else(|| missing("title"))?,
        description: stored.description.unwrap_or_default(),
        state,
        due: due_date(stored.due_on),
    };
    Ok((copy, milestone))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_due_date_is_written_as_its_last_second_and_read_back_as_its_date() {
        let date = Date::constant(2026, 12, 24);
        let written = due_on(Some(date));
        assert_eq!(written.unix_timestamp(), 1_798_156_799);
        assert_eq!(due_date(Some(written)), Some(date));
        // Answered in another offset, it is the same date.
        let answered = written.to_offset(time::UtcOffset::from_hms(9, 0, 0).unwrap());
        assert_eq!(due_date(Some(answered)), Some(date));
    }

    #[test]
    fn no_due_date_is_written_as_9999_12_31_and_read_back_as_none() {
        let written = due_on(None);
        assert_eq!(
            (written.year(), u8::from(written.month()), written.day()),
            (9999, 12, 31)
        );
        assert_eq!(due_date(Some(written)), None);
        assert_eq!(due_date(None), None);
    }
}
