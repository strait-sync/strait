// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Version negotiation (PROTO-4, PROTO-11): each side lists the majors of a surface it speaks
//! with the highest minor of each, and they settle on the highest version both share.

use std::fmt;

use strait_schema::Version;

/// One of the three versioned surfaces of the schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Model,
    Protocol,
    Control,
}

impl fmt::Display for Surface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Surface::Model => "the model",
            Surface::Protocol => "the protocol",
            Surface::Control => "the control messages",
        })
    }
}

/// The version of each surface a connector and the engine settled on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settled {
    pub model: Version,
    pub protocol: Version,
}

/// A surface settled on an older major than the engine's current one, which the next major
/// ends the support of. Its text is the warning to log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deprecation {
    /// The connector's id.
    pub connector: String,
    pub surface: Surface,
    pub settled: Version,
    pub current: Version,
}

impl fmt::Display for Deprecation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the connector {} speaks version {} of {}, whose support ends with the next major of \
             the engine's: {} is current",
            self.connector,
            shown(self.settled),
            self.surface,
            shown(self.current),
        )
    }
}

/// What two sides settle on for one surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Agreed {
    pub(crate) version: Version,
    /// The newest version `ours` speaks, when the one settled on is of an older major.
    pub(crate) behind: Option<Version>,
}

/// The highest version both sides share, none when they share none.
pub(crate) fn settle(ours: &[Version], theirs: &[Version]) -> Option<Agreed> {
    let shared = ours.iter().flat_map(|our| {
        let same = theirs.iter().filter(|their| line(**their) == line(*our));
        same.map(|their| *their.min(our))
    });
    let version = shared.max()?;
    let current = ours.iter().copied().max();
    Some(Agreed {
        version,
        behind: current.filter(|current| line(*current) != line(version)),
    })
}

/// What two versions of a surface must have in common to be read by the same code: the major,
/// and before 1.0 the minor too, which may break (ADR 0012).
fn line(version: Version) -> (u64, u64) {
    match version.major {
        0 => (0, version.minor),
        major => (major, 0),
    }
}

/// A version as people compare them: the patch counts before 1.0 only.
fn shown(version: Version) -> String {
    match version.major {
        0 => version.to_string(),
        major => format!("{major}.{}", version.minor),
    }
}

/// `versions`, as a sentence names them.
#[cfg(feature = "client")]
pub(crate) fn listed(versions: &[Version]) -> String {
    let mut versions = versions.to_vec();
    versions.sort_unstable();
    let versions: Vec<_> = versions.into_iter().map(shown).collect();
    match &versions[..] {
        [] => "none".to_string(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}
