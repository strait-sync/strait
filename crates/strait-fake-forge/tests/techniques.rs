// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The technique the connector picks for what its forge links, how it proves it, and what it
//! writes to do so (NEU-A5).

use http::Method;
use strait_fake_forge::{FakeForge, Forge};
use strait_sdk::ConnectorContext;
use strait_sdk::protocol::{
    Account, Compose, ComposeText, DeclaredTechnique, ProbeTechniques, ProbedTechniques,
    RepositoryPath, ScratchFailure, ScratchNamespace, Syntax, Technique, TechniqueReason, TextKind,
};
use strait_sdk::testing::{start, start_here};

const BOT_TOKEN: &str = "fake-SENTINEL-bot-token";

struct World {
    _dir: tempfile::TempDir,
    forge: Forge,
}

impl World {
    /// A forge with the replica `replicas/widgets`, and the organization `scratch`.
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let forge = Forge::new(dir.path(), || jiff::Timestamp::UNIX_EPOCH);
        forge.organization("replicas");
        forge.organization("scratch");
        forge.user("strait-bot", BOT_TOKEN);
        forge.repository("replicas", "widgets");
        World { _dir: dir, forge }
    }

    fn context(&self) -> ConnectorContext {
        ConnectorContext {
            instance: "fake".into(),
            url: self.forge.url().clone(),
            credential: "test".into(),
            credential_kind: "token".into(),
            engine: Default::default(),
            transport: self.forge.transport(BOT_TOKEN),
        }
    }

    /// What the connector of a forge with an external tracker picks at `version`.
    async fn picked(&self, version: &str, scratch: Option<ScratchNamespace>) -> ProbedTechniques {
        start_here(FakeForge::numbering, self.context())
            .probe_techniques(arguments(version, scratch))
            .await
            .unwrap()
    }

    /// The repositories written to, or the namespaces written in.
    fn written(&self) -> Vec<String> {
        let requests = self.forge.requests().into_iter();
        let writes = requests.filter(|request| request.method != Method::GET);
        writes.map(|request| request.path).collect()
    }
}

fn arguments(version: &str, scratch: Option<ScratchNamespace>) -> ProbeTechniques {
    ProbeTechniques {
        account: Account {
            id: 1,
            login: "strait-bot".into(),
        },
        version: Some(version.into()),
        replica: Some(RepositoryPath {
            owner: "replicas".into(),
            name: "widgets".into(),
        }),
        scratch,
    }
}

fn scratch(namespace: &str) -> Option<ScratchNamespace> {
    Some(ScratchNamespace {
        namespace: namespace.into(),
        last: None,
    })
}

/// The technique and the reason of the body, then of the title.
fn told(probed: &ProbedTechniques) -> Vec<(Technique, TechniqueReason)> {
    let techniques = probed.techniques.iter();
    let places: Vec<_> = techniques.clone().map(|declared| declared.place).collect();
    assert_eq!(places, [TextKind::Body, TextKind::Title]);
    techniques
        .map(|declared| (declared.technique, declared.reason))
        .collect()
}

use Technique::{EmptyComment, InlineCode};
use TechniqueReason::{NoRenderEndpoint, RenderEndpoint, Scratch, UnprovenVersion, VersionTable};

/// NEU-A5: the render endpoint on a line where it is proven, the table on a version it lists,
/// the scratch namespace when one is configured, and the fallbacks otherwise.
#[tokio::test]
async fn each_proof_is_taken_where_it_holds_and_only_the_scratch_namespace_is_written_to() {
    let world = World::new();
    // The endpoint proves the body alone.
    let endpoint = [
        (EmptyComment, RenderEndpoint),
        (InlineCode, UnprovenVersion),
    ];
    assert_eq!(told(&world.picked("3.1.0", None).await), endpoint);
    let table = [(EmptyComment, VersionTable), (InlineCode, VersionTable)];
    for scratch in [None, scratch("scratch")] {
        assert_eq!(told(&world.picked("4.0.2", scratch).await), table);
    }
    let fallbacks = [(InlineCode, UnprovenVersion), (InlineCode, UnprovenVersion)];
    assert_eq!(told(&world.picked("5.0.0", None).await), fallbacks);
    assert!(world.written().is_empty());

    let proven = world.picked("5.0.0", scratch("scratch")).await;
    assert_eq!(
        told(&proven),
        [(EmptyComment, Scratch), (InlineCode, Scratch)]
    );
    let created = [
        "/api/namespaces/scratch/repositories",
        "/api/repositories/scratch/strait-scratch/issues",
    ];
    assert_eq!(world.written(), created);
    // What the endpoint doesn't prove, the scratch namespace does; the repository is there.
    let both = world.picked("3.1.0", scratch("scratch")).await;
    assert_eq!(
        told(&both),
        [(EmptyComment, RenderEndpoint), (InlineCode, Scratch)]
    );
    assert_eq!(world.written()[2..], created[1..]);

    // A proof that stands is written once.
    let last = proven.scratch.clone();
    let namespace = "scratch".to_string();
    let stands = Some(ScratchNamespace { namespace, last });
    assert_eq!(world.picked("5.0.0", stands).await, proven);
    assert_eq!(world.written().len(), 3);
}

#[tokio::test]
async fn a_proof_that_fails_leaves_the_fallback_with_its_reason() {
    let world = World::new();
    let missing = world.picked("5.0.0", scratch("elsewhere")).await;
    let failure = missing.scratch.as_ref().unwrap().failure;
    assert_eq!(failure, Some(ScratchFailure::NotFound));

    // A repository that was moved to a destination: nothing is written there.
    world.forge.repository("scratch", "strait-scratch");
    world
        .forge
        .transfer("scratch", "strait-scratch", "replicas");
    let before = world.written().len();
    let moved = world.picked("5.0.0", scratch("scratch")).await;
    assert_ne!(moved.scratch.as_ref().unwrap().failure, None);
    assert_eq!(told(&moved)[0], (InlineCode, UnprovenVersion));
    assert_eq!(world.written().len(), before);

    // A forge that links across the comment: its endpoint says so, and it isn't used, whatever
    // the scratch namespace would say.
    world.forge.set_links_across_comments(true);
    let linked = world.picked("3.1.0", None).await;
    assert_eq!(told(&linked)[0], (InlineCode, UnprovenVersion));

    world.forge.set_render_endpoint(false);
    let gone = world.picked("3.1.0", None).await;
    assert_eq!(
        told(&gone),
        [
            (InlineCode, NoRenderEndpoint),
            (InlineCode, UnprovenVersion)
        ]
    );
}

/// The other connector's forge links nothing `compose` would unlink.
#[tokio::test]
async fn a_connector_without_a_technique_declares_none_and_writes_nothing() {
    let world = World::new();
    let probed = start(FakeForge::new, world.context())
        .probe_techniques(arguments("5.0.0", scratch("scratch")))
        .await
        .unwrap();
    assert_eq!(probed, ProbedTechniques::default());
    assert!(world.forge.requests().is_empty());
}

/// NEU-3, NEU-11: what is proven is written, and its fallback is told.
#[tokio::test]
async fn compose_writes_the_technique_that_is_proven() {
    let world = World::new();
    let composed = async |techniques: Vec<DeclaredTechnique>| {
        let text = |kind| ComposeText {
            kind,
            text: "See ABC-1 now".into(),
            spans: Vec::new(),
            blocks: Vec::new(),
        };
        let arguments = Compose {
            texts: vec![text(TextKind::Body), text(TextKind::Title)],
            external_tracker: Some(true),
            command_ran: None,
            techniques,
        };
        let composed = start_here(FakeForge::numbering, world.context())
            .compose(arguments)
            .await;
        let composed = composed.unwrap().into_iter();
        composed
            .map(|composed| (composed.text, composed.degraded.len()))
            .collect::<Vec<_>>()
    };
    let coded = "See `ABC-1` now";
    let text = |text: &str, degraded| (text.to_string(), degraded);
    let unproven = world.picked("5.0.0", None).await.techniques;
    assert_eq!(composed(unproven).await, [text(coded, 1), text(coded, 1)]);
    let proven = world.picked("4.0.0", None).await.techniques;
    assert_eq!(proven[0].syntax, Syntax::ExternalReference);
    assert_eq!(
        composed(proven).await,
        [text("See ABC-<!-- -->1 now", 0), text(coded, 0)]
    );
}
