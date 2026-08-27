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
use crate::domain::{now, now_ms, AppState, Spot};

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
            !spots.get(*asset).is_some_and(|spot| {
                current_ms.saturating_sub(spot.observed_at_ms)
                    <= state.cfg.oracle.fast_staleness_secs.saturating_mul(1_000)
            })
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
fn spot_usd(
    cfg: &crate::config::Config,
    spots: &std::collections::HashMap<String, Spot>,
    asset: &str,
    now_ms: u64,
) -> Result<f64, ApiError> {
    if !cfg.oracle.assets.contains_key(asset) {
        return Err(ApiError::BadRequest(format!("unknown asset {asset}")));
    }
    spots
        .get(asset)
        .filter(|spot| {
            now_ms.saturating_sub(spot.observed_at_ms)
                <= cfg.oracle.fast_staleness_secs.saturating_mul(1_000)
        })
        .map(|spot| spot.price)
        .ok_or_else(|| ApiError::Unavailable(format!("no fresh price for {asset}")))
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
    if !(p.amount.is_finite() && p.amount > 0.0) {
        return Err(ApiError::BadRequest("amount must be > 0".into()));
    }
    let (from, to) = (p.from.to_uppercase(), p.to.to_uppercase());
    let now = now();
    let price = {
        let spots = state
            .spots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current_ms = now_ms();
        spot_usd(&state.cfg, &spots, &from, current_ms)?
            / spot_usd(&state.cfg, &spots, &to, current_ms)?
    };
    let amount_out = p.amount * price * (1.0 - state.cfg.fee_pct / 100.0);
    // f64 overflow serializes as JSON null; reject instead of 200-with-null.
    if !amount_out.is_finite() {
        return Err(ApiError::BadRequest("amount too large".into()));
    }
    let expires_at = now + state.cfg.quote_ttl_secs;
    let payload = format!(
        "kage-quote:{from}:{to}:{amount_in}:{amount_out}:{expires_at}",
        amount_in = p.amount
    );
    let signature = auth::sign_eip191(signer, &payload);
    // Every quote is a signed commitment; keep the audit trail.
    tracing::info!(
        from,
        to,
        amount_in = p.amount,
        amount_out,
        expires_at,
        "quote"
    );
    Ok(Json(QuoteResponse {
        from,
        to,
        price,
        amount_in: p.amount,
        amount_out,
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
            let tick = spots.get(asset).map_or(serde_json::Value::Null, |spot| {
                serde_json::json!({
                    "price_e18": spot.price_e18,
                    "observed_at_ms": spot.observed_at_ms,
                    "sequence": spot.sequence,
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
    use crate::config::Config;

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
            .insert("ETH".into(), Spot::new(3200.0, now_ms(), 1).unwrap());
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
            fee_pct: 0.1,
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
            spots.insert("ETH".into(), Spot::new(3200.0, observed_at_ms, 1).unwrap());
            spots.insert("USDC".into(), Spot::new(1.0, observed_at_ms, 2).unwrap());
        }
        let p = QuoteParams {
            from: "eth".into(),
            to: "usdc".into(),
            amount: 2.0,
        };

        let q = quote(State(state.clone()), Query(p)).await.unwrap().0;
        assert_eq!(q.amount_out, 2.0 * 3200.0 * 0.999); // fee applied
        assert!(q.expires_at > now() && q.expires_at <= now() + 5);
        // The orderbook's check: recover the signer from the exact payload.
        assert_eq!(
            auth::recover_eip191(&q.payload, &q.signature).unwrap(),
            address
        );
        assert_eq!(
            q.payload,
            format!("kage-quote:ETH:USDC:2:{}:{}", q.amount_out, q.expires_at)
        );

        // No key configured -> unavailable, never unsigned.
        let mut no_key = state;
        no_key.signer = None;
        let p = QuoteParams {
            from: "eth".into(),
            to: "usdc".into(),
            amount: 2.0,
        };
        assert!(quote(State(no_key), Query(p)).await.is_err());
    }
}
