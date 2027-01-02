// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The one trait every connector implements, core and plugin alike (PROTO-21).

use async_trait::async_trait;
use url::Url;

use crate::protocol::{
    Actors, ActorsFound, BlobRequest, BlobSource, BlobUpload, CandidatesFound, Carriers,
    CarriersFound, Compose, Composed, Cursor, CursorNow, DerivePath, DerivedPath, Detection,
    EngineCapabilities, Estimate, Find, GitRemote, Keys, KeysFound, KeysIn, Known, List, Listed,
    Manifest, Namespace, ObjectPath, Outcome, Parse, Parsed, Pass, Probe, ProbeContainer,
    ProbeTechniques, ProbedContainer, ProbedTechniques, Read, ReadCopy, ReadObject, ReplicaObject,
    RepositoryPath, Side, WriteItem, Written,
};
use crate::transport::HttpService;

/// What the engine gives a connector it starts for one forge instance and credential.
#[derive(Clone)]
pub struct ConnectorContext {
    /// The Strait-assigned instance id, which every origin the connector builds carries.
    pub instance: String,
    /// The instance's base URL, from the configuration.
    pub url: Url,
    /// The credential's key in the configuration. The credential itself never reaches a
    /// connector (PROTO-23).
    pub credential: String,
    /// The kind of the credential, one of those the connector's manifest names.
    pub credential_kind: String,
    /// What the engine can do, as its handshake says it (ADR 0011).
    pub engine: EngineCapabilities,
    /// The engine's transport, already bound to the instance's credential.
    pub transport: HttpService,
}

/// A connector: it reads or writes one kind of forge and translates its objects to and from
/// the canonical model. An operation outside the connector's roles answers
/// [`Outcome::Refused`].
#[async_trait]
pub trait Connector: Send + Sync {
    /// What the connector declares it can ever do.
    fn manifest(&self) -> Manifest;

    /// The account the credential resolves to, and the namespace answering to the
    /// configured login, of whichever kind it is (GH-9, FJ-6). It reports, and refuses
    /// nothing: the engine applies the rules.
    async fn probe(&self, namespace: &Namespace) -> Result<Probe, Outcome> {
        let _ = namespace;
        Err(not_in_role("probe"))
    }

    /// Destination: the technique in use for each syntax the destination links and the source
    /// may not, in bodies and in titles, with how it was proven (NEU-15): the part of the probe
    /// after [`Connector::probe`], whose version it takes. It writes nowhere but in the scratch
    /// namespace (NEU-19). [`crate::techniques::probe`] answers it.
    async fn probe_techniques(
        &self,
        arguments: ProbeTechniques,
    ) -> Result<ProbedTechniques, Outcome> {
        let _ = arguments;
        Err(not_in_role("probe"))
    }

    /// Destination: what one existing replica allows the account, its capabilities at the
    /// repository scope (ADR 0014, FJ-6, FJ-13): only what the forge exposes cheaply about
    /// it. The engine runs it when the replica joins a sync and at each of the probe's
    /// triggers (ENG-36). A connector whose capabilities never vary below the namespace
    /// reports nothing.
    async fn probe_container(&self, arguments: ProbeContainer) -> Result<ProbedContainer, Outcome> {
        let _ = arguments;
        Ok(ProbedContainer::default())
    }

    /// Source: what changed in a namespace since `cursor`, over the repositories it owns
    /// (ADR 0011, ENG-58).
    async fn detect(
        &self,
        namespace: &Namespace,
        cursor: Option<&Cursor>,
        known: &Known,
    ) -> Result<Detection, Outcome> {
        let _ = (namespace, cursor, known);
        Err(not_in_role("detect"))
    }

    /// Source: what a pass will cost on each bucket, before the engine runs it (ENG-6). The
    /// engine plans on the estimate and corrects it with what the pass actually cost, so it
    /// needn't be exact: pagination makes the real cost unknowable up front (ADR 0008).
    async fn estimate(&self, pass: Pass) -> Result<Estimate, Outcome> {
        let _ = pass;
        Err(not_in_role("estimate"))
    }

    /// Source: a repository's objects of one kind that changed since the cursor, or all of
    /// them without one, as canonical snapshots, and the next cursor (ADR 0011, GH-18). An
    /// object it couldn't read whole is listed as incomplete, never as an empty value
    /// (GH-36). Issues are listed with the relations of each; relations are listed on their
    /// own for the issues a `detect` named (GH-16, GH-19).
    async fn list(&self, arguments: List) -> Result<Listed, Outcome> {
        let _ = arguments;
        Err(not_in_role("list"))
    }

    /// Source: the keys of a repository's objects of one kind, every one of them, and never
    /// their content (ADR 0011): what the engine compares with the objects it knows, to find
    /// those the source no longer has (ENG-20). For the reconciliation pass, each comes with its
    /// update stamp, and each issue with its number, which a `read` of it takes, and its
    /// relations (ENG-11, GH-24). A listing cut off is `incomplete`.
    async fn keys(&self, arguments: Keys) -> Result<KeysFound, Outcome> {
        let _ = arguments;
        Err(not_in_role("keys"))
    }

    /// Source: whether Actors still go by the login the engine holds, or exist at all (ADR
    /// 0011): the next of those asked for, as many as the connector checks in one go. The
    /// engine calls again, with the cursor it got back, while there are more (GH-25, GH-26). It
    /// compares the logins: a cursor holds none (GH-41).
    async fn actors(&self, arguments: Actors) -> Result<ActorsFound, Outcome> {
        let _ = arguments;
        Err(not_in_role("actors"))
    }

    /// Source: a cursor at the present for a repository's objects of one kind, positions
    /// only, taken before a provisioning read so that what changes during the read is read
    /// afterwards (GH-27, GIT-28).
    async fn cursor_now(&self, arguments: CursorNow) -> Result<Cursor, Outcome> {
        let _ = arguments;
        Err(not_in_role("cursor_now"))
    }

    /// Source: one object, as a canonical snapshot (ADR 0011), an issue with its relations
    /// (GH-19), and every comment it has where they are asked for: one not read whole is named
    /// as incomplete, and comments not all listed make the read `incomplete` (GH-36). An issue
    /// transferred is `moved`, with its successor; one gone is `not_found` or `deleted` only
    /// once its repository was found readable, and `no_access` otherwise (ENG-20).
    async fn read(&self, arguments: Read) -> Result<ReadObject, Outcome> {
        let _ = arguments;
        Err(not_in_role("read"))
    }

    /// Destination: one object as the destination stores it, normalised as a written
    /// fingerprint takes it, for read before write; with no copy, the replica's settings,
    /// the access check (ADR 0011's destination `read`, ENG-29, ENG-32). A copy gone is
    /// `not_found` only while its replica is readable, `no_access` otherwise: a connector
    /// whose forge answers `404` for both checks the replica first (FJ-36).
    async fn read_copy(&self, arguments: ReadCopy) -> Result<ReplicaObject, Outcome> {
        let _ = arguments;
        Err(not_in_role("read"))
    }

    /// Destination: the keys of a replica's objects of one kind, native ones among them, each
    /// with its update stamp where the forge gives the kind one, and never their content (ADR
    /// 0011's destination `keys`, FJ-39, GL-44). A listing cut off is `incomplete`, and a replica
    /// that doesn't read `no_access`.
    async fn keys_in(&self, arguments: KeysIn) -> Result<KeysFound, Outcome> {
        let _ = arguments;
        Err(not_in_role("keys"))
    }

    /// Destination: every issue and every merge or pull request of a replica that carries a
    /// label's or a milestone's copy, in every state, by key and never with its content: those
    /// that aren't Strait's copies are the native objects that keep it from being deleted
    /// (ENG-74, ADR 0013). A listing cut off is `incomplete`; a copy gone is `not_found`, as in
    /// a read of it.
    async fn carriers(&self, arguments: Carriers) -> Result<CarriersFound, Outcome> {
        let _ = arguments;
        Err(not_in_role("carriers"))
    }

    /// Destination: what Strait may have written there, under one of a closed set of filters
    /// (FJ-38, GL-43): what its accounts created since a time, to resolve a pending row (ENG-83);
    /// what carries an origin's marker, what changed since a time, and the repository at a path,
    /// to adopt replicas. Every candidate had its marker checked exactly, with
    /// [`crate::marker`]: a search that finds one, or a listing, is never enough. A repository
    /// that may be a replica and that nothing proves Strait created is reported apart, for a
    /// person to confirm. A listing cut off is `incomplete`.
    async fn find(&self, arguments: Find) -> Result<CandidatesFound, Outcome> {
        let _ = arguments;
        Err(not_in_role("find"))
    }

    /// Destination: writes one repository's batch, one result per item, in order. A
    /// replayed batch converges on the same end state. An item after a rename names the
    /// replica by its old path: [`crate::batch::Moves`] writes it at the new one.
    async fn write(&self, batch: Vec<WriteItem>) -> Vec<Result<Written, Outcome>> {
        batch.iter().map(|_| Err(not_in_role("write"))).collect()
    }

    /// Source: the download of one object's bytes, a release's asset (GH-38), which the
    /// engine sends itself: they never reach the connector (PROTO-24).
    async fn blob_source(&self, arguments: BlobSource) -> Result<BlobRequest, Outcome> {
        let _ = arguments;
        Err(not_in_role("blob_source"))
    }

    /// Destination: creates an object with its bytes inside another's copy, a release's asset,
    /// from the engine's handle to them, and answers as for a write item (PROTO-24, FJ-29,
    /// GL-30). The upload's body is a [`crate::blob::BlobBody`]. One to `resume` may have landed
    /// before: it is looked for first (ENG-85).
    async fn blob_upload(&self, arguments: BlobUpload) -> Result<Written, Outcome> {
        let _ = arguments;
        Err(not_in_role("blob_upload"))
    }

    /// Destination: a replica path for a source repository's name, by a deterministic rule:
    /// the name itself when the forge takes it, and otherwise a derived one; `validation`
    /// when no path can be hosted (ADR 0009, ADR 0011, FJ-16). The engine calls it at
    /// provisioning and on a source rename only, and checks that a derived path takes no
    /// other source repository's name (ENG-66).
    async fn derive_path(&self, arguments: DerivePath) -> Result<DerivedPath, Outcome> {
        let _ = arguments;
        Err(not_in_role("derive_path"))
    }

    /// The Git remote of a repository on this forge (GIT-3).
    async fn git_remote(
        &self,
        repository: &RepositoryPath,
        side: Side,
    ) -> Result<GitRemote, Outcome> {
        let _ = (repository, side);
        Err(not_in_role("git_remote"))
    }

    /// Source: the spans of every text of one object that the forge autolinks, and whether
    /// each text is closed, one result per text in order (NEU-1, ENG-42).
    async fn parse(&self, arguments: Parse) -> Result<Vec<Parsed>, Outcome> {
        let _ = arguments;
        Err(not_in_role("parse"))
    }

    /// Destination: every text of one object in the destination's dialect, its resolved spans
    /// formatted and the rest neutralised, one result per text in order (NEU-2, ENG-42).
    async fn compose(&self, arguments: Compose) -> Result<Vec<Composed>, Outcome> {
        let _ = arguments;
        Err(not_in_role("compose"))
    }

    /// Source: the URL of an object on the source, for signposting, link forms, mentions and
    /// the attribution line (GH-39, ENG-43, ENG-47). Destination: the page of a replica,
    /// which `strait replica delete` shows before it deletes it (CLI-21), and of what a
    /// replica holds, which the URLs of its source are rewritten to (ENG-43); never an
    /// account's or a team's, since a mention links no destination account.
    async fn url_of(&self, object: &ObjectPath) -> Result<Url, Outcome> {
        let _ = object;
        Err(not_in_role("url_of"))
    }
}

fn not_in_role(operation: &str) -> Outcome {
    Outcome::refused(format!("the role for {operation}"))
}
