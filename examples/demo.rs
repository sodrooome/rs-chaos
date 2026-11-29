//! Runnable walkthrough of the main fault types, adapted from the
//! patterns in the README. `Timeout`, `ConnectionDrop` and `Malformed`
//! never touch the network, so their rule URLs are illustrative only;
//! the final scenario allows real traffic through to a local HTTP server
//! (the same one the test suite uses, started on a random port) so you
//! can see a genuine passthrough alongside the injected ones, fully
//! offline.
//!
//! Run with `make example` or `cargo run --example demo`.

#[path = "../tests/support/mod.rs"]
mod support;

use std::time::Duration;

use rs_chaos::{ChaosRule, ChaosSession, Fault};
use support::TestServer;

/// Small constructor used by each scenario below. `seed` makes the
/// probabilistic parts of the library reproducible.
fn chaos_client() -> ChaosSession {
    ChaosSession::new(reqwest::Client::new()).seed(1234)
}

#[tokio::main]
async fn main() {
    let server = TestServer::start().await;
    let base_url = server.url("");

    timeout_fault_raises(&base_url).await;
    malformed_response_fault(&base_url).await;
    circuit_breaker_trips_after_repeated_drops(&base_url).await;
    allow_real_latency_then_passthrough(&base_url).await;

    // Only the last scenario's two calls should have reached the server.
    println!(
        "\nrequests that reached the local server: {:?}",
        server.hits()
    );
    assert_eq!(server.hits().len(), 2);
}

async fn timeout_fault_raises(base_url: &str) {
    println!("\n== timeout fault (never reaches the network) ==");
    let chaos = chaos_client();
    chaos.add_rule(
        ChaosRule::new("slow-posts-service", Fault::Timeout)
            .url_pattern(r"/posts/.*")
            .unwrap(),
    );

    let err = chaos.get(&format!("{base_url}/posts/1")).await.unwrap_err();
    println!("got expected error: {err:?}");
    assert!(matches!(err, rs_chaos::ChaosError::Timeout { .. }));
}

async fn malformed_response_fault(base_url: &str) {
    println!("\n== malformed response fault ==");
    let chaos = chaos_client();
    chaos.add_rule(
        ChaosRule::new("corrupt-users-service", Fault::Malformed)
            .url_pattern(r"/users/.*")
            .unwrap(),
    );

    let resp = chaos.get(&format!("{base_url}/users/1")).await.unwrap();
    let err = resp.json::<serde_json::Value>().await.unwrap_err();
    println!("got expected JSON parse error: {err:?}");
    assert!(matches!(err, rs_chaos::ChaosError::Json(_)));
}

/// Point ChaosSession at your real client (e.g. the service-registry
/// client) and confirm its circuit breaker opens after N consecutive
/// failures.
async fn circuit_breaker_trips_after_repeated_drops(base_url: &str) {
    println!("\n== repeated connection drops ==");
    let chaos = chaos_client();
    chaos.add_rule(
        ChaosRule::new("registry-connection-drop", Fault::ConnectionDrop)
            .url_pattern(r"/todos.*")
            .unwrap(),
    );

    let mut failures = 0;
    for _ in 0..5 {
        if chaos.get(&format!("{base_url}/todos/1")).await.is_err() {
            failures += 1;
        }
    }

    assert_eq!(failures, 5);
    // The event log proves the fault actually fired, not just that
    // *something* failed:
    assert_eq!(chaos.fired(Some("registry-connection-drop")).len(), 5);
    println!("{:?}", chaos.summary());
    // Then assert your breaker state here, e.g.:
    // assert_eq!(service_registry.breaker_state("registry"), "open");
}

/// Shows the three-layer real-traffic guard together: a rule that wants
/// real latency, a session that allows real traffic, and GET already in
/// the default `real_methods`. The latency rule fires (mocked delay),
/// then forwards to the local server since allow_real +
/// is_mock(false) + a safe method all agree. A second call with no
/// matching rule shows an ordinary untouched passthrough.
async fn allow_real_latency_then_passthrough(base_url: &str) {
    println!("\n== real traffic allowed: mocked latency, then a real call ==");
    let chaos = ChaosSession::new(reqwest::Client::new()).allow_real(true);
    chaos.add_rule(
        ChaosRule::new("staging-latency-check", Fault::Latency)
            .url_pattern(r"/comments/.*")
            .unwrap()
            .latency(Duration::from_millis(10))
            .is_mock(false),
    );

    let resp = chaos.get(&format!("{base_url}/comments/1")).await.unwrap();
    println!(
        "delayed-then-forwarded: status={}, chaos_injected={}",
        resp.status(),
        resp.is_chaos_injected()
    );

    let resp = chaos.get(&format!("{base_url}/posts/1")).await.unwrap();
    println!(
        "plain passthrough: status={}, chaos_injected={}",
        resp.status(),
        resp.is_chaos_injected()
    );
}
