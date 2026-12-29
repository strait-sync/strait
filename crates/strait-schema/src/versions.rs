// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The versions this build speaks, as a handshake lists them (PROTO-11, PROTO-30).

use crate::Version;
use crate::control::ControlVersion;
use crate::protocol::{Call, EngineCapabilities, Handshake, SurfaceVersion, SurfaceVersions};

impl SurfaceVersions {
    /// The current version of each surface alone: what a connector built with this crate
    /// speaks.
    pub fn current() -> Self {
        SurfaceVersions {
            model: vec![crate::model::VERSION.into()],
            protocol: vec![crate::protocol::VERSION.into()],
        }
    }
}

impl Handshake {
    /// What the engine built with this crate opens a connection with. It speaks no major
    /// before the current one: none ever crossed the wire.
    pub fn current() -> Self {
        Handshake {
            versions: SurfaceVersions::current(),
            capabilities: EngineCapabilities { costs: Some(true) },
        }
    }
}

impl Call {
    /// The name of each operation, the JSON-RPC method that calls it. There is no other
    /// (PROTO-26).
    pub const METHODS: [&'static str; 20] = [
        "handshake",
        "probe",
        "probe_techniques",
        "detect",
        "estimate",
        "list",
        "keys",
        "actors",
        "cursor_now",
        "read",
        "carriers",
        "find",
        "write",
        "blob_source",
        "blob_upload",
        "derive_path",
        "git_remote",
        "parse",
        "compose",
        "url_of",
    ];
}

impl From<Version> for SurfaceVersion {
    fn from(version: Version) -> Self {
        SurfaceVersion {
            major: version.major,
            minor: version.minor,
            patch: Some(version.patch).filter(|patch| *patch != 0),
        }
    }
}

impl From<Version> for ControlVersion {
    fn from(version: Version) -> Self {
        ControlVersion {
            major: version.major,
            minor: version.minor,
            patch: Some(version.patch).filter(|patch| *patch != 0),
        }
    }
}

impl From<&SurfaceVersion> for Version {
    fn from(line: &SurfaceVersion) -> Self {
        Version {
            major: line.major,
            minor: line.minor,
            patch: line.patch.unwrap_or(0),
        }
    }
}

impl From<&ControlVersion> for Version {
    fn from(line: &ControlVersion) -> Self {
        Version {
            major: line.major,
            minor: line.minor,
            patch: line.patch.unwrap_or(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_operations_are_those_the_schema_calls() {
        let bundle: serde_json::Value = serde_json::from_str(crate::BUNDLE).unwrap();
        for union in ["Call", "CallAnswer"] {
            let variants = bundle["$defs"][union]["oneOf"].as_array().unwrap();
            let tags: Vec<_> = variants
                .iter()
                .map(|variant| variant["properties"]["tag"]["const"].as_str().unwrap())
                .collect();
            assert_eq!(tags, Call::METHODS, "{union}");
        }
    }
}
