// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reactions: the rollup GitHub's REST API answers on an issue or a comment, as counts per
//! emoji key (GH-32). GitHub names each of its reactions by a shortcode, mapped here to its
//! Unicode sequence; the key then drops U+FE0F, so `heart` is `❤` (ADR 0004).

use serde::Deserialize;
use strait_sdk::emoji;
use strait_sdk::model::Reaction;

/// The rollup, with only the counts the model reads.
#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct RestReactions {
    #[serde(rename = "+1", default)]
    thumbs_up: u64,
    #[serde(rename = "-1", default)]
    thumbs_down: u64,
    #[serde(default)]
    laugh: u64,
    #[serde(default)]
    hooray: u64,
    #[serde(default)]
    confused: u64,
    #[serde(default)]
    heart: u64,
    #[serde(default)]
    rocket: u64,
    #[serde(default)]
    eyes: u64,
}

impl RestReactions {
    /// Each reaction with at least one count, in the order GitHub shows them (GH-32).
    pub(crate) fn counts(&self) -> Vec<Reaction> {
        [
            ("👍", self.thumbs_up),
            ("👎", self.thumbs_down),
            ("😄", self.laugh),
            ("🎉", self.hooray),
            ("😕", self.confused),
            ("\u{2764}\u{FE0F}", self.heart),
            ("🚀", self.rocket),
            ("👀", self.eyes),
        ]
        .into_iter()
        .filter_map(|(sequence, count)| {
            Some(Reaction {
                emoji: emoji::key(sequence),
                count: count.try_into().ok()?,
            })
        })
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(json: &str) -> Vec<(String, u64)> {
        serde_json::from_str::<RestReactions>(json)
            .unwrap()
            .counts()
            .into_iter()
            .map(|reaction| (reaction.emoji, reaction.count.get()))
            .collect()
    }

    #[test]
    fn shortcodes_map_to_keys_in_githubs_order_and_none_is_no_reaction() {
        let rollup = r#"{"url": "https://api.github.com/x", "total_count": 6, "+1": 3, "-1": 0,
            "laugh": 0, "hooray": 1, "confused": 0, "heart": 2, "rocket": 0, "eyes": 0}"#;
        assert_eq!(
            counts(rollup),
            [
                ("👍".to_string(), 3),
                ("🎉".to_string(), 1),
                ("\u{2764}".to_string(), 2)
            ]
        );
        assert!(counts(r#"{"total_count": 0}"#).is_empty());
    }
}
