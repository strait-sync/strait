// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

use std::sync::Mutex;

use super::*;
use crate::protocol::{Account, ScratchNamespace};

const VERSION: &str = "17.0.3+gitea-1.22.0";

/// A connector with three techniques, and what its forge answers.
struct Fake {
    render: Option<Shown>,
    scratch: Result<Shown, ScratchFailure>,
    /// What it asked the forge, and wrote.
    asked: Mutex<Vec<String>>,
}

impl Default for Fake {
    fn default() -> Self {
        Fake {
            render: None,
            scratch: Err(ScratchFailure::NotFound),
            asked: Mutex::default(),
        }
    }
}

#[async_trait]
impl Prover for Fake {
    fn candidates(&self) -> Vec<Candidate> {
        [
            (
                Syntax::Number,
                TextKind::Body,
                Technique::EmptyComment,
                Technique::InlineCode,
            ),
            (
                Syntax::Number,
                TextKind::Title,
                Technique::InlineCode,
                Technique::FullwidthSigil,
            ),
            (
                Syntax::QuickAction,
                TextKind::Body,
                Technique::Backslash,
                Technique::InlineCode,
            ),
        ]
        .map(|(syntax, place, technique, fallback)| Candidate {
            syntax,
            place,
            technique,
            fallback,
        })
        .to_vec()
    }

    fn line(&self, version: &str) -> Option<String> {
        version.split('.').next().map(str::to_string)
    }

    async fn render(&self, replica: &RepositoryPath) -> Result<Option<Shown>, Outcome> {
        let asked = format!("render in {}", replica.owner);
        self.asked.lock().unwrap().push(asked);
        Ok(self.render.clone())
    }

    async fn scratch(&self, namespace: &str) -> Result<Result<Shown, ScratchFailure>, Outcome> {
        let asked = format!("write in {namespace}");
        self.asked.lock().unwrap().push(asked);
        Ok(self.scratch.clone())
    }
}

const RENDERING: KitProofs = KitProofs {
    rendering: &["17"],
    techniques: &[],
};
const TABLE: KitProofs = KitProofs {
    rendering: &[],
    techniques: &[
        ProvenTechnique {
            syntax: Syntax::Number,
            place: TextKind::Body,
            technique: Technique::EmptyComment,
            lines: &["16", "17"],
        },
        ProvenTechnique {
            syntax: Syntax::Number,
            place: TextKind::Title,
            technique: Technique::InlineCode,
            lines: &["17"],
        },
        ProvenTechnique {
            syntax: Syntax::QuickAction,
            place: TextKind::Body,
            technique: Technique::Backslash,
            lines: &["17"],
        },
    ],
};

fn arguments(scratch: Option<ScratchNamespace>) -> ProbeTechniques {
    ProbeTechniques {
        account: Account {
            id: 1,
            login: "bot".into(),
        },
        version: Some(VERSION.into()),
        replica: Some(RepositoryPath {
            owner: "replicas".into(),
            name: "widgets".into(),
        }),
        scratch,
    }
}

fn scratch(last: Option<ScratchProof>) -> Option<ScratchNamespace> {
    Some(ScratchNamespace {
        namespace: "scratch".into(),
        last,
    })
}

fn shown(shown: &[(Syntax, TextKind, bool)]) -> Shown {
    let shown = shown.iter();
    shown
        .map(|(syntax, place, held)| ((*syntax, *place), *held))
        .collect()
}

/// What each candidate took, in order: the number in a body, in a title, the quick action.
fn picked(probed: &ProbedTechniques) -> Vec<(Technique, TechniqueReason)> {
    let techniques = probed.techniques.iter();
    techniques
        .map(|declared| (declared.technique, declared.reason))
        .collect()
}

fn asked(fake: &Fake) -> Vec<String> {
    std::mem::take(&mut fake.asked.lock().unwrap())
}

#[tokio::test]
async fn a_version_nothing_covers_takes_the_fallbacks_and_asks_the_forge_nothing() {
    use TechniqueReason::UnprovenVersion;
    let fake = Fake::default();
    let probed = probe(&fake, &KitProofs::default(), arguments(None))
        .await
        .unwrap();
    assert_eq!(
        picked(&probed),
        [
            (Technique::InlineCode, UnprovenVersion),
            (Technique::FullwidthSigil, UnprovenVersion),
            (Technique::InlineCode, UnprovenVersion),
        ]
    );
    assert_eq!(probed.scratch, None);
    assert!(asked(&fake).is_empty());
}

/// NEU-16: the endpoint proves bodies alone, titles and quick actions aside.
#[tokio::test]
async fn the_render_endpoint_proves_a_body_technique_on_a_line_that_renders_as_stored() {
    use TechniqueReason::{NoRenderEndpoint, RenderEndpoint, UnprovenVersion};
    let fake = Fake {
        render: Some(shown(&[(Syntax::Number, TextKind::Body, true)])),
        ..Fake::default()
    };
    let probed = probe(&fake, &RENDERING, arguments(None)).await.unwrap();
    assert_eq!(
        picked(&probed),
        [
            (Technique::EmptyComment, RenderEndpoint),
            (Technique::FullwidthSigil, UnprovenVersion),
            (Technique::InlineCode, UnprovenVersion),
        ]
    );
    assert_eq!(asked(&fake), ["render in replicas"]);

    // With no endpoint there, or no replica to ask it in, a body falls back for that.
    let none = Fake::default();
    let unreached = probe(&none, &RENDERING, arguments(None)).await.unwrap();
    let no_replica = ProbeTechniques {
        replica: None,
        ..arguments(None)
    };
    for probed in [
        unreached,
        probe(&none, &RENDERING, no_replica).await.unwrap(),
    ] {
        assert_eq!(
            picked(&probed),
            [
                (Technique::InlineCode, NoRenderEndpoint),
                (Technique::FullwidthSigil, UnprovenVersion),
                (Technique::InlineCode, UnprovenVersion),
            ]
        );
    }
}

/// What the endpoint shows on this very instance goes before what the kit saw on another.
#[tokio::test]
async fn a_technique_the_render_endpoint_shows_failing_is_never_used() {
    let both = KitProofs {
        rendering: RENDERING.rendering,
        techniques: TABLE.techniques,
    };
    let fake = Fake {
        render: Some(shown(&[(Syntax::Number, TextKind::Body, false)])),
        scratch: Ok(shown(&[(Syntax::Number, TextKind::Body, true)])),
        ..Fake::default()
    };
    let probed = probe(&fake, &both, arguments(scratch(None))).await.unwrap();
    assert_eq!(
        picked(&probed)[0],
        (Technique::InlineCode, TechniqueReason::UnprovenVersion)
    );
    assert_eq!(
        asked(&fake),
        ["render in replicas"],
        "and nothing is written to try again"
    );
}

/// NEU-17: titles and quick actions included.
#[tokio::test]
async fn the_table_proves_what_it_lists_and_leaves_the_scratch_namespace_alone() {
    let fake = Fake::default();
    let probed = probe(&fake, &TABLE, arguments(scratch(None)))
        .await
        .unwrap();
    assert_eq!(
        picked(&probed),
        [
            Technique::EmptyComment,
            Technique::InlineCode,
            Technique::Backslash
        ]
        .map(|technique| (technique, TechniqueReason::VersionTable))
    );
    assert_eq!(probed.scratch, None);
    assert!(asked(&fake).is_empty());

    // Its `16` lists one of the three.
    let older = ProbeTechniques {
        version: Some("16.0.0".into()),
        ..arguments(None)
    };
    let probed = probe(&fake, &TABLE, older).await.unwrap();
    assert_eq!(
        picked(&probed),
        [
            (Technique::EmptyComment, TechniqueReason::VersionTable),
            (Technique::FullwidthSigil, TechniqueReason::UnprovenVersion),
            (Technique::InlineCode, TechniqueReason::UnprovenVersion),
        ]
    );
}

/// NEU-19: it covers what nothing else does, and says so when something in it doesn't hold.
#[tokio::test]
async fn the_scratch_namespace_proves_what_held_there() {
    use TechniqueReason::{Scratch, UnprovenVersion};
    let fake = Fake {
        scratch: Ok(shown(&[
            (Syntax::Number, TextKind::Body, true),
            (Syntax::Number, TextKind::Title, true),
            (Syntax::QuickAction, TextKind::Body, false),
        ])),
        ..Fake::default()
    };
    let probed = probe(&fake, &KitProofs::default(), arguments(scratch(None)))
        .await
        .unwrap();
    assert_eq!(
        picked(&probed),
        [
            (Technique::EmptyComment, Scratch),
            (Technique::InlineCode, Scratch),
            (Technique::InlineCode, UnprovenVersion),
        ]
    );
    let proof = probed.scratch.unwrap();
    assert_eq!(proof.version, VERSION);
    assert_eq!(proof.proven.len(), 2);
    assert_eq!(proof.failure, Some(ScratchFailure::Unproven));
    assert_eq!(asked(&fake), ["write in scratch"]);
}

/// The engine keeps the last proof: it is taken as it is, but on another version.
#[tokio::test]
async fn a_proof_that_stands_is_written_again_for_another_version_only() {
    let last = ScratchProof {
        version: VERSION.into(),
        proven: vec![SyntaxPlace {
            syntax: Syntax::Number,
            place: TextKind::Body,
        }],
        failure: Some(ScratchFailure::Unproven),
    };
    let fake = Fake::default();
    let kit = KitProofs::default();
    let probed = probe(&fake, &kit, arguments(scratch(Some(last.clone()))))
        .await
        .unwrap();
    assert_eq!(
        picked(&probed)[0],
        (Technique::EmptyComment, TechniqueReason::Scratch)
    );
    assert_eq!(probed.scratch.as_ref(), Some(&last));
    assert!(asked(&fake).is_empty());

    let upgraded = ProbeTechniques {
        version: Some("18.0.0".into()),
        ..arguments(scratch(Some(last.clone())))
    };
    let probed = probe(&fake, &kit, upgraded).await.unwrap();
    assert_eq!(
        picked(&probed)[0],
        (Technique::InlineCode, TechniqueReason::UnprovenVersion)
    );
    let failed = probed.scratch.unwrap();
    assert_eq!(
        (failed.version.as_str(), failed.failure),
        ("18.0.0", Some(ScratchFailure::NotFound))
    );
    assert_eq!(asked(&fake), ["write in scratch"]);

    // A version that couldn't be read is no other version.
    let unread = ProbeTechniques {
        version: None,
        ..arguments(scratch(Some(last.clone())))
    };
    let probed = probe(&fake, &kit, unread).await.unwrap();
    assert_eq!(probed.scratch, Some(last));
    assert!(asked(&fake).is_empty());
}

fn sample(syntax: Syntax, source: &str, written: &str, evidence: Evidence) -> Sample {
    Sample {
        syntax,
        source: source.into(),
        written: written.into(),
        evidence,
    }
}

fn sheet() -> Sheet {
    Sheet::new(
        TextKind::Body,
        vec![
            sample(Syntax::Number, "#1", "#<!-- -->1", Evidence::Contrast),
            sample(Syntax::Epic, "&1", "`&1`", Evidence::Within("<code")),
        ],
    )
}

#[test]
fn a_sheet_holds_each_sample_and_the_source_text_it_is_told_from() {
    assert_eq!(sheet().text(), "zb00 #<!-- -->1 zb01 #1 zb02 `&1` zb03");
}

#[test]
fn a_sample_holds_where_it_reads_as_the_source_and_links_nothing() {
    let holds = |html: &str| {
        let shown = sheet().read(html);
        [Syntax::Number, Syntax::Epic].map(|syntax| shown[&(syntax, TextKind::Body)])
    };
    let linked = "<a href=\"/1\" class=\"ref\">#1</a>";
    assert_eq!(
        holds(&format!(
            "<p>zb00 #1 zb01 {linked} zb02 <code>&amp;1</code> zb03</p>"
        )),
        [true, true]
    );
    // The comment does nothing there.
    assert_eq!(
        holds(&format!(
            "<p>zb00 {linked} zb01 {linked} zb02 <code>&#38;1</code> zb03</p>"
        )),
        [false, true]
    );
    // Nothing links there at all, so that nothing is told of the comment; nor of a code that
    // isn't one.
    assert_eq!(
        holds("<p>zb00 #1 zb01 #1 zb02 &amp;1 zb03</p>"),
        [false, false]
    );
    // It shows more than the source.
    assert_eq!(
        holds(&format!(
            "zb00 #&lt;!-- --&gt;1 zb01 {linked} zb02 <code>`&1`</code> zb03"
        )),
        [false, false]
    );
    // A page holds the source beside its rendering: neither may be linked, one must read right.
    let source = "zb00 #&lt;!-- --&gt;1 zb01 #1 zb02 `&amp;1` zb03";
    let rendered = format!("zb00 #1 zb01 {linked} zb02 <code class=\"c\">&1</code> zb03");
    assert_eq!(
        holds(&format!("<title>{source}</title>{rendered}")),
        [true, true]
    );
    let relinked = format!("{source}{rendered} zb00 {linked} zb01");
    assert_eq!(holds(&relinked), [false, true]);
    // A page of something else, such as a sign-in form, shows nothing.
    assert_eq!(holds("<form>Sign in</form>"), [false, false]);
    assert!(!sheet().is_on("<form>Sign in</form>"));

    // The title over a body is read apart.
    let title = Sheet::new(
        TextKind::Title,
        vec![sample(
            Syntax::Number,
            "#1",
            "`#1`",
            Evidence::Within("<code"),
        )],
    );
    let page = format!("<h1>{}</h1><p>zb00 <code>#1</code> zb01</p>", title.text());
    assert!(title.is_on(&page));
    assert!(!title.read(&page)[&(Syntax::Number, TextKind::Title)]);
}

/// Bracket forms and sigils of one syntax stand or fall together.
#[test]
fn a_syntax_holds_only_when_every_sample_of_it_does() {
    let escaped = Evidence::Within("<span data-escaped-char");
    let sheet = Sheet::new(
        TextKind::Body,
        vec![
            sample(Syntax::Number, "#1", "\\#1", escaped),
            sample(Syntax::Number, "[issue:1]", "[issue\\:1]", escaped),
        ],
    );
    let sigil = |text: &str| format!("<span data-escaped-char=\"\">{text}</span>");
    let html = format!("zb00 {}1 zb01 [issue{}1] zb02", sigil("#"), sigil(":"));
    let number = (Syntax::Number, TextKind::Body);
    assert!(sheet.read(&html)[&number]);
    let html = format!("zb00 {}1 zb01 [issue:1] zb02", sigil("#"));
    assert!(!sheet.read(&html)[&number]);
}

#[test]
fn compose_takes_a_technique_that_was_proven_and_no_other() {
    let declared = |syntax, technique, reason| DeclaredTechnique {
        syntax,
        place: TextKind::Body,
        technique,
        reason,
    };
    let in_use = InUse::proven(&[
        declared(
            Syntax::Number,
            Technique::EmptyComment,
            TechniqueReason::Scratch,
        ),
        declared(
            Syntax::Pull,
            Technique::EmptyComment,
            TechniqueReason::UnprovenVersion,
        ),
    ]);
    let holds = |syntax, place| in_use.holds(syntax, place, Technique::EmptyComment);
    assert!(holds(Syntax::Number, TextKind::Body));
    assert!(!holds(Syntax::Number, TextKind::Title));
    assert!(!holds(Syntax::Pull, TextKind::Body));
    assert!(!in_use.holds(Syntax::Number, TextKind::Body, Technique::Backslash));
}
