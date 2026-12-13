// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Emoji keys, as reactions are counted by (ADR 0004, GH-32): the Unicode emoji sequence
//! with the variation selector U+FE0F removed, so that `❤️` and `❤` are one key. Skin-tone
//! variants stay keys of their own: folding them into the base emoji would be an
//! approximation, and approximations belong at the destination edge. A connector maps its
//! forge's shortcodes to the sequence before taking its key.

/// The variation selector that asks for the emoji presentation.
const EMOJI_PRESENTATION: char = '\u{FE0F}';

/// The key of an emoji sequence.
pub fn key(sequence: &str) -> String {
    sequence
        .chars()
        .filter(|c| *c != EMOJI_PRESENTATION)
        .collect()
}

/// The key of a custom emoji, by its name on its forge (ADR 0004).
pub fn custom(name: &str) -> String {
    format!("custom:{name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_emoji_presentation_selector_is_removed() {
        assert_eq!(key("\u{2764}\u{FE0F}"), "\u{2764}");
        assert_eq!(key("\u{2764}"), "\u{2764}");
        // Inside a sequence too: the rainbow flag.
        assert_eq!(
            key("\u{1F3F3}\u{FE0F}\u{200D}\u{1F308}"),
            "\u{1F3F3}\u{200D}\u{1F308}"
        );
    }

    #[test]
    fn skin_tones_stay_apart() {
        let medium = key("\u{1F44D}\u{1F3FD}");
        assert_eq!(medium, "👍🏽");
        assert_ne!(medium, key("👍"));
        assert_ne!(medium, key("\u{1F44D}\u{1F3FF}"));
    }

    #[test]
    fn a_custom_emoji_is_keyed_by_its_name() {
        assert_eq!(custom("partyparrot"), "custom:partyparrot");
    }
}
