// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The assets of releases (GH-34, GH-38), which their releases' listing holds.
//!
//! An asset's origin is its `id`: one replaced under the same name is another asset. Its bytes
//! are never read here: [`download`] describes the request the engine sends for them.

use jiff::Timestamp;
use serde::Deserialize;
use strait_sdk::model::{Asset, AssetKind, ObjectKind, Origin};
use strait_sdk::protocol::{BlobRequest, BlobSource, HttpHeader, Outcome};

use crate::client::REST;
use crate::endpoints::Endpoints;
use crate::releases::releases_url;

/// The download of an asset's bytes (GH-38). GitHub answers it with a redirect to signed
/// storage, on another origin, which gets no credential: the engine strips it (PROTO-23).
pub(crate) fn download(
    endpoints: &Endpoints,
    arguments: &BlobSource,
) -> Result<BlobRequest, Outcome> {
    if arguments.origin.kind != ObjectKind::Asset {
        return Err(Outcome::refused(format!(
            "a download of a {}'s bytes",
            arguments.origin.kind
        )));
    }
    let url = releases_url(
        endpoints,
        &arguments.path,
        &["assets", &arguments.origin.key],
    );
    Ok(BlobRequest {
        url: url.to_string(),
        headers: vec![HttpHeader {
            name: "accept".into(),
            value: "application/octet-stream".into(),
        }],
        bucket: REST.0.to_string(),
        anonymous: None,
        name: None,
    })
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RestAsset {
    id: u64,
    name: String,
    label: Option<String>,
    state: String,
    content_type: Option<String>,
    size: u64,
    digest: Option<String>,
    created_at: Timestamp,
}

impl RestAsset {
    /// Whether its bytes are there: one whose upload failed or goes on has none to copy, and
    /// GitHub shows it to nobody. Its upload's end moves its release's update time.
    pub(crate) fn is_uploaded(&self) -> bool {
        self.state == "uploaded"
    }

    pub(crate) fn into_asset(self, instance: &str) -> Asset {
        Asset {
            origin: Origin {
                instance: instance.to_string(),
                kind: ObjectKind::Asset,
                key: self.id.to_string(),
            },
            kind: AssetKind::File,
            name: self.name,
            label: self.label.filter(|label| !label.is_empty()),
            content_type: self.content_type.filter(|value| !value.is_empty()),
            size: Some(self.size),
            digest: self.digest.as_deref().and_then(sha256),
            created_at: self.created_at,
            url: None,
        }
    }
}

/// A digest as the model holds it, the SHA-256 in lowercase hexadecimal: GitHub writes its
/// algorithm before it, and an asset uploaded before it kept digests has none.
fn sha256(digest: &str) -> Option<String> {
    let digits = digest.strip_prefix("sha256:")?;
    (digits.len() == 64 && digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| digits.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_digest_is_its_sha256_in_lowercase_hex() {
        let digits = "26A34E75D326C6E0466DC6680784AB787A509E70BB8B2C7B5C48C2A9C6CEBB30";
        assert_eq!(
            sha256(&format!("sha256:{digits}")),
            Some(digits.to_ascii_lowercase())
        );
        for other in ["", digits, "sha512:26a34e", "sha256:26a34e", "sha256:"] {
            assert_eq!(sha256(other), None, "{other:?}");
        }
    }
}
