.PHONY: help build release test doc example fmt fmt-check lint clean check publish-dry-run publish

help:
	@echo "Targets:"
	@echo "  build            - debug build of the library"
	@echo "  release          - optimized release build"
	@echo "  check            - fast type-check, no codegen"
	@echo "  test             - run unit, integration and doc tests"
	@echo "  doc              - build and open the docs"
	@echo "  example          - run the demo example (hits jsonplaceholder.typicode.com)"
	@echo "  fmt              - format the code"
	@echo "  fmt-check        - check formatting without writing changes"
	@echo "  lint             - run clippy with warnings denied"
	@echo "  clean            - remove the target directory"
	@echo "  publish-dry-run  - verify the crates.io package without publishing"
	@echo "  publish          - publish the crate to crates.io"

build:
	cargo build

release:
	cargo build --release

check:
	cargo check --all-targets

test:
	cargo test

doc:
	cargo doc --no-deps --open

example:
	cargo run --example demo

fmt:
	cargo fmt

fmt-check:
	cargo fmt -- --check

lint:
	cargo clippy --all-targets -- -D warnings

clean:
	cargo clean

publish-dry-run:
	cargo publish --dry-run

publish:
	cargo publish
