//! DO NOT MODIFY without explicit knowledge of MKRB / the company's auth
//! service this is wired against. This file is kept as a real-world
//! reference scenario for conducting live traffic through `rs-chaos`
//! (see the README's "Live smoke check against actual authentication
//! service" section). Changing
//! the request shape, env var names, or assertions without understanding
//! that service's actual contract will silently break what this is meant
//! to prove.
//!
//! Live integration test for `POST /auth/login` on a real environment,
//! wired through `ChaosSession` instead of a bare `reqwest::Client`.
//!
//! Two scenarios:
//! - `timeout_fault_raises_without_touching_the_network`: a `Fault::Timeout`
//!   rule scoped to the login path raises `ChaosError::Timeout` *without*
//!   reaching the network — the event log confirms the request was raised,
//!   not forwarded.
//! - `login_passthrough_reaches_the_real_service`: no rule is registered,
//!   so this is a pure passthrough call that genuinely hits the login
//!   endpoint, useful as a "golden path" check to run before the chaos
//!   test above: if this fails, a failure there doesn't tell you whether
//!   the fault injection or the login itself is broken.
//!
//! Both hit a real service, so they're `#[ignore]`d by default:
//!     cargo test --test live_auth_login_test -- --ignored
//!
//! Configure the target via env vars (all required when run):
//!     MKRB_AUTH_BASE_URL, MKRB_TEST_EMAIL, MKRB_TEST_PASSWORD, MKRB_TEST_PLATFORM_ID

use serde::Deserialize;

use rs_chaos::{Action, ChaosError, ChaosRule, ChaosSession, Fault};

#[derive(Deserialize, Debug)]
struct LoginResponse {
    success: bool,
    token: String,
    status: String,
}

fn required_env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set to run this test"))
}

/// `(base_url, login_url, body)` built from the required env vars.
fn login_request() -> (String, String, serde_json::Value) {
    let base_url = required_env("MKRB_AUTH_BASE_URL");
    let email = required_env("MKRB_TEST_EMAIL");
    let password = required_env("MKRB_TEST_PASSWORD");
    let platform_id: u64 = required_env("MKRB_TEST_PLATFORM_ID")
        .parse()
        .expect("MKRB_TEST_PLATFORM_ID must be an integer");

    let url = format!("{base_url}/auth/login");
    let body = serde_json::json!({
        "email": email,
        "password": password,
        "platformId": platform_id,
    });
    (base_url, url, body)
}

#[tokio::test]
#[ignore = "hits a real dev service, run explicitly with `cargo test -- --ignored`"]
async fn timeout_fault_raises_without_touching_the_network() {
    let (_, url, body) = login_request();

    let chaos = ChaosSession::new(reqwest::Client::new());
    chaos.add_rule(
        ChaosRule::new("slow-login-service", Fault::Timeout)
            .url_pattern(r"/auth/login")
            .unwrap(),
    );

    let err = chaos
        .post_json(&url, &body)
        .await
        .expect_err("expected the timeout fault to raise before reaching the network");
    assert!(matches!(err, ChaosError::Timeout { .. }));

    let events = chaos.events();
    assert_eq!(events[0].action, Action::Raised);
}

#[tokio::test]
#[ignore = "hits a real dev service, run explicitly with `cargo test -- --ignored`"]
async fn login_passthrough_reaches_the_real_service() {
    let (_, url, body) = login_request();

    let chaos = ChaosSession::new(reqwest::Client::new());
    // No rule registered: this must be a genuine passthrough to the real
    // endpoint, not a fake response.

    let resp = chaos
        .post_json(&url, &body)
        .await
        .expect("request to the login endpoint failed");
    assert!(
        !resp.is_chaos_injected(),
        "expected a real response, not a faked one"
    );

    let status = resp.status();
    let resp = resp.error_for_status().unwrap_or_else(|err| {
        panic!(
            "login endpoint returned a non-success status {status}; \
             check MKRB_TEST_EMAIL/MKRB_TEST_PASSWORD/MKRB_TEST_PLATFORM_ID in .env ({err})"
        )
    });

    let login: LoginResponse = resp
        .json()
        .await
        .expect("response body didn't match the expected shape");
    assert!(login.success, "expected success=true, got {login:?}");
    assert_eq!(login.status, "active");
    assert!(
        !login.token.trim().is_empty(),
        "expected non-empty token, got {login:?}"
    );

    let events = chaos.events();
    assert_eq!(events[0].action, Action::Passthrough);
    assert!(chaos.fired(None).is_empty());
}
