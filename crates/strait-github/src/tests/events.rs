// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Repository events, reported against the cursor's marks (GH-12, GH-A4).

use strait_sdk::protocol::{Known, RepositoryEvent, RepositoryEventKind};

use super::*;

fn event(repository: &str, kind: RepositoryEventKind) -> RepositoryEvent {
    RepositoryEvent {
        repository: repository.into(),
        kind,
    }
}

/// GH-A4 (part): created, renamed, archived, narrowed and vanished repositories are each
/// reported as their event; a first sweep has nothing to report them against, and the
/// cursor keeps no name.
#[tokio::test]
async fn each_repository_event_is_reported_against_the_cursor() {
    // widgets (4242) is public at first.
    let public = PAGE_1.replace("\"visibility\": \"PRIVATE\"", "\"visibility\": \"PUBLIC\"");
    assert_ne!(public, PAGE_1);
    let replay = Replay::new([ok(&public), ok(PAGE_2), collections()]);
    let github = connector(&replay, "https://github.com");
    let first = github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap();
    assert_eq!(first.events, []);

    // widgets is renamed, archived and made private, a narrowing; gadgets (4343) is gone,
    // and 4444 is new.
    let page_1 = PAGE_1
        .replace("\"name\": \"widgets\"", "\"name\": \"sprockets\"")
        .replace("\"isArchived\": false", "\"isArchived\": true");
    let page_2 = PAGE_2.replace("4343", "4444");
    let listed = collections_of(&[(4242, &["2024-03-04T05:06:08Z"]), (4444, &[])]);
    let replay = Replay::new([ok(&page_1), ok(&page_2), ok(&listed)]);
    let github = connector(&replay, "https://github.com");
    let second = github
        .detect(&org("acme"), Some(&first.cursor), &Known::default())
        .await
        .unwrap();
    let mut events = second.events.clone();
    events.sort_by(|a, b| (&a.repository, a.kind).cmp(&(&b.repository, b.kind)));
    assert_eq!(
        events,
        [
            event("4242", RepositoryEventKind::Renamed),
            event("4242", RepositoryEventKind::Archived),
            event("4242", RepositoryEventKind::VisibilityChanged),
            event("4343", RepositoryEventKind::Vanished),
            event("4444", RepositoryEventKind::Created),
        ]
    );
    for text in ["widgets", "sprockets"] {
        assert!(!second.cursor.0.contains(text), "{}", second.cursor.0);
    }

    // Nothing since: no event; unarchived again, one.
    let replay = Replay::new([ok(&page_1), ok(&page_2), ok(&listed)]);
    let github = connector(&replay, "https://github.com");
    let third = github
        .detect(&org("acme"), Some(&second.cursor), &Known::default())
        .await
        .unwrap();
    assert_eq!(third.events, []);
    let unarchived = page_1.replace("\"isArchived\": true", "\"isArchived\": false");
    let replay = Replay::new([ok(&unarchived), ok(&page_2), ok(&listed)]);
    let github = connector(&replay, "https://github.com");
    let fourth = github
        .detect(&org("acme"), Some(&third.cursor), &Known::default())
        .await
        .unwrap();
    assert_eq!(
        fourth.events,
        [event("4242", RepositoryEventKind::Unarchived)]
    );
}

/// A cursor written before each repository's standing was kept reports no rename,
/// archiving or visibility change, having nothing to compare against, and no creation of
/// a repository it knows.
#[tokio::test]
async fn a_cursor_from_before_standing_was_kept_reports_no_change_of_it() {
    let old =
        r#"{"version":1,"repositories":{"4242":{"pushed_at":null},"4343":{"pushed_at":null}}}"#;
    let renamed = PAGE_1
        .replace("\"name\": \"widgets\"", "\"name\": \"sprockets\"")
        .replace("\"isArchived\": false", "\"isArchived\": true");
    let replay = Replay::new([ok(&renamed), ok(PAGE_2), collections()]);
    let github = connector(&replay, "https://github.com");
    let detection = github
        .detect(&org("acme"), Some(&Cursor(old.into())), &Known::default())
        .await
        .unwrap();
    assert_eq!(detection.events, []);
}

/// GH-12: a cursor of a namespace that held no repository, written before the window start
/// was kept, is no first sweep: what the namespace holds now was created since.
#[tokio::test]
async fn an_old_cursor_of_an_empty_namespace_reports_what_was_created_since() {
    let old = r#"{"version":1,"repositories":{}}"#;
    let replay = Replay::new([ok(PAGE_1), ok(PAGE_2), collections()]);
    let github = connector(&replay, "https://github.com");
    let detection = github
        .detect(&org("acme"), Some(&Cursor(old.into())), &Known::default())
        .await
        .unwrap();
    let mut events = detection.events;
    events.sort_by(|a, b| a.repository.cmp(&b.repository));
    assert_eq!(
        events,
        [
            event("4242", RepositoryEventKind::Created),
            event("4343", RepositoryEventKind::Created),
        ]
    );
}
