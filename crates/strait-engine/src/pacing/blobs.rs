// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The bytes the engine moves from one forge to another (PROTO-24): held in a file with no
//! name while an upload sends them, and named to the connector by a handle alone. The
//! transport sends a request that carries a [`BlobBody`] as what goes before the bytes, the
//! bytes as they are read from the file, and what goes after, never whole in memory.

use std::collections::BTreeMap;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Seek};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use http_body::{Body, Frame, SizeHint};
use strait_sdk::blob::BlobBody;
use strait_sdk::protocol::Blob;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::time::Instant;

/// How much of a file goes in one frame.
const CHUNK: usize = 64 * 1024;

/// The blobs a transport may send, by their handle's id. Clones share them.
#[derive(Clone, Default)]
pub(crate) struct Blobs {
    held: Arc<Mutex<BTreeMap<String, std::fs::File>>>,
}

/// A blob the transport may send for as long as this lives.
pub(crate) struct HeldBlob {
    pub(crate) blob: Blob,
    blobs: Blobs,
}

impl Drop for HeldBlob {
    fn drop(&mut self) {
        self.blobs.held.lock().unwrap().remove(&self.blob.id);
    }
}

impl Blobs {
    /// Holds a file's bytes, `size` of them, under an id nobody who wrote them can know: a
    /// multipart body's boundary is made of it.
    pub(crate) fn hold(&self, file: std::fs::File, size: u64) -> HeldBlob {
        let half = || RandomState::new().hash_one(size);
        let id = format!("{:016x}{:016x}", half(), half());
        self.held.lock().unwrap().insert(id.clone(), file);
        HeldBlob {
            blob: Blob { id, size },
            blobs: self.clone(),
        }
    }

    /// The body `upload` describes, read from its start; none for a blob that isn't held.
    pub(super) fn body(&self, upload: &BlobBody) -> io::Result<Option<Upload>> {
        let file = match self.held.lock().unwrap().get(&upload.blob.id) {
            Some(file) => file.try_clone()?,
            None => return Ok(None),
        };
        (&file).rewind()?;
        Ok(Some(Upload {
            before: upload.before.clone(),
            file: tokio::fs::File::from_std(file),
            left: upload.blob.size,
            after: upload.after.clone(),
            chunk: vec![0; CHUNK],
            progress: Progress::default(),
        }))
    }
}

/// When an upload last went on, which [`Progress::stalled`] watches.
#[derive(Clone)]
pub(super) struct Progress(Arc<Mutex<Instant>>);

impl Default for Progress {
    fn default() -> Self {
        Progress(Arc::new(Mutex::new(Instant::now())))
    }
}

impl Progress {
    fn went_on(&self) {
        *self.0.lock().unwrap() = Instant::now();
    }

    /// Returns once nothing more was asked of the upload for `silence`: neither its bytes by
    /// the connection, nor, once they are all sent, an answer by the forge.
    pub(super) async fn stalled(&self, silence: Duration) {
        loop {
            let last = *self.0.lock().unwrap();
            tokio::time::sleep_until(last + silence).await;
            if *self.0.lock().unwrap() == last {
                return;
            }
        }
    }
}

/// A request's body around a blob, sent as it is read.
pub(super) struct Upload {
    before: Bytes,
    file: tokio::fs::File,
    /// How much of the file is left to send.
    left: u64,
    after: Bytes,
    chunk: Vec<u8>,
    progress: Progress,
}

impl Upload {
    pub(super) fn progress(&self) -> Progress {
        self.progress.clone()
    }
}

impl Body for Upload {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        let this = &mut *self;
        this.progress.went_on();
        if !this.before.is_empty() {
            return Poll::Ready(Some(Ok(Frame::data(std::mem::take(&mut this.before)))));
        }
        if this.left > 0 {
            let wanted = usize::try_from(this.left).map_or(CHUNK, |left| left.min(CHUNK));
            let mut buffer = ReadBuf::new(&mut this.chunk[..wanted]);
            ready!(Pin::new(&mut this.file).poll_read(cx, &mut buffer))?;
            let read = Bytes::copy_from_slice(buffer.filled());
            if read.is_empty() {
                return Poll::Ready(Some(Err(io::ErrorKind::UnexpectedEof.into())));
            }
            this.left -= read.len() as u64;
            return Poll::Ready(Some(Ok(Frame::data(read))));
        }
        if !this.after.is_empty() {
            return Poll::Ready(Some(Ok(Frame::data(std::mem::take(&mut this.after)))));
        }
        Poll::Ready(None)
    }

    fn is_end_stream(&self) -> bool {
        self.before.is_empty() && self.left == 0 && self.after.is_empty()
    }

    /// The exact size, which the request then says: a forge may take no body without it.
    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.before.len() as u64 + self.left + self.after.len() as u64)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, SeekFrom, Write};

    use axum::Router;
    use axum::body::Body as AxumBody;
    use axum::extract::Request as AxumRequest;
    use axum::response::IntoResponse;
    use axum::routing::any;
    use http::{HeaderMap, HeaderValue, Request, StatusCode};
    use sha2::{Digest, Sha256};
    use strait_sdk::protocol::{BlobRequest, HttpHeader, Presentation};
    use strait_sdk::transport::{Bucket, TransportError, send};
    use url::Url;

    use super::*;
    use crate::pacing::Pacing;
    use crate::pacing::backoff::Schedule;
    use crate::pacing::budget::InstanceBudgets;
    use crate::pacing::clock::SystemClock;
    use crate::pacing::transport::{Credential, Downloaded, Token, Transport, http};
    use crate::secret::Secret;

    type Seen = Arc<Mutex<Vec<(String, HeaderMap, Bytes)>>>;

    /// A forge whose `/redirect?<url>` sends elsewhere, whose `/asset` holds [`content`], and
    /// which records what it gets.
    async fn server() -> (Url, Seen) {
        let seen: Seen = Arc::default();
        let recorder = seen.clone();
        let app = Router::new().fallback(any(move |request: AxumRequest| {
            let recorder = recorder.clone();
            async move {
                let (parts, body) = request.into_parts();
                let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                let path = parts.uri.path().to_string();
                recorder
                    .lock()
                    .unwrap()
                    .push((path.clone(), parts.headers, body));
                match path.as_str() {
                    "/redirect" => {
                        let to = parts.uri.query().unwrap_or_default().to_string();
                        (StatusCode::FOUND, [("location", to)]).into_response()
                    }
                    "/asset" => AxumBody::from(content()).into_response(),
                    "/down" => StatusCode::BAD_GATEWAY.into_response(),
                    "/gone" => StatusCode::NOT_FOUND.into_response(),
                    "/throttled" => StatusCode::TOO_MANY_REQUESTS.into_response(),
                    "/later" => (StatusCode::FORBIDDEN, [("retry-after", "60")]).into_response(),
                    _ => StatusCode::CREATED.into_response(),
                }
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, seen)
    }

    /// More than a chunk, and no multiple of one.
    fn content() -> Bytes {
        (0..CHUNK * 2 + 17).map(|at| (at % 251) as u8).collect()
    }

    fn transport(url: &Url) -> (Transport, Pacing) {
        let pacing = Pacing::new(Arc::new(SystemClock));
        let paced = pacing.paced("home", "c", InstanceBudgets::default(), Schedule::default());
        let transport = Transport::new(
            http(),
            Credential {
                origins: vec![url.origin()],
                token: Token::Fixed(Secret::new("tok3n")),
            },
            Presentation::Bearer,
            &["api".to_string()],
            paced,
        );
        (transport, pacing)
    }

    /// What a download of `url` gives, and what it left in the file.
    async fn download(
        transport: &Transport,
        url: Url,
        size: Option<u64>,
    ) -> (Result<Downloaded, TransportError>, Vec<u8>) {
        download_as(transport, url, size, false).await
    }

    /// The same, with no credential where `anonymous` says so.
    async fn download_as(
        transport: &Transport,
        url: Url,
        size: Option<u64>,
        anonymous: bool,
    ) -> (Result<Downloaded, TransportError>, Vec<u8>) {
        let request = BlobRequest {
            url: url.to_string(),
            headers: vec![HttpHeader {
                name: "accept".into(),
                value: "application/octet-stream".into(),
            }],
            bucket: "api".into(),
            anonymous: anonymous.then_some(true),
            name: None,
        };
        let mut kept = tempfile::tempfile().unwrap();
        let mut file = tokio::fs::File::from_std(kept.try_clone().unwrap());
        let downloaded = transport.download(&request, &mut file, size).await;
        drop(file);
        kept.seek(SeekFrom::Start(0)).unwrap();
        let mut held = Vec::new();
        kept.read_to_end(&mut held).unwrap();
        (downloaded.map(Result::unwrap), held)
    }

    /// GH-A12: the storage an asset is redirected to gets the request without the credential.
    #[tokio::test]
    async fn a_download_goes_to_the_storage_without_the_credential() {
        let (url, seen) = server().await;
        let (storage, stored) = server().await;
        let (transport, pacing) = transport(&url);
        let asset = storage.join("asset").unwrap();
        let from = url.join(&format!("redirect?{asset}")).unwrap();

        let (downloaded, held) = download(&transport, from, Some(content().len() as u64)).await;
        let digest = data_encoding::HEXLOWER.encode(&Sha256::digest(content()));
        assert_eq!(
            downloaded.unwrap(),
            Downloaded::Whole {
                size: content().len() as u64,
                sha256: digest,
            }
        );
        assert_eq!(held, content());

        let (_, headers, _) = seen.lock().unwrap()[0].clone();
        assert_eq!(headers["authorization"], "Bearer tok3n");
        assert_eq!(headers["accept"], "application/octet-stream");
        let (_, headers, _) = stored.lock().unwrap()[0].clone();
        assert!(!headers.contains_key("authorization"));
        assert_eq!(headers["accept"], "application/octet-stream");
        assert_eq!(pacing.requests_sent("home", "api"), 1);
    }

    /// GH-37, GH-A12 (part): an attachment's download carries no credential, to the instance's
    /// own origins either, and what its storage answers says nothing of the forge.
    #[tokio::test]
    async fn an_anonymous_download_carries_no_credential_anywhere() {
        let (url, seen) = server().await;
        let (transport, pacing) = transport(&url);
        let origin = url.origin().ascii_serialization();
        for (path, expected) in [
            ("asset", None),
            ("gone", Some(Ok(Downloaded::Refused(StatusCode::NOT_FOUND)))),
            ("throttled", Some(Ok(Downloaded::Throttled))),
            ("down", Some(Err(TransportError::Unavailable))),
        ] {
            let from = url.join(path).unwrap();
            let (downloaded, held) = download_as(&transport, from, None, true).await;
            match expected {
                Some(expected) => assert_eq!(downloaded, expected, "{path}"),
                None => assert_eq!(held, content()),
            }
            assert_eq!(pacing.backoff().until(&origin), None, "{path}");
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 4);
        for (path, headers, _) in &*seen {
            assert!(!headers.contains_key("authorization"), "{path}");
        }
    }

    #[tokio::test]
    async fn a_download_stops_past_the_size_it_was_to_have() {
        let (url, _) = server().await;
        let (transport, _) = transport(&url);
        let (downloaded, held) = download(&transport, url.join("asset").unwrap(), Some(10)).await;
        assert_eq!(downloaded.unwrap(), Downloaded::TooLong);
        assert!(held.len() <= 10);

        let (downloaded, _) = download(&transport, url.join("gone").unwrap(), None).await;
        let refused = Downloaded::Refused(StatusCode::NOT_FOUND);
        assert_eq!(downloaded.unwrap(), refused);
    }

    /// A request asked to come later isn't one refused, whichever status asks (GH-38, ENG-14).
    #[tokio::test]
    async fn a_download_asked_to_come_later_is_throttled() {
        let (url, _) = server().await;
        let (storage, _) = server().await;
        for path in ["throttled", "later"] {
            let (transport, pacing) = transport(&url);
            let to = storage.join(path).unwrap();
            let from = url.join(&format!("redirect?{to}")).unwrap();
            let (downloaded, _) = download(&transport, from, None).await;
            assert_eq!(downloaded.unwrap(), Downloaded::Throttled, "{path}");
            // The storage's own limit, not the forge's.
            let origin = url.origin().ascii_serialization();
            assert_eq!(pacing.backoff().until(&origin), None, "{path}");

            let (downloaded, _) = download(&transport, url.join(path).unwrap(), None).await;
            assert_eq!(downloaded.unwrap(), Downloaded::Throttled, "{path}");
        }
    }

    /// A storage that is down says nothing of the forge that redirected to it: only a
    /// forge's own failure backs its origin off (ENG-13).
    #[tokio::test]
    async fn a_storage_that_is_down_leaves_the_forge_alone() {
        let (url, _) = server().await;
        let (storage, _) = server().await;
        let (transport, pacing) = transport(&url);
        let origin = url.origin().ascii_serialization();

        let down = storage.join("down").unwrap();
        let from = url.join(&format!("redirect?{down}")).unwrap();
        let (downloaded, _) = download(&transport, from, None).await;
        assert_eq!(downloaded, Err(TransportError::Unavailable));
        assert_eq!(pacing.backoff().until(&origin), None);

        let (downloaded, _) = download(&transport, url.join("down").unwrap(), None).await;
        assert_eq!(downloaded, Err(TransportError::Unavailable));
        assert!(pacing.backoff().until(&origin).is_some());
    }

    fn upload(url: &Url, body: BlobBody) -> Request<Bytes> {
        let mut request = Request::post(url.join("upload").unwrap().as_str())
            .body(Bytes::new())
            .unwrap();
        request.extensions_mut().insert(Bucket("api"));
        request.extensions_mut().insert(body);
        request
    }

    #[tokio::test]
    async fn an_upload_sends_the_bytes_it_holds_with_their_length() {
        let (url, seen) = server().await;
        let (transport, _) = transport(&url);
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&content()).unwrap();
        let held = transport.hold(file, content().len() as u64);
        let (content_type, body) = BlobBody::multipart(
            "attachment",
            "app.bin",
            "application/octet-stream",
            held.blob.clone(),
        );
        let service = transport.clone().service();

        // Twice: a body is read from its start each time.
        for sent in 0..2 {
            let mut request = upload(&url, body.clone());
            let headers = request.headers_mut();
            headers.insert("content-type", content_type.clone());
            let response = send(&service, request).await.unwrap();
            assert_eq!(response.status(), StatusCode::CREATED);
            let (_, headers, got) = seen.lock().unwrap()[sent].clone();
            assert_eq!(headers["authorization"], "Bearer tok3n");
            assert_eq!(headers["content-type"], content_type);
            assert_eq!(
                headers["content-length"],
                HeaderValue::from(body.size()),
                "a forge may take no body without its length"
            );
            let whole = [&body.before[..], &content()[..], &body.after[..]].concat();
            assert_eq!(got, whole);
        }

        // Released, it is sent no more.
        drop(held);
        let refused = send(&service, upload(&url, body)).await.unwrap_err();
        assert!(matches!(refused, TransportError::Invalid(_)));
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    /// Two handles never share an id, nor does one follow from the size.
    #[test]
    fn a_handle_cannot_be_guessed() {
        let blobs = Blobs::default();
        let ids: std::collections::BTreeSet<String> = (0..50)
            .map(|_| blobs.hold(tempfile::tempfile().unwrap(), 3).blob.id.clone())
            .collect();
        assert_eq!(ids.len(), 50);
        assert!(ids.iter().all(|id| id.len() == 32));
        assert!(blobs.held.lock().unwrap().is_empty());
    }
}
