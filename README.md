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
proves the opposite, that your system **degrades gracefully** when a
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
> **What it's not.** It injects faults on the _client_ side, so it only
> tests how _consumers_ of a service react to failure. It won't tell you
> whether a migrated service is _correct_ (you may use response diffing / shadow
> traffic), how it performs under load (you may use tools such as `goose`, k6, Locust), or how
> it fails server-side (Toxiproxy, Chaos Mesh).

## Real-world scenarios

The table above maps a behavior to a fault. These are the situations
where teams typically reach for it, each with the rule that reproduces
it. All of them run fully mocked in `cargo test`.

**1. A flaky upstream, not a dead one.** A third-party or external partner API that 
fails on a request, which is exposes bad retry logic such as: missing backoff, retrying non-idempotent calls, or giving up too early. 
Use `probability` with a fixed `seed` so the "random" failures are the same on every run:

```rust
let chaos = ChaosSession::new(client).seed(42);
chaos.add_rule(
    ChaosRule::new("partner-flaky", Fault::StatusOverride)
        .url_pattern(r"/partner/.*")?
        .status_code(503)
        .probability(0.2)?,
);
```

**2. Rate limiting from an external API.**
External API starts returning `429 Too Many Requests`. Your client should
back off and slow down, not retry in a tight loop and make it worse.
Return `429` for every call and assert, through the
[event log](#event-log), how many requests your client actually sent:

```rust
chaos.add_rule(
    ChaosRule::new("rate-limited", Fault::StatusOverride)
        .url_pattern(r"api\.example\.com")?
        .status_code(429),
);
// ...exercise your client...
assert!(chaos.fired(Some("rate-limited")).len() <= 3);
```

**3. A bad deploy upstream that returns broken JSON.**
A team you depend on ships a release that returns truncated or
malformed bodies with a `200`. Your service should log it, raised a
typed error, and keep serving other requests, not panic on an
`unwrap()` deep in a deserializer:

```rust
chaos.add_rule(
    ChaosRule::new("profile-garbage", Fault::Malformed)
        .url_pattern(r"/users/\d+/profile")?,
);
```

## How it works

`Timeout`, `ConnectionDrop`, `Malformed` and `StatusOverride` never touch
the network. `Latency` is the only fault that can optionally forward to
a real endpoint, authorized by the guard below. Requests that match no
rule pass through to the wrapped client unchanged.

### Mocked vs. real traffic

**Default to mocked.** Reach for real traffic only when you need to
observe true end-to-end behavior (for example, "does the whole pipeline handle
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

By default, only read-only methods (`GET`, `HEAD`, `OPTIONS`) can reach a
real server. If you really need a method that changes data (like `POST`)
to reach it too, add that method to the allowed list yourself:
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
fired_ rather than interpreting it from a failure:

```rust
chaos.events()                              // Vec<ChaosEvent>, one per request
chaos.fired(None)                           // only requests where a rule fired
chaos.fired(Some("registry-health-drop"))
chaos.summary()                             // counts: requests, passthrough, injected per rule:fault
chaos.clear_events()
```

Each `ChaosEvent` has `ts, method, url, rule, fault, action, note`.
`action` is one of `Passthrough`, `Raised`, `Mocked`, `Forwarded`,
`MockFallback` (a real request was blocked by the guard). Events are also emitted via the `log` crate (`INFO` for fired
rules, `DEBUG` for passthrough, `WARN` for a blocked real-traffic
attempt). Wire up `env_logger` or your logger of choice to see them.

## API reference

### `Fault`

An enum: `Latency | Timeout | ConnectionDrop | Malformed | StatusOverride`.
A typo here is a **compile error**, not a rule that silently falls
through to a real request: the fault-kind-typo bug class is eliminated
by construction.

### `ChaosRule`

Built with chaining setters, the two of error-prone ones will return `Result`:

| Method                                  | Default | Meaning                                             |
| --------------------------------------- | ------- | --------------------------------------------------- |
| `ChaosRule::new(name, fault)`           | —       | Required: name + fault kind                         |
| `.url_pattern(&str) -> Result<Self, _>` | `".*"`  | Regex, matched with `find` against the URL          |
| `.method(&str) -> Self`                 | `"*"`   | HTTP method to match, or `"*"` for any              |
| `.probability(f64) -> Result<Self, _>`  | `1.0`   | Chance the rule fires when matched (0 to 1)         |
| `.latency(Duration) -> Self`            | 2s      | Delay for `Fault::Latency`                          |
| `.status_code(u16) -> Self`             | 500     | Status returned for `Fault::StatusOverride`         |
| `.is_mock(bool) -> Self`                | `true`  | `Latency` only: may it forward to the real backend? |

Rules are evaluated in order: **the first matching rule wins**, and the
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

Tested with Rust 1.88, `reqwest` 0.11.24, `tokio` 1.35.

### When to use what

| Check                                        | Command                                                  | When to use it                                                                                                                   |
| -------------------------------------------- | -------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| Hermetic suite                               | `cargo test` / `make test`                               | Always: on every change and as the required CI gate. Offline and deterministic.                                                  |
| Lint & format                                | `make lint` / `make fmt-check`                           | Before every commit or PR: mirrors what CI runs.                                                                                 |
| Live auth check (`#[ignore]`d)               | `cargo test --test live_auth_login_test -- --ignored`    | Occasionally, against **staging**: after touching the passthrough/forwarding path, or before a release. Never as a required CI step. |

### Hermetic suite

`cargo test` runs 17 integration tests plus a doc test, all hermetic and
offline. They run against a local `hyper` server that records every
request reaching it, covering passthrough, every fault type, the
real-traffic guard (including the method-widening case), seeding, and
the event log. This is what should stay deterministic and what CI
depends on.

### Live smoke check against actual authentication service

`tests/live_auth_login_test.rs` is an `#[ignore]`d live check, pointed at
your own login endpoint via env vars (see the file's doc comment), with
two scenarios:

- a `Fault::Timeout` rule that must raise without touching the network
- and a plain passthrough call that must genuinely reach the real endpoint.

The passthrough test found a real bug. The real server kept answering
with `401` or `500` errors, even though every offline test passed.

The cause: JSON requests were sent without a
`Content-Type: application/json` header. The local test server in
`tests/support/mod.rs` ignores headers, so the offline tests never
noticed. The real server requires that header, so it rejected the
requests.

In other words, the request _did_ reach the real server, but it wasn't
_exactly_ the same request a plain `reqwest::Client` would have sent.
Only testing against a real server revealed that difference.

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
