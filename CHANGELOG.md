# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Breaking

- **Upgraded to `reqwest` 0.13** (from 0.11). `ChaosSession::new` now
  takes a `reqwest` 0.13 `Client`, and `Method`, `StatusCode`,
  `HeaderMap` and `ChaosError::Request` are the `http` 1.x types that
  `reqwest` 0.13 re-exports.
- New `ChaosError::InvalidHeader` variant. Exhaustive `match`es on
  `ChaosError` need an extra arm.

### Added

- `ChaosSession::request_builder(method, url)`, returning a
  `ChaosRequestBuilder` with `.header()`, `.headers()`, `.bearer_auth()`,
  `.body()`, `.json()` and `.send()`. This lets code under test send
  `Authorization`, API keys and tracing headers. Before this, there was no
  way to set caller headers at all. Headers only go over the wire when the
  request actually reaches the backend (passthrough or a forwarded
  `Latency` fault). An invalid header name/value is returned from
  `.send()` as `ChaosError::InvalidHeader` without touching the network.
- `put` and `patch` (raw body) and `patch_json` helpers on
  `ChaosSession`.
- Regression tests for the request builder (custom headers, repeated
  headers, header maps, bearer auth, headers on a forwarded `Latency`
  fault, invalid headers, `.json()` respecting an explicit
  `Content-Type`) and for `put`/`patch`/`patch_json` (method, body,
  content type, method-scoped rules, the real-traffic guard for `PATCH`).
- README "Real-world scenarios" section: four concrete situations
  (flaky upstream, rate limiting, malformed upstream JSON, refactor
  regression), each showing how to reproduce it.

### Changed

- `examples/demo.rs` (`make example`) now runs fully offline against the
  local test server from `tests/support/mod.rs`, instead of the public
  `jsonplaceholder.typicode.com` API.
- `tokio` dependency trimmed from `features = ["full"]` to `["time"]`
  for the library (the only part it uses is `tokio::time::sleep`).
  `full` is still used in dev-dependencies.
- Dropped the unused direct `http` 0.2 dependency.
- Dev-dependencies: `hyper` 0.14 → 1.x (plus `hyper-util`,
  `http-body-util`). The test server now records full headers and bodies
  of every request it receives.
- README "Testing" section now opens with a "when to use what" guide
  (hermetic suite, lint/format, live auth check) and drops the
  jsonplaceholder live smoke check write-up.

### Fixed

- `tests/live_auth_login_test.rs` doc comment pointed to a README section
  ("What a live smoke test caught") that doesn't exist.

## [0.2.0] - 2026-10-08

### Fixed

- `post_json`/`put_json` now set `Content-Type: application/json` on the
  real outgoing request (passthrough, or forwarded via a `Latency` rule
  with `is_mock(false)`), matching what `reqwest::RequestBuilder::json`
  sends. Previously the body was serialized with `serde_json::to_vec` and
  attached with no content type at all, so a passthrough JSON request
  wasn't actually indistinguishable from a bare `reqwest::Client` call —
  real servers reject or mishandle a JSON body sent without it.

### Added

- `.github/workflows/ci.yml`: CI running `cargo test`, `cargo fmt --check`
  and `cargo clippy -- -D warnings` on `stable` and the crate's MSRV
  (1.88).
- `make publish-dry-run` / `make publish` targets wrapping `cargo publish
  --dry-run` / `cargo publish`.
- Regression tests pinning the `Content-Type` fix above:
  `post_json_sets_json_content_type_on_passthrough`,
  `put_json_sets_json_content_type_on_passthrough`,
  `raw_post_sets_no_content_type`.
- `.rustfmt.toml` for consistent formatting.
- `Cargo.lock` is now committed, and CI runs with `--locked`, so builds
  are reproducible instead of re-resolving to the newest compatible
  dependency versions on every run.

### Changed

- **MSRV raised from 1.75 to 1.88.** 1.75 (Dec 2023) could no longer
  build a from-scratch dependency resolution: several transitive
  dependencies (`encoding_rs`, the `idna`/ICU4X chain, others) have since
  moved their own minimum supported Rust version past it, some requiring
  the 2024 edition (stabilized in Rust 1.85). 1.88 is the oldest version
  that builds the current dependency graph cleanly; verified directly
  against `cargo +1.88.0 build/test --all-targets --locked`, not inferred.
- README's real-traffic guard diagram replaced with a hand-drawn
  illustration (`assets/real-traffic-guard.png`).

## [0.1.0] - 2026-10-01

### Added

- `ChaosSession`, wrapping a `reqwest::Client` to inject faults on
  matched requests: `get`/`head`/`delete`/`post`/`post_json`/`put_json`/`request`.
- `Fault` enum: `Latency`, `Timeout`, `ConnectionDrop`, `Malformed`,
  `StatusOverride`.
- `ChaosRule` builder: `url_pattern` (regex), `method`, `probability`,
  `latency`, `status_code`, `is_mock`.
- Three-layer real-traffic guard (rule `is_mock(false)` + session
  `allow_real(true)` + method in `real_methods`) gating whether a
  request is allowed to reach a real backend.
- Event log: `events()`, `fired()`, `summary()`, `clear_events()`, plus
  `log` crate integration (`INFO`/`DEBUG`/`WARN`).
- Reproducible probability rolls via `ChaosSession::seed`.
- `examples/demo.rs`: runnable walkthrough of the fault types, including
  a live smoke check against `jsonplaceholder.typicode.com`.
- `Makefile` with `build`, `release`, `check`, `test`, `doc`, `example`,
  `fmt`, `fmt-check`, `lint`, `clean` targets.
