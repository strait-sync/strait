// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What a forge keeps of a release: its title, for KIT-C20, and KIT-C22, its date on a forge
//! that takes none, in the cases of <https://github.com/strait-sync/strait/issues/2>.

use jiff::{SignedDuration, Timestamp};
use strait_sdk::model::{ObjectKind, Visibility};
use strait_sdk::pins::ReleaseDates;
use strait_sdk::protocol::{Action, ReplicaKey, ReplicaObject, ReplicaRelease};

use super::{Kept, README, World, item, named, whole};
use crate::report::{Checked, Flaw, Parts, ensure};
use crate::stage::{Push, Tag};

/// When the commits of the case were made, when their tags were, and when their source says it
/// published the releases: far from one another and from now.
const COMMITTED: Timestamp = Timestamp::constant(1_583_316_000, 0);
const TAGGED: Timestamp = Timestamp::constant(1_614_852_000, 0);
const PUBLISHED: Timestamp = Timestamp::constant(1_646_388_000, 0);

impl World<'_> {
    /// KIT-C22.
    pub(super) async fn release_dates(&self, parts: &mut Parts) {
        let Some(dated) = self.subject.pins.release_dates else {
            let none = Flaw::skipped("the forge takes a release's date");
            return parts.add("a release's date", Err(none));
        };
        let replica = self.replica("release-dates", Visibility::Public).await;
        let Some(replica) = parts.needs("a replica", replica) else {
            return;
        };
        parts.add("it is told as a loss", self.told_degraded().await);
        let cases = [
            ("a lightweight tag", "light", None, COMMITTED),
            ("an annotated tag", "annotated", Some(TAGGED), TAGGED),
        ];
        for (name, tag, tagged_at, of_tag) in cases {
            let checked = self.dated(&replica, tag, tagged_at, (dated, of_tag)).await;
            parts.add(name, checked);
        }
        let moved = self.moved_tag(&replica, dated).await;
        parts.add("a tag that moves after its release", moved);
    }

    /// A release's title as the forge keeps it, on a tag of its own.
    pub(super) async fn release_title_kept(&self, replica: &ReplicaKey, title: &str) -> Kept {
        // No two titles of the case are as long in both units.
        let tag = format!("title-{}-{}", title.len(), title.chars().count());
        self.tag(replica, &tag, COMMITTED, None).await?;
        let release = release(&tag, title, None);
        let create = item(Action::Create, replica, release, &["name", "body"]);
        let written = match self.write(self.main(), create).await {
            Ok(written) => named(&whole(written)?)?,
            Err(outcome) => return Ok(Err(outcome)),
        };
        match self
            .copy(replica, None, ObjectKind::Release, &written)
            .await?
        {
            ReplicaObject::Release(release) => Ok(Ok(release.name)),
            _ => Err(Flaw::failed("a release reads back as another kind")),
        }
    }

    async fn told_degraded(&self) -> Checked {
        let probe = self.main().probe(&self.subject.namespace).await?;
        let mut degraded = probe.degraded.iter();
        let told = degraded.any(|lost| {
            lost.kind == ObjectKind::Release
                && lost.fields.iter().any(|field| field == "published_at")
        });
        ensure(told, "the probe doesn't declare the date degraded")
    }

    /// The date of a release made right after the push of its tag, once the forge is done with
    /// both: nothing waits between the two, which is the race of the issue.
    async fn dated(
        &self,
        replica: &ReplicaKey,
        tag: &str,
        tagged_at: Option<Timestamp>,
        (dated, of_tag): (ReleaseDates, Timestamp),
    ) -> Checked {
        let before = Timestamp::now();
        self.tag(replica, tag, COMMITTED, tagged_at).await?;
        let release = release(tag, "Kit release", Some(PUBLISHED));
        let written = self.make(replica, None, release, &["name", "body"]).await?;
        self.subject.stage.settle().await;
        let read = self.published(replica, &named(&written)?).await?;
        expected(dated, of_tag, before, read)
    }

    async fn moved_tag(&self, replica: &ReplicaKey, dated: ReleaseDates) -> Checked {
        let before = Timestamp::now();
        self.tag(replica, "moving", COMMITTED, None).await?;
        let release = release("moving", "Kit release", None);
        let written = self.make(replica, None, release, &["name", "body"]).await?;
        let copy = named(&written)?;
        self.tag(replica, "moving", TAGGED, None).await?;
        self.subject.stage.settle().await;
        let read = self.published(replica, &copy).await?;
        expected(dated, TAGGED, before, read)
    }

    async fn tag(
        &self,
        replica: &ReplicaKey,
        name: &str,
        committed_at: Timestamp,
        tagged_at: Option<Timestamp>,
    ) -> Checked {
        let push = Push {
            files: &README,
            committed_at: Some(committed_at),
            tag: Some(Tag { name, tagged_at }),
        };
        Ok(self.subject.stage.push(&replica.path, push).await?)
    }

    async fn published(
        &self,
        replica: &ReplicaKey,
        copy: &strait_sdk::protocol::CopyKey,
    ) -> Result<Option<Timestamp>, Flaw> {
        match self.copy(replica, None, ObjectKind::Release, copy).await? {
            ReplicaObject::Release(release) => Ok(release.published_at),
            _ => Err(Flaw::failed("a release reads back as another kind")),
        }
    }
}

fn release(tag: &str, title: &str, published_at: Option<Timestamp>) -> ReplicaObject {
    ReplicaObject::Release(ReplicaRelease {
        tag: tag.into(),
        name: title.into(),
        body: "What the kit writes.".into(),
        prerelease: false,
        latest: None,
        published_at,
    })
}

/// Whether a release has the date its forge gives it, as the connector pins it.
fn expected(
    dated: ReleaseDates,
    of_tag: Timestamp,
    before: Timestamp,
    read: Option<Timestamp>,
) -> Checked {
    let read = read.ok_or_else(|| Flaw::failed("the release has no date"))?;
    match dated {
        ReleaseDates::FromTag => ensure(read == of_tag, "the date isn't its tag's"),
        // An hour is more than any forge's clock is off by, and less than a run ago.
        ReleaseDates::FromCreation => ensure(
            read.duration_since(before).abs() < SignedDuration::from_hours(1),
            "the date isn't its creation's",
        ),
    }
}
