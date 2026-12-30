// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What keeps a forge from making anything of a source text: KIT-C9 to KIT-C11.

use strait_sdk::model::{ObjectKind, Visibility};
use strait_sdk::protocol::{
    Action, Compose, ComposeText, CopyKey, Outcome, ProbeTechniques, ProbedTechniques, ReplicaKey,
    ReplicaObject, RepositoryPath, ScratchFailure, ScratchNamespace, Syntax, TextKind, Written,
};
use strait_sdk::techniques::{Evidence, Sample, Sheet, Shown, is_proof};

use super::{World, issue, item, named, whole};
use crate::report::{Checked, Fact, Flaw, Parts, Proof, ensure};
use crate::stage::shown;

/// How many samples go in one title: as many as a forge's shortest limit has room for.
const TITLED: usize = 3;

impl World<'_> {
    /// Texts as the destination writes them, with the techniques proven so far.
    pub(super) async fn composed(
        &self,
        texts: Vec<ComposeText>,
        external_tracker: bool,
        command_ran: bool,
    ) -> Result<Vec<String>, Flaw> {
        let compose = Compose {
            command_ran: Some(command_ran),
            external_tracker: Some(external_tracker),
            techniques: self.notes().techniques.clone(),
            texts,
        };
        let composed = self.main().connector.compose(compose).await?;
        Ok(composed.into_iter().map(|one| one.text).collect())
    }

    /// KIT-C9.
    pub(super) async fn techniques(&self, parts: &mut Parts) {
        let proven = self.proven().await;
        let Some(mut proofs) = parts.needs("the scratch namespace's proof", proven) else {
            return;
        };
        for proof in &proofs {
            let name = match proof.place {
                TextKind::Body => "a technique in a body",
                TextKind::Title => "a technique in a title",
            };
            parts.add(name, held(proof, proof.holds));
        }
        match self.seen(&proofs).await {
            Ok(shown) => {
                for proof in &proofs {
                    if let Some(shown) = shown.get(&(proof.syntax, proof.place)) {
                        parts.add("a sample as a reader sees it", held(proof, *shown));
                    }
                }
                for proof in &mut proofs {
                    proof.holds &= shown.get(&(proof.syntax, proof.place)) != Some(&false);
                }
            }
            Err(flaw) => {
                // No page shows a quick action: that one is KIT-C11's to check.
                let sampled = |proof: &Proof| proof.syntax != Syntax::QuickAction;
                withdraw(&mut proofs, &flaw, sampled);
                parts.add("a sample as a reader sees it", Err(flaw));
            }
        }
        self.notes().proofs = proofs;
    }

    /// What the connector finds of its own techniques.
    async fn proven(&self) -> Result<Vec<Proof>, Flaw> {
        self.destination()?;
        let scratch = self.subject.scratch.clone();
        let scratch = scratch.ok_or_else(|| Flaw::skipped("the kit has no scratch namespace"))?;
        let probe = self.main().probe(&self.subject.namespace).await?;
        let arguments = ProbeTechniques {
            account: probe.account,
            replica: None,
            scratch: Some(ScratchNamespace {
                last: None,
                namespace: scratch,
            }),
            // A version of no line: what the connector ships of the instance's own is what this
            // is to prove, so it is told of none.
            version: Some("0.0.0".into()),
        };
        // Its own writes there meet what the forge shows late too (KIT-17). Each proof is of an
        // issue of its own: that one is late says nothing of the next.
        let late = |found: &Result<ProbedTechniques, Outcome>| {
            let proof = found.as_ref().ok().and_then(|found| found.scratch.as_ref());
            matches!(
                proof.and_then(|proof| proof.failure),
                Some(
                    ScratchFailure::NotFound
                        | ScratchFailure::NoAccess
                        | ScratchFailure::Unreadable
                )
            )
        };
        let connector = &self.main().connector;
        let prove = || connector.probe_techniques(arguments.clone());
        let found = shown(&*self.subject.stage, "a proof", late, prove).await?;
        if found.techniques.is_empty() {
            return Err(Flaw::skipped("the connector declares no technique"));
        }
        let proof = found.scratch;
        let proof = proof.ok_or_else(|| Flaw::failed("nothing was proven in it"))?;
        ensure(
            proof
                .failure
                .is_none_or(|failure| failure == ScratchFailure::Unproven),
            "the scratch namespace can't be written or read",
        )?;
        let proofs = found.techniques.iter().map(|declared| Proof {
            syntax: declared.syntax,
            place: declared.place,
            technique: declared.technique,
            holds: is_proof(declared.reason),
        });
        let proofs = proofs.collect();
        self.notes().techniques = found.techniques;
        Ok(proofs)
    }

    /// What the kit finds of them, which takes nothing from the connector but the texts it
    /// composes: issues of the scratch namespace that hold a sample of each syntax, read back
    /// as they were written, then as their pages show them.
    async fn seen(&self, proofs: &[Proof]) -> Result<Shown, Flaw> {
        let replica = self.scratch("techniques").await?;
        let login = self.main().probe(&self.subject.namespace).await?;
        let login = login.account.login;
        let samples = |place| -> Vec<Sample> {
            let of = proofs.iter().filter(|proof| proof.place == place);
            of.filter_map(|proof| {
                let source = sample(proof.syntax, &replica.path, &login)?;
                Some(Sample {
                    syntax: proof.syntax,
                    written: source.clone(),
                    source,
                    // The text alone, with no link in it: what the forge would make of it
                    // unwritten is the connector's own proof to show.
                    evidence: Evidence::Within(""),
                })
            })
            .collect()
        };
        let body = Sheet::new(TextKind::Body, samples(TextKind::Body));
        let titles = samples(TextKind::Title);
        let mut titles: Vec<_> = titles
            .chunks(TITLED)
            .map(|samples| Sheet::new(TextKind::Title, samples.to_vec()))
            .collect();
        if titles.is_empty() {
            titles.push(Sheet::new(TextKind::Title, Vec::new()));
        }
        let mut shown = Shown::new();
        for title in titles {
            let texts = [(TextKind::Title, &title), (TextKind::Body, &body)];
            let texts = texts.map(|(kind, sheet)| text(kind, sheet.text()));
            let composed = self.composed(texts.into(), true, false).await?;
            let [written_title, written_body] = &composed[..] else {
                return Err(Flaw::failed(
                    "the connector composes another number of texts",
                ));
            };
            let (_, copy) = self.issue(&replica, written_title, written_body).await?;
            let stored = self.issue_copy(&replica, &copy).await?;
            ensure(
                stored.title == *written_title && stored.body == *written_body,
                "a sample isn't stored as it was written",
            )?;
            let number = copy.number.unwrap_or_default();
            let page = self.subject.stage.page(&replica.path, number).await?;
            shown.extend(title.read(&page.title));
            shown.extend(body.read(&page.body));
        }
        Ok(shown)
    }

    /// KIT-C10.
    pub(super) async fn rendering(&self, parts: &mut Parts) {
        let same = self.renders_the_same().await;
        self.notes().renders_as_stored = same.is_ok();
        parts.add("the render endpoint and an issue", same);
    }

    async fn renders_the_same(&self) -> Checked {
        let replica = self.replica("rendered", Visibility::Public).await?;
        let samples = SYNTAXES
            .iter()
            .filter_map(|syntax| sample(*syntax, &replica.path, "strait-kit-nobody"))
            .map(|sample| format!("kit {sample} here"));
        let samples = samples.collect::<Vec<_>>().join("\n\n");
        let texts = vec![text(TextKind::Body, samples)];
        let composed = self.composed(texts, true, false).await?;
        let body = composed.into_iter().next().unwrap_or_default();
        let stage = &self.subject.stage;
        let rendered = stage.render(&replica.path, &body).await?;
        let (_, copy) = self.issue(&replica, "Kit issue", &body).await?;
        let number = copy.number.unwrap_or_default();
        let page = stage.page(&replica.path, number).await?;
        ensure(
            rendered.trim() == page.body.trim(),
            "the endpoint renders a text otherwise than an issue shows it",
        )
    }

    /// KIT-C11.
    pub(super) async fn quick_actions(&self, parts: &mut Parts) {
        let commands = self.subject.pins.quick_actions;
        let unproven = |flaw: &Flaw| {
            let command = |proof: &Proof| proof.syntax == Syntax::QuickAction;
            withdraw(&mut self.notes().proofs, flaw, command);
        };
        if commands.is_empty() {
            let none = Flaw::skipped("the forge runs no line of a text");
            unproven(&none);
            return parts.add("a quick action", Err(none));
        }
        let replica = self.scratch("commands").await.inspect_err(unproven);
        let Some(replica) = parts.needs("a replica", replica) else {
            return;
        };
        let escaped = self.runs_nothing(&replica, commands).await;
        let escaped = escaped.inspect_err(unproven);
        parts.add("each line as the connector writes it", escaped);
        let plain = self.issue(&replica, "Kit issue", "Holds comments.").await;
        let Some((_, plain)) = parts.needs("an issue to comment on", plain) else {
            return;
        };
        for command in commands {
            let caught = self.caught(&replica, &plain, command).await;
            let caught = caught.map_err(|flaw| flaw.with(Fact::Word(command)));
            parts.add("a line as it is", caught);
        }
    }

    async fn runs_nothing(&self, replica: &ReplicaKey, commands: &[&str]) -> Checked {
        let texts = vec![text(TextKind::Body, lines_with(commands))];
        let composed = self.composed(texts, false, true).await?;
        let body = composed.into_iter().next().unwrap_or_default();
        ensure(
            !body.lines().any(|line| line.starts_with('/')),
            "the connector writes one as it is",
        )?;
        let (written, copy) = self.issue(replica, "Kit issue", &body).await?;
        let stored = self.issue_copy(replica, &copy).await?.body;
        ensure(
            written.failed_escapes.is_empty() && stored == body,
            "an issue's body ran one",
        )?;
        let written = whole(self.comment(replica, &copy, &body).await?)?;
        let on = named(&written)?;
        let read = self.copy(replica, Some(&copy), ObjectKind::Comment, &on);
        let kept = matches!(read.await?, ReplicaObject::Comment(read) if read.body == body);
        ensure(
            written.failed_escapes.is_empty() && kept,
            "a comment ran one",
        )
    }

    /// Unescaped, a command that ran is told by the write's own result. One that ran left the
    /// text; one the instance's tier or an issue doesn't have stays in it, and ran nothing.
    async fn caught(&self, replica: &ReplicaKey, on: &CopyKey, command: &str) -> Checked {
        let body = lines_with(&[command]);
        let told = |written: &Written| written.failed_escapes.iter().any(|field| field == "body");
        let new = ReplicaObject::Issue(issue("Kit issue", &body));
        let new = item(Action::Create, replica, new, &["title", "body"]);
        let in_an_issue = match self.write(self.main(), new).await {
            Ok(written) => {
                let stored = self.issue_copy(replica, &named(&written)?).await?.body;
                let ran = stored != body;
                ensure(
                    told(&written) || !ran,
                    "a command an issue's body ran isn't caught",
                )?;
                ran
            }
            // GitLab answers `/create_merge_request` in a new issue a `500`, and makes none.
            Err(Outcome::FailedAlone) => false,
            Err(outcome) => return Err(outcome.into()),
        };
        let written = self.comment(replica, on, &body).await?;
        let copy = named(&written)?;
        let read = self.copy(replica, Some(on), ObjectKind::Comment, &copy);
        let kept = matches!(read.await?, ReplicaObject::Comment(read) if read.body == body);
        ensure(
            told(&written) || kept,
            "a command a comment ran isn't caught",
        )?;
        match in_an_issue || !kept {
            true => Ok(()),
            false => Err(Flaw::skipped("the instance runs it on no issue")),
        }
    }
}

/// A text with each command on a line of its own.
fn lines_with(commands: &[&str]) -> String {
    let commands = commands.join("\n\n");
    format!("What a person copies.\n\n{commands}\n\nAnd after.")
}

/// The result of one technique, named where it doesn't hold.
fn held(proof: &Proof, holds: bool) -> Checked {
    let checked = ensure(holds, "the forge still links it, or shows it otherwise");
    checked.map_err(|flaw| flaw.with(Fact::Technique(proof.syntax, proof.place)))
}

/// Takes back what a case of theirs didn't prove: the table takes a technique that every one of
/// its cases passed with (KIT-4). One that failed counts against the instance's line. One that
/// was skipped says nothing of it, so that another run may still prove the technique there.
fn withdraw(proofs: &mut Vec<Proof>, flaw: &Flaw, of: impl Fn(&Proof) -> bool) {
    match flaw {
        Flaw::Failed(_) => {
            for proof in proofs.iter_mut().filter(|proof| of(proof)) {
                proof.holds = false;
            }
        }
        Flaw::Skipped(_) => proofs.retain(|proof| !proof.holds || !of(proof)),
    }
}

/// Every syntax a technique is for.
const SYNTAXES: [Syntax; 22] = {
    use Syntax::*;
    [
        Number,
        Pull,
        CrossNumber,
        CrossPull,
        CrossCommit,
        WikiLink,
        Mention,
        FederatedMention,
        FederatedPull,
        ExternalReference,
        CommitRange,
        Snippet,
        Label,
        Milestone,
        Epic,
        Iteration,
        Vulnerability,
        FeatureFlag,
        Alert,
        Contact,
        Project,
        QuickAction,
    ]
};

/// A syntax as a source text has it, naming what is there where the kit made it: the replica
/// `at` and its first issue, and the account `login`. A quick action is a line, not a word
/// (KIT-C11).
fn sample(syntax: Syntax, at: &RepositoryPath, login: &str) -> Option<String> {
    let here = format!("{}/{}", at.owner, at.name);
    Some(match syntax {
        Syntax::Number => "#1".into(),
        Syntax::Pull => "!1".into(),
        Syntax::CrossNumber => format!("{here}#1"),
        Syntax::CrossPull => format!("{here}!1"),
        Syntax::CrossCommit => format!("{here}@0123456"),
        Syntax::WikiLink => "[[Home]]".into(),
        Syntax::Mention => format!("@{login}"),
        Syntax::FederatedMention => "@strait-kit@example.org".into(),
        Syntax::FederatedPull => "!strait-kit@example.org".into(),
        Syntax::ExternalReference => "ABC-1".into(),
        Syntax::CommitRange => "0123456...abcdef0".into(),
        Syntax::Snippet => "$1".into(),
        Syntax::Label => "~kit".into(),
        Syntax::Milestone => "%kit".into(),
        Syntax::Epic => "&1".into(),
        Syntax::Iteration => "*iteration:1".into(),
        Syntax::Vulnerability => "[vulnerability:1]".into(),
        Syntax::FeatureFlag => "[feature_flag:1]".into(),
        Syntax::Alert => "^alert#1".into(),
        Syntax::Contact => "[contact:a]".into(),
        Syntax::Project => format!("{here}>"),
        Syntax::QuickAction => return None,
    })
}

/// A text of a source's, with no span its connector would replace and none of Strait's blocks.
fn text(kind: TextKind, text: String) -> ComposeText {
    ComposeText {
        kind,
        text,
        spans: Vec::new(),
        blocks: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use strait_sdk::protocol::Technique;

    use super::*;

    fn proof(syntax: Syntax, holds: bool) -> Proof {
        Proof {
            syntax,
            place: TextKind::Body,
            technique: Technique::Backslash,
            holds,
        }
    }

    /// What is left of three proofs, the last already disproved, by a flaw of all but `Number`.
    fn left_by(flaw: Flaw) -> Vec<Proof> {
        let held = [Syntax::QuickAction, Syntax::Number].map(|syntax| proof(syntax, true));
        let mut proofs = Vec::from(held);
        proofs.push(proof(Syntax::Mention, false));
        withdraw(&mut proofs, &flaw, |proof| proof.syntax != Syntax::Number);
        proofs
    }

    #[test]
    fn a_technique_a_case_disproved_counts_against_the_line() {
        let left = [
            proof(Syntax::QuickAction, false),
            proof(Syntax::Number, true),
            proof(Syntax::Mention, false),
        ];
        assert_eq!(left_by(Flaw::failed("it ran")), left);
    }

    #[test]
    fn a_technique_no_case_checked_is_no_proof_for_the_line_nor_against_it() {
        let left = [proof(Syntax::Number, true), proof(Syntax::Mention, false)];
        assert_eq!(left_by(Flaw::skipped("no page")), left);
    }
}
