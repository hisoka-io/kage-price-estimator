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
    let (feed_tx, _) = tokio::sync::broadcast::channel(256);
    let state = AppState {
        cfg: cfg.clone(),
        buffers: Default::default(),
        feed: feed_tx.clone(),
    };
    let latest: Latest = Default::default();
    ingestion::spawn_pollers(cfg.clone(), latest.clone());
    engine::spawn_aggregator(cfg.clone(), latest, state.buffers.clone(), feed_tx);

    let listener = tokio::net::TcpListener::bind(cfg.listen_addr).await?;
    tracing::info!(addr = %cfg.listen_addr, "kage-pricing listening");
    axum::serve(listener, api::router(state)).await?;
    Ok(())
}
