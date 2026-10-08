mod support;

use std::time::Duration;

use reqwest::Method;
use rs_chaos::{Action, ChaosRule, ChaosSession, Fault};
use support::TestServer;

fn client() -> reqwest::Client {
    reqwest::Client::new()
}

// ---- passthrough & basic response shape ------------------------------- //

#[tokio::test]
async fn passthrough_when_no_rule() {
    let server = TestServer::start().await;
    let chaos = ChaosSession::new(client());

    let resp = chaos.get(&server.url("/x")).await.unwrap();
    assert_eq!(resp.status(), 200);
    assert!(!resp.is_chaos_injected());
    assert_eq!(server.hits(), vec![("GET".to_string(), "/x".to_string())]);
    assert!(chaos.fired(None).is_empty());
}

// Regression: post_json/put_json used to send real requests with no
// Content-Type header at all (serde_json::to_vec + req.body(bytes), unlike
// reqwest::RequestBuilder::json which sets it), so a passthrough or
// forwarded JSON request didn't match what a bare reqwest::Client sends.
#[tokio::test]
async fn post_json_sets_json_content_type_on_passthrough() {
    let server = TestServer::start().await;
    let chaos = ChaosSession::new(client());

    chaos
        .post_json(&server.url("/x"), &serde_json::json!({"a": 1}))
        .await
        .unwrap();

    assert_eq!(
        server.content_types(),
        vec![Some("application/json".to_string())]
    );
}

#[tokio::test]
async fn put_json_sets_json_content_type_on_passthrough() {
    let server = TestServer::start().await;
    let chaos = ChaosSession::new(client());

    chaos
        .put_json(&server.url("/x"), &serde_json::json!({"a": 1}))
        .await
        .unwrap();

    assert_eq!(
        server.content_types(),
        vec![Some("application/json".to_string())]
    );
}

// Raw-byte post/put carry a body of unknown kind, so they must NOT get an
// assumed Content-Type the way the *_json methods do.
#[tokio::test]
async fn raw_post_sets_no_content_type() {
    let server = TestServer::start().await;
    let chaos = ChaosSession::new(client());

    chaos
        .post(&server.url("/x"), b"raw bytes".to_vec())
        .await
        .unwrap();

    assert_eq!(server.content_types(), vec![None]);
}

#[tokio::test]
async fn fake_response_carries_chaos_header_and_error_for_status() {
    let server = TestServer::start().await;
    let chaos = ChaosSession::new(client());
    chaos.add_rule(
        ChaosRule::new("s", Fault::StatusOverride)
            .url_pattern("/fake")
            .unwrap()
            .status_code(503),
    );

    let resp = chaos.get(&server.url("/fake")).await.unwrap();
    assert_eq!(resp.status(), 503);
    assert!(!resp.ok());
    assert!(resp.is_chaos_injected());
    assert_eq!(resp.headers().get("x-chaos-injected").unwrap(), "1");

    let err = resp.error_for_status().unwrap_err();
    assert!(matches!(err, rs_chaos::ChaosError::InjectedStatus { status } if status == 503));
}

// ---- faults that never touch the backend ------------------------------- //

#[tokio::test]
async fn timeout_and_connection_drop_raise_without_touching_backend() {
    let server = TestServer::start().await;
    let chaos = ChaosSession::new(client());
    chaos.add_rule(
        ChaosRule::new("t", Fault::Timeout)
            .url_pattern("/t")
            .unwrap(),
    );
    chaos.add_rule(
        ChaosRule::new("d", Fault::ConnectionDrop)
            .url_pattern("/d")
            .unwrap(),
    );

    let err1 = chaos.get(&server.url("/t")).await.unwrap_err();
    assert!(matches!(err1, rs_chaos::ChaosError::Timeout { .. }));

    let err2 = chaos.get(&server.url("/d")).await.unwrap_err();
    assert!(matches!(err2, rs_chaos::ChaosError::ConnectionDrop { .. }));

    assert!(server.hits().is_empty());
}

#[tokio::test]
async fn malformed_body_fails_json_parsing_without_touching_backend() {
    let server = TestServer::start().await;
    let chaos = ChaosSession::new(client());
    chaos.add_rule(ChaosRule::new("m", Fault::Malformed));

    let resp = chaos.get(&server.url("/m")).await.unwrap();
    assert_eq!(resp.status(), 200);
    let err = resp.json::<serde_json::Value>().await.unwrap_err();
    assert!(matches!(err, rs_chaos::ChaosError::Json(_)));
    assert!(server.hits().is_empty());
}

// ---- latency + the three-layer real-traffic guard ---------------------- //

#[tokio::test]
async fn latency_mock_delays_and_never_hits_backend() {
    let server = TestServer::start().await;
    let chaos = ChaosSession::new(client());
    chaos.add_rule(ChaosRule::new("l", Fault::Latency).latency(Duration::from_millis(50)));

    let t0 = std::time::Instant::now();
    let resp = chaos.get(&server.url("/l")).await.unwrap();
    assert!(t0.elapsed() >= Duration::from_millis(40));
    assert_eq!(resp.status(), 200);
    assert!(server.hits().is_empty());

    let events = chaos.events();
    assert_eq!(events.last().unwrap().action, Action::Mocked);
}

#[tokio::test]
async fn is_mock_false_without_allow_real_falls_back_to_mock() {
    let server = TestServer::start().await;
    let chaos = ChaosSession::new(client()); // allow_real defaults to false
    chaos.add_rule(
        ChaosRule::new("l", Fault::Latency)
            .latency(Duration::ZERO)
            .is_mock(false),
    );

    let resp = chaos.get(&server.url("/l")).await.unwrap();
    assert!(resp.is_chaos_injected());
    assert!(server.hits().is_empty());

    let ev = chaos.events().into_iter().last().unwrap();
    assert_eq!(ev.action, Action::MockFallback);
    assert!(ev.note.contains("allow_real"));
}

#[tokio::test]
async fn real_forwarding_when_all_three_guards_agree() {
    let server = TestServer::start().await;
    let chaos = ChaosSession::new(client()).allow_real(true);
    chaos.add_rule(
        ChaosRule::new("l", Fault::Latency)
            .latency(Duration::ZERO)
            .is_mock(false),
    );

    let resp = chaos.get(&server.url("/real")).await.unwrap();
    assert!(!resp.is_chaos_injected());
    assert_eq!(
        server.hits(),
        vec![("GET".to_string(), "/real".to_string())]
    );
    assert_eq!(chaos.events().last().unwrap().action, Action::Forwarded);
}

#[tokio::test]
async fn unsafe_method_blocked_unless_explicitly_widened() {
    let server = TestServer::start().await;

    let chaos = ChaosSession::new(client()).allow_real(true);
    chaos.add_rule(
        ChaosRule::new("l", Fault::Latency)
            .latency(Duration::ZERO)
            .is_mock(false),
    );
    let resp = chaos
        .post(&server.url("/create"), b"{}".to_vec())
        .await
        .unwrap();
    assert!(resp.is_chaos_injected()); // POST never reached the backend
    assert!(server.hits().is_empty());

    let chaos2 = ChaosSession::new(client())
        .allow_real(true)
        .real_methods(["GET", "POST"]);
    chaos2.add_rule(
        ChaosRule::new("l", Fault::Latency)
            .latency(Duration::ZERO)
            .is_mock(false),
    );
    let resp2 = chaos2
        .post(&server.url("/create"), b"{}".to_vec())
        .await
        .unwrap();
    assert!(!resp2.is_chaos_injected());
    assert_eq!(
        server.hits(),
        vec![("POST".to_string(), "/create".to_string())]
    );
}

// ---- rule validation, probability, seeding ------------------------------ //

#[test]
fn invalid_probability_rejected() {
    let err = ChaosRule::new("p", Fault::ConnectionDrop)
        .probability(1.5)
        .unwrap_err();
    assert!(matches!(err, rs_chaos::ChaosError::InvalidRule(_)));
}

#[test]
fn invalid_url_pattern_rejected() {
    let err = ChaosRule::new("p", Fault::ConnectionDrop)
        .url_pattern("(unclosed")
        .unwrap_err();
    assert!(matches!(err, rs_chaos::ChaosError::InvalidRule(_)));
}

#[tokio::test]
async fn probability_zero_never_fires() {
    let server = TestServer::start().await;
    let chaos = ChaosSession::new(client());
    chaos.add_rule(
        ChaosRule::new("never", Fault::ConnectionDrop)
            .probability(0.0)
            .unwrap(),
    );

    for _ in 0..20 {
        chaos.get(&server.url("/x")).await.unwrap();
    }
    assert!(chaos.fired(None).is_empty());
    assert_eq!(server.hits().len(), 20);
}

#[tokio::test]
async fn same_seed_gives_same_fault_sequence() {
    async fn run(seed: u64) -> Vec<Option<String>> {
        let server = TestServer::start().await;
        let chaos = ChaosSession::new(client()).seed(seed);
        chaos.add_rule(
            ChaosRule::new("flaky", Fault::StatusOverride)
                .probability(0.5)
                .unwrap(),
        );
        for _ in 0..30 {
            chaos.get(&server.url("/x")).await.unwrap();
        }
        chaos.events().into_iter().map(|e| e.rule).collect()
    }

    let a = run(42).await;
    let b = run(42).await;
    let c = run(7).await;
    assert_eq!(a, b);
    assert_ne!(a, c);
}

// ---- event log ----------------------------------------------------------- //

#[tokio::test]
async fn event_log_and_summary() {
    let server = TestServer::start().await;
    let chaos = ChaosSession::new(client());
    chaos.add_rule(
        ChaosRule::new("drop-a", Fault::ConnectionDrop)
            .url_pattern("/a")
            .unwrap(),
    );
    chaos.add_rule(
        ChaosRule::new("503-b", Fault::StatusOverride)
            .url_pattern("/b")
            .unwrap()
            .status_code(503),
    );

    assert!(chaos.get(&server.url("/a")).await.is_err());
    chaos.get(&server.url("/b")).await.unwrap();
    chaos.get(&server.url("/c")).await.unwrap();

    let events = chaos.events();
    assert_eq!(
        events.iter().map(|e| e.action).collect::<Vec<_>>(),
        vec![Action::Raised, Action::Mocked, Action::Passthrough]
    );
    assert_eq!(
        chaos
            .fired(None)
            .iter()
            .map(|e| e.rule.clone())
            .collect::<Vec<_>>(),
        vec![Some("drop-a".to_string()), Some("503-b".to_string())]
    );
    assert_eq!(chaos.fired(Some("503-b")).len(), 1);

    let summary = chaos.summary();
    assert_eq!(summary.requests, 3);
    assert_eq!(summary.passthrough, 1);
    assert_eq!(summary.injected.get("drop-a:connectiondrop"), Some(&1));
    assert_eq!(summary.injected.get("503-b:statusoverride"), Some(&1));

    chaos.clear_events();
    assert!(chaos.events().is_empty());
}

#[tokio::test]
async fn method_matching_is_case_insensitive_on_input_but_exact_on_rule() {
    let server = TestServer::start().await;
    let chaos = ChaosSession::new(client());
    chaos.add_rule(ChaosRule::new("get-only", Fault::ConnectionDrop).method("get"));

    assert!(chaos.get(&server.url("/x")).await.is_err());
    chaos
        .request(Method::POST, &server.url("/x"))
        .await
        .unwrap(); // POST doesn't match a GET-scoped rule
    assert_eq!(server.hits(), vec![("POST".to_string(), "/x".to_string())]);
}
