// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The title of an issue or a release cut to the destination's limit, in the unit it counts
//! (FJ-21, GL-23, ENG-48).

use strait_sdk::model::Release;

use super::releases::{published, rendered};
use super::*;

/// The family: three people joined into one emoji, five code points and 18 bytes.
const FAMILY: &str = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
/// `e` and a combining acute accent: one character, two code points and 3 bytes.
const COMBINED: &str = "e\u{301}";
/// The flag of France, two regional indicators: one character, two code points and 8 bytes.
const FLAG: &str = "\u{1f1eb}\u{1f1f7}";

/// A title of `count` times `character`, as the destination gets it with the title its fields
/// line holds, if it has one.
async fn cut(
    destination: &dyn Connector,
    (character, count): (&str, usize),
    limit: TextLimit,
) -> (String, Option<String>) {
    let issue = plain(&character.repeat(count), None);
    let (title, body) = render_for(destination, &issue, Some(limit)).await;
    let whole = body.lines().find_map(|line| line.strip_prefix("Title: "));
    (title, whole.map(str::to_string))
}

/// The same of a release's (#138).
async fn cut_release(
    destination: &dyn Connector,
    (character, count): (&str, usize),
    limit: TextLimit,
) -> (String, Option<String>) {
    let release = Release {
        name: Some(character.repeat(count)),
        ..published()
    };
    let shown = ReleaseFields {
        title_limit: Some(limit),
        ..ReleaseFields::default()
    };
    let (title, body) = rendered(destination, &release, shown).await;
    let whole = body.lines().find_map(|line| line.strip_prefix("Title: "));
    (title, whole.map(str::to_string))
}

/// Forgejo's limit: each is what 255 bytes hold with the ellipsis, which takes 3 of them.
#[tokio::test]
async fn forgejo_gets_a_title_cut_in_bytes_and_whole_on_the_fields_line() {
    for (character, count, kept) in [
        ("a", 256, 252),
        ("\u{e9}", 128, 126),
        ("\u{e9}", 255, 126),
        ("\u{1f600}", 64, 63),
        ("\u{1f600}", 256, 63),
        (COMBINED, 128, 84),
        (FAMILY, 15, 14),
        (FLAG, 32, 31),
    ] {
        let of = (character, count);
        for (title, whole) in [
            cut(&*forgejo(), of, bytes(255)).await,
            cut_release(&*forgejo(), of, bytes(255)).await,
        ] {
            assert_eq!(title, format!("{}…", character.repeat(kept)));
            assert!(title.len() <= 255, "{title}");
            assert_eq!(whole, Some(character.repeat(count)));
        }
    }
}

#[tokio::test]
async fn forgejo_gets_a_title_at_its_limit_whole() {
    for (character, count) in [("a", 255), ("\u{e9}", 127), ("\u{1f600}", 63), (FAMILY, 14)] {
        let (of, kept) = ((character, count), (character.repeat(count), None));
        assert_eq!(cut(&*forgejo(), of, bytes(255)).await, kept);
        assert_eq!(cut_release(&*forgejo(), of, bytes(255)).await, kept);
    }
}

/// GitLab's limit: 255 emoji are 1,020 bytes, and it keeps them.
#[tokio::test]
async fn gitlab_gets_a_title_cut_in_code_points() {
    let (of, kept) = (("\u{1f600}", 255), ("\u{1f600}".repeat(255), None));
    assert_eq!(cut(&*gitlab(), of, points(255)).await, kept);
    assert_eq!(cut_release(&*gitlab(), of, points(255)).await, kept);
    for (character, count, kept) in [
        ("\u{1f600}", 256, 254),
        ("\u{e9}", 256, 254),
        (COMBINED, 128, 127),
        (FAMILY, 52, 50),
    ] {
        let of = (character, count);
        for (title, whole) in [
            cut(&*gitlab(), of, points(255)).await,
            cut_release(&*gitlab(), of, points(255)).await,
        ] {
            assert_eq!(title, format!("{}…", character.repeat(kept)));
            assert_eq!(whole, Some(character.repeat(count)));
        }
    }
}

/// What a reader sees as one character is kept or left out whole, wherever the limit falls.
#[test]
fn a_cut_never_leaves_part_of_a_character() {
    for character in [COMBINED, FAMILY, FLAG, "\u{e9}", "\u{1f600}"] {
        let title = format!("Ship it {}", character.repeat(4));
        for unit in [TextUnit::Bytes, TextUnit::CodePoints] {
            for max in 1..unit.length(&title) {
                let limit = limit(max, unit);
                let cut = cut_title(&title, limit);
                assert!(limit.holds(&cut), "{cut:?} at {max} {unit}");
                let kept = cut.strip_suffix('…').unwrap_or(&cut);
                let characters = kept.strip_prefix("Ship it ").unwrap_or_default();
                let whole = characters.len() / character.len();
                assert!(title.starts_with(kept), "{cut:?}");
                assert_eq!(characters, character.repeat(whole), "at {max} {unit}");
            }
        }
    }
}

#[test]
fn a_title_that_fits_is_not_cut() {
    assert_eq!(cut_title("ééé", points(3)), "ééé");
    assert_eq!(cut_title("ééé", bytes(6)), "ééé");
    assert_eq!(cut_title("éééé", points(3)), "éé…");
    assert_eq!(cut_title("éééé", bytes(7)), "éé…");
}

/// The mention's inline code is composed again after each cut: a limit in bytes ends too.
#[tokio::test]
async fn a_title_cut_in_bytes_never_lays_bare_what_was_neutralised() {
    let issue = plain("Ask @octocat né", None);
    for max in 1..="Ask `@octocat` né".len() as u64 {
        let limit = bytes(max);
        let (title, body) = render_for(&*gitlab(), &issue, Some(limit)).await;
        assert!(limit.holds(&title), "{title:?} at {max}");
        // Wherever some of the login shows, the code around it is closed.
        let mentions = title.contains("@o");
        assert!(!mentions || title.matches('`').count() == 2, "{title:?}");
        let cut = title != "Ask `@octocat` né";
        assert_eq!(body.contains("\nTitle: "), cut, "{body}");
    }
}
