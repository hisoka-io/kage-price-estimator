# kage-price-estimate

Embedded Rust pricing library shared by the Kage orderbook and solver. It
polls Coinbase, Kraken, and Chainlink, then publishes atomic USD price
snapshots using integer-only, 18-decimal fixed-point arithmetic.

## Safety model

- Every published asset price requires two fresh sources within `max_spread_bps`.
- Coinbase and Kraken use the bid/ask midpoint; Chainlink rejects incomplete and stale rounds.
- Pair reads come from one immutable snapshot and fail when either asset is unknown or stale.
- `calculate_output` rounds conversion and fees down to token atomic units.

## Use

```toml
kage-price-estimate = { git = "https://github.com/hisoka-io/kage-price-estimator ", branch = "main"}
```

Deserialize [config/example.json](config/example.json) into `OracleConfig`,
call `validate()`, and start `PricingOracle`. Keep `OracleRuntime` supervised
and use `PricingHandle::fresh_pair` immediately before pricing an order.

The embedding service supplies RPC URLs through its own configuration. This
repository intentionally has no `.env.example`.

Shared output-calculation vectors are in
[test-vectors/output-calculation.json](test-vectors/output-calculation.json).

## Checks

```sh
just ci
```
