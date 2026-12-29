// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The facts of GitHub the connector relies on, for the conformance kit to check (KIT-3). GitHub
//! is a source alone: what the kit pins of it is in the operations' own results (KIT-C2, KIT-C4,
//! KIT-C13, KIT-C25), and there is no release line to name.

use strait_sdk::pins::{Pins, Routes};

/// The words of the paths the connector's requests have.
const WORDS: [&str; 16] = [
    "assets",
    "comments",
    "commits",
    "events",
    "graphql",
    "installation",
    "issues",
    "labels",
    "milestones",
    "releases",
    "repos",
    "repositories",
    "search",
    "user",
    "user-attachments",
    "users",
];

/// What the connector pins.
pub fn pins() -> Pins {
    Pins {
        routes: Routes::Words(&WORDS),
        ..Pins::default()
    }
}
