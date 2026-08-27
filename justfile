default: ci

run profile="localnet":
    test -f "config/{{profile}}.json"
    set -a; . ./.env; set +a; KAGE_PRICING_CONFIG="config/{{profile}}.json" cargo run

fmt:
    cargo fmt

lint:
    cargo clippy --all-targets -- -D warnings

test:
    cargo test

ci:
    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test
