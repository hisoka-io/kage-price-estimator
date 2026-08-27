use std::sync::Arc;

use kage_price_estimate::{api, config::Config, domain::AppState, oracle::PricingOracle};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let cfg = Arc::new(Config::load()?);
    let signer = match std::env::var("KAGE_PRICING_QUOTE_SIGNING_KEY") {
        Ok(hex) => {
            let (key, address) = api::parse_signing_key(&hex)?;
            tracing::info!(address, "quote signing enabled");
            Some(Arc::new(key))
        }
        Err(_) => {
            tracing::warn!("KAGE_PRICING_QUOTE_SIGNING_KEY not set; /quote will return 503");
            None
        }
    };
    let feed_token = std::env::var("KAGE_PRICING_FEED_TOKEN")
        .ok()
        .map(Arc::<str>::from);
    if feed_token.is_none() {
        tracing::warn!("KAGE_PRICING_FEED_TOKEN not set; /feed will return 503");
    }
    let (pricing, pricing_runtime) = PricingOracle::start(Arc::new(cfg.oracle.clone()))?;
    let state = AppState {
        cfg: cfg.clone(),
        spots: pricing.spots(),
        feed: pricing.feed_sender(),
        feed_token,
        signer,
    };

    let listener = tokio::net::TcpListener::bind(cfg.listen_addr).await?;
    tracing::info!(addr = %cfg.listen_addr, "kage-pricing listening");
    let server = axum::serve(listener, api::router(state));
    tokio::select! {
        result = server => result?,
        error = pricing_runtime.wait_for_failure() => return Err(error.into()),
    }
    Ok(())
}
