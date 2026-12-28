// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A GitHub App's installation tokens, which the engine gets itself (PROTO-23, ADR 0011).
//!
//! It builds a JWT with claims it sets, signs it with the App's private key, and posts it
//! under the instance's API root, which the configuration gives: a connector says at which
//! path, and which fields of the answer to read, nothing else. One that chose the URL or the
//! claims would make the engine a signing oracle, since the JWT gets a token of every
//! installation of the App.
//!
//! A token lasts an hour. It is kept in memory alone, shared by every connector the
//! credential starts for as long as the process lives, and renewed before it expires. The
//! private key is read again at each renewal, so a rotated one is taken without a restart.
//!
//! The request draws on no bucket: the forge counts it on the App, whose installations'
//! budgets it leaves alone. It waits for the origin's backoff, and feeds it, like any other.

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::KeyPair;
use aws_lc_rs::signature::RSA_PKCS1_SHA256;
use data_encoding::BASE64URL_NOPAD;
use http::header::{ACCEPT, AUTHORIZATION};
use http::{HeaderValue, StatusCode};
use jiff::{SignedDuration, Timestamp};
use rustls_pki_types::PrivateKeyDer;
use rustls_pki_types::pem::PemObject;
use strait_sdk::protocol::Unreadable;
use strait_sdk::transport::TransportError;
use tokio::sync::Mutex;
use url::Url;

use crate::AppError;
use crate::config::App;
use crate::pacing::Paced;
use crate::pacing::backoff::Failure;
use crate::pacing::transport::{SILENCE_TIMEOUT, retry_after};
use crate::secret::Secret;

/// How long before it expires a token is renewed, so that a Git command that took it has
/// time to end.
const RENEWED_AHEAD: SignedDuration = SignedDuration::from_mins(10);

/// How far back a JWT is dated, for a forge whose clock is behind this one's, and how long
/// it lasts from now: GitHub takes ten minutes at most.
const BACKDATED: SignedDuration = SignedDuration::from_mins(1);
const JWT_LIFE: SignedDuration = SignedDuration::from_mins(9);

/// What stands for the credential's installation in a connector's path.
const INSTALLATION: &str = "{installation_id}";

/// What gets a credential's tokens: the App's installation and its key, from the
/// configuration, where under the instance's API root, and the fields of the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExchangeSpec {
    app: App,
    url: Url,
    token_field: String,
    expires_field: String,
}

/// What a connector's manifest says of the exchange.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Declared<'a> {
    pub(crate) path: &'a str,
    pub(crate) token_field: &'a str,
    pub(crate) expires_field: &'a str,
}

impl ExchangeSpec {
    /// The exchange of `app` at the path declared under `api_root`. Whatever a connector
    /// names there stays under it.
    pub(crate) fn new(app: App, api_root: &Url, declared: Declared<'_>) -> Self {
        let Declared {
            path,
            token_field,
            expires_field,
        } = declared;
        let mut url = api_root.clone();
        let path = path.replace(INSTALLATION, &app.installation_id.to_string());
        let root = api_root.path().trim_end_matches('/');
        url.set_path(&format!("{root}/{}", path.trim_start_matches('/')));
        ExchangeSpec {
            app,
            url,
            token_field: token_field.to_string(),
            expires_field: expires_field.to_string(),
        }
    }
}

/// The installation token of one credential, got when it is first needed.
#[derive(Debug)]
pub(crate) struct Exchange {
    from: ExchangeSpec,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    minted: Option<Minted>,
    /// Whether the last exchange was refused, for a reason that lasts: only a probe asks
    /// again.
    refused: bool,
}

#[derive(Debug, Clone)]
struct Minted {
    token: Secret,
    expires_at: Timestamp,
    /// From when it is renewed.
    renewed_from: Timestamp,
}

/// Why there is no token.
#[derive(Debug)]
pub(crate) enum NoToken {
    /// It passes by itself: the forge doesn't answer, or asks to wait.
    Transient(TransportError),
    /// It lasts until a person does something.
    Refused(AppError),
}

impl From<AppError> for NoToken {
    fn from(error: AppError) -> Self {
        NoToken::Refused(error)
    }
}

impl Exchange {
    pub(crate) fn new(from: ExchangeSpec) -> Self {
        Exchange {
            from,
            state: Mutex::default(),
        }
    }

    pub(crate) fn is_from(&self, from: &ExchangeSpec) -> bool {
        self.from == *from
    }

    /// The id of the installation its tokens are of.
    pub(crate) fn installation(&self) -> u64 {
        self.from.app.installation_id
    }

    /// The current token, renewed first if it is about to expire. Once an exchange is
    /// refused, there is none until a probe gets one: every request would be refused too.
    pub(crate) async fn token(
        &self,
        client: &reqwest::Client,
        paced: &Paced,
    ) -> Result<Secret, NoToken> {
        let current = self.current(client, paced, false).await;
        current.map(|minted| minted.token)
    }

    /// When the current token expires, as the forge said when it gave it (GH-9): what a probe
    /// asks first.
    pub(crate) async fn expires_at(
        &self,
        client: &reqwest::Client,
        paced: &Paced,
    ) -> Result<Timestamp, NoToken> {
        let current = self.current(client, paced, true).await;
        current.map(|minted| minted.expires_at)
    }

    /// Forgets the token the forge refused, unless another took its place since: the next
    /// request gets a new one.
    pub(crate) async fn forget(&self, presented: &HeaderValue) {
        let mut state = self.state.lock().await;
        let current = state.minted.as_ref();
        let current = current.and_then(|minted| bearer(&minted.token));
        if current.as_ref() == Some(presented) {
            state.minted = None;
        }
    }

    async fn current(
        &self,
        client: &reqwest::Client,
        paced: &Paced,
        probes: bool,
    ) -> Result<Minted, NoToken> {
        let origin = self.from.url.origin().ascii_serialization();
        loop {
            let mut state = self.state.lock().await;
            if let Some(minted) = self.fresh(&state.minted, paced) {
                return Ok(minted);
            }
            if state.refused && !probes {
                return Err(NoToken::Transient(TransportError::Unavailable));
            }
            // Looked at under the lock: a request before this one may have begun it.
            if paced.backing_off(&origin).is_none() {
                let minted = self.mint(client, paced, &origin).await;
                state.refused = matches!(minted, Err(NoToken::Refused(_)));
                let minted = minted?;
                tracing::debug!(
                    credential = %paced.credential,
                    expires_at = %minted.expires_at,
                    "got an installation token"
                );
                return Ok(state.minted.insert(minted).clone());
            }
            // Waited for without it: each request may wait only so long.
            drop(state);
            let held = |held| NoToken::Transient(TransportError::from(held));
            paced.ready(&origin).await.map_err(held)?;
        }
    }

    fn fresh(&self, minted: &Option<Minted>, paced: &Paced) -> Option<Minted> {
        let now = paced.now();
        minted.clone().filter(|minted| now < minted.renewed_from)
    }

    /// Exchanges a JWT for a token.
    async fn mint(
        &self,
        client: &reqwest::Client,
        paced: &Paced,
        origin: &str,
    ) -> Result<Minted, NoToken> {
        let now = paced.now();
        let jwt = bearer(&jwt(&self.from.app, now)?).ok_or(AppError::Key)?;
        let request = client
            .post(self.from.url.clone())
            .header(ACCEPT, "application/json")
            .header(AUTHORIZATION, jwt)
            .timeout(SILENCE_TIMEOUT);
        let unavailable = |retry_after| {
            paced.fail(origin, Failure::Unavailable, retry_after);
            NoToken::Transient(TransportError::Unavailable)
        };
        let response = request.send().await.map_err(|_| unavailable(None))?;
        let status = response.status();
        let wait = retry_after(response.headers(), now);
        if status.is_server_error() {
            return Err(unavailable(wait));
        }
        // GitHub throttles with a `403` too, which then says how long to wait.
        if status == StatusCode::TOO_MANY_REQUESTS
            || (status == StatusCode::FORBIDDEN && wait.is_some())
        {
            paced.fail(origin, Failure::RateLimited, wait);
            let retry_after = wait.unwrap_or(BACKDATED).as_secs().unsigned_abs();
            return Err(NoToken::Transient(TransportError::Held { retry_after }));
        }
        if !status.is_success() {
            return Err(AppError::Refused(status.as_u16()).into());
        }
        let body = response.bytes().await.map_err(|_| unavailable(None))?;
        paced.succeed(origin);
        // Where, never serde's message, which quotes the forge's values (ADR 0016).
        let answer: serde_json::Value = serde_json::from_slice(&body).map_err(|error| {
            AppError::Unreadable(Unreadable::Body {
                line: error.line() as u64,
                column: error.column() as u64,
            })
        })?;
        let field = |name: &str| {
            let field = answer.get(name).and_then(serde_json::Value::as_str);
            let missing = || Unreadable::MissingField { field: name.into() };
            field.ok_or_else(|| AppError::Unreadable(missing()))
        };
        let token = Secret::new(field(&self.from.token_field)?);
        let expires_at: Timestamp = field(&self.from.expires_field)?.parse().map_err(|_| {
            let field = self.from.expires_field.clone();
            AppError::Unreadable(Unreadable::MissingField { field })
        })?;
        let life = expires_at.duration_since(now).max(SignedDuration::ZERO);
        // A short-lived one is kept for half its life, rather than got again each time.
        let kept = (life - RENEWED_AHEAD).max(life / 2);
        Ok(Minted {
            token,
            expires_at,
            renewed_from: now.saturating_add(kept).expect("a wait stays in range"),
        })
    }
}

/// A token as a bearer header's value, never shown by its `Debug`.
pub(super) fn bearer(token: &Secret) -> Option<HeaderValue> {
    let mut value = HeaderValue::from_str(&format!("Bearer {}", token.expose())).ok()?;
    value.set_sensitive(true);
    Some(value)
}

/// The App's JWT at `now`, signed with RS256.
fn jwt(app: &App, now: Timestamp) -> Result<Secret, AppError> {
    let key = private_key(app)?;
    let at = |by: SignedDuration| now.saturating_add(by).expect("a minute stays in range");
    let claims = serde_json::json!({
        "iat": at(-BACKDATED).as_second(),
        "exp": at(JWT_LIFE).as_second(),
        "iss": app.app_id.to_string(),
    });
    let encoded = |value: serde_json::Value| BASE64URL_NOPAD.encode(value.to_string().as_bytes());
    let header = serde_json::json!({ "alg": "RS256", "typ": "JWT" });
    let signed = format!("{}.{}", encoded(header), encoded(claims));
    let mut signature = vec![0; key.public_modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        signed.as_bytes(),
        &mut signature,
    )
    .map_err(|_| AppError::Key)?;
    Ok(Secret::new(format!(
        "{signed}.{}",
        BASE64URL_NOPAD.encode(&signature)
    )))
}

/// The App's private key: PKCS#1, as GitHub gives it, or PKCS#8.
fn private_key(app: &App) -> Result<KeyPair, AppError> {
    let pem = std::fs::read(&app.private_key_file).map_err(AppError::KeyFile)?;
    let key = match PrivateKeyDer::from_pem_slice(&pem) {
        Ok(PrivateKeyDer::Pkcs1(key)) => KeyPair::from_der(key.secret_pkcs1_der()),
        Ok(PrivateKeyDer::Pkcs8(key)) => KeyPair::from_pkcs8(key.secret_pkcs8_der()),
        _ => return Err(AppError::Key),
    };
    key.map_err(|_| AppError::Key)
}

#[cfg(test)]
mod tests;
