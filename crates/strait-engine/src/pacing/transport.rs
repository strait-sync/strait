// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The engine's transport: the tower `Service` every connector's requests go through
//! (ADR 0003, PROTO-22).
//!
//! It refuses a request that names no bucket, waits for the origin's backoff and the
//! bucket's budget and counts the request before sending it (ENG-4, ENG-13), sets the
//! User-Agent (CLI-18), and presents the credential only to the instance's origins, never
//! past a redirect to another one (PROTO-23). It never retries and keeps no cache, so a
//! `429` or a `304` reaches the connector as sent: the engine waits instead, for the
//! `Retry-After` of a `429` or of any other answer (ENG-5), and for the backoff of an
//! origin that answered a `5xx`, a `429` or nothing. A `500` on a write backs nothing off by
//! itself: the connector's read right after it tells whose fault it is (PROTO-25). A request
//! that would wait longer than its work has isn't sent (ENG-23). Every response carries a
//! [`Meter`] for the connector's report of its cost.
//!
//! The bytes of a release's assets go through it too, and never through a connector
//! (PROTO-24): [`Transport::download`] writes an answer to a file as it comes, and a request
//! that carries a `BlobBody` is sent with the bytes the engine holds (see [`super::blobs`]).
//!
//! Nothing it logs holds a token, a path or a query.

use std::borrow::Cow;
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use http::header::{AUTHORIZATION, PROXY_AUTHORIZATION};
use http::{HeaderMap, HeaderName, HeaderValue, Request, Response, StatusCode};
use jiff::{SignedDuration, Timestamp};
use sha2::{Digest, Sha256};
use strait_sdk::blob::BlobBody;
use strait_sdk::protocol::{BlobRequest, Presentation};
use strait_sdk::transport::{
    Bucket, Check, Held, HttpService, Meter, Redirected, RefusedBody, ServerErrors, TransportError,
};
use tokio::io::AsyncWriteExt;
use tower::util::BoxCloneSyncService;
use tower::{Service, ServiceExt};
use url::Url;

use crate::USER_AGENT;
use crate::pacing::Paced;
use crate::pacing::backoff::Failure;
use crate::pacing::blobs::{Blobs, HeldBlob};
use crate::pacing::budget::{Charge, Ticket};
use crate::pacing::exchange::{Exchange, NoToken, bearer};
use crate::secret::Secret;

/// A credential bound to the origins it may be presented to.
#[derive(Debug, Clone)]
pub(crate) struct Credential {
    pub(crate) origins: Vec<url::Origin>,
    pub(crate) token: Token,
}

/// Where a credential's token comes from.
#[derive(Debug, Clone)]
pub(crate) enum Token {
    /// The one the configuration names.
    Fixed(Secret),
    /// A GitHub App's installation token, which the engine gets for a JWT.
    Exchanged(Arc<Exchange>),
}

impl Token {
    fn exchange(&self) -> Option<&Exchange> {
        match self {
            Token::Fixed(_) => None,
            Token::Exchanged(exchange) => Some(exchange),
        }
    }
}

/// The header that presents `token` under `presentation`, whose value its `Debug` never
/// shows; `None` for a token that can't go in one.
fn presented(token: &Secret, presentation: &Presentation) -> Option<(HeaderName, HeaderValue)> {
    let mut value = match presentation {
        // An exchanged token is presented as any bearer token.
        Presentation::Bearer | Presentation::TokenExchange { .. } => bearer(token)?,
        Presentation::Basic { username } => {
            let pair = format!("{username}:{}", token.expose());
            let encoded = base64::engine::general_purpose::STANDARD.encode(pair);
            HeaderValue::from_str(&format!("Basic {encoded}")).ok()?
        }
        Presentation::Header { .. } => HeaderValue::from_str(token.expose()).ok()?,
    };
    value.set_sensitive(true);
    Some((header(presentation)?, value))
}

/// The header `presentation` puts the credential in; `None` for one with an invalid name.
fn header(presentation: &Presentation) -> Option<HeaderName> {
    match presentation {
        Presentation::Bearer | Presentation::Basic { .. } | Presentation::TokenExchange { .. } => {
            Some(AUTHORIZATION)
        }
        Presentation::Header { name } => HeaderName::from_bytes(name.as_bytes()).ok(),
    }
}

/// The transport for one instance and credential.
#[derive(Clone)]
pub(crate) struct Transport {
    http: Http,
    credential: Arc<Credential>,
    presentation: Presentation,
    buckets: Arc<[String]>,
    paced: Paced,
    /// The bytes its uploads may name.
    blobs: Blobs,
}

/// Marks a request that goes without the credential, to the instance's own origins too: the
/// download of an attachment, whose URL is its own authorization (GH-37).
#[derive(Debug, Clone, Copy)]
struct Anonymous;

/// A response whose headers are in, and what its request is counted on.
struct Opened {
    response: reqwest::Response,
    ticket: Ticket,
    charge: Charge,
    /// The origin the request went to.
    origin: String,
    /// Whether the forge's API isn't what answered, but a storage: at another origin, which the
    /// request was redirected to, or where one with no credential went.
    elsewhere: bool,
}

/// What became of a download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Downloaded {
    /// All of it is in the file: its size, in bytes, and its SHA-256, in lowercase hexadecimal.
    Whole { size: u64, sha256: String },
    /// It passed the size it was to have, and the rest wasn't read.
    TooLong,
    /// The forge, or where it redirected, asked to be asked again later.
    Throttled,
    /// The forge, or where it redirected, answered this status instead.
    Refused(StatusCode),
}

impl std::fmt::Display for Downloaded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Downloaded::Whole { size, sha256 } => write!(f, "{size} bytes, SHA-256 {sha256}"),
            Downloaded::TooLong => f.write_str("more bytes than that"),
            Downloaded::Throttled => f.write_str("throttled"),
            Downloaded::Refused(status) => write!(f, "{status}"),
        }
    }
}

impl Transport {
    pub(crate) fn new(
        http: Http,
        credential: Credential,
        presentation: Presentation,
        buckets: &[String],
        paced: Paced,
    ) -> Self {
        Transport {
            http,
            credential: Arc::new(credential),
            presentation,
            buckets: buckets.into(),
            paced,
            blobs: Blobs::default(),
        }
    }

    /// The transport as the service a connector gets.
    pub(crate) fn service(self) -> HttpService {
        BoxCloneSyncService::new(self)
    }

    /// The same, whose requests all go without the credential, as a browser with no session
    /// sends them.
    pub(crate) fn anonymous(self) -> HttpService {
        BoxCloneSyncService::new(self.map_request(|mut request: Request<Bytes>| {
            request.extensions_mut().insert(Anonymous);
            request
        }))
    }

    /// The origins the credential may be presented to.
    pub(crate) fn origins(&self) -> &[url::Origin] {
        &self.credential.origins
    }

    /// The header that presents the credential to `url` under `presentation`, or `None` when
    /// `url` isn't one of the credential's origins. A GitHub App's token is got first, if
    /// there is none or it is about to expire.
    pub(crate) async fn presented(
        &self,
        url: &Url,
        presentation: &Presentation,
    ) -> Result<Option<(HeaderName, HeaderValue)>, NoToken> {
        if !self.credential.origins.contains(&url.origin()) {
            return Ok(None);
        }
        let token = match &self.credential.token {
            Token::Fixed(token) => token.clone(),
            Token::Exchanged(exchange) => exchange.token(&self.http.client, &self.paced).await?,
        };
        Ok(presented(&token, presentation))
    }

    /// The credential's token, for another transport to present as it stands: the one the
    /// probe checked, whatever its file holds since.
    pub(crate) fn token(&self) -> &Token {
        &self.credential.token
    }

    /// The GitHub App installation the credential is, if it is one: the engine renews its
    /// token itself.
    pub(crate) fn installation(&self) -> Option<u64> {
        let exchange = self.credential.token.exchange();
        exchange.map(Exchange::installation)
    }

    /// When the App's installation token the credential presents expires, `None` for a token
    /// the configuration names, whose expiry only its forge says.
    pub(crate) async fn token_expires_at(&self) -> Result<Option<Timestamp>, NoToken> {
        let Some(exchange) = self.credential.token.exchange() else {
            return Ok(None);
        };
        let expires_at = exchange.expires_at(&self.http.client, &self.paced).await?;
        Ok(Some(expires_at))
    }

    /// Holds a file's bytes for an upload through this transport, for as long as what it
    /// returns lives.
    pub(crate) fn hold(&self, file: std::fs::File, size: u64) -> HeldBlob {
        self.blobs.hold(file, size)
    }
}

/// How many redirects a request follows.
const REDIRECTS: usize = 10;

/// How long a forge may take to accept a connection, and how long it may send nothing while
/// a request waits for its answer: one that answers nothing is `unavailable`, and its
/// origin backs off, rather than holding the work that waits for it (ENG-13, ENG-23).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const SILENCE_TIMEOUT: Duration = Duration::from_secs(120);
/// How long the body of an answer a connector reads may take, once its headers are in.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(600);

/// The HTTP clients every transport shares.
#[derive(Clone)]
pub(crate) struct Http {
    client: reqwest::Client,
    /// For a request whose body is a blob: a forge answers nothing before it has the whole of
    /// it, however long that takes, so its silence is timed from the last bytes it took.
    uploads: reqwest::Client,
}

/// The HTTP clients every transport shares. Each follows a redirect inside an origin, and
/// stops at one to another, which [`Transport::execute`] follows without the credential.
pub(crate) fn http() -> Http {
    let requests = client().read_timeout(SILENCE_TIMEOUT);
    Http {
        client: requests.build().expect("the HTTP client builds"),
        uploads: client().build().expect("the HTTP client builds"),
    }
}

fn client() -> reqwest::ClientBuilder {
    let inside = reqwest::redirect::Policy::custom(|attempt| {
        let from = attempt.previous().last().map(Url::origin);
        if attempt.previous().len() > REDIRECTS {
            attempt.error("too many redirects")
        } else if from == Some(attempt.url().origin()) {
            attempt.follow()
        } else {
            attempt.stop()
        }
    });
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .redirect(inside)
        .connect_timeout(CONNECT_TIMEOUT)
}

/// Where a response redirects to, if it does.
fn redirected(response: &reqwest::Response) -> Option<Url> {
    if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let to = response.headers().get(http::header::LOCATION)?;
    response.url().join(to.to_str().ok()?).ok()
}

impl Service<Request<Bytes>> for Transport {
    type Response = Response<Bytes>;
    type Error = TransportError;
    type Future = Pin<Box<dyn Future<Output = Result<Response<Bytes>, TransportError>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), TransportError>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request<Bytes>) -> Self::Future {
        let this = self.clone();
        Box::pin(async move { this.send(request).await })
    }
}

impl Transport {
    /// Sends the request, and says whether another origin answered. A read redirected to
    /// another origin is followed there without the credential, whatever header carries it
    /// (PROTO-23), and never gets it back; a write is not, since its body is the instance's:
    /// the redirect is its answer.
    async fn execute(
        &self,
        request: reqwest::Request,
    ) -> (reqwest::Result<reqwest::Response>, bool) {
        let method = request.method().clone();
        let mut headers = request.headers().clone();
        for name in self.credential_headers() {
            headers.remove(name);
        }
        let mut answer = self.http.client.execute(request).await;
        let mut elsewhere = false;
        for _ in 0..REDIRECTS {
            let to = answer.as_ref().ok().and_then(redirected);
            let Some(to) = to.filter(|_| method.is_safe()) else {
                break;
            };
            let mut anonymous = reqwest::Request::new(method.clone(), to);
            *anonymous.headers_mut() = headers.clone();
            elsewhere = true;
            answer = self.http.client.execute(anonymous).await;
        }
        (answer, elsewhere)
    }

    /// Sends the request with the bytes `upload` names for its body, unless the forge stops
    /// taking them, or then answers nothing. None for bytes the engine doesn't hold.
    async fn upload(
        &self,
        mut request: reqwest::Request,
        upload: &BlobBody,
    ) -> Result<Option<reqwest::Response>, TransportError> {
        let body = self
            .blobs
            .body(upload)
            .map_err(|error| TransportError::Invalid(format!("its bytes can't be read: {error}")))?
            .ok_or_else(|| {
                TransportError::Invalid("it names bytes the engine doesn't hold".into())
            })?;
        let progress = body.progress();
        *request.body_mut() = Some(reqwest::Body::wrap(body));
        tokio::select! {
            answer = self.http.uploads.execute(request) => Ok(answer.ok()),
            () = progress.stalled(SILENCE_TIMEOUT) => Ok(None),
        }
    }

    /// The headers a credential goes in, which a connector never sets: `Authorization`, and
    /// the one the presentation names.
    fn credential_headers(&self) -> impl Iterator<Item = HeaderName> {
        [AUTHORIZATION, PROXY_AUTHORIZATION]
            .into_iter()
            .chain(header(&self.presentation))
    }

    /// Sends a request once `bucket` lets it through, and returns its answer with its body
    /// still to read. Whatever says that the origin fails, or asks to wait, is recorded; what a
    /// storage answered, where the request was redirected or went with no credential, says
    /// nothing of it.
    async fn open(&self, bucket: &str, request: Request<Bytes>) -> Result<Opened, TransportError> {
        if !self.buckets.iter().any(|name| name == bucket) {
            return Err(TransportError::Invalid(format!(
                "the bucket {bucket:?} isn't in the connector's manifest"
            )));
        }
        let held = request.extensions().get::<Held>().cloned();
        let refusals = request
            .extensions()
            .get::<RefusedBody>()
            .map_or_else(Cow::default, |pinned| pinned.0.clone());
        let every_answer = request.extensions().get::<ServerErrors>().is_some();
        // A write whose `500` a read tells the cause of, and what it is known by.
        let checked = request.extensions().get::<Check>().is_some();
        let write = checked.then(|| digest(&request));
        let (mut parts, body) = request.into_parts();
        let upload = parts.extensions.remove::<BlobBody>();
        let anonymous = parts.extensions.remove::<Anonymous>().is_some();
        let url = Url::parse(&parts.uri.to_string())
            .map_err(|_| TransportError::Invalid("the request's URI isn't absolute".into()))?;

        // A connector never chooses where a token goes.
        for name in self.credential_headers() {
            parts.headers.remove(name);
        }
        parts.headers.insert(
            http::header::USER_AGENT,
            HeaderValue::from_static(USER_AGENT),
        );

        let method = parts.method.clone();
        let host = url.host_str().unwrap_or_default().to_string();
        let origin = url.origin().ascii_serialization();

        // Held until the response is read: a serial bucket has one request in flight. How
        // long the request waited for it is the connector's to know (GH-11).
        let waiting = tokio::time::Instant::now();
        let ticket = self.paced.ticket(&origin, bucket).await?;
        if let Some(held) = held {
            held.record(waiting.elapsed());
        }
        let charge = ticket.charge();
        // After the wait, which may be longer than an App's token lasts.
        let presented = match anonymous {
            true => None,
            false => self
                .presented(&url, &self.presentation)
                .await
                .map_err(|no| {
                    match no {
                        NoToken::Transient(error) => error,
                        // Said once: only the next cycle's probe asks for a token again.
                        NoToken::Refused(error) => {
                            tracing::error!(credential = %self.paced.credential, "{error}");
                            TransportError::Unavailable
                        }
                    }
                })?,
        };
        if let Some((name, value)) = presented.clone() {
            parts.headers.insert(name, value);
        }
        let request = reqwest::Request::try_from(Request::from_parts(parts, body))
            .map_err(|_| TransportError::Invalid("the request can't be built".into()))?;
        let (answer, elsewhere) = match upload {
            Some(upload) => (self.upload(request, &upload).await?, false),
            None => {
                let (answer, elsewhere) = self.execute(request).await;
                (answer.ok(), elsewhere || anonymous)
            }
        };
        let Some(response) = answer else {
            tracing::debug!(%method, %host, bucket, elsewhere, "no response");
            if !elsewhere {
                self.paced.fail(&origin, Failure::Unavailable, None);
            }
            return Err(TransportError::Unavailable);
        };
        let status = response.status();
        let code = status.as_u16();
        tracing::trace!(%method, %host, bucket, elsewhere, status = code, "request sent");
        let opened = Opened {
            response,
            ticket,
            charge,
            origin,
            elsewhere,
        };
        if elsewhere {
            if status.is_server_error() && !every_answer {
                return Err(TransportError::Unavailable);
            }
            return Ok(opened);
        }
        let (origin, headers) = (&opened.origin, opened.response.headers());
        let now = self.paced.now();
        let retry_after = retry_after(headers, now);
        if let Some(wait) = retry_after {
            let until = now.saturating_add(wait).expect("a wait stays in range");
            opened.charge.block_until(until);
        }
        // The connector's read tells whether the write alone fails, before anything backs off
        // (PROTO-25): unless the forge asks to wait, or fails on every write. The answer isn't
        // handed over then, over the wire either: whoever got it would make the read.
        if let Some(write) = write
            && status == StatusCode::INTERNAL_SERVER_ERROR
            && !refusals.contains(&status)
        {
            if retry_after.is_none() && self.paced.write_failed(origin, write) {
                return Ok(opened);
            }
            self.paced.fail(origin, Failure::Unavailable, retry_after);
            return Err(TransportError::Unavailable);
        }
        // The engine assigns `unavailable` to a 5xx before a connector sees it (ADR 0015),
        // but for one the connector pins as a refusal of this body: the forge is up. The
        // adapter of one over the wire hands it the answer, and assigns it afterwards.
        if status.is_server_error() && !refusals.contains(&status) {
            self.paced.fail(origin, Failure::Unavailable, retry_after);
            return match every_answer {
                true => Ok(opened),
                false => Err(TransportError::Unavailable),
            };
        }
        // An App's token the forge no longer takes isn't presented again.
        if status == StatusCode::UNAUTHORIZED
            && let Some(exchange) = self.credential.token.exchange()
            && let Some((_, value)) = &presented
        {
            exchange.forget(value).await;
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            self.paced.fail(origin, Failure::RateLimited, retry_after);
        } else if !status.is_client_error() && !status.is_server_error() {
            self.paced.succeed(origin);
            if checked {
                self.paced.took_write(origin);
            }
        }
        for header in ["deprecation", "sunset"] {
            if headers.contains_key(header) {
                tracing::warn!(%host, header, "the forge announces a deprecation");
            }
        }
        Ok(opened)
    }

    async fn send(&self, request: Request<Bytes>) -> Result<Response<Bytes>, TransportError> {
        let bucket = *request
            .extensions()
            .get::<Bucket>()
            .ok_or(TransportError::NoBucket)?;
        let asked = Url::parse(&request.uri().to_string());
        let Opened {
            response,
            ticket,
            charge,
            origin,
            elsewhere,
        } = self.open(bucket.0, request).await?;
        let status = response.status();
        let mut builder = Response::builder()
            .status(status)
            .version(response.version());
        // What a redirect leads to may be the answer: an issue's successor (GH-22).
        if asked.is_ok_and(|asked| asked != *response.url()) {
            builder = builder.extension(Redirected(response.url().clone()));
        }
        if let Some(headers) = builder.headers_mut() {
            *headers = response.headers().clone();
        }
        // The uploads' client times nothing itself.
        let body = tokio::time::timeout(ANSWER_TIMEOUT, response.bytes());
        let body = body.await.ok().and_then(Result::ok).ok_or_else(|| {
            if !elsewhere {
                self.paced.fail(&origin, Failure::Unavailable, None);
            }
            TransportError::Unavailable
        })?;
        drop(ticket);
        let paced = self.paced.clone();
        builder = builder.extension(Meter::new(move |cost| {
            charge.report(&cost, paced.now());
            // A 429 already backed the origin off above: once per failure.
            if cost.secondary_limit && status != StatusCode::TOO_MANY_REQUESTS {
                paced.fail(&origin, Failure::RateLimited, None);
            }
        }));
        builder
            .body(body)
            .map_err(|_| TransportError::Invalid("the response can't be rebuilt".into()))
    }

    /// Downloads what `request` describes into `file`, as it comes, `size` bytes at most
    /// (GH-38). A failure to write the file is the inner error.
    pub(crate) async fn download(
        &self,
        request: &BlobRequest,
        file: &mut tokio::fs::File,
        size: Option<u64>,
    ) -> Result<std::io::Result<Downloaded>, TransportError> {
        let invalid = |_| TransportError::Invalid("the download can't be built".into());
        let mut get = Request::get(&request.url);
        for header in &request.headers {
            get = get.header(&header.name, &header.value);
        }
        if request.anonymous == Some(true) {
            get = get.extension(Anonymous);
        }
        let get = get.body(Bytes::new()).map_err(invalid)?;
        let Opened {
            mut response,
            ticket,
            origin,
            elsewhere,
            ..
        } = self.open(&request.bucket, get).await?;
        // The bucket is the forge's API's, which takes other requests while its storage
        // answers.
        let _ticket = (!elsewhere).then_some(ticket);
        let status = response.status();
        if !status.is_success() {
            let throttled = status == StatusCode::TOO_MANY_REQUESTS
                || response.headers().contains_key(http::header::RETRY_AFTER);
            return Ok(Ok(match throttled {
                true => Downloaded::Throttled,
                false => Downloaded::Refused(status),
            }));
        }
        let mut digest = Sha256::new();
        let mut written = 0;
        loop {
            let chunk = response.chunk().await.map_err(|_| {
                if !elsewhere {
                    self.paced.fail(&origin, Failure::Unavailable, None);
                }
                TransportError::Unavailable
            })?;
            let Some(chunk) = chunk else {
                break;
            };
            written += chunk.len() as u64;
            if size.is_some_and(|size| written > size) {
                return Ok(Ok(Downloaded::TooLong));
            }
            digest.update(&chunk);
            if let Err(error) = file.write_all(&chunk).await {
                return Ok(Err(error));
            }
        }
        if let Err(error) = file.flush().await {
            return Ok(Err(error));
        }
        Ok(Ok(Downloaded::Whole {
            size: written,
            sha256: data_encoding::HEXLOWER.encode(&digest.finalize()),
        }))
    }
}

/// What a write is known by, for as long as this process runs: its method, its URL and its body.
/// A file's bytes are known by their size, and by what is around them but for the id the engine
/// held them under, drawn again each time.
fn digest(request: &Request<Bytes>) -> u64 {
    let mut hasher = DefaultHasher::new();
    request.method().hash(&mut hasher);
    request.uri().hash(&mut hasher);
    request.body().hash(&mut hasher);
    if let Some(upload) = request.extensions().get::<BlobBody>() {
        let before = String::from_utf8_lossy(&upload.before).replace(&upload.blob.id, "");
        (before, upload.blob.size).hash(&mut hasher);
    }
    hasher.finish()
}

/// How long a response's `Retry-After` asks to wait: a number of seconds, or an HTTP date.
pub(super) fn retry_after(headers: &HeaderMap, now: Timestamp) -> Option<SignedDuration> {
    let value = headers
        .get(http::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if let Ok(seconds) = value.parse::<i64>() {
        return Some(SignedDuration::from_secs(seconds.max(0)));
    }
    let at = jiff::fmt::rfc2822::DateTimeParser::new()
        .parse_timestamp(value)
        .ok()?;
    Some(at.duration_since(now).max(SignedDuration::ZERO))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use axum::Router;
    use axum::extract::Request as AxumRequest;
    use axum::response::IntoResponse;
    use axum::routing::any;
    use strait_sdk::protocol::Blob;
    use strait_sdk::transport::{Cost, report, send};

    use super::*;
    use crate::pacing::Pacing;
    use crate::pacing::backoff::Schedule;
    use crate::pacing::budget::InstanceBudgets;
    use crate::pacing::clock::{Clock, FakeClock};

    const T0: Timestamp = Timestamp::constant(1_000_000, 0);

    type Seen = Arc<StdMutex<Vec<(String, http::HeaderMap)>>>;

    /// A local server answering each path with a chosen status, recording what it gets.
    async fn server() -> (Url, Seen) {
        let seen: Seen = Arc::default();
        let recorder = seen.clone();
        let app = Router::new().fallback(any(move |request: AxumRequest| {
            let recorder = recorder.clone();
            async move {
                recorder
                    .lock()
                    .unwrap()
                    .push((request.uri().to_string(), request.headers().clone()));
                match request.uri().path() {
                    "/not-modified" => StatusCode::NOT_MODIFIED.into_response(),
                    "/slow-down" => StatusCode::TOO_MANY_REQUESTS.into_response(),
                    "/slow-down-120" => {
                        (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "120")]).into_response()
                    }
                    "/forbidden-until" => (
                        StatusCode::FORBIDDEN,
                        [("retry-after", "Mon, 12 Jan 1970 13:48:20 GMT")],
                    )
                        .into_response(),
                    "/down" => StatusCode::BAD_GATEWAY.into_response(),
                    "/fails" => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                    "/fails-until" => {
                        (StatusCode::INTERNAL_SERVER_ERROR, [("retry-after", "60")]).into_response()
                    }
                    "/missing" => StatusCode::NOT_FOUND.into_response(),
                    "/redirect" => {
                        let to = request.uri().query().unwrap_or_default().to_string();
                        (StatusCode::TEMPORARY_REDIRECT, [("location", to)]).into_response()
                    }
                    _ => StatusCode::OK.into_response(),
                }
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, seen)
    }

    /// Pacing on a fake clock at `T0`, with backoffs at their ceiling.
    fn pacing() -> (Pacing, FakeClock) {
        let clock = FakeClock::at(T0);
        let pacing = Pacing::with_jitter(Arc::new(clock.clone()), Arc::new(|ceiling| ceiling));
        (pacing, clock)
    }

    fn transport(origin: &Url, presentation: Presentation, pacing: &Pacing) -> HttpService {
        transport_on(origin, presentation, pacing, Schedule::default())
    }

    fn transport_on(
        origin: &Url,
        presentation: Presentation,
        pacing: &Pacing,
        schedule: Schedule,
    ) -> HttpService {
        connection(origin, presentation, pacing, schedule).service()
    }

    /// The transport of a connection of its own, as each queue has.
    fn connection(
        origin: &Url,
        presentation: Presentation,
        pacing: &Pacing,
        schedule: Schedule,
    ) -> Transport {
        let paced = pacing.paced("home", "c", InstanceBudgets::default(), schedule);
        Transport::new(
            http(),
            Credential {
                origins: vec![origin.origin()],
                token: Token::Fixed(Secret::new("tok3n")),
            },
            presentation,
            &["api".to_string(), "git".to_string()],
            paced,
        )
    }

    async fn get(
        service: &HttpService,
        url: &Url,
        path: &str,
        bucket: &'static str,
    ) -> Result<Response<Bytes>, TransportError> {
        send(
            service,
            request(&url.join(path).unwrap(), Some(Bucket(bucket))),
        )
        .await
    }

    fn request(url: &Url, bucket: Option<Bucket>) -> Request<Bytes> {
        let mut request = Request::get(url.as_str())
            .header("authorization", "Bearer chosen-by-the-connector")
            .body(Bytes::new())
            .unwrap();
        if let Some(bucket) = bucket {
            request.extensions_mut().insert(bucket);
        }
        request
    }

    #[tokio::test]
    async fn the_token_goes_in_authorization_with_the_user_agent() {
        let (url, seen) = server().await;
        let (pacing, _) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);

        let response = send(
            &service,
            request(&url.join("x").unwrap(), Some(Bucket("api"))),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), 200);

        let (_, headers) = seen.lock().unwrap()[0].clone();
        assert_eq!(headers["authorization"], "Bearer tok3n");
        assert_eq!(headers["user-agent"], USER_AGENT);
        assert!(USER_AGENT.starts_with("strait/"));
        assert!(USER_AGENT.ends_with(" (+https://github.com/strait-sync/strait)"));
        assert_eq!(pacing.requests_sent("home", "api"), 1);
    }

    #[tokio::test]
    async fn basic_presentation_carries_the_fixed_username() {
        let (url, seen) = server().await;
        let service = transport(
            &url,
            Presentation::Basic {
                username: "x-access-token".into(),
            },
            &pacing().0,
        );
        send(&service, request(&url, Some(Bucket("api"))))
            .await
            .unwrap();
        let (_, headers) = seen.lock().unwrap()[0].clone();
        let expected = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("x-access-token:tok3n")
        );
        assert_eq!(headers["authorization"], expected.as_str());
    }

    #[tokio::test]
    async fn no_credential_reaches_another_origin() {
        let (url, seen) = server().await;
        let (elsewhere, _) = server().await;
        let service = transport(&elsewhere, Presentation::Bearer, &pacing().0);
        send(&service, request(&url, Some(Bucket("api"))))
            .await
            .unwrap();
        let (_, headers) = seen.lock().unwrap()[0].clone();
        assert!(!headers.contains_key("authorization"));
        assert_eq!(headers["user-agent"], USER_AGENT);
    }

    fn private_token() -> Presentation {
        Presentation::Header {
            name: "PRIVATE-TOKEN".into(),
        }
    }

    /// PROTO-23, GL-4: the token alone in the header the forge names, one the connector set
    /// itself dropped, and no `Authorization`.
    #[tokio::test]
    async fn a_named_header_carries_the_token_alone() {
        let (url, seen) = server().await;
        let service = transport(&url, private_token(), &pacing().0);
        let mut request = request(&url, Some(Bucket("api")));
        request.headers_mut().insert(
            "private-token",
            HeaderValue::from_static("chosen-by-the-connector"),
        );
        send(&service, request).await.unwrap();
        let (_, headers) = seen.lock().unwrap()[0].clone();
        let tokens: Vec<_> = headers.get_all("private-token").iter().collect();
        assert_eq!(tokens, ["tok3n"]);
        assert!(!headers.contains_key("authorization"));
    }

    /// PROTO-23: neither presentation reaches another origin, asked for or redirected to;
    /// a redirect inside the instance keeps the credential.
    #[tokio::test]
    async fn a_redirect_to_another_origin_goes_without_the_credential() {
        for presentation in [Presentation::Bearer, private_token()] {
            let header = match &presentation {
                Presentation::Header { name } => name.to_ascii_lowercase(),
                _ => "authorization".to_string(),
            };
            let (url, seen) = server().await;
            let (elsewhere, seen_elsewhere) = server().await;
            let (pacing, _) = pacing();
            let service = transport(&url, presentation, &pacing);

            let inside = format!("redirect?{}", url.join("inside").unwrap());
            let response = get(&service, &url, &inside, "api").await.unwrap();
            assert_eq!(response.status(), 200);
            let (path, headers) = seen.lock().unwrap().last().unwrap().clone();
            assert_eq!(path, "/inside");
            assert!(
                headers.contains_key(&header),
                "{header} inside the instance"
            );

            // Back to the instance from there, it still goes without.
            let back = url.join("back").unwrap();
            let away = elsewhere.join(&format!("redirect?{back}")).unwrap();
            let response = get(&service, &url, &format!("redirect?{away}"), "api")
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            let (_, headers) = seen_elsewhere.lock().unwrap()[0].clone();
            assert!(!headers.contains_key(&header), "{header} elsewhere");
            assert_eq!(headers["user-agent"], USER_AGENT);
            let (path, headers) = seen.lock().unwrap().last().unwrap().clone();
            assert_eq!(path, "/back");
            assert!(!headers.contains_key(&header), "{header} on the way back");
            // The connector learns where it led (GH-22), and that a plain answer led nowhere.
            let led_to = |response: &Response<Bytes>| {
                let to = response.extensions().get::<Redirected>().cloned();
                to.map(|Redirected(url)| url)
            };
            assert_eq!(led_to(&response), Some(back));
            let response = get(&service, &url, &inside, "api").await.unwrap();
            assert_eq!(led_to(&response), Some(url.join("inside").unwrap()));
            let response = get(&service, &url, "inside", "api").await.unwrap();
            assert_eq!(led_to(&response), None);
        }
    }

    /// A write is never sent on to another origin: its body is the instance's.
    #[tokio::test]
    async fn a_write_redirected_to_another_origin_stops_there() {
        let (url, _) = server().await;
        let (elsewhere, seen_elsewhere) = server().await;
        let service = transport(&url, private_token(), &pacing().0);
        let to = elsewhere.join("taken").unwrap();
        let mut request = Request::post(url.join(&format!("redirect?{to}")).unwrap().as_str())
            .body(Bytes::from_static(b"{}"))
            .unwrap();
        request.extensions_mut().insert(Bucket("api"));
        let response = send(&service, request).await.unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        assert!(seen_elsewhere.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_request_without_a_bucket_is_never_sent() {
        let (url, seen) = server().await;
        let (pacing, _) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        let error = send(&service, request(&url, None)).await.unwrap_err();
        assert_eq!(error, TransportError::NoBucket);
        let error = send(&service, request(&url, Some(Bucket("other"))))
            .await
            .unwrap_err();
        assert!(matches!(error, TransportError::Invalid(_)));
        assert!(seen.lock().unwrap().is_empty());
        assert_eq!(pacing.requests_sent("home", "api"), 0);
    }

    #[tokio::test]
    async fn a_304_and_a_429_pass_through_unretried() {
        let (url, seen) = server().await;
        let service = transport(&url, Presentation::Bearer, &pacing().0);
        let response = send(
            &service,
            request(&url.join("not-modified").unwrap(), Some(Bucket("api"))),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), 304);
        let response = send(
            &service,
            request(&url.join("slow-down").unwrap(), Some(Bucket("api"))),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), 429);
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_5xx_is_unavailable_and_still_counted() {
        let (url, seen) = server().await;
        let (pacing, _) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        let error = send(
            &service,
            request(&url.join("down").unwrap(), Some(Bucket("api"))),
        )
        .await
        .unwrap_err();
        assert_eq!(error, TransportError::Unavailable);
        assert_eq!(seen.lock().unwrap().len(), 1, "sent once, not retried");
        assert_eq!(pacing.requests_sent("home", "api"), 1);
    }

    /// PROTO-25: a `5xx` a connector pins as the forge refusing the request's body reaches
    /// it as a response, and doesn't back its origin off; any other stays `unavailable`.
    #[tokio::test]
    async fn a_pinned_5xx_reaches_the_connector() {
        let (url, _) = server().await;
        let (pacing, clock) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        let pinning = |statuses: &'static [StatusCode]| {
            let mut request = request(&url.join("down").unwrap(), Some(Bucket("api")));
            request
                .extensions_mut()
                .insert(RefusedBody(statuses.into()));
            request
        };
        let response = send(&service, pinning(&[StatusCode::BAD_GATEWAY]))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        // Still sent at once: no backoff holds the origin, which would move the clock.
        assert!(get(&service, &url, "ok", "api").await.is_ok());
        assert_eq!(clock.now(), T0);

        let error = send(&service, pinning(&[StatusCode::INTERNAL_SERVER_ERROR]))
            .await
            .unwrap_err();
        assert_eq!(error, TransportError::Unavailable);
    }

    /// A write to `path` with `body`, checked by a read of `check`.
    fn checked(url: &Url, (path, body): (&str, &'static str), check: &str) -> Request<Bytes> {
        let mut write = request(&url.join(path).unwrap(), Some(Bucket("api")));
        *write.method_mut() = http::Method::POST;
        *write.body_mut() = Bytes::from_static(body.as_bytes());
        let read = request(&url.join(check).unwrap(), Some(Bucket("api")));
        write.extensions_mut().insert(Check(read));
        write
    }

    /// Sends one.
    async fn write(
        service: &HttpService,
        url: &Url,
        write: (&str, &'static str),
        check: &str,
    ) -> Result<Response<Bytes>, TransportError> {
        send(service, checked(url, write, check)).await
    }

    /// PROTO-25, ENG-13: a `500` on a write is checked by a read before anything backs off.
    /// Where it answers, the write alone fails; where it doesn't, the origin backs off once.
    #[tokio::test]
    async fn a_500_on_a_write_backs_off_only_where_the_read_after_it_fails() {
        let (url, seen) = server().await;
        let (pacing, clock) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        let origin = url.origin().ascii_serialization();
        let paths = || -> Vec<String> {
            let seen = std::mem::take(&mut *seen.lock().unwrap());
            seen.into_iter().map(|(path, _)| path).collect()
        };

        let failed = write(&service, &url, ("fails", "a"), "ok").await;
        assert_eq!(failed.unwrap_err(), TransportError::FailedAlone);
        assert_eq!(paths(), ["/fails", "/ok"]);
        assert_eq!(pacing.requests_sent("home", "api"), 2);
        assert!(!pacing.backoff().failing(&origin));

        let failed = write(&service, &url, ("fails", "a"), "down").await;
        assert_eq!(failed.unwrap_err(), TransportError::Unavailable);
        assert_eq!(paths(), ["/fails", "/down"]);
        let until = pacing.backoff().until(&origin);
        assert_eq!(until, Some(T0 + SignedDuration::from_secs(30)));
        clock.advance(SignedDuration::from_secs(30));

        // Any other `5xx`, or one that asks to wait, is unavailable at once.
        for path in ["down", "fails-until"] {
            let failed = write(&service, &url, (path, "a"), "ok").await;
            assert_eq!(failed.unwrap_err(), TransportError::Unavailable, "{path}");
            assert_eq!(paths(), [format!("/{path}")]);
        }
    }

    /// PROTO-25: over the wire too, where every other `5xx` is handed over.
    #[tokio::test]
    async fn a_500_that_asks_to_wait_is_checked_by_no_read_over_the_wire() {
        let (url, seen) = server().await;
        let (pacing, _) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        let mut asked = checked(&url, ("fails-until", "a"), "ok");
        asked.extensions_mut().insert(ServerErrors);
        let failed = send(&service, asked).await;
        assert_eq!(failed.unwrap_err(), TransportError::Unavailable);
        assert_eq!(seen.lock().unwrap().len(), 1);
        let origin = url.origin().ascii_serialization();
        let until = pacing.backoff().until(&origin);
        assert_eq!(until, Some(T0 + SignedDuration::from_secs(60)));
    }

    /// ENG-13: a file held again to be uploaded again is the same write, not a different one.
    #[test]
    fn an_upload_is_known_by_what_it_sends_and_not_by_its_blobs_id() {
        let upload = |id: &str, name: &str| {
            let blob = Blob {
                id: id.into(),
                size: 31,
            };
            let (_, body) = BlobBody::multipart("attachment", name, "text/plain", blob);
            let mut request = Request::post("https://forge.example/assets")
                .body(Bytes::new())
                .unwrap();
            request.extensions_mut().insert(body);
            digest(&request)
        };
        assert_eq!(upload("5f0c9a", "a.txt"), upload("77b1e2", "a.txt"));
        assert_ne!(upload("5f0c9a", "a.txt"), upload("5f0c9a", "b.txt"));
    }

    /// ENG-13, ENG-83, FJ-42: queues write to one instance side by side. What one excuses is
    /// its own write alone, whatever another's met meanwhile, and what another's met isn't its.
    #[tokio::test]
    async fn a_queue_excuses_its_own_writes_alone() {
        let (url, _) = server().await;
        let (pacing, _) = pacing();
        let connect = || {
            let (bearer, schedule) = (Presentation::Bearer, Schedule::default());
            let transport = connection(&url, bearer, &pacing, schedule);
            (transport.clone().service(), transport.paced)
        };
        let ((one, creates), (other, _)) = (connect(), connect());
        let fails = async |service: &HttpService, body: &'static str| {
            let failed = write(service, &url, ("fails", body), "ok").await;
            failed.unwrap_err()
        };
        for body in ["a", "b", "c"] {
            assert_eq!(fails(&other, body).await, TransportError::FailedAlone);
        }

        // A write the other takes meanwhile ends the count, and the excuse doesn't bring it back.
        let before = creates.failed_writes();
        assert_eq!(fails(&one, "create").await, TransportError::FailedAlone);
        write(&other, &url, ("ok", "a"), "ok").await.unwrap();
        assert_eq!(creates.failed_writes(), before + 1);
        creates.excuse_writes_since(before);
        for body in ["p", "q", "r"] {
            assert_eq!(fails(&other, body).await, TransportError::FailedAlone);
        }

        // One that fails for the other meanwhile stays counted.
        let before = creates.failed_writes();
        assert_eq!(fails(&other, "d").await, TransportError::FailedAlone);
        assert_eq!(creates.failed_writes(), before);
        creates.excuse_writes_since(before);
        assert_eq!(fails(&other, "e").await, TransportError::Unavailable);
    }

    /// ENG-13: an instance that answers its reads and takes no write is failing.
    #[tokio::test]
    async fn an_origin_that_fails_on_every_write_backs_off() {
        let (url, seen) = server().await;
        let (pacing, _) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        let origin = url.origin().ascii_serialization();
        for body in ["a", "b", "a", "c", "d"] {
            let failed = write(&service, &url, ("fails", body), "ok").await;
            assert_eq!(failed.unwrap_err(), TransportError::FailedAlone, "{body}");
        }
        assert!(!pacing.backoff().failing(&origin));
        seen.lock().unwrap().clear();
        let failed = write(&service, &url, ("fails", "e"), "ok").await;
        assert_eq!(failed.unwrap_err(), TransportError::Unavailable);
        assert_eq!(seen.lock().unwrap().len(), 1, "nothing left to check");
        assert!(pacing.backoff().failing(&origin));

        // A read that answers says nothing of its writes; one it takes does.
        get(&service, &url, "ok", "api").await.unwrap();
        let failed = write(&service, &url, ("fails", "a"), "ok").await;
        assert_eq!(failed.unwrap_err(), TransportError::Unavailable);
        write(&service, &url, ("ok", "a"), "ok").await.unwrap();
        let failed = write(&service, &url, ("fails", "e"), "ok").await;
        assert_eq!(failed.unwrap_err(), TransportError::FailedAlone);
    }

    #[tokio::test]
    async fn an_unreachable_forge_is_unavailable() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        drop(listener);
        let service = transport(&url, Presentation::Bearer, &pacing().0);
        let error = send(&service, request(&url, Some(Bucket("api"))))
            .await
            .unwrap_err();
        assert_eq!(error, TransportError::Unavailable);
    }

    /// ENG-13: an origin answering `5xx` backs off from 30 seconds, doubling, and a success
    /// resets it; a `4xx` is neither.
    #[tokio::test]
    async fn an_origin_answering_5xx_backs_off_and_a_success_resets_it() {
        let (url, _) = server().await;
        let (pacing, clock) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        let origin = url.origin().ascii_serialization();

        get(&service, &url, "down", "api").await.unwrap_err();
        assert_eq!(
            pacing.backoff().until(&origin),
            Some(T0 + SignedDuration::from_secs(30))
        );
        get(&service, &url, "down", "git").await.unwrap_err();
        assert_eq!(
            clock.now(),
            T0 + SignedDuration::from_secs(30),
            "every bucket waits"
        );
        assert_eq!(
            pacing.backoff().until(&origin),
            Some(T0 + SignedDuration::from_secs(90))
        );
        // A 404 answers, but isn't the success that resets the backoff.
        get(&service, &url, "missing", "api").await.unwrap();
        assert_eq!(clock.now(), T0 + SignedDuration::from_secs(90));
        assert!(pacing.backoff().until(&origin).is_some());
        get(&service, &url, "ok", "api").await.unwrap();
        assert_eq!(pacing.backoff().until(&origin), None);
        assert!(pacing.backoff().starts().is_empty());
    }

    /// ENG-5: on a `429` with `Retry-After`, nothing goes to that bucket until the time
    /// passes.
    #[tokio::test]
    async fn a_429_with_retry_after_holds_its_bucket_until_the_time_passes() {
        let (url, _) = server().await;
        let (pacing, clock) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        let response = get(&service, &url, "slow-down-120", "api").await.unwrap();
        assert_eq!(response.status(), 429, "the connector sees the 429");
        get(&service, &url, "ok", "api").await.unwrap();
        assert_eq!(clock.now(), T0 + SignedDuration::from_secs(120));
    }

    #[tokio::test]
    async fn a_retry_after_as_a_date_on_any_answer_holds_the_bucket() {
        let (url, _) = server().await;
        let (pacing, clock) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        get(&service, &url, "forbidden-until", "api").await.unwrap();
        get(&service, &url, "ok", "git").await.unwrap();
        assert_eq!(clock.now(), T0, "another bucket isn't held");
        get(&service, &url, "ok", "api").await.unwrap();
        // 13:48:20 on 12 January 1970 is 100 seconds after T0.
        assert_eq!(clock.now(), T0 + SignedDuration::from_secs(100));
    }

    #[test]
    fn retry_after_reads_seconds_and_dates() {
        let mut headers = HeaderMap::new();
        let now = Timestamp::from_second(1_000).unwrap();
        assert_eq!(retry_after(&headers, now), None);
        headers.insert("retry-after", HeaderValue::from_static(" 30 "));
        assert_eq!(
            retry_after(&headers, now),
            Some(SignedDuration::from_secs(30))
        );
        headers.insert(
            "retry-after",
            HeaderValue::from_static("Thu, 01 Jan 1970 00:17:30 GMT"),
        );
        assert_eq!(
            retry_after(&headers, now),
            Some(SignedDuration::from_secs(50))
        );
        headers.insert("retry-after", HeaderValue::from_static("soon"));
        assert_eq!(retry_after(&headers, now), None);
    }

    /// ENG-4: a connector reports what a response says about its cost to the meter on it.
    #[tokio::test]
    async fn a_reported_cost_reaches_the_budget_and_a_secondary_limit_backs_off() {
        let (url, _) = server().await;
        let (pacing, clock) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);

        let response = get(&service, &url, "ok", "api").await.unwrap();
        report(
            &response,
            Cost {
                limit: Some(5_000),
                remaining: Some(0),
                reset: Some(T0 + SignedDuration::from_mins(10)),
                ..Cost::default()
            },
        );
        get(&service, &url, "ok", "api").await.unwrap();
        assert_eq!(clock.now(), T0 + SignedDuration::from_mins(10));

        let response = get(&service, &url, "ok", "git").await.unwrap();
        report(
            &response,
            Cost {
                secondary_limit: true,
                ..Cost::default()
            },
        );
        let origin = url.origin().ascii_serialization();
        assert_eq!(
            pacing.backoff().until(&origin),
            Some(clock.now() + SignedDuration::from_secs(60)),
            "a rate limit waits at least 60 seconds"
        );
    }

    /// A secondary-limit `429` is one failure: the origin backs off once, not twice.
    #[tokio::test]
    async fn a_secondary_limit_429_backs_the_origin_off_once() {
        let (url, _) = server().await;
        let (pacing, _) = pacing();
        // A first wait of 100 seconds: a second failure would make it 200.
        let schedule = Schedule {
            initial: SignedDuration::from_secs(100),
            ..Schedule::default()
        };
        let service = transport_on(&url, Presentation::Bearer, &pacing, schedule);
        let response = get(&service, &url, "slow-down", "api").await.unwrap();
        report(
            &response,
            Cost {
                secondary_limit: true,
                ..Cost::default()
            },
        );
        let origin = url.origin().ascii_serialization();
        assert_eq!(
            pacing.backoff().until(&origin),
            Some(T0 + SignedDuration::from_secs(100))
        );
    }

    /// ENG-5 and ENG-13: a `429` without `Retry-After` is never retried blindly: the
    /// origin waits at least 60 seconds.
    #[tokio::test]
    async fn a_429_without_retry_after_waits_at_least_60_seconds() {
        let (url, _) = server().await;
        let (pacing, clock) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        get(&service, &url, "slow-down", "api").await.unwrap();
        get(&service, &url, "ok", "git").await.unwrap();
        assert_eq!(clock.now(), T0 + SignedDuration::from_secs(60));
    }

    #[test]
    fn a_secret_never_shows_in_debug_output() {
        let credential = Credential {
            origins: vec![],
            token: Token::Fixed(Secret::new("tok3n")),
        };
        assert!(!format!("{credential:?}").contains("tok3n"));
    }
}
