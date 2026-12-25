// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Uploads around a blob handle (PROTO-24): the bytes are the engine's, and a connector
//! names them in the body of a request it never sees whole. It puts a [`BlobBody`] in the
//! request's extensions and leaves the request's own body empty; the engine's transport
//! sends what the [`BlobBody`] says, reading the bytes where it holds them.

use bytes::Bytes;
use http::HeaderValue;

use crate::protocol::Blob;

/// A request's body: a blob, and what the forge's upload endpoint wants around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobBody {
    pub before: Bytes,
    pub blob: Blob,
    pub after: Bytes,
}

impl BlobBody {
    /// A `multipart/form-data` body of one file part, `field`, named `filename`, and the
    /// `Content-Type` header to send with it. The part's type is `content_type`, checked as
    /// [`crate::request::content_type`] does, since it is the source's.
    ///
    /// The boundary is made of the blob's id, which nobody who wrote its bytes can know: they
    /// can't end the part and open another. What would end the file name's quotes or its
    /// header is encoded, as a browser encodes it (GH-4, FJ-2, GL-3).
    pub fn multipart(
        field: &'static str,
        filename: &str,
        content_type: &str,
        blob: Blob,
    ) -> (HeaderValue, BlobBody) {
        let boundary: String = std::iter::once("strait-")
            .chain([blob.id.as_str()])
            .flat_map(str::chars)
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(70)
            .collect();
        let part_type = crate::request::content_type(content_type);
        let part_type = part_type.to_str().unwrap_or("application/octet-stream");
        let filename: String = filename
            .chars()
            .map(|c| match c {
                '"' => "%22".to_string(),
                '\r' => "%0D".to_string(),
                '\n' => "%0A".to_string(),
                c => c.to_string(),
            })
            .collect();
        let before = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; \
             filename=\"{filename}\"\r\nContent-Type: {part_type}\r\n\r\n"
        );
        let after = format!("\r\n--{boundary}--\r\n");
        let header = HeaderValue::from_str(&format!("multipart/form-data; boundary={boundary}"))
            .expect("a boundary is letters, digits and dashes");
        let body = BlobBody {
            before: before.into(),
            blob,
            after: after.into(),
        };
        (header, body)
    }

    /// The whole body's length, in bytes.
    pub fn size(&self) -> u64 {
        self.before.len() as u64 + self.blob.size + self.after.len() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blob() -> Blob {
        Blob {
            id: "5f0c9a".into(),
            size: 10,
        }
    }

    #[test]
    fn a_multipart_body_is_one_file_part_around_the_blob() {
        let (header, body) =
            BlobBody::multipart("attachment", "app.tar.gz", "application/gzip", blob());
        assert_eq!(header, "multipart/form-data; boundary=strait-5f0c9a");
        assert_eq!(
            body.before,
            "--strait-5f0c9a\r\nContent-Disposition: form-data; name=\"attachment\"; \
             filename=\"app.tar.gz\"\r\nContent-Type: application/gzip\r\n\r\n"
        );
        assert_eq!(body.after, "\r\n--strait-5f0c9a--\r\n");
        assert_eq!(body.blob, blob());
        assert_eq!(
            body.size(),
            (body.before.len() + 10 + body.after.len()) as u64
        );
    }

    #[test]
    fn an_untrusted_name_or_type_opens_no_header_and_no_part() {
        let (_, body) = BlobBody::multipart(
            "file",
            "a\"; name=\"b\r\nX-Evil: 1",
            "text/plain\r\nX-Evil: 1",
            blob(),
        );
        let before = String::from_utf8(body.before.to_vec()).unwrap();
        assert!(before.contains("filename=\"a%22; name=%22b%0D%0AX-Evil: 1\"\r\n"));
        assert!(before.contains("Content-Type: application/octet-stream\r\n\r\n"));
        assert_eq!(before.lines().count(), 4, "{before}");
    }
}
