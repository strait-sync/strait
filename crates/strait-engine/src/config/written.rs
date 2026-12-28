// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The forms the file writes its values in: durations, sizes and how long kept tips stay
//! (CLI-4).

use jiff::SignedDuration;
use serde::{Deserialize, Serialize};

pub(super) fn duration<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<SignedDuration, D::Error> {
    parse_duration(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
}

pub(super) fn some_duration<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<SignedDuration>, D::Error> {
    duration(deserializer).map(Some)
}

/// How long kept tips of one kind stay on a replica; `None` keeps none (GIT-16, GIT-17).
/// Written as a duration (`"90d"`), `0` or `false` for none, or `true` for 90 days.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct KeepTips(pub Option<SignedDuration>);

impl KeepTips {
    /// What `true` means, and how long overwritten tips stay by default.
    pub const DEFAULT: SignedDuration = SignedDuration::from_hours(90 * 24);

    pub(super) fn overwritten() -> KeepTips {
        KeepTips(Some(KeepTips::DEFAULT))
    }
}

impl<'de> Deserialize<'de> for KeepTips {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Written {
            Flag(bool),
            Number(i64),
            Text(String),
        }
        let keep = match Written::deserialize(deserializer)? {
            Written::Flag(true) => Some(KeepTips::DEFAULT),
            Written::Flag(false) | Written::Number(0) => None,
            Written::Number(_) => {
                return Err(serde::de::Error::custom(
                    "a duration takes a unit, such as \"90d\"; 0 keeps none",
                ));
            }
            Written::Text(text) => {
                let duration = parse_duration(&text).map_err(serde::de::Error::custom)?;
                (!duration.is_zero()).then_some(duration)
            }
        };
        Ok(KeepTips(keep))
    }
}

/// A duration as the file writes it: a number and a unit, `s`, `m`, `h` or `d`, such as
/// `30s` or `90d`; `0` alone is none (CLI-4).
pub fn parse_duration(text: &str) -> Result<SignedDuration, String> {
    if text == "0" {
        return Ok(SignedDuration::ZERO);
    }
    let invalid =
        || format!("{text:?} isn't a duration such as \"30s\", \"5m\", \"1h\" or \"90d\"");
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .filter(|at| *at > 0)
        .ok_or_else(invalid)?;
    let (number, unit) = text.split_at(split);
    let number: i64 = number.parse().map_err(|_| invalid())?;
    let seconds = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        _ => return Err(invalid()),
    };
    number
        .checked_mul(seconds)
        .map(SignedDuration::from_secs)
        .ok_or_else(invalid)
}

pub(super) fn size<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    parse_size(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
}

/// A size as the file writes it: a number and a binary unit, `B`, `KiB`, `MiB`, `GiB` or
/// `TiB`, such as `500MiB` or `5GiB`; `0` alone is none (CLI-4).
pub fn parse_size(text: &str) -> Result<u64, String> {
    if text == "0" {
        return Ok(0);
    }
    let invalid = || format!("{text:?} isn't a size such as \"500MiB\" or \"5GiB\"");
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .filter(|at| *at > 0)
        .ok_or_else(invalid)?;
    let (number, unit) = text.split_at(split);
    let number: u64 = number.parse().map_err(|_| invalid())?;
    let shift = match unit {
        "B" => 0,
        "KiB" => 10,
        "MiB" => 20,
        "GiB" => 30,
        "TiB" => 40,
        _ => return Err(invalid()),
    };
    number.checked_mul(1 << shift).ok_or_else(invalid)
}
