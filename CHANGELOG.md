# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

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
