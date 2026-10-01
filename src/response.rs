//! [`ChaosResponse`]: either a real `reqwest::Response`, or a
//! [`FakeResponse`] synthesized by an injected fault.

use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE};
use reqwest::{Method, StatusCode, Url};
use serde::de::DeserializeOwned;

use crate::ChaosError;

/// A response that never touched the network. Carries
/// `X-Chaos-Injected: 1` so it's identifiable even if a caller only
/// looks at headers.
#[derive(Debug, Clone)]
pub struct FakeResponse {
    #[allow(dead_code)]
    method: Method,
    url: String,
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl FakeResponse {
    pub(crate) fn new(
        method: Method,
        url: impl Into<String>,
        status: StatusCode,
        body: Vec<u8>,
    ) -> Self {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert("x-chaos-injected", HeaderValue::from_static("1"));
        Self {
            method,
            url: url.into(),
            status,
            headers,
            body,
        }
    }
}

/// Returned by every [`crate::ChaosSession`] request method. Either a real
/// `reqwest::Response` (passthrough, or a forwarded `Latency` fault) or a
/// [`FakeResponse`] (every other fault, or a mocked `Latency` fault).
pub enum ChaosResponse {
    Real(reqwest::Response),
    Fake(FakeResponse),
}

impl std::fmt::Debug for ChaosResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Real(r) => f
                .debug_struct("ChaosResponse::Real")
                .field("status", &r.status())
                .finish(),
            Self::Fake(fr) => f.debug_tuple("ChaosResponse::Fake").field(fr).finish(),
        }
    }
}

impl ChaosResponse {
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Real(r) => r.status(),
            Self::Fake(f) => f.status,
        }
    }

    pub fn ok(&self) -> bool {
        !self.status().is_client_error() && !self.status().is_server_error()
    }

    pub fn headers(&self) -> &HeaderMap {
        match self {
            Self::Real(r) => r.headers(),
            Self::Fake(f) => &f.headers,
        }
    }

    pub fn url(&self) -> Option<Url> {
        match self {
            Self::Real(r) => Some(r.url().clone()),
            Self::Fake(f) => Url::parse(&f.url).ok(),
        }
    }

    /// `true` for any response synthesized by a fault (every `Fake`
    /// variant); `false` for a genuine response from the backend.
    pub fn is_chaos_injected(&self) -> bool {
        matches!(self, Self::Fake(_))
    }

    pub async fn bytes(self) -> Result<Vec<u8>, ChaosError> {
        match self {
            Self::Real(r) => Ok(r.bytes().await?.to_vec()),
            Self::Fake(f) => Ok(f.body),
        }
    }

    pub async fn text(self) -> Result<String, ChaosError> {
        match self {
            Self::Real(r) => Ok(r.text().await?),
            Self::Fake(f) => Ok(String::from_utf8_lossy(&f.body).into_owned()),
        }
    }

    pub async fn json<T: DeserializeOwned>(self) -> Result<T, ChaosError> {
        match self {
            Self::Real(r) => Ok(r.json::<T>().await?),
            Self::Fake(f) => Ok(serde_json::from_slice(&f.body)?),
        }
    }

    /// Mirrors `reqwest::Response::error_for_status`: `Err` if the status
    /// is 4xx/5xx (for a `Fake`, that includes a chaos-injected status).
    pub fn error_for_status(self) -> Result<Self, ChaosError> {
        match self {
            Self::Real(r) => r
                .error_for_status()
                .map(Self::Real)
                .map_err(ChaosError::from),
            Self::Fake(f) => {
                if f.status.is_client_error() || f.status.is_server_error() {
                    Err(ChaosError::InjectedStatus { status: f.status })
                } else {
                    Ok(Self::Fake(f))
                }
            }
        }
    }
}
