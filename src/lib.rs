//! `rs_chaos` (crate name `rs-chaos`): async fault-injection middleware
//! for `reqwest` clients.
//!
//! Wraps a `reqwest::Client` and injects configurable faults (latency,
//! timeout, connection drop, malformed response, status override) based
//! on rules matched against method + URL. Every request is recorded in
//! an event log so tests can assert on what actually fired.
//!
//! Unlike a transparent proxy, `ChaosSession` is a facade: it exposes its
//! own `get`/`post_json`/`request` methods rather than subclassing
//! `reqwest::Client` (Rust has no inheritance). Code under test must be
//! written against `ChaosSession` (or a trait it implements), not against
//! `reqwest::Client` directly. See the README's Compatibility section.

use std::collections::{BTreeMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use regex::Regex;
use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};
use serde::Serialize;

mod request;
mod response;
pub use request::ChaosRequestBuilder;
pub use response::{ChaosResponse, FakeResponse};

/// HTTP methods allowed to reach a real backend by default: read-only,
/// side-effect-free methods. Widen explicitly via
/// [`ChaosSession::real_methods`] to allow state-changing methods through.
pub const SAFE_METHODS: &[&str] = &["GET", "HEAD", "OPTIONS"];

/// The kind of failure a [`ChaosRule`] injects.
///
/// Represented as an enum, not a string: a typo in the fault kind is a
/// compile error, not a rule that silently falls through to a real
/// request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Delay, then either return a mocked response or (if every guard
    /// agrees) forward to the real backend.
    Latency,
    /// Raise a timeout error. Never touches the network.
    Timeout,
    /// Raise a connection-drop error. Never touches the network.
    ConnectionDrop,
    /// Return 200 with an invalid JSON body. Never touches the network.
    Malformed,
    /// Return a configured status code with a fake error body. Never
    /// touches the network.
    StatusOverride,
}

/// Errors `ChaosSession` can return: either an injected fault or a
/// passthrough failure from the underlying `reqwest` call.
#[derive(Debug, thiserror::Error)]
pub enum ChaosError {
    #[error("[chaos:{rule}] simulated timeout for {method} {url}")]
    Timeout {
        rule: String,
        method: String,
        url: String,
    },

    #[error("[chaos:{rule}] simulated connection drop for {method} {url}")]
    ConnectionDrop {
        rule: String,
        method: String,
        url: String,
    },

    #[error("invalid chaos rule: {0}")]
    InvalidRule(String),

    #[error("chaos-injected status {status}")]
    InjectedStatus { status: StatusCode },

    #[error("invalid header: {0}")]
    InvalidHeader(String),

    #[error("invalid json: {0}")]
    Json(#[from] serde_json::Error),

    #[error(transparent)]
    Request(#[from] reqwest::Error),
}

/// A fault-injection rule: when it fires (method + URL regex +
/// probability), what it does.
///
/// Built with chaining setters. The two fallible ones (`url_pattern`,
/// `probability`) return `Result` so a bad regex or an out-of-range
/// probability is caught at rule construction, not silently ignored:
///
/// ```
/// use rs_chaos::{ChaosRule, Fault};
/// let rule = ChaosRule::new("drop-health", Fault::ConnectionDrop)
///     .url_pattern(r"/health.*").unwrap()
///     .probability(1.0).unwrap();
/// ```
#[derive(Debug, Clone)]
pub struct ChaosRule {
    name: String,
    #[allow(dead_code)]
    url_pattern_str: String,
    compiled: Regex,
    method: String, // "*" or an uppercase HTTP method
    probability: f64,
    fault: Fault,
    latency: Duration,
    status_code: u16,
    is_mock: bool,
}

impl ChaosRule {
    /// A rule matching any method and any URL (`.*`) with probability 1.0.
    /// Narrow it with `url_pattern`, `method`, and `probability`.
    pub fn new(name: impl Into<String>, fault: Fault) -> Self {
        Self {
            name: name.into(),
            url_pattern_str: ".*".to_string(),
            compiled: Regex::new(".*").expect("'.*' is always a valid regex"),
            method: "*".to_string(),
            probability: 1.0,
            fault,
            latency: Duration::from_secs(2),
            status_code: 500,
            is_mock: true,
        }
    }

    /// Regex (matched with `find`, i.e. search-not-anchor) against the
    /// request URL. Errors if `pattern` doesn't compile.
    pub fn url_pattern(mut self, pattern: &str) -> Result<Self, ChaosError> {
        self.compiled = Regex::new(pattern)
            .map_err(|e| ChaosError::InvalidRule(format!("bad url_pattern {pattern:?}: {e}")))?;
        self.url_pattern_str = pattern.to_string();
        Ok(self)
    }

    /// HTTP method to match, case-insensitive. Default: any method.
    pub fn method(mut self, method: &str) -> Self {
        self.method = method.to_uppercase();
        self
    }

    /// Chance this rule fires once matched, in `0.0..=1.0`. Errors outside
    /// that range.
    pub fn probability(mut self, p: f64) -> Result<Self, ChaosError> {
        if !(0.0..=1.0).contains(&p) {
            return Err(ChaosError::InvalidRule(format!(
                "probability must be between 0 and 1, got {p}"
            )));
        }
        self.probability = p;
        Ok(self)
    }

    /// Delay applied for [`Fault::Latency`]. Default: 2s.
    pub fn latency(mut self, d: Duration) -> Self {
        self.latency = d;
        self
    }

    /// Status code returned for [`Fault::StatusOverride`]. Default: 500.
    pub fn status_code(mut self, code: u16) -> Self {
        self.status_code = code;
        self
    }

    /// For [`Fault::Latency`] only: whether the backend may still be
    /// reached after the delay. `true` (default) means it never is.
    /// Forwarding additionally requires [`ChaosSession::allow_real`] and
    /// the method being in [`ChaosSession`]'s `real_methods` — see the
    /// README's three-layer guard.
    pub fn is_mock(mut self, v: bool) -> Self {
        self.is_mock = v;
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn fault(&self) -> Fault {
        self.fault
    }

    fn matches(&self, method: &Method, url: &str, rng: &mut StdRng) -> bool {
        if self.method != "*" && self.method != method.as_str() {
            return false;
        }
        if !self.compiled.is_match(url) {
            return false;
        }
        rng.gen::<f64>() < self.probability
    }
}

/// What happened to one request, recorded in [`ChaosSession::events`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// No rule matched; forwarded to the real backend unchanged.
    Passthrough,
    /// A rule raised an error (`Timeout` / `ConnectionDrop`).
    Raised,
    /// A rule returned a fake response, backend never touched.
    Mocked,
    /// A `Latency` rule's delay elapsed and the request was genuinely
    /// forwarded to the real backend.
    Forwarded,
    /// A `Latency` rule asked to forward (`is_mock(false)`) but the
    /// session's real-traffic guard blocked it; a fake response was
    /// returned instead. See `note` for which guard blocked it.
    MockFallback,
}

/// One recorded request. `rule` and `fault` are `None` for passthrough.
#[derive(Debug, Clone)]
pub struct ChaosEvent {
    pub ts: SystemTime,
    pub method: Method,
    pub url: String,
    pub rule: Option<String>,
    pub fault: Option<Fault>,
    pub action: Action,
    pub note: String,
}

/// Counts from the event log: total requests, how many passed through
/// untouched, and how many times each `rule:fault` pair fired.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub requests: usize,
    pub passthrough: usize,
    pub injected: BTreeMap<String, usize>,
}

/// Wraps a `reqwest::Client` and injects faults from its rule set.
///
/// Real traffic for a `Latency` rule with `is_mock(false)` requires all
/// three independent guards to agree:
/// 1. the rule itself (`is_mock(false)`),
/// 2. the session (`allow_real(true)`), and
/// 3. the method being in `real_methods` (default: [`SAFE_METHODS`]).
///
/// If any is missing, the request is mocked and a `WARN`-level log line
/// plus a `MockFallback` event explain why — see
/// [`ChaosSession::events`].
pub struct ChaosSession {
    inner: reqwest::Client,
    rules: Mutex<Vec<ChaosRule>>,
    allow_real: bool,
    real_methods: HashSet<String>,
    rng: Mutex<StdRng>,
    events: Mutex<Vec<ChaosEvent>>,
}

impl ChaosSession {
    /// Wraps `inner`. Defaults: no rules, `allow_real=false`,
    /// `real_methods` = [`SAFE_METHODS`], unseeded RNG.
    pub fn new(inner: reqwest::Client) -> Self {
        Self {
            inner,
            rules: Mutex::new(Vec::new()),
            allow_real: false,
            real_methods: SAFE_METHODS.iter().map(|s| s.to_string()).collect(),
            rng: Mutex::new(StdRng::from_entropy()),
            events: Mutex::new(Vec::new()),
        }
    }

    /// Session-level half of the real-traffic guard (layer 2 of 3).
    pub fn allow_real(mut self, v: bool) -> Self {
        self.allow_real = v;
        self
    }

    /// HTTP methods allowed to reach a real backend (layer 3 of 3).
    /// Default: [`SAFE_METHODS`]. Widen explicitly to allow a
    /// state-changing method, e.g. `["GET", "POST"]`.
    pub fn real_methods<I, S>(mut self, methods: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.real_methods = methods
            .into_iter()
            .map(|s| s.into().to_uppercase())
            .collect();
        self
    }

    /// Seeds the RNG that resolves rule `probability`, so probabilistic
    /// faults are reproducible across runs (e.g. in CI).
    pub fn seed(mut self, seed: u64) -> Self {
        self.rng = Mutex::new(StdRng::seed_from_u64(seed));
        self
    }

    pub fn add_rule(&self, rule: ChaosRule) {
        self.rules.lock().unwrap().push(rule);
    }

    pub fn clear_rules(&self) {
        self.rules.lock().unwrap().clear();
    }

    fn match_rule(&self, method: &Method, url: &str) -> Option<ChaosRule> {
        let rules = self.rules.lock().unwrap();
        let mut rng = self.rng.lock().unwrap();
        rules
            .iter()
            .find(|r| r.matches(method, url, &mut rng))
            .cloned()
    }

    fn record(
        &self,
        method: &Method,
        url: &str,
        rule: Option<&ChaosRule>,
        action: Action,
        note: &str,
    ) {
        let ev = ChaosEvent {
            ts: SystemTime::now(),
            method: method.clone(),
            url: url.to_string(),
            rule: rule.map(|r| r.name.clone()),
            fault: rule.map(|r| r.fault),
            action,
            note: note.to_string(),
        };
        match rule {
            Some(r) => log::info!(
                "{} {} rule={} fault={:?} action={:?} {}",
                method,
                url,
                r.name,
                ev.fault,
                action,
                note
            ),
            None => log::debug!("{} {} action={:?}", method, url, action),
        }
        self.events.lock().unwrap().push(ev);
    }

    /// All recorded requests, in order, passthrough included.
    pub fn events(&self) -> Vec<ChaosEvent> {
        self.events.lock().unwrap().clone()
    }

    /// Events where a rule fired (passthrough excluded), optionally
    /// filtered to one rule by name.
    pub fn fired(&self, rule: Option<&str>) -> Vec<ChaosEvent> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.rule.is_some() && rule.is_none_or(|n| e.rule.as_deref() == Some(n)))
            .cloned()
            .collect()
    }

    pub fn summary(&self) -> Summary {
        let events = self.events.lock().unwrap();
        let mut injected: BTreeMap<String, usize> = BTreeMap::new();
        for e in events.iter().filter(|e| e.rule.is_some()) {
            let key =
                format!("{}:{:?}", e.rule.as_deref().unwrap(), e.fault.unwrap()).to_lowercase();
            *injected.entry(key).or_default() += 1;
        }
        Summary {
            requests: events.len(),
            passthrough: events.iter().filter(|e| e.rule.is_none()).count(),
            injected,
        }
    }

    pub fn clear_events(&self) {
        self.events.lock().unwrap().clear();
    }

    /// Starts building a request with custom headers, auth or body. See
    /// [`ChaosRequestBuilder`]. The convenience methods below (`get`,
    /// `post_json`, ...) are shorthands for this with no extra headers.
    pub fn request_builder(&self, method: Method, url: &str) -> ChaosRequestBuilder<'_> {
        ChaosRequestBuilder::new(self, method, url)
    }

    /// Issues a request with no body, through the chaos rule set.
    pub async fn request(&self, method: Method, url: &str) -> Result<ChaosResponse, ChaosError> {
        self.request_builder(method, url).send().await
    }

    /// Issues a request with a raw body, through the chaos rule set.
    pub async fn request_with_body(
        &self,
        method: Method,
        url: &str,
        body: Option<Vec<u8>>,
    ) -> Result<ChaosResponse, ChaosError> {
        self.execute(method, url, body, HeaderMap::new()).await
    }

    /// Runs one request through the rule set. `headers` and `body` are
    /// only sent when the request actually reaches the backend.
    pub(crate) async fn execute(
        &self,
        method: Method,
        url: &str,
        body: Option<Vec<u8>>,
        headers: HeaderMap,
    ) -> Result<ChaosResponse, ChaosError> {
        let rule = self.match_rule(&method, url);

        let Some(rule) = rule else {
            self.record(&method, url, None, Action::Passthrough, "");
            return Ok(ChaosResponse::Real(
                self.send(&method, url, body, headers).await?,
            ));
        };

        match rule.fault {
            Fault::Timeout => {
                self.record(&method, url, Some(&rule), Action::Raised, "");
                Err(ChaosError::Timeout {
                    rule: rule.name.clone(),
                    method: method.to_string(),
                    url: url.to_string(),
                })
            }
            Fault::ConnectionDrop => {
                self.record(&method, url, Some(&rule), Action::Raised, "");
                Err(ChaosError::ConnectionDrop {
                    rule: rule.name.clone(),
                    method: method.to_string(),
                    url: url.to_string(),
                })
            }
            Fault::StatusOverride => {
                self.record(&method, url, Some(&rule), Action::Mocked, "");
                let status = StatusCode::from_u16(rule.status_code)
                    .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                Ok(ChaosResponse::Fake(FakeResponse::new(
                    method,
                    url,
                    status,
                    br#"{"error": "chaos injected"}"#.to_vec(),
                )))
            }
            Fault::Malformed => {
                self.record(&method, url, Some(&rule), Action::Mocked, "");
                Ok(ChaosResponse::Fake(FakeResponse::new(
                    method,
                    url,
                    StatusCode::OK,
                    b"{not-valid-json::".to_vec(),
                )))
            }
            Fault::Latency => {
                tokio::time::sleep(rule.latency).await;

                if rule.is_mock {
                    self.record(&method, url, Some(&rule), Action::Mocked, "");
                    return Ok(ChaosResponse::Fake(FakeResponse::new(
                        method,
                        url,
                        StatusCode::OK,
                        br#"{"chaos": "mocked latency"}"#.to_vec(),
                    )));
                }

                let reason = if !self.allow_real {
                    Some("session allow_real=false".to_string())
                } else if !self.real_methods.contains(method.as_str()) {
                    let mut methods: Vec<&String> = self.real_methods.iter().collect();
                    methods.sort();
                    Some(format!("{method} not in real_methods {methods:?}"))
                } else {
                    None
                };

                if let Some(reason) = reason {
                    log::warn!(
                        "[chaos:{}] rule set is_mock=false but real traffic is blocked ({reason}); \
                         returning a mocked response instead of hitting {url}.",
                        rule.name
                    );
                    self.record(&method, url, Some(&rule), Action::MockFallback, &reason);
                    return Ok(ChaosResponse::Fake(FakeResponse::new(
                        method,
                        url,
                        StatusCode::OK,
                        br#"{"chaos": "mocked latency"}"#.to_vec(),
                    )));
                }

                self.record(&method, url, Some(&rule), Action::Forwarded, "");
                Ok(ChaosResponse::Real(
                    self.send(&method, url, body, headers).await?,
                ))
            }
        }
    }

    async fn send(
        &self,
        method: &Method,
        url: &str,
        body: Option<Vec<u8>>,
        headers: HeaderMap,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let mut req = self.inner.request(method.clone(), url).headers(headers);
        if let Some(b) = body {
            req = req.body(b);
        }
        req.send().await
    }

    pub async fn get(&self, url: &str) -> Result<ChaosResponse, ChaosError> {
        self.request(Method::GET, url).await
    }

    pub async fn head(&self, url: &str) -> Result<ChaosResponse, ChaosError> {
        self.request(Method::HEAD, url).await
    }

    pub async fn delete(&self, url: &str) -> Result<ChaosResponse, ChaosError> {
        self.request(Method::DELETE, url).await
    }

    /// POST with a raw body. No `Content-Type` is assumed.
    pub async fn post(&self, url: &str, body: Vec<u8>) -> Result<ChaosResponse, ChaosError> {
        self.request_with_body(Method::POST, url, Some(body)).await
    }

    /// PUT with a raw body. No `Content-Type` is assumed.
    pub async fn put(&self, url: &str, body: Vec<u8>) -> Result<ChaosResponse, ChaosError> {
        self.request_with_body(Method::PUT, url, Some(body)).await
    }

    /// PATCH with a raw body. No `Content-Type` is assumed.
    pub async fn patch(&self, url: &str, body: Vec<u8>) -> Result<ChaosResponse, ChaosError> {
        self.request_with_body(Method::PATCH, url, Some(body)).await
    }

    /// POST with a JSON-serialized body. Sets `Content-Type: application/json`
    /// on the real request, same as `reqwest::RequestBuilder::json`.
    pub async fn post_json<T: Serialize + ?Sized>(
        &self,
        url: &str,
        json: &T,
    ) -> Result<ChaosResponse, ChaosError> {
        self.request_builder(Method::POST, url)
            .json(json)
            .send()
            .await
    }

    /// PUT with a JSON-serialized body. Sets `Content-Type: application/json`
    /// on the real request, same as `reqwest::RequestBuilder::json`.
    pub async fn put_json<T: Serialize + ?Sized>(
        &self,
        url: &str,
        json: &T,
    ) -> Result<ChaosResponse, ChaosError> {
        self.request_builder(Method::PUT, url)
            .json(json)
            .send()
            .await
    }

    /// PATCH with a JSON-serialized body. Sets `Content-Type: application/json`
    /// on the real request, same as `reqwest::RequestBuilder::json`.
    pub async fn patch_json<T: Serialize + ?Sized>(
        &self,
        url: &str,
        json: &T,
    ) -> Result<ChaosResponse, ChaosError> {
        self.request_builder(Method::PATCH, url)
            .json(json)
            .send()
            .await
    }
}
