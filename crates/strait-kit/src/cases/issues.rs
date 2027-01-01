// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What a forge keeps of an issue: KIT-C8, KIT-C14, KIT-C20, with the title of a release, and
//! KIT-C21.

use strait_sdk::model::{ObjectKind, Visibility};
use strait_sdk::pins::ScopedLabels;
use strait_sdk::protocol::{
    CopyKey, LOCK_SIGNPOST, Outcome, ReplicaIssue, ReplicaKey, ReplicaLabel, ReplicaObject,
    TextLimit, WriteItem,
};

use super::{Kept, World, issue, item, named, repository, whole};
use crate::report::{Checked, Fact, Flaw, Parts, ensure};
use crate::stage::Change;

impl World<'_> {
    /// KIT-C8.
    pub(super) async fn scoped_labels(&self, parts: &mut Parts) {
        let Some(scoped) = self.subject.pins.scoped_labels else {
            let none = Flaw::skipped("the forge has no labels that exclude each other");
            return parts.add("a scoped label's name", Err(none));
        };
        let replica = self.replica("labels", Visibility::Public).await;
        let Some(replica) = parts.needs("a replica", replica) else {
            return;
        };
        let labels = self.two_of_a_scope(&replica, &scoped).await;
        let Some(labels) = parts.needs("a scoped label's name", labels) else {
            return;
        };
        parts.add("a scoped label's name", Ok(()));
        let both = self.both_stay(&replica, &scoped, labels).await;
        parts.add("two labels of a scope on one issue", both);
    }

    /// Two labels of one scope, each read back under the name the connector writes it by.
    async fn two_of_a_scope(
        &self,
        replica: &ReplicaKey,
        scoped: &ScopedLabels,
    ) -> Result<Vec<String>, Flaw> {
        let mut keys = Vec::new();
        for value in ["one", "two"] {
            let name = |separator| format!("kit{separator}{value}");
            let object = ReplicaObject::Label(ReplicaLabel {
                name: name(scoped.separator),
                color: "#1d76db".into(),
                description: String::new(),
            });
            let written = self.make(replica, None, object, &["name", "color"]).await?;
            let copy = named(&written)?;
            // The connector may read a name back as its source has it: the forge is asked.
            let labels = self.subject.stage.labels(&replica.path).await?;
            ensure(
                labels.contains(&name(scoped.written)),
                "the name isn't read back as it is written",
            )?;
            keys.push(copy.key);
        }
        Ok(keys)
    }

    async fn both_stay(
        &self,
        replica: &ReplicaKey,
        scoped: &ScopedLabels,
        mut labels: Vec<String>,
    ) -> Checked {
        let probe = self.main().probe(&self.subject.namespace).await?;
        let Some(tier) = probe.tier else {
            // Below that tier both would stay whatever they are named: it proves nothing.
            return Err(Flaw::skipped(
                "no tier is read, and below one it would always hold",
            ));
        };
        if !scoped.tiers.contains(&tier.as_str()) {
            return Err(Flaw::skipped(
                "needs a tier with scoped labels: below it, it would always hold",
            ));
        }
        let object = ReplicaObject::Issue(ReplicaIssue {
            labels: labels.clone(),
            ..issue("Kit issue", "Labelled twice.")
        });
        let fields = ["title", "body", "labels"];
        let written = self.make(replica, None, object, &fields).await?;
        let mut held = self.issue_copy(replica, &named(&written)?).await?.labels;
        held.sort();
        labels.sort();
        ensure(held == labels, "one label took the other's place")
    }

    /// KIT-C14.
    pub(super) async fn numbers(&self, parts: &mut Parts) {
        if !self.subject.pins.issue_numbers {
            let none = Flaw::skipped("the forge takes no issue's number");
            return parts.add("an issue's number", Err(none));
        }
        let replica = self.replica("numbers", Visibility::Public).await;
        let Some(replica) = parts.needs("a replica", replica) else {
            return;
        };
        let below = self.below_the_highest(&replica).await;
        parts.add("a number below the highest", below);
        let gap = self.gap_stays(&replica).await;
        parts.add("a native issue after a rejected create", gap);
    }

    async fn below_the_highest(&self, replica: &ReplicaKey) -> Checked {
        for number in [5, 3] {
            let written = whole(self.titled(replica, "Kit issue", Some(number)).await?)?;
            ensure(
                named(&written)?.number == Some(number),
                "an issue takes another number than its create gives",
            )?;
        }
        Ok(())
    }

    async fn gap_stays(&self, replica: &ReplicaKey) -> Checked {
        let limit = self.subject.pins.title_limit;
        let limit = limit.ok_or_else(|| Flaw::skipped("no pinned limit rejects a create"))?;
        let rejected = self.titled(replica, &past(limit, "n"), Some(6)).await;
        ensure(rejected.is_err(), "a create past a limit is taken")?;
        let open = Change::OpenIssue {
            title: "Native issue",
            body: "What a person writes on a replica.",
        };
        let native = self.subject.stage.change(&replica.path, open).await?;
        match native.number {
            Some(6) => Ok(()),
            other => Err(Flaw::failed(
                "a native issue takes another number than the highest plus one",
            )
            .with(Fact::Number(other.unwrap_or_default()))),
        }
    }

    /// KIT-C20.
    pub(super) async fn limits(&self, parts: &mut Parts) {
        let pins = &self.subject.pins;
        if pins.title_limit.is_none() && pins.topic_limit.is_none() {
            let none = Flaw::skipped("the connector pins no limit");
            return parts.add("a limit", Err(none));
        }
        let replica = self.replica("limits", Visibility::Public).await;
        let Some(replica) = parts.needs("a replica", replica) else {
            return;
        };
        if let Some(limit) = pins.title_limit {
            // One byte a character, then two, then four: in ASCII alone, a limit in bytes and
            // one in code points are the same.
            for (of_issue, of_release, character) in [
                ("an issue's title", "a release's title", "k"),
                (
                    "an issue's title in accents",
                    "a release's title in accents",
                    "\u{e9}",
                ),
                (
                    "an issue's title in emoji",
                    "a release's title in emoji",
                    "\u{1f600}",
                ),
            ] {
                let held = title_limit(limit, character, async |title| {
                    self.title_kept(&replica, title).await
                });
                parts.add(of_issue, held.await);
                let held = title_limit(limit, character, async |title| {
                    self.release_title_kept(&replica, title).await
                });
                parts.add(of_release, held.await);
            }
        }
        if let Some(limit) = pins.topic_limit {
            let held = self.topic_limit(&replica, limit).await;
            parts.add("a topic", held);
        }
    }

    /// An issue's title as the forge keeps it.
    async fn title_kept(&self, replica: &ReplicaKey, title: &str) -> Kept {
        match self.titled(replica, title, None).await {
            Ok(written) => {
                let stored = self.issue_copy(replica, &named(&whole(written)?)?).await?;
                Ok(Ok(stored.title))
            }
            Err(outcome) => Ok(Err(outcome)),
        }
    }

    async fn topic_limit(&self, replica: &ReplicaKey, limit: usize) -> Checked {
        let longest = "k".repeat(limit);
        let topics = strait_sdk::protocol::ReplicaRepository {
            topics: vec![longest.clone()],
            ..repository(&replica.path.name, Visibility::Public)
        };
        let key = self
            .change(self.main(), replica, topics, &["topics"])
            .await?;
        let read = strait_sdk::protocol::ReadCopy {
            replica: key,
            parent: None,
            kind: ObjectKind::Repository,
            copy: None,
        };
        let read = self.main().connector.read_copy(read).await?;
        let kept = matches!(read, ReplicaObject::Repository(read) if read.topics == [longest]);
        ensure(kept, "a topic at the limit isn't kept")?;
        // The connector leaves out what it knows the forge refuses: the kit asks the forge.
        let past = "k".repeat(limit + 1);
        let kept = self.subject.stage.keeps_topic(&replica.path, &past).await?;
        ensure(!kept, "a topic past the limit is kept")
    }

    /// KIT-C21.
    pub(super) async fn locks(&self, parts: &mut Parts) {
        if !self.subject.pins.lock_needs_reason {
            let none = Flaw::skipped("the connector pins nothing of a lock");
            return parts.add("a lock", Err(none));
        }
        let replica = self.replica("locks", Visibility::Public).await;
        let Some(replica) = parts.needs("a replica", replica) else {
            return;
        };
        let issue = self.issue(&replica, "Kit issue", "To be locked.").await;
        let Some((_, copy)) = parts.needs("an issue", issue) else {
            return;
        };
        let refused = self.no_reason(&replica, &copy).await;
        parts.add("a lock without a reason", refused);
        let signposted = self.signposted(&replica, copy).await;
        parts.add("a lock with the signposting reason", signposted);
    }

    async fn no_reason(&self, replica: &ReplicaKey, copy: &CopyKey) -> Checked {
        let number = copy.number.unwrap_or_default();
        let stage = &self.subject.stage;
        let taken = stage.locks_without_reason(&replica.path, number).await?;
        ensure(!taken, "the forge takes it")
    }

    async fn signposted(&self, replica: &ReplicaKey, copy: CopyKey) -> Checked {
        let number = copy.number.unwrap_or_default();
        let locked = ReplicaIssue {
            locked: true,
            ..issue("Kit issue", "To be locked.")
        };
        let action = strait_sdk::protocol::Action::Update;
        let lock = item(action, replica, ReplicaObject::Issue(locked), &["locked"]);
        let lock = WriteItem {
            copy: Some(copy.clone()),
            ..lock
        };
        whole(self.write(self.main(), lock).await?)?;
        let stored = self.issue_copy(replica, &copy).await?;
        ensure(stored.locked, "the forge doesn't keep the lock")?;
        let shown = self
            .subject
            .stage
            .lock_reason(&replica.path, number)
            .await?;
        ensure(
            shown.as_deref() == Some(LOCK_SIGNPOST),
            "the reason isn't shown on the issue",
        )
    }
}

/// Whether a title of `character` is kept whole at the limit, and isn't one past it. `keep`
/// creates an object with the title it is given.
async fn title_limit(
    limit: TextLimit,
    character: &str,
    keep: impl AsyncFn(&str) -> Kept,
) -> Checked {
    let longest = longest(limit, character);
    let kept = keep(&longest).await?.map_err(|outcome| {
        Flaw::failed("a title at the limit is refused").with(Fact::Outcome(outcome.name()))
    })?;
    ensure(kept == longest, "a title at the limit isn't kept")?;
    let past = past(limit, character);
    match keep(&past).await? {
        Err(Outcome::Validation { .. }) => Ok(()),
        Err(outcome) => Err(Flaw::failed("a title past the limit is refused otherwise")
            .with(Fact::Outcome(outcome.name()))),
        // Forgejo cuts one rather than refuse it.
        Ok(kept) => ensure(kept != past, "a title past the limit is kept"),
    }
}

/// The longest text of `character` within a limit, exactly as long as it: what `character`
/// doesn't fill is ASCII, which is one of either unit.
fn longest(limit: TextLimit, character: &str) -> String {
    let (max, one) = (limit.max.get(), limit.unit.length(character));
    let filled = character.repeat((max / one) as usize);
    "k".repeat((max % one) as usize) + &filled
}

/// The same, one longer than the limit.
fn past(limit: TextLimit, character: &str) -> String {
    format!("k{}", longest(limit, character))
}

#[cfg(test)]
mod tests {
    use strait_sdk::protocol::TextUnit;

    use super::*;

    #[test]
    fn a_title_is_at_the_limit_and_one_past_it_in_either_unit() {
        for unit in [TextUnit::Bytes, TextUnit::CodePoints] {
            let max = 255.try_into().unwrap();
            let limit = TextLimit { max, unit };
            for character in ["k", "\u{e9}", "\u{1f600}"] {
                assert_eq!(unit.length(&longest(limit, character)), 255);
                assert_eq!(unit.length(&past(limit, character)), 256);
            }
        }
    }
}
