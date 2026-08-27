use std::{collections::HashSet, convert::Infallible};

use axum::{
    extract::{Query, State},
    http::{header::AUTHORIZATION, HeaderMap, StatusCode},
    response::sse::{Event, KeepAlive, Sse},
    Json,
};
use tokio_stream::{wrappers::BroadcastStream, Stream, StreamExt};

use super::{
    auth,
    dto::{FeedParams, QuoteParams, QuoteResponse},
    error::ApiError,
};
use crate::domain::{now, now_ms, AppState, PriceE18, PriceSnapshot, PRICE_E18_SCALE};

const BPS_SCALE: u16 = 10_000;

mod fixed {
    #![allow(clippy::assign_op_pattern, clippy::manual_div_ceil)]

    uint::construct_uint! {
        pub struct U256(4);
    }
}

use fixed::U256;

/// Ok only when every configured asset has a fresh price; catches dead
/// pollers and a dead aggregator.
pub async fn healthz(State(state): State<AppState>) -> (StatusCode, Json<serde_json::Value>) {
    let current_ms = now_ms();
    let spots = state
        .spots
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let stale: Vec<&str> = state
        .cfg
        .oracle
        .assets
        .keys()
        .filter(|asset| {
            !spots
                .spots
                .get(*asset)
                .is_some_and(|spot| current_ms <= spot.valid_until_ms)
        })
        .map(String::as_str)
        .collect();
    if stale.is_empty() {
        (StatusCode::OK, Json(serde_json::json!({ "status": "ok" })))
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "status": "stale", "assets": stale })),
        )
    }
}

/// The asset's USD spot, or an error if the asset is unknown or its price
/// has gone stale (pollers down / quorum lost).
fn spot_usd_e18(
    cfg: &crate::config::Config,
    spots: &PriceSnapshot,
    asset: &str,
    now_ms: u64,
) -> Result<(u128, u64), ApiError> {
    if !cfg.oracle.assets.contains_key(asset) {
        return Err(ApiError::BadRequest(format!("unknown asset {asset}")));
    }
    spots
        .spots
        .get(asset)
        .filter(|spot| now_ms <= spot.valid_until_ms)
        .map(|spot| (spot.price.raw(), spot.valid_until_ms))
        .ok_or_else(|| ApiError::Unavailable(format!("no fresh price for {asset}")))
}

fn parse_amount_e18(value: &str) -> Option<u128> {
    let value = value.trim();
    let fraction_len = value
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len());
    (fraction_len <= 18)
        .then(|| PriceE18::parse_decimal(value))
        .flatten()
        .map(PriceE18::raw)
}

fn mul_div(a: u128, b: u128, denominator: u128) -> Option<U256> {
    U256::from(a)
        .checked_mul(U256::from(b))?
        .checked_div(U256::from(denominator))
}

fn apply_fee_bps(amount: U256, fee_bps: u16) -> Option<U256> {
    let scale = U256::from(BPS_SCALE);
    let multiplier = U256::from(BPS_SCALE.checked_sub(fee_bps)?);
    let quotient = amount / scale;
    let remainder = amount % scale;
    quotient
        .checked_mul(multiplier)?
        .checked_add(remainder.checked_mul(multiplier)? / scale)
}

/// Executable quote off the in-memory USD spots: cross rate spot(from/USD) /
/// spot(to/USD), fee applied, short expiry, EIP-191 signed by the server key
/// so the orderbook can verify it came from us. The signature covers the
/// exact `payload` string in the response. No network I/O at request time.
pub async fn quote(
    State(state): State<AppState>,
    Query(p): Query<QuoteParams>,
) -> Result<Json<QuoteResponse>, ApiError> {
    let signer = state
        .signer
        .as_ref()
        .ok_or_else(|| ApiError::Unavailable("quote signing not configured".into()))?;
    let amount_in_e18 = parse_amount_e18(&p.amount).ok_or_else(|| {
        ApiError::BadRequest("amount must be > 0 with at most 18 decimal places".into())
    })?;
    let (from, to) = (p.from.to_uppercase(), p.to.to_uppercase());
    let now = now();
    let (from_price_e18, to_price_e18, valid_until_ms) = {
        let spots = state
            .spots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current_ms = now_ms();
        let (from_price, from_valid_until_ms) =
            spot_usd_e18(&state.cfg, &spots, &from, current_ms)?;
        let (to_price, to_valid_until_ms) = spot_usd_e18(&state.cfg, &spots, &to, current_ms)?;
        (
            from_price,
            to_price,
            from_valid_until_ms.min(to_valid_until_ms),
        )
    };
    let price_e18 = mul_div(from_price_e18, PRICE_E18_SCALE, to_price_e18)
        .ok_or_else(|| ApiError::BadRequest("price is outside the supported range".into()))?;
    let gross_amount_out_e18 = mul_div(amount_in_e18, from_price_e18, to_price_e18)
        .ok_or_else(|| ApiError::BadRequest("amount is outside the supported range".into()))?;
    let amount_out_e18 = apply_fee_bps(gross_amount_out_e18, state.cfg.fee_bps)
        .filter(|amount| !amount.is_zero())
        .ok_or_else(|| ApiError::BadRequest("amount is too small".into()))?;
    let expires_at = (now + state.cfg.quote_ttl_secs).min(valid_until_ms / 1_000);
    if expires_at <= now {
        return Err(ApiError::Unavailable(
            "prices expire before a quote can be issued".into(),
        ));
    }
    let price_e18 = price_e18.to_string();
    let amount_in_e18 = amount_in_e18.to_string();
    let amount_out_e18 = amount_out_e18.to_string();
    let payload = format!(
        "kage-quote-v2:{from}:{to}:{price_e18}:{amount_in_e18}:{amount_out_e18}:{fee_bps}:{expires_at}",
        fee_bps = state.cfg.fee_bps,
    );
    let signature = auth::sign_eip191(signer, &payload);
    // Every quote is a signed commitment; keep the audit trail.
    tracing::info!(
        from,
        to,
        amount_in_e18,
        amount_out_e18,
        fee_bps = state.cfg.fee_bps,
        expires_at,
        "quote"
    );
    Ok(Json(QuoteResponse {
        from,
        to,
        price_e18,
        amount_in_e18,
        amount_out_e18,
        fee_bps: state.cfg.fee_bps,
        expires_at,
        payload,
        signature,
    }))
}

/// Uppercased, deduped subscription list; every symbol must be configured.
fn validate_assets(state: &AppState, assets: &[String]) -> Result<HashSet<String>, ApiError> {
    if assets.is_empty() {
        return Err(ApiError::BadRequest("assets must not be empty".into()));
    }
    let assets: HashSet<String> = assets.iter().map(|a| a.to_uppercase()).collect();
    for asset in &assets {
        if !state.cfg.oracle.assets.contains_key(asset) {
            return Err(ApiError::BadRequest(format!("unknown asset {asset}")));
        }
    }
    Ok(assets)
}

fn authorize_feed(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    let expected = state
        .feed_token
        .as_deref()
        .ok_or_else(|| ApiError::Unavailable("feed authentication not configured".into()))?;
    let value = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| ApiError::Unauthorized("missing bearer token".into()))?;
    let (scheme, token) = value
        .split_once(" ")
        .ok_or_else(|| ApiError::Unauthorized("invalid bearer token".into()))?;
    if !scheme.eq_ignore_ascii_case("bearer") || token != expected {
        return Err(ApiError::Unauthorized("invalid bearer token".into()));
    }
    Ok(())
}

/// Current price per subscribed asset (null until its first tick), sent as
/// the first SSE event so clients start with a full picture.
fn snapshot(state: &AppState, assets: &HashSet<String>) -> serde_json::Value {
    let spots = state
        .spots
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assets
        .iter()
        .map(|asset| {
            let tick = spots
                .spots
                .get(asset)
                .filter(|spot| now_ms() <= spot.valid_until_ms)
                .map_or(serde_json::Value::Null, |spot| {
                    serde_json::json!({
                        "price_e18": spot.price.to_string(),
                        "observed_at_ms": spot.observed_at_ms,
                        "valid_until_ms": spot.valid_until_ms,
                        "sequence": spot.sequence,
                        "sources": spot.samples.iter().map(|sample| sample.source).collect::<Vec<_>>(),
                        "spread_bps": spot.spread_bps,
                    })
                });
            (asset.clone(), tick)
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// Authenticated SSE subscription with a snapshot followed by live ticks.
pub async fn feed(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(p): Json<FeedParams>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    authorize_feed(&state, &headers)?;
    let assets = validate_assets(&state, &p.assets)?;

    let first = Event::default()
        .event("snapshot")
        .data(snapshot(&state, &assets).to_string());
    let live = BroadcastStream::new(state.feed.subscribe()).filter_map(move |tick| {
        // A lagged receiver just skips missed ticks; fresh ones keep coming.
        let tick = tick.ok()?;
        assets.contains(&tick.asset).then(|| {
            Ok(Event::default()
                .event("tick")
                .data(serde_json::to_string(&tick).expect("tick serializes")))
        })
    });
    let stream = tokio_stream::once(Ok(first)).chain(live);
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{
        config::Config,
        domain::{PriceE18, Source, SourceSample, Spot},
    };

    fn spot(price: &str, sequence: u64) -> Spot {
        let current_ms = now_ms();
        let price = PriceE18::parse_decimal(price).unwrap();
        Spot {
            price,
            observed_at_ms: current_ms,
            valid_until_ms: current_ms + 10_000,
            sequence,
            min_price: price,
            max_price: price,
            spread_bps: 0,
            samples: vec![SourceSample {
                source: Source::Kraken,
                price,
                observed_at_ms: current_ms,
                valid_until_ms: current_ms + 10_000,
            }],
        }
    }

    #[tokio::test]
    async fn healthz_tracks_spot_freshness() {
        let mut cfg = Config::default();
        cfg.oracle.assets.insert("ETH".into(), Default::default());
        let state = AppState {
            cfg: Arc::new(cfg),
            spots: Default::default(),
            feed: tokio::sync::broadcast::channel(8).0,
            feed_token: None,
            signer: None,
        };

        let (status, _) = healthz(State(state.clone())).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

        state
            .spots
            .write()
            .unwrap()
            .spots
            .insert("ETH".into(), spot("3200", 1));
        let (status, _) = healthz(State(state)).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[test]
    fn feed_requires_the_configured_bearer_token() {
        let state = AppState {
            cfg: Arc::new(Config::default()),
            spots: Default::default(),
            feed: tokio::sync::broadcast::channel(8).0,
            feed_token: Some(Arc::<str>::from("secret")),
            signer: None,
        };
        let mut headers = HeaderMap::new();

        assert!(matches!(
            authorize_feed(&state, &headers),
            Err(ApiError::Unauthorized(_))
        ));
        headers.insert(AUTHORIZATION, "Bearer wrong".parse().unwrap());
        assert!(matches!(
            authorize_feed(&state, &headers),
            Err(ApiError::Unauthorized(_))
        ));
        headers.insert(AUTHORIZATION, "Bearer secret".parse().unwrap());
        assert!(authorize_feed(&state, &headers).is_ok());

        let mut disabled = state;
        disabled.feed_token = None;
        assert!(matches!(
            authorize_feed(&disabled, &headers),
            Err(ApiError::Unavailable(_))
        ));
    }

    #[tokio::test]
    async fn quote_signs_verifiable_payload() {
        let mut cfg = Config {
            fee_bps: 10,
            ..Default::default()
        };
        cfg.oracle.assets.insert("ETH".into(), Default::default());
        cfg.oracle.assets.insert("USDC".into(), Default::default());
        let (key, address) = auth::parse_signing_key(&"07".repeat(32)).unwrap();
        let state = AppState {
            cfg: Arc::new(cfg),
            spots: Default::default(),
            feed: tokio::sync::broadcast::channel(8).0,
            feed_token: None,
            signer: Some(Arc::new(key)),
        };
        {
            let mut spots = state.spots.write().unwrap();
            let observed_at_ms = now_ms();
            spots.published_at_ms = observed_at_ms;
            spots.sequence = 2;
            spots.spots.insert("ETH".into(), spot("3200", 2));
            spots.spots.insert("USDC".into(), spot("1", 2));
        }
        let p = QuoteParams {
            from: "eth".into(),
            to: "usdc".into(),
            amount: "2".into(),
        };

        let q = quote(State(state.clone()), Query(p)).await.unwrap().0;
        assert_eq!(q.price_e18, "3200000000000000000000");
        assert_eq!(q.amount_in_e18, "2000000000000000000");
        assert_eq!(q.amount_out_e18, "6393600000000000000000");
        assert_eq!(q.fee_bps, 10);
        assert!(q.expires_at > now() && q.expires_at <= now() + 5);
        // The orderbook's check: recover the signer from the exact payload.
        assert_eq!(
            auth::recover_eip191(&q.payload, &q.signature).unwrap(),
            address
        );
        assert_eq!(
            q.payload,
            format!(
                "kage-quote-v2:ETH:USDC:{}:{}:{}:10:{}",
                q.price_e18, q.amount_in_e18, q.amount_out_e18, q.expires_at
            )
        );

        // No key configured -> unavailable, never unsigned.
        let mut no_key = state;
        no_key.signer = None;
        let p = QuoteParams {
            from: "eth".into(),
            to: "usdc".into(),
            amount: "2".into(),
        };
        assert!(quote(State(no_key), Query(p)).await.is_err());
    }

    #[test]
    fn quote_math_is_exact_and_floors_the_output() {
        let one = PRICE_E18_SCALE;
        assert_eq!(
            mul_div(one, one, 3 * one).unwrap().to_string(),
            "333333333333333333"
        );
        assert_eq!(
            apply_fee_bps(U256::from(1_000_001_u64), 10)
                .unwrap()
                .to_string(),
            "999000"
        );
        assert!(parse_amount_e18("1.0000000000000000001").is_none());
        assert_eq!(parse_amount_e18("0.000000000000000001"), Some(1));
    }
}
