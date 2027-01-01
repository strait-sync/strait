// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A copy's header written again alone (ENG-55): it must read as a whole new render would.

use strait_sdk::model::Release;
use strait_sdk::protocol::Outcome;

use super::*;
use crate::store::{Named, People};

fn named(actor: &Actor) -> Named {
    Named::from(actor)
}

fn people(issue: &Issue) -> People {
    People {
        author: named(&issue.author),
        assignees: issue.assignees.iter().map(named).collect(),
        closed_by: issue.closed_by.as_ref().map(named),
    }
}

/// The page of issue 3 of the repository `name`.
async fn page(name: &str) -> Url {
    let repository = RepositoryPath {
        owner: "acme".into(),
        name: name.into(),
    };
    let path = ObjectPath::Issue {
        repository,
        number: 3,
    };
    github().url_of(&path).await.unwrap()
}

/// `body` with its header written again on `destination`, for an object credited to `people`.
async fn again(
    destination: &dyn Connector,
    body: &str,
    (origin, people, closed): (&Origin, &People, bool),
    (url, former_name): (&Url, Option<&str>),
) -> Option<String> {
    let source = Source {
        forge: "GitHub",
        url,
    };
    let header = Header {
        origin,
        people,
        source,
        closed,
        former_name,
    };
    let written = header_again(body, &header, async |text| {
        let composed = destination
            .compose(Compose {
                texts: vec![text],
                external_tracker: None,
                command_ran: None,
                techniques: Vec::new(),
            })
            .await?;
        Ok::<_, Outcome>(composed.into_iter().next().unwrap())
    });
    written.await.unwrap().map(|composed| composed.text)
}

/// Every shape of the lines that name someone, before the text a user wrote.
fn shapes() -> Vec<Issue> {
    let text = "Thanks @bea on GitHub · see #4\n\nAssigned to bea · Closed by bea on 2020-01-01\n";
    let day = Some("2026-11-30T10:00:00Z".parse().unwrap());
    let bea = || person("bea", 2, ActorKind::User);
    let mut shapes = Vec::new();
    for assignees in 0..3 {
        for (state, closed_by, closed_at) in [
            (IssueState::Open, None, None),
            (IssueState::Closed, Some(bea()), day),
            (IssueState::Closed, Some(bea()), None),
            (IssueState::Closed, None, day),
            (IssueState::Closed, None, None),
        ] {
            for body in [None, Some(text)] {
                let mut issue = plain("Broken", body);
                issue.author = bea();
                issue.assignees = [person("ada", 1, ActorKind::User), bea()]
                    .into_iter()
                    .take(assignees)
                    .collect();
                (issue.state, issue.closed_by, issue.closed_at) =
                    (state, closed_by.clone(), closed_at);
                issue.locked = body.is_some();
                issue.reactions = vec![reaction("👍", 3)];
                shapes.push(issue);
            }
        }
    }
    shapes
}

#[tokio::test]
async fn a_header_written_again_reads_as_a_whole_new_render_does() {
    let becomes = [
        person("beatrix", 2, ActorKind::User),
        person("a-1234567", 2, ActorKind::User),
        person("0123456789abcdef0123", 2, ActorKind::User),
        person("bea[bot]", 2, ActorKind::Bot),
        person("ghost", 2, ActorKind::Ghost),
    ];
    // Opened once: it is on disk.
    let state = State::empty();
    let render =
        async |to: &dyn Connector, issue: &Issue| render_from(&state, to, issue, None).await.1;
    for destination in [forgejo(), gitlab()] {
        for issue in shapes() {
            let before = render(&*destination, &issue).await;
            for actor in &becomes {
                let mut renamed = issue.clone();
                renamed.author = actor.clone();
                for credited in renamed.assignees.iter_mut().chain(&mut renamed.closed_by) {
                    if credited.id == actor.id {
                        *credited = actor.clone();
                    }
                }
                let whole = render(&*destination, &renamed).await;
                let credits = people(&renamed);
                let of = (&issue.origin, &credits, issue.state == IssueState::Closed);
                let written =
                    again(&*destination, &before, of, (&page("widgets").await, None)).await;
                assert_eq!(written.as_deref(), Some(whole.as_str()), "from {before}");
            }
        }
    }
}

/// An issue opened again may still credit who closed it: its header doesn't name them.
#[tokio::test]
async fn an_open_issues_closer_is_on_no_line() {
    let mut issue = plain("Open again", Some("Text."));
    issue.closed_by = Some(person("bea", 2, ActorKind::User));
    let (_, before) = render(&issue, None).await;
    let credits = people(&issue);
    let of = (&issue.origin, &credits, false);
    let written = again(&*forgejo(), &before, of, (&page("widgets").await, None)).await;
    assert_eq!(written, Some(before));
}

/// ADR 0009: the source link of a renamed repository is on the header's line; a link to it in
/// the text needs the whole body rendered again.
#[tokio::test]
async fn a_renamed_repositorys_link_is_written_again_unless_the_text_names_it_too() {
    let named = |text| plain("Broken", Some(text));
    let of = async |issue: &Issue| {
        let (_, before) = render(issue, None).await;
        let credits = people(issue);
        let of = (&issue.origin, &credits, false);
        again(
            &*forgejo(),
            &before,
            of,
            (&page("gadgets").await, Some("acme/Widgets")),
        )
        .await
    };
    let written = of(&named("It breaks.")).await.unwrap();
    assert!(
        written.contains(" · [source](https://github.com/acme/gadgets/issues/3) · "),
        "{written}"
    );
    assert!(!written.contains("acme/widgets"), "{written}");
    assert_eq!(of(&named("See #4.")).await, None);
}

#[tokio::test]
async fn a_body_laid_out_otherwise_is_left_to_a_whole_render() {
    let mut issue = plain("Broken", Some("Text."));
    issue.assignees = vec![person("ada", 1, ActorKind::User)];
    let (_, whole) = render(&issue, None).await;
    let credits = people(&issue);
    let page = page("widgets").await;
    let written = async |body: &str| {
        let of = (&issue.origin, &credits, false);
        again(&*forgejo(), body, of, (&page, None)).await
    };
    assert_eq!(written(&whole).await.as_ref(), Some(&whole));
    for (from, to) in [
        ("strait:attribution", "strait:other"),
        ("<!-- strait origin ", "<!-- strait origin 2 "),
        (" on GitHub · ", " on Another forge · "),
        (" · 2026-11-01", " · yesterday"),
        ("Assigned to ada\n", ""),
        ("<!-- /strait -->", ""),
        ("\n", "\r\n"),
    ] {
        let other = whole.replace(from, to);
        assert_ne!(other, whole);
        assert_eq!(written(&other).await, None, "{other}");
    }
    assert_eq!(written(&deleted_issue_stub(&issue.origin).body).await, None);
    assert_eq!(written("").await, None);
}

/// A comment's header, its collapse after it, and an undated release's.
#[tokio::test]
async fn a_comment_and_a_release_have_their_author_written_again() {
    let mut comment = plain_comment(Some("Fine by @bea."));
    comment.minimized = Some("spam".into());
    let (before, _) = render_comment(&comment).await;
    let author = person("beatrix", 2, ActorKind::User);
    comment.author = author.clone();
    let credits = People {
        author: named(&author),
        assignees: Vec::new(),
        closed_by: None,
    };
    let url = page("widgets").await.join("#issuecomment-1300002").unwrap();
    let of = (&comment.origin, &credits, false);
    let written = again(&*forgejo(), &before, of, (&url, None)).await;
    assert_eq!(written, Some(render_comment(&comment).await.0));

    let mut release: Release = releases::published();
    release.published_at = None;
    // Its full title, which the line below the attribution holds, stays as it is.
    let shown = ReleaseFields {
        title_limit: Some(points(4)),
        prerelease: true,
        labels: true,
    };
    let before = releases::body(&*forgejo(), &release, shown).await;
    release.author = author;
    let tag = "v1.0".to_string();
    let repository = widgets();
    let url = github()
        .url_of(&ObjectPath::Release { repository, tag })
        .await;
    let of = (&release.origin, &credits, false);
    let written = again(&*forgejo(), &before, of, (&url.unwrap(), None)).await;
    assert_eq!(
        written,
        Some(releases::body(&*forgejo(), &release, shown).await)
    );
}
