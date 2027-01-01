// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The cases of the conformance kit, by the ids of the milestone spec: each module holds those
//! of one matter, and [`World`] what they all work with.
//!
//! A case makes its own repositories, so that none depends on another. Those that look at the
//! whole run come last.

mod accounts;
mod answers;
mod detection;
mod issues;
mod personal;
mod releases;
mod repositories;
mod techniques;
mod texts;
mod uploads;
mod writes;

use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Mutex, MutexGuard};

use serde::{Serialize, Serializer};
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{IssueState, ObjectFormat, ObjectKind, Origin, Visibility};
use strait_sdk::pins::{Answer, Provocation};
use strait_sdk::protocol::{
    Action, BlobUpload, CapabilityLevel, CopyKey, DeclaredTechnique, KindFields, LowerCapability,
    Namespace, NamespaceKind, Outcome, ReadCopy, ReplicaIssue, ReplicaKey, ReplicaObject,
    ReplicaRepository, RepositoryPath, WriteItem, Written,
};

use crate::report::{Announced, CaseReport, Checked, Fact, Flaw, Parts, Proof};
use crate::stage::{Push, shown};
use crate::subject::{Party, Subject};

/// A case of the spec, `KIT-C1` to `KIT-C25`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CaseId(u8);

impl CaseId {
    /// Every case, in the order a run makes them: those that look at all the others last, and
    /// before them KIT-C12, which creates more repositories than all the others together. A
    /// forge that allows so many a day may take the rest of the run's before it refuses.
    pub const ALL: [CaseId; 25] = {
        const ORDER: [u8; 25] = [
            1, 2, 3, 4, 5, 7, 8, 9, 10, 11, 13, 14, 15, 16, 17, 19, 20, 21, 22, 24, 25, 12, 6, 18,
            23,
        ];
        let mut all = [CaseId(0); 25];
        let mut at = 0;
        while at < all.len() {
            all[at] = CaseId(ORDER[at]);
            at += 1;
        }
        all
    };

    /// The case of that number.
    ///
    /// # Panics
    ///
    /// When there is none.
    pub fn new(number: u8) -> CaseId {
        assert!((1..=25).contains(&number), "no case KIT-C{number}");
        CaseId(number)
    }
}

impl fmt::Display for CaseId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KIT-C{}", self.0)
    }
}

impl Serialize for CaseId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// What a case finds that the report, or a later case, takes.
#[derive(Default)]
struct Notes {
    version: Option<String>,
    /// The fields the instance has no way to keep as sent, degraded or rendered in another, as
    /// the probe declares them.
    lost: Vec<KindFields>,
    /// The names of the capabilities the probe declares not held.
    not_held: Vec<String>,
    /// The techniques in use, as the scratch namespace proved them (KIT-C9).
    techniques: Vec<DeclaredTechnique>,
    proofs: Vec<Proof>,
    renders_as_stored: bool,
}

/// What the cases work with.
pub(crate) struct World<'a> {
    pub(crate) subject: &'a Subject,
    /// What this run's repositories are named after.
    pub(crate) prefix: String,
    notes: Mutex<Notes>,
}

/// A title as the forge keeps it, or the outcome of the create it refused.
type Kept = Result<Result<String, Outcome>, Flaw>;

/// Every field of an issue's copy the kit writes.
const ISSUE_FIELDS: [&str; 4] = ["title", "body", "state", "created_at"];

impl<'a> World<'a> {
    pub(crate) fn new(subject: &'a Subject, prefix: String) -> World<'a> {
        World {
            subject,
            prefix,
            notes: Mutex::default(),
        }
    }

    /// Reads the version the instance reports, which the report and the table take, and what the
    /// connector declares lost there. A probe that fails is the cases' to tell.
    pub(crate) async fn begin(&self) {
        if let Ok(probe) = self.main().probe(&self.subject.namespace).await {
            let mut notes = self.notes();
            notes.version = probe.version;
            notes.lost = probe.degraded;
            notes.lost.extend(probe.rendered);
            let not_held = |lower: &LowerCapability| lower.level == CapabilityLevel::NotHeld;
            let lower = probe.lower.into_iter().filter(not_held);
            notes.not_held = lower.map(|lower| lower.capability).collect();
        }
    }

    pub(crate) async fn case(&self, case: CaseId) -> CaseReport {
        let mut parts = Parts::default();
        let to = &mut parts;
        match case.0 {
            1 => self.writes(to).await,
            2 => self.detection(to).await,
            3 => self.classified(to).await,
            4 => self.missing(to).await,
            5 => self.refused_bodies(to).await,
            6 => self.announcements(to),
            7 => self.blocks(to).await,
            8 => self.scoped_labels(to).await,
            9 => self.techniques(to).await,
            10 => self.rendering(to).await,
            11 => self.quick_actions(to).await,
            12 => self.names(to).await,
            13 => self.accounts_and_dates(to).await,
            14 => self.numbers(to).await,
            15 => self.upload_listing(to).await,
            16 => self.links(to).await,
            17 => self.private_uploads(to).await,
            18 => self.scopes(to).await,
            19 => self.workflows(to).await,
            20 => self.limits(to).await,
            21 => self.locks(to).await,
            22 => self.release_dates(to).await,
            23 => self.closed_list(to),
            24 => self.personal_destination(to).await,
            25 => self.personal_source(to).await,
            _ => unreachable!("no case {case}"),
        }
        CaseReport::new(case, parts)
    }

    /// Whether the probe declares that this instance can't keep a field of a kind.
    fn declared_lost(&self, kind: ObjectKind, field: &str) -> bool {
        let notes = self.notes();
        let mut lost = notes.lost.iter();
        lost.any(|one| one.kind == kind && one.fields.iter().any(|held| held == field))
    }

    /// Whether the probe declares that this instance doesn't hold a capability.
    fn declared_not_held(&self, capability: &str) -> bool {
        let notes = self.notes();
        notes.not_held.iter().any(|name| name == capability)
    }

    fn notes(&self) -> MutexGuard<'_, Notes> {
        self.notes.lock().unwrap_or_else(|held| held.into_inner())
    }

    pub(crate) fn version(&self) -> Option<String> {
        self.notes().version.clone()
    }

    pub(crate) fn proofs(&self) -> Vec<Proof> {
        self.notes().proofs.clone()
    }

    pub(crate) fn renders_as_stored(&self) -> bool {
        self.notes().renders_as_stored
    }

    /// Every connector the subject has, whatever its credential.
    fn parties(&self) -> impl Iterator<Item = &'a Party> {
        let personal = self.subject.personal.as_ref();
        std::iter::once(&self.subject.main)
            .chain(&self.subject.others)
            .chain(personal.map(|personal| &personal.party))
            .chain(personal.into_iter().flat_map(|personal| &personal.others))
    }

    /// The headers announcing a route's end, over the whole run (KIT-5).
    pub(crate) fn announced(&self) -> BTreeSet<Announced> {
        self.parties()
            .flat_map(|party| party.traffic.announced())
            .collect()
    }

    /// Skips a part on an instance that is no destination to the kit.
    fn destination(&self) -> Checked {
        match self.subject.destination {
            true => Ok(()),
            false => Err(Flaw::skipped("the instance is no destination")),
        }
    }

    /// Skips a part on an instance that is no source to the kit.
    fn source(&self) -> Checked {
        match self.subject.source {
            true => Ok(()),
            false => Err(Flaw::skipped("the instance is no source")),
        }
    }

    fn main(&self) -> &'a Party {
        &self.subject.main
    }

    /// The name of a repository of this run.
    fn name(&self, of: &str) -> String {
        format!("{}{of}", self.prefix)
    }

    /// Creates a repository through a connector, as the engine creates a replica.
    async fn create(
        &self,
        party: &Party,
        namespace: &Namespace,
        name: &str,
        visibility: Visibility,
    ) -> Result<Written, Outcome> {
        let repository = ReplicaRepository {
            namespace: Some(namespace.clone()),
            object_format: Some(ObjectFormat::Sha1),
            default_branch: Some("main".into()),
            ..repository(name, visibility)
        };
        let item = WriteItem {
            action: Action::Create,
            object: ReplicaObject::Repository(repository),
            mask: Vec::new(),
            replica: None,
            parent: None,
            copy: None,
        };
        self.write(party, item).await
    }

    /// A replica of this run, in the kit's namespace, through the main connector.
    async fn replica(&self, name: &str, visibility: Visibility) -> Result<ReplicaKey, Flaw> {
        self.destination()?;
        let (party, namespace) = (self.main(), &self.subject.namespace);
        let name = self.name(name);
        let created = self.create(party, namespace, &name, visibility);
        Ok(whole(created.await?)?.key)
    }

    /// A public repository of this run in the scratch namespace, through the main connector.
    async fn scratch(&self, name: &str) -> Result<ReplicaKey, Flaw> {
        self.destination()?;
        let login = self.subject.scratch.clone();
        let namespace = Namespace {
            kind: NamespaceKind::Organization,
            login: login.ok_or_else(|| Flaw::skipped("the kit has no scratch namespace"))?,
        };
        let name = self.name(name);
        let created = self.create(self.main(), &namespace, &name, Visibility::Public);
        Ok(whole(created.await?)?.key)
    }

    /// A public replica that holds a commit and the tag `v1`.
    async fn tagged_replica(&self, name: &str) -> Result<ReplicaKey, Flaw> {
        let replica = self.replica(name, Visibility::Public).await?;
        let push = Push {
            files: &README,
            tag: Some(crate::stage::Tag {
                name: "v1",
                tagged_at: None,
            }),
            ..Push::default()
        };
        self.subject.stage.push(&replica.path, push).await?;
        Ok(replica)
    }

    /// The path of a repository of this run in the kit's namespace.
    fn path(&self, name: &str) -> RepositoryPath {
        RepositoryPath {
            owner: self.subject.namespace.login.clone(),
            name: self.name(name),
        }
    }

    /// Creates an object of a replica, its result whole.
    async fn make(
        &self,
        replica: &ReplicaKey,
        parent: Option<&CopyKey>,
        object: ReplicaObject,
        mask: &[&str],
    ) -> Result<Written, Flaw> {
        let item = item(Action::Create, replica, object, mask);
        let item = WriteItem {
            parent: parent.cloned(),
            ..item
        };
        whole(self.write(self.main(), item).await?)
    }

    /// Writes one item, again while its forge doesn't show what it is on or what it made
    /// (KIT-17).
    async fn write(&self, party: &Party, item: WriteItem) -> Result<Written, Outcome> {
        let written = one(party, item.clone()).await;
        self.landed(party, item, written).await
    }

    /// Uploads a file, again while its forge doesn't show what it is for or what it made.
    async fn upload(&self, party: &Party, upload: BlobUpload) -> Result<Written, Outcome> {
        let refused = |sent: &Result<Written, Outcome>| sent.as_ref().is_err_and(unseen);
        let send = || party.upload(upload.clone());
        let sent = shown(&*self.subject.stage, "an upload", refused, send).await?;
        let item = WriteItem {
            action: Action::Update,
            object: upload.object,
            mask: upload.mask,
            replica: Some(upload.replica),
            parent: upload.parent,
            copy: sent.copy.clone(),
        };
        self.landed(party, item, Ok(sent)).await
    }

    /// What writing `item` comes to, of its first result, for as long as the stage has the kit
    /// ask again. An object left unfinished is there: an update finishes it, as the engine's
    /// next pass does (ENG-83).
    async fn landed(
        &self,
        party: &Party,
        mut item: WriteItem,
        mut written: Result<Written, Outcome>,
    ) -> Result<Written, Outcome> {
        let (mut made, mut asked) = (None, 0);
        loop {
            asked += 1;
            if !unlanded(&written) || !self.subject.stage.shows_late("a write", asked).await {
                return match (written, made) {
                    (Err(outcome), Some(made)) if unseen(&outcome) => Ok(made),
                    (written, _) => written,
                };
            }
            if let Ok(unfinished) = written {
                item.action = Action::Update;
                item.copy.clone_from(&unfinished.copy);
                made = Some(unfinished);
            }
            written = one(party, item.clone()).await;
        }
    }

    /// Changes a replica's own fields.
    async fn change(
        &self,
        party: &Party,
        replica: &ReplicaKey,
        to: ReplicaRepository,
        fields: &[&str],
    ) -> Result<ReplicaKey, Outcome> {
        let object = ReplicaObject::Repository(to);
        let change = item(Action::Update, replica, object, fields);
        Ok(self.write(party, change).await?.key)
    }

    /// An issue of a replica with that title and body, and its copy.
    async fn issue(
        &self,
        replica: &ReplicaKey,
        title: &str,
        body: &str,
    ) -> Result<(Written, CopyKey), Flaw> {
        let object = ReplicaObject::Issue(issue(title, body));
        let written = self.make(replica, None, object, &ISSUE_FIELDS[..3]).await?;
        let copy = named(&written)?;
        Ok((written, copy))
    }

    /// A copy as the forge stores it, once it shows it (KIT-17).
    async fn copy(
        &self,
        replica: &ReplicaKey,
        parent: Option<&CopyKey>,
        kind: ObjectKind,
        copy: &CopyKey,
    ) -> Result<ReplicaObject, Outcome> {
        let missing = |read: &Result<ReplicaObject, Outcome>| read.as_ref().is_err_and(unseen);
        let read = || self.copy_now(replica, parent, kind, copy);
        shown(&*self.subject.stage, "a read back", missing, read).await
    }

    /// What the forge says of a copy now, one there may be none of.
    async fn copy_now(
        &self,
        replica: &ReplicaKey,
        parent: Option<&CopyKey>,
        kind: ObjectKind,
        copy: &CopyKey,
    ) -> Result<ReplicaObject, Outcome> {
        let read = ReadCopy {
            replica: replica.clone(),
            parent: parent.cloned(),
            kind,
            copy: Some(copy.clone()),
        };
        self.main().connector.read_copy(read).await
    }

    /// An issue's copy as the forge stores it.
    async fn issue_copy(&self, replica: &ReplicaKey, copy: &CopyKey) -> Result<ReplicaIssue, Flaw> {
        match self.copy(replica, None, ObjectKind::Issue, copy).await? {
            ReplicaObject::Issue(issue) => Ok(issue),
            _ => Err(Flaw::failed("an issue reads back as another kind")),
        }
    }

    /// The answer the connector pins to a provocation, or that it pins none.
    fn pinned(&self, to: Provocation) -> Result<Answer, Flaw> {
        let mut pinned = self.subject.pins.answers.iter();
        let pinned = pinned.find(|answer| answer.to == to).copied();
        pinned.ok_or_else(|| Flaw::skipped("the connector pins no answer to it"))
    }

    /// Whether the forge answered what the connector pins since `mark`, and the connector made
    /// of it what it says (PROTO-27).
    fn answered<T>(
        &self,
        party: &Party,
        mark: usize,
        result: &Result<T, Outcome>,
        pinned: Answer,
    ) -> Checked {
        // Of a forge that takes no more for now, nothing is known.
        if let Err(outcome @ Outcome::RateLimited { .. }) = result
            && pinned.outcome != outcome.name()
        {
            return Err(outcome.clone().into());
        }
        let exchanges = party.traffic.since(mark);
        if !exchanges.iter().any(|one| one.status == pinned.status) {
            let refused = exchanges.iter().rev().find(|one| !one.succeeded());
            let otherwise = refused.or(exchanges.last()).map_or(0, |one| one.status);
            let flaw = Flaw::failed("the forge no longer answers as pinned");
            return Err(flaw
                .with(Fact::Word("pinned"))
                .with(Fact::Status(pinned.status))
                .with(Fact::Word("answered"))
                .with(Fact::Status(otherwise)));
        }
        match result {
            Ok(_) => Err(Flaw::failed("the connector took a refusal for a success")),
            Err(outcome) if outcome.name() == pinned.outcome => Ok(()),
            Err(outcome) => Err(Flaw::failed("the connector classifies it otherwise")
                .with(Fact::Outcome(outcome.name()))),
        }
    }
}

/// What a commit of the kit's holds.
const README: [(&str, &str); 1] = [("README.md", "Made by Strait's conformance kit.\n")];

/// A repository's fields for a write, most of them not in its mask.
fn repository(name: &str, visibility: Visibility) -> ReplicaRepository {
    ReplicaRepository {
        name: name.to_string(),
        visibility,
        archived: None,
        default_branch: None,
        description: None,
        features_off: None,
        namespace: None,
        object_format: None,
        path: None,
        topics: Vec::new(),
    }
}

/// An open issue with no label and no milestone.
fn issue(title: &str, body: &str) -> ReplicaIssue {
    ReplicaIssue {
        title: title.to_string(),
        body: body.to_string(),
        state: IssueState::Open,
        labels: Vec::new(),
        milestone: None,
        locked: false,
        lock_reason: None,
        number: None,
        created_at: None,
    }
}

fn mask(fields: &[&str]) -> Vec<String> {
    fields.iter().map(|field| field.to_string()).collect()
}

/// A write of an object under no other.
fn item(action: Action, replica: &ReplicaKey, object: ReplicaObject, fields: &[&str]) -> WriteItem {
    WriteItem {
        action,
        object,
        mask: mask(fields),
        replica: Some(replica.clone()),
        parent: None,
        copy: None,
    }
}

/// Writes one item, once.
async fn one(party: &Party, item: WriteItem) -> Result<Written, Outcome> {
    let mut results = party.write(vec![item]).await;
    let detail = "a batch of one item has one result";
    match results.len() {
        1 => results.remove(0),
        _ => Err(Outcome::ProtocolError {
            detail: detail.into(),
        }),
    }
}

/// Whether a forge that shows late what it made may have answered so of it (KIT-17): a
/// repository it doesn't show yet is one the credential has no access to.
fn unseen(outcome: &Outcome) -> bool {
    matches!(outcome, Outcome::NotFound | Outcome::NoAccess)
}

/// Whether a write met what its forge doesn't show yet, before what it made or after. One whose
/// text ran a command is never written again (NEU-21).
fn unlanded(written: &Result<Written, Outcome>) -> bool {
    match written {
        Ok(written) => {
            let unfinished = written.unfinished.as_ref().is_some_and(unseen);
            unfinished && written.copy.is_some() && written.failed_escapes.is_empty()
        }
        Err(outcome) => unseen(outcome),
    }
}

/// A result whose write landed whole.
fn whole(written: Written) -> Result<Written, Flaw> {
    match &written.unfinished {
        Some(outcome) => {
            Err(Flaw::failed("a write was left unfinished").with(Fact::Outcome(outcome.name())))
        }
        None => Ok(written),
    }
}

/// The copy a create names.
fn named(written: &Written) -> Result<CopyKey, Flaw> {
    let copy = written.copy.clone();
    copy.ok_or_else(|| Flaw::failed("a create names no copy"))
}

/// The fingerprint of an object's fields in a mask, as the engine records and compares it.
fn fingerprint(object: &ReplicaObject, mask: FieldMask<'_>) -> String {
    match object {
        ReplicaObject::Repository(object) => mask.fingerprint(object),
        ReplicaObject::ReplicaSettings(object) => mask.fingerprint(object),
        ReplicaObject::Issue(object) => mask.fingerprint(object),
        ReplicaObject::Comment(object) => mask.fingerprint(object),
        ReplicaObject::Label(object) => mask.fingerprint(object),
        ReplicaObject::Milestone(object) => mask.fingerprint(object),
        ReplicaObject::Release(object) => mask.fingerprint(object),
        ReplicaObject::Asset(object) => mask.fingerprint(object),
        ReplicaObject::Attachment(object) => mask.fingerprint(object),
    }
}

/// An address the kit has a replica show, as its source's.
const SOURCE: &str = "https://example.com/acme/widgets";

/// The origin the kit gives what it writes: of no instance the engine knows.
fn origin(key: &str) -> Origin {
    Origin {
        instance: "strait-kit".into(),
        kind: ObjectKind::Issue,
        key: key.into(),
    }
}
