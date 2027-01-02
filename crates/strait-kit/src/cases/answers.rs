// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What the forge answers, and what the connector makes of it: KIT-C3 to KIT-C6, then the two
//! that look at every request of the run, KIT-C18 and KIT-C23.

use strait_sdk::model::{MilestoneState, ObjectKind, Origin, Visibility};
use strait_sdk::pins::{Provocation, Routes};
use strait_sdk::protocol::{
    CopyKey, Namespace, Outcome, Read, ReadCopy, ReplicaComment, ReplicaKey, ReplicaLabel,
    ReplicaMilestone, ReplicaObject, WriteItem,
};

use super::{World, issue, item, named, repository, unseen, whole};
use crate::report::{Checked, Fact, Flaw, Parts, ensure};
use crate::stage::{Change, shown};
use crate::subject::Party;

/// A key and a number no object of a new repository has.
const NO_SUCH: u64 = 987_654_321;

impl World<'_> {
    /// KIT-C3.
    pub(super) async fn classified(&self, parts: &mut Parts) {
        let replica = self.replica("classified", Visibility::Public).await;
        let Some(replica) = parts.needs("a replica", replica) else {
            return;
        };
        let any = self.any_success(&replica).await;
        parts.add("any 2xx is success", any);
        let taken = self.taken_path(&replica).await;
        parts.add("a path another repository holds", taken);
        let refused = self.lesser_role(&replica).await;
        parts.add("a deletion by a lesser role", refused);
        let archived = self.archived(&replica).await;
        parts.add("a write in an archived repository", archived);
    }

    /// The connector takes a `201` where the forge answers `200`, and the other way about.
    async fn any_success(&self, replica: &ReplicaKey) -> Checked {
        let label = |description: &str| {
            ReplicaObject::Label(ReplicaLabel {
                name: "kit label".into(),
                color: "#1d76db".into(),
                description: description.into(),
            })
        };
        let traffic = &self.main().traffic;
        traffic.shift_successes(true);
        let fields = ["name", "color", "description"];
        let made = self.make(replica, None, label("Shifted"), &fields).await;
        let edited = match made.as_ref().map(|made| made.copy.clone()) {
            Ok(copy) => {
                let action = strait_sdk::protocol::Action::Update;
                let edit = item(action, replica, label("Shifted again"), &["description"]);
                self.write(self.main(), WriteItem { copy, ..edit }).await
            }
            Err(_) => Err(Outcome::Unavailable),
        };
        traffic.shift_successes(false);
        let taken = made.is_ok() && edited.is_ok_and(|edited| edited.unfinished.is_none());
        ensure(taken, "a success is taken for something else by its status")
    }

    async fn taken_path(&self, replica: &ReplicaKey) -> Checked {
        let pinned = self.pinned(Provocation::TakenPath)?;
        let (party, namespace) = (self.main(), &self.subject.namespace);
        let mark = party.traffic.mark();
        let again = self.create(party, namespace, &replica.path.name, Visibility::Public);
        self.answered(party, mark, &again.await, pinned)
    }

    /// What takes the role of the main credential, asked by another's.
    async fn lesser_role(&self, replica: &ReplicaKey) -> Checked {
        let pinned = self.pinned(Provocation::LesserRole)?;
        let main = self.main().role;
        let mut others = self.subject.others.iter();
        let lesser = others.find(|party| party.role.is_some() && party.role != main);
        let lesser = lesser.ok_or_else(|| Flaw::skipped("needs a credential of a lesser role"))?;
        let object = repository(&replica.path.name, Visibility::Public);
        let object = ReplicaObject::Repository(object);
        let delete = item(strait_sdk::protocol::Action::Delete, replica, object, &[]);
        let mark = lesser.traffic.mark();
        let refused = self.write(lesser, delete).await;
        self.answered(lesser, mark, &refused, pinned)
    }

    async fn archived(&self, replica: &ReplicaKey) -> Checked {
        let pinned = self.pinned(Provocation::ArchivedRepository)?;
        let (_, copy) = self.issue(replica, "Kit issue", "Archived.").await?;
        let archive = strait_sdk::protocol::ReplicaRepository {
            archived: Some(true),
            ..repository(&replica.path.name, Visibility::Public)
        };
        self.change(self.main(), replica, archive, &["archived"])
            .await?;
        let mark = self.main().traffic.mark();
        let refused = self.comment(replica, &copy, "Too late.").await;
        self.answered(self.main(), mark, &refused, pinned)
    }

    /// Writes a comment, its result as the connector gives it.
    pub(super) async fn comment(
        &self,
        replica: &ReplicaKey,
        on: &CopyKey,
        body: &str,
    ) -> Result<strait_sdk::protocol::Written, Outcome> {
        let comment = ReplicaObject::Comment(ReplicaComment {
            body: body.into(),
            created_at: None,
        });
        let create = strait_sdk::protocol::Action::Create;
        let create = item(create, replica, comment, &["body"]);
        let create = WriteItem {
            parent: Some(on.clone()),
            ..create
        };
        self.write(self.main(), create).await
    }

    /// KIT-C4.
    pub(super) async fn missing(&self, parts: &mut Parts) {
        let missing = self.missing_object().await;
        parts.add("a missing object", missing);
        let unreadable = self.unreadable().await;
        parts.add("an object of an unreadable repository", unreadable);
        let left = self.left_the_source().await;
        parts.add("a repository transferred and one deleted", left);
        let moved = self.transferred_issue().await;
        parts.add("a transferred issue", moved);
    }

    /// Reads a copy that isn't there, then the replica itself.
    async fn missing_from(
        &self,
        replica: &ReplicaKey,
        kind: ObjectKind,
    ) -> (usize, Result<(), Outcome>, Result<(), Outcome>) {
        let none = CopyKey {
            key: NO_SUCH.to_string(),
            number: Some(NO_SUCH),
        };
        let mark = self.main().traffic.mark();
        let read = self.copy_now(replica, None, kind, &none).await;
        let itself = ReadCopy {
            replica: replica.clone(),
            parent: None,
            kind: ObjectKind::Repository,
            copy: None,
        };
        let itself = self.main().connector.read_copy(itself).await;
        (mark, read.map(|_| ()), itself.map(|_| ()))
    }

    async fn missing_object(&self) -> Checked {
        let replica = self.replica("missing", Visibility::Public).await?;
        let pinned = self.pinned(Provocation::MissingObject)?;
        // GitLab finds an issue in a listing, which is empty: a milestone is asked by its id.
        // Whatever its replica answers is awaited, and what it holds none of never is (KIT-17).
        let late = |(_, _, itself): &(usize, Result<(), Outcome>, Result<(), Outcome>)| {
            itself.as_ref().is_err_and(unseen)
        };
        let ask = || self.missing_from(&replica, ObjectKind::Milestone);
        let (mark, read, _) = shown(&*self.subject.stage, "a replica", late, ask).await;
        self.answered(self.main(), mark, &read, pinned)?;
        let (_, read, itself) = self.missing_from(&replica, ObjectKind::Issue).await;
        ensure(
            read.is_err_and(|outcome| outcome.name() == pinned.outcome),
            "a missing issue is taken for something else",
        )?;
        ensure(
            itself.is_ok(),
            "the repository itself is taken for lost where one object of it is missing",
        )
    }

    async fn unreadable(&self) -> Checked {
        self.destination()?;
        let pinned = self.pinned(Provocation::UnreadableRepository)?;
        let unreadable = self.subject.unreadable.as_ref();
        let unreadable =
            unreadable.ok_or_else(|| Flaw::skipped("the instance has no unreadable repository"))?;
        // The same answer as a missing object's may be, which the connector's own check of the
        // repository tells apart from it.
        let (mark, read, _) = self.missing_from(unreadable, ObjectKind::Issue).await;
        self.answered(self.main(), mark, &read, pinned)
    }

    /// What a source's repository reads as, once it is elsewhere, and once it is nowhere.
    async fn left_the_source(&self) -> Checked {
        self.source()?;
        let second = self.subject.second.as_ref();
        let second = second.ok_or_else(|| Flaw::skipped("the kit has no second namespace"))?;
        let stage = &self.subject.stage;
        let path = self.path("leaving");
        let made = stage.create_repository(&path).await?;
        let transfer = Change::Transfer { to: &second.login };
        stage.change(&path, transfer).await?;
        let swept = self.subject.main.connector.manifest().id;
        let read = Read {
            comments: None,
            number: None,
            parent: None,
            repository: None,
            path: path.clone(),
            origin: Origin {
                // The connector looks for the key; the instance is only what it answers with.
                instance: swept,
                kind: ObjectKind::Repository,
                key: made.key,
            },
        };
        let connector = &self.main().connector;
        let mark = self.main().traffic.mark();
        let found = connector.read(read.clone()).await?;
        let asked = self.main().traffic.since(mark);
        ensure(
            asked.iter().any(|one| one.redirected),
            "the forge doesn't send a transferred repository's reader to it",
        )?;
        let there = matches!(
            found.snapshot,
            strait_sdk::model::Snapshot::Repository(found) if found.owner == second.login
        );
        ensure(
            there,
            "a transferred repository isn't found at its new owner",
        )?;
        let there = strait_sdk::protocol::RepositoryPath {
            owner: second.login.clone(),
            name: path.name.clone(),
        };
        stage.delete_repository(&there).await?;
        let mark = self.main().traffic.mark();
        let read = connector.read(read).await;
        let asked = self.main().traffic.since(mark);
        ensure(
            asked.iter().all(|one| one.status != 410),
            "a deleted repository answers 410",
        )?;
        ensure(
            matches!(read, Err(Outcome::NotFound)),
            "a deleted repository isn't one not found",
        )
    }

    async fn transferred_issue(&self) -> Checked {
        self.source()?;
        let stage = &self.subject.stage;
        let (from, to) = (self.path("from"), self.path("to"));
        let made = stage.create_repository(&from).await?;
        stage.create_repository(&to).await?;
        let open = Change::OpenIssue {
            title: "Kit issue",
            body: "What a person writes.",
        };
        let issue = stage.change(&from, open).await?;
        let number = issue.number.unwrap_or_default();
        let transfer = Change::TransferIssue {
            number,
            to: &to.name,
        };
        stage.change(&from, transfer).await?;
        let origin = |kind, key: String| Origin {
            instance: self.main().connector.manifest().id,
            kind,
            key,
        };
        let read = Read {
            comments: None,
            number: Some(number),
            parent: None,
            repository: Some(origin(ObjectKind::Repository, made.key)),
            path: from,
            origin: origin(ObjectKind::Issue, issue.key),
        };
        let mark = self.main().traffic.mark();
        let read = self.main().connector.read(read).await;
        let asked = self.main().traffic.since(mark);
        ensure(
            asked.iter().any(|one| one.redirected),
            "the forge doesn't send a transferred issue's reader to its successor",
        )?;
        let named = matches!(read, Err(Outcome::Moved { successor }) if successor.path == to);
        ensure(named, "its read names no successor")
    }

    /// KIT-C5.
    pub(super) async fn refused_bodies(&self, parts: &mut Parts) {
        if let Err(flaw) = self.destination() {
            return parts.add("a 5xx for a refused body", Err(flaw));
        }
        let refused = self.nul_character().await;
        parts.add("a text with a NUL character", refused);
        let Some(limit) = self.subject.pins.column_limit else {
            let none = Flaw::skipped("the connector pins no length of a database's");
            return parts.add("a text too long for a database", Err(none));
        };
        let replica = self.replica("too-long", Visibility::Public).await;
        let Some(replica) = parts.needs("a replica", replica) else {
            return;
        };
        let long = "\u{e9}".repeat(limit + 1);
        let label = |name: &str, description: &str| {
            ReplicaObject::Label(ReplicaLabel {
                name: name.into(),
                color: "#1d76db".into(),
                description: description.into(),
            })
        };
        let milestone = ReplicaObject::Milestone(ReplicaMilestone {
            title: long.clone(),
            description: String::new(),
            state: MilestoneState::Open,
            due: None,
        });
        let (titled, colored) = (["title", "state"], ["name", "color", "description"]);
        for (name, object, fields) in [
            ("a milestone's title too long", milestone, &titled[..]),
            ("a label's name too long", label(&long, ""), &colored),
            (
                "a label's description too long",
                label("described", &long),
                &colored,
            ),
        ] {
            let held = self.whole_or_failed_alone(&replica, object, fields).await;
            parts.add(name, held);
        }
    }

    /// Whether the forge holds an object whole, or fails on it alone: a `500`, and an answer to
    /// the read after it.
    async fn whole_or_failed_alone(
        &self,
        replica: &ReplicaKey,
        object: ReplicaObject,
        fields: &[&str],
    ) -> Checked {
        let create = strait_sdk::protocol::Action::Create;
        let mark = self.main().traffic.mark();
        let create = item(create, replica, object.clone(), fields);
        let written = self.write(self.main(), create).await;
        match written {
            Ok(written) => {
                let copy = named(&whole(written)?)?;
                let kind = match object {
                    ReplicaObject::Label(_) => ObjectKind::Label,
                    _ => ObjectKind::Milestone,
                };
                let stored = self.copy(replica, None, kind, &copy).await?;
                ensure(stored == object, "a text too long for some is kept cut")
            }
            Err(Outcome::FailedAlone) => {
                let asked = self.main().traffic.since(mark);
                ensure(
                    asked.iter().any(|one| one.status == 500),
                    "the connector takes another answer for a 500",
                )
            }
            Err(outcome) => Err(Flaw::failed("a text too long is refused otherwise")
                .with(Fact::Outcome(outcome.name()))),
        }
    }

    async fn nul_character(&self) -> Checked {
        let pinned = self.pinned(Provocation::NulCharacter)?;
        let replica = self.replica("refused", Visibility::Public).await?;
        let (_, copy) = self.issue(&replica, "Kit issue", "Refused.").await?;
        let mark = self.main().traffic.mark();
        let refused = self.comment(&replica, &copy, "A NUL \0 character.").await;
        self.answered(self.main(), mark, &refused, pinned)
    }

    /// KIT-C6.
    pub(super) fn announcements(&self, parts: &mut Parts) {
        let checked = self.subject.stage.deprecated().map_err(Flaw::from);
        let checked = checked.and_then(|route| {
            let name = format!("{} {}", route.method, route.path);
            let announced = self.announced();
            for header in ["deprecation", "sunset"] {
                let reported = announced
                    .iter()
                    .any(|one| one.route == name && one.header == header);
                if !reported {
                    return Err(Flaw::failed("the report lacks a header the instance sends")
                        .with(Fact::Word(header)));
                }
            }
            Ok(())
        });
        parts.add("a route whose end is announced", checked);
    }

    /// KIT-C18.
    pub(super) async fn scopes(&self, parts: &mut Parts) {
        let pins = &self.subject.pins;
        let main = (self.main(), &self.subject.namespace);
        let checked = self.scopes_suffice(pins.token_scopes, main).await;
        parts.add("the credential with the listed scopes", checked);
        let checked = match &self.subject.personal {
            Some(personal) => {
                let personal = (&personal.party, &personal.namespace);
                self.scopes_suffice(pins.personal_token_scopes, personal)
                    .await
            }
            None => Err(Flaw::skipped("the instance has no user of the kit's")),
        };
        parts.add("the user's credential with those listed for one", checked);
    }

    /// Whether every operation of the run was within a credential's scopes. That it was given
    /// no other is how the instance was set up (KIT-9): a token can't read its own.
    async fn scopes_suffice(
        &self,
        listed: &[&str],
        (party, namespace): (&Party, &Namespace),
    ) -> Checked {
        self.destination()?;
        if listed.is_empty() {
            return Err(Flaw::skipped("the connector lists no token scopes for it"));
        }
        ensure(
            !party.scope_missing(),
            "an operation of the run was refused for a scope the token lacks",
        )?;
        let probe = party.probe(namespace).await?;
        ensure(
            probe.namespace_owner == Some(true) && probe.can_create == Some(true),
            "the probe doesn't read that the account owns the namespace and may create in it",
        )
    }

    /// KIT-C23.
    pub(super) fn closed_list(&self, parts: &mut Parts) {
        let Routes::Closed(_) = self.subject.pins.routes else {
            let none = Flaw::skipped("the connector has no closed list of requests");
            return parts.add("every request of the run", Err(none));
        };
        let asked = self.parties().flat_map(|party| party.traffic.since(0));
        let unlisted = asked.filter(|one| one.route.is_none()).count();
        let checked = match unlisted {
            0 => Ok(()),
            unlisted => Err(Flaw::failed("requests off the connector's closed list")
                .with(Fact::Number(unlisted as u64))),
        };
        parts.add("every request of the run", checked);
    }

    /// An issue with a title and a number, its result as the connector gives it.
    pub(super) async fn titled(
        &self,
        replica: &ReplicaKey,
        title: &str,
        number: Option<u64>,
    ) -> Result<strait_sdk::protocol::Written, Outcome> {
        let object = ReplicaObject::Issue(strait_sdk::protocol::ReplicaIssue {
            number,
            ..issue(title, "What the kit writes.")
        });
        let mut fields = vec!["title", "body"];
        fields.extend(number.map(|_| "number"));
        let create = strait_sdk::protocol::Action::Create;
        self.write(self.main(), item(create, replica, object, &fields))
            .await
    }
}
