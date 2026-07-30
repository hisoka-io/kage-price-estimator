use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::config::Config;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Source {
    Coinbase,
    Pyth,
    Chainlink,
}

/// Latest normalized sample per (asset symbol, source): (price_usd, unix ts).
pub type Latest = Arc<RwLock<HashMap<(String, Source), (f64, u64)>>>;

/// Per-asset ring buffer of (unix ts, median spot price), trimmed to the TWAP window.
pub type Buffers = Arc<RwLock<HashMap<String, VecDeque<(u64, f64)>>>>;

/// One aggregated spot price, as broadcast to /feed subscribers.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Tick {
    pub asset: String,
    pub price: f64,
    pub ts: u64,
}

/// Broadcast of every aggregated tick; one receiver per /feed subscriber.
pub type FeedTx = tokio::sync::broadcast::Sender<Tick>;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub buffers: Buffers,
    pub feed: FeedTx,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_secs()
}
