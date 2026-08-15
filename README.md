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
Additionally per source:

- **Pyth**: rejected if its confidence interval exceeds
  `pyth_max_confidence_pct` of the price — fresh but uncertain is still junk.
- **Chainlink**: rejected if the round is incomplete (`updatedAt = 0`) or the
  answer was carried over from a stale round (`answeredInRound < roundId`).

**Quorum** over the n fresh samples for an asset, where two prices *agree*
iff `spread ≤ max_spread_pct` with `spread = (hi − lo) / midpoint × 100`.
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

**A /feed subscription is accepted** iff all requested assets are configured,
the signed message is `kage-feed:<unix_ts>` with `|now − ts| ≤ 300`, the
EIP-191 signature recovers to the claimed address, and that address is in
`feed_allowed_addresses` (empty list = anyone).

The initial `snapshot` and subsequent `tick` events publish fixed-point USD
prices. `price_e18` is a decimal string with 18 implied decimals, normalized
from the aggregated price at 8-decimal precision. `sequence` increases for
every published asset tick.

```json
{
  "asset": "ETH",
  "price_e18": "3200125000000000000000",
  "observed_at_ms": 1786812345000,
  "sequence": 1024
}
```

## Equations

**Quote** (`GET /quote?from=A&to=B&amount=x`): a signed executable quote off
the latest spot prices —

```
price      = spot(A/USD) / spot(B/USD)
amount_out = x × price × (1 − fee_pct / 100)
expires_at = now + quote_ttl_secs
payload    = "kage-quote:<FROM>:<TO>:<amount_in>:<amount_out>:<expires_at>"
```

signed EIP-191 with the key in `KAGE_PRICING_QUOTE_SIGNING_KEY` (env only,
never the config file; unset → 503). Verifiers recover the signer from the
**exact `payload` bytes** and parse the terms from it — never reconstruct the
string. Keep `quote_ttl_secs` ≤ `fast_staleness_secs`: a quote must not
outlive the data it was priced on. Every quote is logged at `info`.
`amount` must be finite and > 0; a non-finite `amount_out` is rejected.

**Chainlink decode**: `latestRoundData()` answer is `int256`:

```
price = answer / 10^chainlink_decimals        (rejected if answer < 0 or ≥ 2^128)
```

`chainlink_decimals` defaults to 8 (all Chainlink USD feeds).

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
