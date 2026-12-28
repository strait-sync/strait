// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The exchange of a GitHub App's JWT for its installation's tokens, against a local forge
//! and on a fake clock (PROTO-A9, GH-A3).

use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rsa::KeySize;
use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use axum::Router;
use axum::extract::Request as AxumRequest;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use bytes::Bytes;
use http::Request;
use strait_sdk::protocol::Presentation;
use strait_sdk::transport::{Bucket, HttpService, send};

use super::*;
use crate::pacing::Pacing;
use crate::pacing::backoff::Schedule;
use crate::pacing::budget::InstanceBudgets;
use crate::pacing::clock::{Clock, FakeClock};
use crate::pacing::transport::{Credential, Token, Transport, http};

const T0: Timestamp = Timestamp::constant(1_780_000_000, 0);
const PATH: &str = "/app/installations/{installation_id}/access_tokens";

/// One key for the whole file: making one takes a while.
fn key() -> &'static KeyPair {
    static KEY: OnceLock<KeyPair> = OnceLock::new();
    KEY.get_or_init(|| KeyPair::generate(KeySize::Rsa2048).unwrap())
}

fn pem(label: &str, der: &[u8]) -> String {
    let encoded = data_encoding::BASE64.encode(der);
    let lines: Vec<&str> = encoded
        .as_bytes()
        .chunks(64)
        .map(|line| std::str::from_utf8(line).unwrap())
        .collect();
    let body = lines.join("\n");
    format!("-----BEGIN {label}-----\n{body}\n-----END {label}-----\n")
}

/// The key as PKCS#8, and as the PKCS#1 a PKCS#8 one of 2048 bits holds past its 26 bytes of
/// header, which is what GitHub gives.
fn pkcs8() -> String {
    pem("PRIVATE KEY", key().as_der().unwrap().as_ref())
}
fn pkcs1() -> String {
    let der = key().as_der().unwrap();
    pem("RSA PRIVATE KEY", &der.as_ref()[26..])
}

fn declared(path: &str) -> Declared<'_> {
    Declared {
        path,
        token_field: "token",
        expires_field: "expires_at",
    }
}

type Seen = Arc<StdMutex<Vec<(String, HeaderMap)>>>;
type Answer = Arc<StdMutex<Box<dyn FnMut() -> Response + Send>>>;

/// A forge that answers the exchange with `answer`, and any other request with `200`, or with
/// a `401` where its path is `/refused`.
struct Forge {
    url: Url,
    seen: Seen,
    answer: Answer,
}

impl Forge {
    async fn new() -> Forge {
        let seen: Seen = Arc::default();
        let mut count = 0;
        let answer: Answer = Arc::new(StdMutex::new(Box::new(move || {
            count += 1;
            minted(&format!("ghs_{count}"), "2026-05-28T21:26:40Z")
        })));
        let (recorder, answering) = (seen.clone(), answer.clone());
        let app = Router::new().fallback(any(move |request: AxumRequest| {
            let path = request.uri().path().to_string();
            let request = (format!("{} {path}", request.method()), request.headers());
            recorder
                .lock()
                .unwrap()
                .push((request.0, request.1.clone()));
            let response = match path.as_str() {
                path if path.ends_with("/access_tokens") => (answering.lock().unwrap())(),
                "/refused" => StatusCode::UNAUTHORIZED.into_response(),
                _ => StatusCode::OK.into_response(),
            };
            async move { response }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Forge { url, seen, answer }
    }

    fn answers(&self, answer: impl FnMut() -> Response + Send + 'static) {
        *self.answer.lock().unwrap() = Box::new(answer);
    }

    /// The requests it got, as `METHOD /path`, with the `Authorization` of each.
    fn requests(&self) -> Vec<(String, String)> {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .map(|(request, headers)| {
                let authorization = headers.get("authorization");
                let authorization = authorization.map(|value| value.to_str().unwrap().to_string());
                (request.clone(), authorization.unwrap_or_default())
            })
            .collect()
    }

    fn exchanges(&self) -> usize {
        let requests = self.requests();
        let exchange = |(request, _): &&(String, String)| request.starts_with("POST /app/");
        requests.iter().filter(exchange).count()
    }
}

fn minted(token: &str, expires_at: &str) -> Response {
    let body = serde_json::json!({ "token": token, "expires_at": expires_at });
    (StatusCode::CREATED, body.to_string()).into_response()
}

struct World {
    dir: tempfile::TempDir,
    clock: FakeClock,
    pacing: Pacing,
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("key.pem"), pkcs1()).unwrap();
        let clock = FakeClock::at(T0);
        let pacing = Pacing::with_jitter(Arc::new(clock.clone()), Arc::new(|ceiling| ceiling));
        World { dir, clock, pacing }
    }

    fn app(&self) -> App {
        App {
            app_id: 1234,
            installation_id: 5678,
            private_key_file: self.dir.path().join("key.pem"),
        }
    }

    /// The transport of the App's credential, on an instance with `api` and those `origins`,
    /// as each connection starts one.
    fn transport(&self, api: &Url, origins: &[&Url]) -> Transport {
        let from = ExchangeSpec::new(self.app(), api, declared(PATH));
        let paced = self
            .pacing
            .paced("gh", "c", InstanceBudgets::default(), Schedule::default());
        Transport::new(
            http(),
            Credential {
                origins: origins.iter().map(|url| url.origin()).collect(),
                token: Token::Exchanged(self.pacing.exchange("c", from)),
            },
            Presentation::TokenExchange {
                path: PATH.into(),
                token_field: "token".into(),
                expires_field: "expires_at".into(),
            },
            &["rest".to_string()],
            paced,
        )
    }

    fn service(&self, forge: &Forge) -> HttpService {
        self.transport(&forge.url, &[&forge.url]).service()
    }
}

async fn get(service: &HttpService, url: Url) -> Result<http::Response<Bytes>, TransportError> {
    let mut request = Request::get(url.as_str()).body(Bytes::new()).unwrap();
    request.extensions_mut().insert(Bucket("rest"));
    send(service, request).await
}

/// A JWT's claims, once its signature is checked against the App's key.
fn claims(authorization: &str) -> serde_json::Value {
    let jwt = authorization.strip_prefix("Bearer ").unwrap();
    let [header, claims, signature] = jwt.split('.').collect::<Vec<_>>()[..] else {
        panic!("not a JWT");
    };
    let decoded = |part: &str| BASE64URL_NOPAD.decode(part.as_bytes()).unwrap();
    let public = UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, key().public_key());
    public
        .verify(format!("{header}.{claims}").as_bytes(), &decoded(signature))
        .expect("the App's key signed it");
    let header: serde_json::Value = serde_json::from_slice(&decoded(header)).unwrap();
    assert_eq!(header, serde_json::json!({ "alg": "RS256", "typ": "JWT" }));
    serde_json::from_slice(&decoded(claims)).unwrap()
}

/// PROTO-23: the engine signs the JWT, with claims it sets, and presents what it gets for it.
#[tokio::test]
async fn a_jwt_the_engine_signs_gets_the_token_a_request_carries() {
    for key in [pkcs1(), pkcs8()] {
        let (world, forge) = (World::new(), Forge::new().await);
        std::fs::write(world.dir.path().join("key.pem"), key).unwrap();
        let service = world.service(&forge);
        get(&service, forge.url.join("x").unwrap()).await.unwrap();

        let requests = forge.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].0, "POST /app/installations/5678/access_tokens");
        let now = T0.as_second();
        let expected = serde_json::json!({ "iss": "1234", "iat": now - 60, "exp": now + 540 });
        assert_eq!(claims(&requests[0].1), expected);
        assert_eq!(requests[1], ("GET /x".into(), "Bearer ghs_1".into()));
        // The exchange draws on no bucket.
        assert_eq!(world.pacing.requests_sent("gh", "rest"), 1);
    }
}

/// PROTO-A9: the JWT goes to the API origin alone, wherever the request that needs a token
/// goes; and a request to an origin outside the instance's list goes without one, and asks
/// for none.
#[tokio::test]
async fn the_jwt_goes_to_the_api_origin_only() {
    let world = World::new();
    let (api, web, elsewhere) = (Forge::new().await, Forge::new().await, Forge::new().await);
    let service = world.transport(&api.url, &[&api.url, &web.url]).service();

    get(&service, elsewhere.url.join("x").unwrap())
        .await
        .unwrap();
    assert_eq!(elsewhere.requests(), [("GET /x".into(), String::new())]);
    assert_eq!(api.requests(), [], "no token is got for it");

    get(&service, web.url.join("y").unwrap()).await.unwrap();
    assert_eq!(web.requests(), [("GET /y".into(), "Bearer ghs_1".into())]);
    assert_eq!(api.exchanges(), 1);
    assert_eq!(api.requests().len(), 1);
}

/// ADR 0011: whatever path a connector names stays under the API root.
#[test]
fn a_path_stays_under_the_api_root() {
    let world = World::new();
    let url = |root: &str, path: &str| {
        let root = Url::parse(root).unwrap();
        let from = ExchangeSpec::new(world.app(), &root, declared(path));
        from.url.to_string()
    };
    assert_eq!(
        url("https://api.github.com/", PATH),
        "https://api.github.com/app/installations/5678/access_tokens"
    );
    assert_eq!(
        url("https://forge.example:3000/api/v3/", PATH),
        "https://forge.example:3000/api/v3/app/installations/5678/access_tokens"
    );
    for path in [
        "//evil.example/x",
        "https://evil.example/x",
        "\\\\evil.example/x",
        "@evil.example/x",
        "../../x?y=z#w",
    ] {
        let url = Url::parse(&url("https://api.github.com/", path)).unwrap();
        assert_eq!(url.origin().ascii_serialization(), "https://api.github.com");
        assert_eq!(
            (url.query(), url.fragment(), url.username()),
            (None, None, "")
        );
    }
}

/// A token serves every connection of the credential for as long as it has ten minutes left,
/// then another is got, with the key as it is by then.
#[tokio::test]
async fn a_token_is_kept_then_renewed_before_it_expires() {
    let (world, forge) = (World::new(), Forge::new().await);
    let url = forge.url.join("x").unwrap();
    let next = Arc::new(StdMutex::new(1));
    let clock = world.clock.clone();
    forge.answers(move || {
        let mut next = next.lock().unwrap();
        let token = format!("ghs_{next}");
        *next += 1;
        let expires_at = clock.now() + SignedDuration::from_hours(1);
        minted(&token, &expires_at.to_string())
    });
    let presented = || forge.requests().last().unwrap().1.clone();

    get(&world.service(&forge), url.clone()).await.unwrap();
    world.clock.advance(SignedDuration::from_mins(49));
    get(&world.service(&forge), url.clone()).await.unwrap();
    assert_eq!(
        (presented().as_str(), forge.exchanges()),
        ("Bearer ghs_1", 1)
    );

    let transport = world.transport(&forge.url, &[&forge.url]);
    let expires_at = transport.token_expires_at().await.unwrap();
    assert_eq!(expires_at, Some(T0 + SignedDuration::from_hours(1)));

    world.clock.advance(SignedDuration::from_mins(1));
    std::fs::write(world.dir.path().join("key.pem"), pkcs8()).unwrap();
    get(&world.service(&forge), url).await.unwrap();
    assert_eq!(
        (presented().as_str(), forge.exchanges()),
        ("Bearer ghs_2", 2)
    );
}

/// Requests side by side get one token.
#[tokio::test]
async fn requests_side_by_side_share_one_exchange() {
    let (world, forge) = (World::new(), Forge::new().await);
    let service = world.service(&forge);
    let url = forge.url.join("x").unwrap();
    let requests = (0..8).map(|_| get(&service, url.clone()));
    for answered in futures_util::future::join_all(requests).await {
        assert_eq!(answered.unwrap().status(), 200);
    }
    assert_eq!(forge.exchanges(), 1);
}

/// A token the forge no longer takes, its App reinstalled for instance, isn't kept for the
/// rest of its hour.
#[tokio::test]
async fn a_token_the_forge_refuses_is_got_again() {
    let (world, forge) = (World::new(), Forge::new().await);
    let service = world.service(&forge);
    let refused = get(&service, forge.url.join("refused").unwrap()).await;
    assert_eq!(refused.unwrap().status(), 401);
    get(&service, forge.url.join("x").unwrap()).await.unwrap();
    assert_eq!(forge.exchanges(), 2);
    assert_eq!(forge.requests().last().unwrap().1, "Bearer ghs_2");
}

async fn refusal(world: &World, forge: &Forge) -> NoToken {
    let transport = world.transport(&forge.url, &[&forge.url]);
    transport.token_expires_at().await.unwrap_err()
}

/// What a person can check is said, without a word of the forge's; and the origin of a
/// refusal is up: it doesn't back off, which would hold other credentials.
#[tokio::test]
async fn a_refusal_says_what_to_check() {
    let (world, forge) = (World::new(), Forge::new().await);
    for (status, hint) in [
        (401, "check app_id and private_key_file"),
        (403, "isn't suspended"),
        (404, "check installation_id"),
        (422, "check app_id, installation_id"),
    ] {
        let status = StatusCode::from_u16(status).unwrap();
        forge.answers(move || (status, "SENTINEL words of the forge").into_response());
        let NoToken::Refused(error) = refusal(&world, &forge).await else {
            panic!("{status} passes by itself");
        };
        let error = error.to_string();
        assert!(
            error.contains(status.as_str()) && error.contains(hint),
            "{error}"
        );
        assert!(!error.contains("SENTINEL"), "{error}");
        assert_eq!(world.pacing.held_until("gh", "c"), None);
    }
    // To a connector, a request that got no token is one that got no answer.
    let answered = get(&world.service(&forge), forge.url.join("x").unwrap()).await;
    assert_eq!(answered.unwrap_err(), TransportError::Unavailable);
}

/// Each request of a cycle would be refused as the first was: none asks again before the next
/// probe does, which finds the App put right.
#[tokio::test]
async fn a_refused_app_is_asked_for_a_token_again_by_a_probe_alone() {
    let (world, forge) = (World::new(), Forge::new().await);
    let transport = world.transport(&forge.url, &[&forge.url]);
    let (service, url) = (transport.clone().service(), forge.url.join("x").unwrap());
    forge.answers(|| StatusCode::NOT_FOUND.into_response());
    let requests = (0..4).map(|_| get(&service, url.clone()));
    for answered in futures_util::future::join_all(requests).await {
        assert_eq!(answered.unwrap_err(), TransportError::Unavailable);
    }
    assert_eq!(forge.requests().len(), 1);

    assert!(matches!(
        transport.token_expires_at().await,
        Err(NoToken::Refused(_))
    ));
    forge.answers(|| minted("ghs_1", "2026-05-28T21:26:40Z"));
    get(&service, url.clone()).await.unwrap_err();
    assert_eq!(forge.exchanges(), 2);
    transport.token_expires_at().await.unwrap();
    get(&service, url).await.unwrap();
    assert_eq!(forge.exchanges(), 3);
}

/// ENG-13: of requests side by side that find the forge down, each waits for the backoff that
/// the one before it fed.
#[tokio::test]
async fn requests_side_by_side_wait_for_each_others_backoff() {
    let (world, forge) = (World::new(), Forge::new().await);
    let transport = world.transport(&forge.url, &[&forge.url]);
    let asked = Arc::new(StdMutex::new(Vec::new()));
    let (clock, times) = (world.clock.clone(), asked.clone());
    forge.answers(move || {
        let since = clock.now().duration_since(T0);
        times.lock().unwrap().push(since.as_secs());
        StatusCode::BAD_GATEWAY.into_response()
    });
    let requests = (0..4).map(|_| transport.token_expires_at());
    for answered in futures_util::future::join_all(requests).await {
        assert!(matches!(answered, Err(NoToken::Transient(_))));
    }
    // 30 s, then twice as long each time.
    assert_eq!(*asked.lock().unwrap(), [0, 30, 90, 210]);
}

#[tokio::test]
async fn an_answer_without_its_fields_is_unreadable() {
    let (world, forge) = (World::new(), Forge::new().await);
    for (body, field) in [
        (r#"{"expires_at":"2026-05-28T21:26:40Z"}"#, "token"),
        (r#"{"token":"ghs_SENTINEL"}"#, "expires_at"),
        (
            r#"{"token":"ghs_SENTINEL","expires_at":"soon"}"#,
            "expires_at",
        ),
        ("ghs_SENTINEL", "line 1"),
    ] {
        forge.answers(move || (StatusCode::CREATED, body).into_response());
        let NoToken::Refused(error) = refusal(&world, &forge).await else {
            panic!("{body} passes by itself");
        };
        let shown = format!("{error} {error:?}");
        assert!(shown.contains(field), "{shown}");
        assert!(!shown.contains("SENTINEL"), "{shown}");
    }
}

/// ENG-13: a forge that is down, or throttles, is asked again once its backoff ends.
#[tokio::test]
async fn an_exchange_waits_for_the_origins_backoff_and_feeds_it() {
    let (world, forge) = (World::new(), Forge::new().await);
    forge.answers(|| StatusCode::BAD_GATEWAY.into_response());
    let down = refusal(&world, &forge).await;
    assert!(matches!(
        down,
        NoToken::Transient(TransportError::Unavailable)
    ));
    let held = world.pacing.held_until("gh", "c").unwrap();
    assert_eq!(held, T0 + SignedDuration::from_secs(30));

    // GitHub's throttling can be a `403`.
    for status in [StatusCode::TOO_MANY_REQUESTS, StatusCode::FORBIDDEN] {
        forge.answers(move || (status, [("retry-after", "120")]).into_response());
        let throttled = refusal(&world, &forge).await;
        assert!(
            matches!(
                throttled,
                NoToken::Transient(TransportError::Held { retry_after: 120 })
            ),
            "{throttled:?}"
        );
    }
    let held = world.pacing.held_until("gh", "c").unwrap();
    forge.answers(|| minted("ghs_1", "2026-05-29T21:26:40Z"));
    get(&world.service(&forge), forge.url.join("x").unwrap())
        .await
        .unwrap();
    assert!(world.clock.now() >= held, "it waited");
}

#[tokio::test]
async fn a_key_that_isnt_one_is_refused_before_anything_is_sent() {
    let (world, forge) = (World::new(), Forge::new().await);
    let key = world.dir.path().join("key.pem");
    for text in [
        "ghp_SENTINEL".to_string(),
        pem("PRIVATE KEY", b"SENTINEL"),
        pem("CERTIFICATE", b"SENTINEL"),
    ] {
        std::fs::write(&key, text).unwrap();
        let NoToken::Refused(error) = refusal(&world, &forge).await else {
            panic!("a key that isn't one passes by itself");
        };
        let shown = format!("{error} {error:?}");
        assert!(
            shown.contains("isn't an RSA private key in PEM form"),
            "{shown}"
        );
        assert!(!shown.contains("SENTINEL"), "{shown}");
    }
    std::fs::remove_file(&key).unwrap();
    let NoToken::Refused(error) = refusal(&world, &forge).await else {
        panic!("a key that isn't there passes by itself");
    };
    assert!(
        error
            .to_string()
            .starts_with("reading its private_key_file")
    );
    assert_eq!(forge.requests(), []);
}

#[test]
fn neither_the_key_nor_a_token_shows_in_debug_output() {
    let world = World::new();
    let api = Url::parse("https://api.github.com/").unwrap();
    let from = ExchangeSpec::new(world.app(), &api, declared(PATH));
    let exchange = Exchange::new(from);
    exchange.state.try_lock().unwrap().minted = Some(Minted {
        token: Secret::new("ghs_SENTINEL"),
        expires_at: T0,
        renewed_from: T0,
    });
    let shown = format!("{exchange:?}");
    assert!(
        shown.contains("5678") && !shown.contains("SENTINEL"),
        "{shown}"
    );
    assert!(!shown.contains("BEGIN"), "{shown}");
    assert!(Path::new(&exchange.from.app.private_key_file).exists());
}
