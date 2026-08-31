default: ci

fmt:
    cargo fmt

lint:
    cargo clippy --all-targets --locked -- -D warnings

test:
    cargo test --locked

ci:
    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test
