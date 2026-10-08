# rs-chaos

**Async fault-injection testing for reqwest clients**

![Crates.io License](https://img.shields.io/crates/l/rs-chaos) ![Crates.io Version](https://img.shields.io/crates/v/rs-chaos)

A small Rust crate for injecting controlled failures (latency, timeouts,
dropped connections, malformed responses, bad status codes) into async
HTTP clients, so you can test how your code **behaves under failure**,
not just whether it works on the happy path.

It wraps `reqwest::Client` as a facade rather than a subclass (see
[compatibility](#compatibility) for why).

## Why this exists

Most test suites prove a system works when everything goes right. This
proves the opposite: that your system **degrades gracefully** when a
dependency doesn't cooperate.

- Validate resilience patterns: circuit breakers trip when they should,
  retries back off, fallbacks/caches kick in
- Build confidence before a dependency you don't control has an outage
- Regression-proof resilience code: if a refactor silently stops a
  circuit breaker from opening, a chaos test catches it in CI where a
  happy-path test never would

## When to use it

| Situation                                                         | Fault to inject                            |
| ----------------------------------------------------------------- | ------------------------------------------ |
| Circuit breaker opens after repeated failures, and recovers after | `Fault::ConnectionDrop`                    |
| Client times out cleanly instead of hanging                       | `Fault::Latency`                           |
| One failing downstream service doesn't cascade to unrelated calls | `Fault::ConnectionDrop` / `Fault::Timeout` |
| JSON parsing doesn't throw an unhandled error in prod             | `Fault::Malformed`                         |
| Client backs off instead of retry-storming a dead service         | `Fault::StatusOverride`                    |

> [!IMPORTANT]
> **What it is not.** It injects faults on the _client_ side, so it only
> tests how _consumers_ of a service react to failure. It won't tell you
> whether a migrated service is _correct_ (use response diffing / shadow
> traffic), how it performs under load (you may use tools such as `goose`, k6, Locust), or how
> it fails server-side (Toxiproxy, Chaos Mesh).

## How it works

`Timeout`, `ConnectionDrop`, `Malformed` and `StatusOverride` never touch
the network. `Latency` is the only fault that can optionally forward to
a real endpoint, governed by the guard below. Requests that match no
rule pass through to the wrapped client unchanged.

### Mocked vs. real traffic

**Default to mocked.** Reach for real traffic only when you need to
observe true end-to-end behavior (e.g. "does the whole pipeline handle
3s of latency?"), and even then point at **staging**, never production or
a third party's live API.

A chaos rule can only reach the real backend if **three independent
layers all agree**:

![Three-layer real-traffic guard](assets/real-traffic-guard.png)

| rule `is_mock`   | session `allow_real` | method                        | Result                                       |
| ---------------- | -------------------- | ----------------------------- | -------------------------------------------- |
| `true` (default) | any                  | any                           | Mocked, backend never touched                |
| `false`          | `false` (default)    | any                           | Mocked **+ WARN log + `MockFallback` event** |
| `false`          | `true`               | `POST`/`PUT`/`PATCH`/`DELETE` | Mocked **+ WARN log**                        |
| `false`          | `true`               | `GET`/`HEAD`/`OPTIONS`        | **Real**                                     |

To deliberately allow a state-changing method against a real endpoint,
widen it explicitly:
`ChaosSession::new(client).allow_real(true).real_methods(["GET", "POST"])`.

## Quick start

```sh
cargo add rs-chaos
```

Common commands are wrapped in a `Makefile`: `make build`, `make test`,
`make example`, `make lint`, `make fmt`. Run `make help` for the full list.

```rust
use std::time::Duration;
use rs_chaos::{ChaosSession, ChaosRule, Fault};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let chaos = ChaosSession::new(reqwest::Client::new()).seed(1234); // reproducible

    chaos.add_rule(
        ChaosRule::new("registry-health-drop", Fault::ConnectionDrop)
            .url_pattern(r"/health.*")?,
    );

    // your client code calls chaos.get(...) / chaos.post_json(...) instead
    // of a bare reqwest::Client, see Compatibility below
    let err = chaos.get("http://localhost:8000/health").await.unwrap_err();
    assert!(matches!(err, rs_chaos::ChaosError::ConnectionDrop { .. }));

    println!("{:?}", chaos.summary());
    // Summary { requests: 1, passthrough: 0, injected: {"registry-health-drop:connectiondrop": 1} }
    Ok(())
}
```

As a test helper (Rust has no fixture system; see `tests/test_chaos.rs` for
the full suite, or `examples/demo.rs` for a runnable walkthrough):

```rust
fn chaos_client() -> ChaosSession {
    ChaosSession::new(reqwest::Client::new()).seed(1234)
}

#[tokio::test]
async fn circuit_breaker_trips() {
    let chaos = chaos_client();
    chaos.add_rule(
        ChaosRule::new("payments-drop", Fault::ConnectionDrop)
            .url_pattern(r"/payments/.*").unwrap(),
    );
    for _ in 0..5 {
        assert!(chaos.get("http://localhost:8000/payments/1").await.is_err());
    }
    // assert your circuit breaker is now open
}
```

## Event log

Every request is recorded, so tests can assert that the fault _actually
fired_ rather than inferring it from a failure:

```rust
chaos.events()                              // Vec<ChaosEvent>, one per request
chaos.fired(None)                           // only requests where a rule fired
chaos.fired(Some("registry-health-drop"))
chaos.summary()                             // counts: requests, passthrough, injected per rule:fault
chaos.clear_events()
```

Each `ChaosEvent` has `ts, method, url, rule, fault, action, note`.
`action` is one of `Passthrough`, `Raised`, `Mocked`, `Forwarded`,
`MockFallback` (a real request was blocked by the guard; `note` says
why). Events are also emitted via the `log` crate (`INFO` for fired
rules, `DEBUG` for passthrough, `WARN` for a blocked real-traffic
attempt). Wire up `env_logger` or your logger of choice to see them.

## API reference

### `Fault`

An enum: `Latency | Timeout | ConnectionDrop | Malformed | StatusOverride`.
A typo here is a **compile error**, not a rule that silently falls
through to a real request: the fault-kind-typo bug class is eliminated
by construction.

### `ChaosRule`

Built with chaining setters; the two fallible ones return `Result`:

| Method                                  | Default | Meaning                                             |
| --------------------------------------- | ------- | --------------------------------------------------- |
| `ChaosRule::new(name, fault)`           | —       | Required: name + fault kind                         |
| `.url_pattern(&str) -> Result<Self, _>` | `".*"`  | Regex, matched with `find` against the URL          |
| `.method(&str) -> Self`                 | `"*"`   | HTTP method to match, or `"*"` for any              |
| `.probability(f64) -> Result<Self, _>`  | `1.0`   | Chance the rule fires when matched (0 to 1)         |
| `.latency(Duration) -> Self`            | 2s      | Delay for `Fault::Latency`                          |
| `.status_code(u16) -> Self`             | 500     | Status returned for `Fault::StatusOverride`         |
| `.is_mock(bool) -> Self`                | `true`  | `Latency` only: may it forward to the real backend? |

Rules are evaluated in order; **the first matching rule wins**, and the
probability roll is part of matching (a rule that loses its roll falls
through to the next rule).

### `ChaosSession`

| Method                                                | Default                           | Meaning                                 |
| ----------------------------------------------------- | --------------------------------- | --------------------------------------- |
| `ChaosSession::new(reqwest::Client)`                  | —                                 | Wraps an existing client                |
| `.allow_real(bool) -> Self`                           | `false`                           | Session half of the real-traffic guard  |
| `.real_methods(impl IntoIterator<Item=&str>) -> Self` | `SAFE_METHODS` (GET/HEAD/OPTIONS) | Methods allowed to reach a real backend |
| `.seed(u64) -> Self`                                  | unseeded                          | Reproducible probability rolls          |
| `.add_rule(ChaosRule)`                                | —                                 | Append a rule                           |
| `.clear_rules()`                                      | —                                 | Remove all rules                        |
| `.events() / .fired() / .summary() / .clear_events()` | —                                 | Event log, see above                    |
| `.get/.head/.delete(url)`                             | —                                 | No-body requests                        |
| `.post/.put_json(url, body)`                          | —                                 | Bodied requests (raw bytes or JSON)     |
| `.request(Method, url)`                               | —                                 | Generic, no body                        |

Returns [`ChaosResponse`], an enum of `Real(reqwest::Response)` or
`Fake(FakeResponse)`, exposing `.status()`, `.ok()`, `.headers()`,
`.url()`, `.is_chaos_injected()`, `.text()`, `.json::<T>()`, and
`.error_for_status()`. Fake responses carry an `X-Chaos-Injected: 1`
header.

## Compatibility

This is **not a drop-in replacement** for `reqwest::Client`. Rust has no
inheritance, and `reqwest::RequestBuilder` isn't an interface you can
intercept mid-build. `ChaosSession` is a facade with its own
`get`/`post_json`/`request` methods. Code under test needs to be written
against `ChaosSession` directly, or against a trait both it and
`reqwest::Client` implement, not against a concrete `reqwest::Client`
field.

Other known limits:

- Streaming response bodies aren't emulated for fake responses: they're
  held fully in memory as `Vec<u8>`.
- Faults are per-request and stateless. There's no built-in "fail the
  first N calls, then recover" scenario; script that in your test.
- Wraps `reqwest` only.

## Testing

Tested with Rust 1.75, `reqwest` 0.11.24, `tokio` 1.35. `cargo test` (or
`make test`) runs the full suite: 17 integration tests plus a doc test,
all hermetic and offline. They run against a local
`hyper` server that records every request reaching it, covering
passthrough, every fault type, the real-traffic guard (including the
method-widening case), seeding, and the event log. `make lint` and
`make fmt-check` run clippy and rustfmt the same way CI would.

### Live smoke check against jsonplaceholder

`examples/demo.rs` (`cargo run --example demo` or `make example`) runs
the same fault patterns as [quick start](#quick-start), then makes a real
HTTPS call to the public [jsonplaceholder.typicode.com](https://jsonplaceholder.typicode.com)
API with `allow_real(true)`, to show the three-layer guard actually
forwarding a request end to end. It needs the `default-tls` feature on
`reqwest` (already enabled for dev builds) and a network connection.

> [!WARNING]
> jsonplaceholder is a free third-party service with no uptime or
> rate-limit guarantee. The example is a smoke check, not a correctness
> test: if it fails, check your network before assuming a library bug,
> and don't wire it into CI as a required step. `cargo test` is what
> should stay deterministic.

### Live smoke check against actual authentication service

`tests/live_auth_login_test.rs` is another `#[ignore]` live check (same
invocation pattern as above, pointed at your own login endpoint via env
vars, see the file's doc comment) with two scenarios:

- a `Fault::Timeout` rule that must raise without touching the network
- and a plain passthrough call that must genuinely reach the real endpoint.

Writing that passthrough case is what surfaced a real bug: it kept
getting `401`/`500` from the real server, even though every hermetic test
against the local `hyper` server in `tests/support/mod.rs` passed.
The local test server doesn't care about headers, so nothing in the hermetic
suite could catch it; only a real server enforcing
`Content-Type: application/json` exposed the gap between "forwards to the
real endpoint" and "forwards _exactly_ what a bare `reqwest::Client`
would send."

**The broader lesson**

a mocked rule set only proves your own matching/injection logic is
correct, occasionally pointing the _passthrough_ path at a real
(ideally staging) service is what proves "unchanged" actually means
unchanged on the wire.

## Before pointing it at a real service

Treat real-traffic mode as opt-in and environment-scoped. Use a staging
endpoint, keep `real_methods` at its read-only default, and note that
_unmatched_ requests always pass through to the wrapped client: a
`ChaosSession` around a client configured for production will still talk
to production for anything no rule matches.

## License

BSD-3
