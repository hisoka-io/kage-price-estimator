# kage-price-estimate

USD price oracle and reusable Rust library. It polls Coinbase, Kraken, and
Chainlink, builds an atomic fixed-point price snapshot, and optionally serves
quotes and an authenticated SSE feed.

## Pipeline

```
Coinbase (2s) ─┐
Kraken   (2s) ─┼─► latest sample per (asset, source) ─► every tick_secs:
Chainlink(12s)─┘      quorum ─► spot price ─► quotes / feed
```

## Conditions

**A sample is fresh** (usable in quorum) iff

```
now − sample_ts ≤ staleness_bound
```

where the bound is `fast_staleness_secs` for Coinbase/Kraken and the per-feed
`chainlink_heartbeat_secs` for Chainlink. Timestamps ahead of the local clock
are clamped to `now` at ingestion, so nothing can stay fresh forever.

**A price is valid** iff it is positive and can be represented exactly at 18
decimal fixed-point precision. Source decimal strings never pass through `f64`.
Additionally per source:

- **Chainlink**: rejected if the round is incomplete (`updatedAt = 0`) or the
  answer was carried over from a stale round (`answeredInRound < roundId`).

**Quorum** over the n fresh samples for an asset, where two prices *agree*
iff `spread_bps ≤ max_spread_bps`.
Invariant: a published price is always corroborated by a second source.

| n       | spot price                                                                     |
| ------- | ------------------------------------------------------------------------------ |
| odd ≥ 3 | median, only if an adjacent (sorted) neighbor agrees with it                   |
| even    | midpoint of the two middle prices, only if they agree                          |
| ≤ 1     | none — tick skipped, never quote off a single source                           |

A median no other source agrees with (e.g. `[3200, 3500, 3800]`) is rejected:
the tick is skipped, the last published spot ages out, and the asset goes
stale (503 / healthz) rather than serving an uncorroborated price.

**A quote is served** iff both assets are configured and each has a fresh
spot price; otherwise 400 (unknown asset) or 503 (stale).

**healthz is OK** iff every configured asset has a fresh spot price.

**A /feed subscription is accepted** iff all requested assets are configured
and the request carries the bearer token configured in
`KAGE_PRICING_FEED_TOKEN`. If the token is unset, `/feed` returns 503.

The initial `snapshot` and subsequent `tick` events publish fixed-point USD
prices. `price_e18` is a decimal string with 18 implied decimals. A tick also
includes its source set, spread, and exact validity deadline. One `sequence`
identifies a complete atomic multi-asset snapshot.

```json
{
  "asset": "ETH",
  "price_e18": "3200125000000000000000",
  "observed_at_ms": 1786812345000,
  "valid_until_ms": 1786812355000,
  "sequence": 1024,
  "sources": ["kraken", "chainlink"],
  "spread_bps": 8
}
```

## Embed in a solver

Disable the server feature and retain `OracleRuntime` so poller failures are
supervised:

```toml
kage-price-estimate = { git = "...", rev = "<pinned commit>", default-features = false }
```

Call `PricingHandle::fresh_pair` immediately before reservation. It returns
both assets from the same immutable snapshot, including source evidence and
validity deadlines. Missing or stale quorum returns an error.

## Equations

**Quote** (`GET /quote?from=A&to=B&amount=x`): a signed executable quote off
the latest spot prices. `amount` is a positive decimal string with at most 18
fractional digits; every calculation below uses integers and rounds down —

```
price_e18      = floor(spot_A_e18 × 10^18 / spot_B_e18)
amount_out_e18 = floor(amount_in_e18 × spot_A_e18 / spot_B_e18 × (10000 − fee_bps) / 10000)
expires_at     = min(now + quote_ttl_secs, source validity deadline)
payload        = "kage-quote-v2:<FROM>:<TO>:<price_e18>:<amount_in_e18>:<amount_out_e18>:<fee_bps>:<expires_at>"
```

signed EIP-191 with the key in `KAGE_PRICING_QUOTE_SIGNING_KEY` (env only,
never the config file; unset → 503). Verifiers recover the signer from the
**exact `payload` bytes** and parse the terms from it — never reconstruct the
string. `price_e18`, `amount_in_e18`, and `amount_out_e18` are JSON strings
containing integers with 18 implied decimals. Every quote is logged at `info`.

**Chainlink decode**: `latestRoundData()` answer is `int256`:

```
price = answer / 10^chainlink_decimals        (rejected if answer < 0 or ≥ 2^128)
```

`chainlink_decimals` defaults to 8 (all Chainlink USD feeds).

Kraken's public ticker endpoint requires no API key.

## Config

See [config/example.json](config/example.json). Load order: defaults ← JSON
file (`KAGE_PRICING_CONFIG`) ← `KAGE_PRICING_*` env vars.

## Run

```
just run localnet
curl 'localhost:8081/quote?from=ETH&to=USDC&amount=1'
FEED_TOKEN=local-pricing-token node scripts/subscribe.mjs ETH LINK
```
