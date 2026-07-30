use std::{collections::HashSet, convert::Infallible};

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::sse::{Event, KeepAlive, Sse},
    Json,
};
use tokio_stream::{wrappers::BroadcastStream, Stream, StreamExt};

use super::{
    auth,
    dto::{FeedParams, QuoteParams, QuoteResponse},
    error::ApiError,
};
use crate::{
    domain::{now, AppState},
    engine::twap::calculate_twap,
};

/// Signed messages older (or further in the future) than this are rejected.
const FEED_MESSAGE_MAX_AGE_SECS: u64 = 300;

type Buf = std::collections::VecDeque<(u64, f64)>;

/// True if the buffer's newest tick is within the staleness bound.
fn is_fresh(buf: &Buf, now: u64, staleness_secs: u64) -> bool {
    buf.back()
        .is_some_and(|(ts, _)| now.saturating_sub(*ts) <= staleness_secs)
}

/// Ok only when every configured asset has a fresh price; catches dead
/// pollers and a dead aggregator.
pub async fn healthz(State(state): State<AppState>) -> (StatusCode, Json<serde_json::Value>) {
    let now = now();
    let bufs = state
        .buffers
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let stale: Vec<&str> = state
        .cfg
        .assets
        .keys()
        .filter(|asset| {
            !bufs
                .get(*asset)
                .is_some_and(|b| is_fresh(b, now, state.cfg.fast_staleness_secs))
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

/// The asset's USD TWAP, or an error if the asset is unknown or its price
/// has gone stale (pollers down / quorum lost).
fn twap_usd(
    cfg: &crate::config::Config,
    bufs: &std::collections::HashMap<String, Buf>,
    asset: &str,
    now: u64,
) -> Result<f64, ApiError> {
    if !cfg.assets.contains_key(asset) {
        return Err(ApiError::BadRequest(format!("unknown asset {asset}")));
    }
    bufs.get(asset)
        .filter(|b| is_fresh(b, now, cfg.fast_staleness_secs))
        .and_then(|b| calculate_twap(b, now, cfg.twap_window_secs))
        .ok_or_else(|| ApiError::Unavailable(format!("no fresh price for {asset}")))
}

/// Cross-rate quote off the in-memory USD TWAPs: amount_out = amount *
/// TWAP(from/USD) / TWAP(to/USD). No network I/O at request time.
pub async fn quote(
    State(state): State<AppState>,
    Query(p): Query<QuoteParams>,
) -> Result<Json<QuoteResponse>, ApiError> {
    if !(p.amount.is_finite() && p.amount > 0.0) {
        return Err(ApiError::BadRequest("amount must be > 0".into()));
    }
    let (from, to) = (p.from.to_uppercase(), p.to.to_uppercase());
    let now = now();
    let bufs = state
        .buffers
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let price = twap_usd(&state.cfg, &bufs, &from, now)? / twap_usd(&state.cfg, &bufs, &to, now)?;
    let amount_out = p.amount * price;
    // f64 overflow serializes as JSON null; reject instead of 200-with-null.
    if !amount_out.is_finite() {
        return Err(ApiError::BadRequest("amount too large".into()));
    }
    Ok(Json(QuoteResponse {
        from,
        to,
        price,
        amount_out,
    }))
}

/// Uppercased, deduped subscription list; every symbol must be configured.
fn validate_assets(state: &AppState, assets: &[String]) -> Result<HashSet<String>, ApiError> {
    if assets.is_empty() {
        return Err(ApiError::BadRequest("assets must not be empty".into()));
    }
    let assets: HashSet<String> = assets.iter().map(|a| a.to_uppercase()).collect();
    for asset in &assets {
        if !state.cfg.assets.contains_key(asset) {
            return Err(ApiError::BadRequest(format!("unknown asset {asset}")));
        }
    }
    Ok(assets)
}

/// Check message freshness, recover the EIP-191 signer, and require it to
/// match the claimed address (and the allowlist, when one is configured).
fn authorize_feed(state: &AppState, p: &FeedParams) -> Result<(), ApiError> {
    let ts: u64 = p
        .message
        .strip_prefix("kage-feed:")
        .and_then(|t| t.parse().ok())
        .ok_or_else(|| ApiError::BadRequest("message must be \"kage-feed:<unix_ts>\"".into()))?;
    if now().abs_diff(ts) > FEED_MESSAGE_MAX_AGE_SECS {
        return Err(ApiError::Unauthorized("message expired".into()));
    }
    let signer = auth::recover_eip191(&p.message, &p.signature).map_err(ApiError::BadRequest)?;
    if !signer.eq_ignore_ascii_case(&p.address) {
        return Err(ApiError::Unauthorized(
            "signature does not match address".into(),
        ));
    }
    let allow = &state.cfg.feed_allowed_addresses;
    if !allow.is_empty() && !allow.iter().any(|a| a.eq_ignore_ascii_case(&signer)) {
        return Err(ApiError::Unauthorized(format!("{signer} not allowed")));
    }
    Ok(())
}

/// Current price per subscribed asset (null until its first tick), sent as
/// the first SSE event so clients start with a full picture.
fn snapshot(state: &AppState, assets: &HashSet<String>) -> serde_json::Value {
    let bufs = state
        .buffers
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assets
        .iter()
        .map(|asset| {
            let tick = bufs.get(asset).and_then(|b| b.back()).map_or(
                serde_json::Value::Null,
                |(ts, price)| serde_json::json!({ "price": price, "ts": ts }),
            );
            (asset.clone(), tick)
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// Authenticated SSE subscription: verify the signed message, then stream a
/// `snapshot` event followed by live `tick` events for the chosen assets.
pub async fn feed(
    State(state): State<AppState>,
    Json(p): Json<FeedParams>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let assets = validate_assets(&state, &p.assets)?;
    authorize_feed(&state, &p)?;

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
    async fn healthz_tracks_buffer_freshness() {
        let mut cfg = Config::default();
        cfg.assets.insert("ETH".into(), Default::default());
        let state = AppState {
            cfg: Arc::new(cfg),
            buffers: Default::default(),
            feed: tokio::sync::broadcast::channel(8).0,
        };

        let (status, _) = healthz(State(state.clone())).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

        state
            .buffers
            .write()
            .unwrap()
            .entry("ETH".into())
            .or_default()
            .push_back((now(), 3200.0));
        let (status, _) = healthz(State(state)).await;
        assert_eq!(status, StatusCode::OK);
    }
}
