//! [`ChaosRequestBuilder`]: build a request with custom headers, then send
//! it through a [`ChaosSession`]'s rule set.

use std::fmt::Display;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::Method;
use serde::Serialize;

use crate::{ChaosError, ChaosResponse, ChaosSession};

/// A request being built against a [`ChaosSession`], created with
/// [`ChaosSession::request_builder`].
///
/// Mirrors the parts of `reqwest::RequestBuilder` that change what goes
/// over the wire: headers, auth and body. Like reqwest, a bad header name
/// or value (or a body that fails to serialize) doesn't fail the builder
/// call itself; the first such error is returned from [`Self::send`].
///
/// ```no_run
/// # async fn run() -> Result<(), rs_chaos::ChaosError> {
/// use rs_chaos::ChaosSession;
/// use reqwest::Method;
///
/// let chaos = ChaosSession::new(reqwest::Client::new());
/// let resp = chaos
///     .request_builder(Method::GET, "https://staging.example.com/me")
///     .bearer_auth("my-token")
///     .header("x-request-id", "abc-123")
///     .send()
///     .await?;
/// # Ok(()) }
/// ```
#[must_use = "a request builder does nothing until you call `.send()`"]
pub struct ChaosRequestBuilder<'a> {
    session: &'a ChaosSession,
    method: Method,
    url: String,
    headers: HeaderMap,
    body: Option<Vec<u8>>,
    error: Option<ChaosError>,
}

impl<'a> ChaosRequestBuilder<'a> {
    pub(crate) fn new(session: &'a ChaosSession, method: Method, url: &str) -> Self {
        Self {
            session,
            method,
            url: url.to_string(),
            headers: HeaderMap::new(),
            body: None,
            error: None,
        }
    }

    /// Adds a header. Repeating a name appends another value rather than
    /// replacing it, the same as `reqwest::RequestBuilder::header`.
    pub fn header<K, V>(mut self, key: K, value: V) -> Self
    where
        HeaderName: TryFrom<K>,
        <HeaderName as TryFrom<K>>::Error: Display,
        HeaderValue: TryFrom<V>,
        <HeaderValue as TryFrom<V>>::Error: Display,
    {
        if self.error.is_some() {
            return self;
        }
        let name = match HeaderName::try_from(key) {
            Ok(n) => n,
            Err(e) => {
                self.error = Some(ChaosError::InvalidHeader(format!("bad header name: {e}")));
                return self;
            }
        };
        match HeaderValue::try_from(value) {
            Ok(v) => {
                self.headers.append(name, v);
            }
            Err(e) => {
                self.error = Some(ChaosError::InvalidHeader(format!(
                    "bad value for header {name}: {e}"
                )));
            }
        }
        self
    }

    /// Adds every header in `headers`, appending to any already set.
    pub fn headers(mut self, headers: HeaderMap) -> Self {
        for (name, value) in headers.iter() {
            self.headers.append(name.clone(), value.clone());
        }
        self
    }

    /// Sets `Authorization: Bearer <token>`, marked sensitive so it's
    /// redacted from `Debug` output.
    pub fn bearer_auth<T: Display>(mut self, token: T) -> Self {
        if self.error.is_some() {
            return self;
        }
        match HeaderValue::try_from(format!("Bearer {token}")) {
            Ok(mut v) => {
                v.set_sensitive(true);
                self.headers.insert(AUTHORIZATION, v);
            }
            Err(e) => {
                self.error = Some(ChaosError::InvalidHeader(format!("bad bearer token: {e}")));
            }
        }
        self
    }

    /// Sets a raw body. No `Content-Type` is assumed; set one with
    /// [`Self::header`] if the server needs it.
    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// Sets a JSON body, and `Content-Type: application/json` unless a
    /// `Content-Type` was already set, the same as
    /// `reqwest::RequestBuilder::json`.
    pub fn json<T: Serialize + ?Sized>(mut self, json: &T) -> Self {
        if self.error.is_some() {
            return self;
        }
        match serde_json::to_vec(json) {
            Ok(b) => {
                if !self.headers.contains_key(CONTENT_TYPE) {
                    self.headers
                        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                }
                self.body = Some(b);
            }
            Err(e) => self.error = Some(ChaosError::Json(e)),
        }
        self
    }

    /// Sends the request through the session's rule set. The headers and
    /// body only go over the wire when the request actually reaches the
    /// backend (passthrough, or a forwarded `Latency` fault).
    pub async fn send(self) -> Result<ChaosResponse, ChaosError> {
        if let Some(e) = self.error {
            return Err(e);
        }
        self.session
            .execute(self.method, &self.url, self.body, self.headers)
            .await
    }
}
