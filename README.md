# kage-price-estimate

USD price oracle: polls Coinbase, Pyth, and Chainlink, aggregates them into a
per-asset median spot price, and serves quotes and a signed SSE feed.

## Pipeline

```
Coinbase (2s) ─┐
Pyth     (1s) ─┼─► latest sample per (asset, source) ─► every tick_secs:
Chainlink(12s)─┘      quorum ─► spot price ─► quotes / feed
```

## Conditions

**A sample is fresh** (usable in quorum) iff

```
now − sample_ts ≤ staleness_bound
```

where the bound is `fast_staleness_secs` for Coinbase/Pyth and the per-feed
`chainlink_heartbeat_secs` for Chainlink. Timestamps ahead of the local clock
are clamped to `now` at ingestion, so nothing can stay fresh forever.

**A price is valid** (accepted at ingestion) iff it is finite and `> 0`.

**Quorum** over the n fresh samples for an asset:

| n       | spot price                                                                                                        |
| ------- | ----------------------------------------------------------------------------------------------------------------- |
| odd ≥ 3 | median                                                                                                            |
| even    | midpoint of the two middle prices, only if `spread ≤ max_spread_pct`, where `spread = (hi − lo) / midpoint × 100` |
| ≤ 1     | none — tick skipped, never quote off a single source                                                              |

**A quote is served** iff both assets are configured and each has a fresh
spot price; otherwise 400 (unknown asset) or 503 (stale).

**healthz is OK** iff every configured asset has a fresh spot price.

**A /feed subscription is accepted** iff all requested assets are configured,
the signed message is `kage-feed:<unix_ts>` with `|now − ts| ≤ 300`, the
EIP-191 signature recovers to the claimed address, and that address is in
`feed_allowed_addresses` (empty list = anyone).

## Equations

**Quote** (`GET /quote?from=A&to=B&amount=x`), off the latest spot prices:

```
price      = spot(A/USD) / spot(B/USD)
amount_out = x × price
```

`amount` must be finite and > 0; a non-finite `amount_out` is rejected.

**Chainlink decode**: `latestRoundData()` answer is `int256` with 8 decimals:

```
price = answer / 1e8        (rejected if answer < 0 or ≥ 2^128)
```

**Pyth decode**:

```
price = raw × 10^expo
```

## Config

See [config.example.json](config.example.json). Load order: defaults ← JSON
file (`KAGE_PRICING_CONFIG`) ← `KAGE_PRICING_*` env vars.

## Run

```
KAGE_PRICING_CONFIG=config.example.json cargo run
curl 'localhost:8081/quote?from=ETH&to=USDC&amount=1'
node scripts/subscribe.mjs ETH LINK      # SSE feed (needs: npm i ethers)
```
