use std::sync::Arc;

use kage_price_estimate::{
    api,
    config::Config,
    domain::{AppState, Latest},
    engine, ingestion,
};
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
    let (feed_tx, _) = tokio::sync::broadcast::channel(256);
    let state = AppState {
        cfg: cfg.clone(),
        spots: Default::default(),
        feed: feed_tx.clone(),
        feed_token,
        signer,
    };
    let latest: Latest = Default::default();
    ingestion::spawn_pollers(cfg.clone(), latest.clone());
    engine::spawn_aggregator(cfg.clone(), latest, state.spots.clone(), feed_tx);

    let listener = tokio::net::TcpListener::bind(cfg.listen_addr).await?;
    tracing::info!(addr = %cfg.listen_addr, "kage-pricing listening");
    axum::serve(listener, api::router(state)).await?;
    Ok(())
}
