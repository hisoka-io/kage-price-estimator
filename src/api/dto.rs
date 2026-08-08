use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
pub struct QuoteParams {
    pub from: String,
    pub to: String,
    pub amount: f64,
}

#[derive(Deserialize)]
pub struct FeedParams {
    /// EOA the client claims to be; must match the recovered signer.
    pub address: String,
    /// "kage-feed:<unix_ts>", personal_sign'ed by `address`.
    pub message: String,
    /// 65-byte r||s||v signature, hex.
    pub signature: String,
    /// Asset symbols to subscribe to; must all exist in config.
    pub assets: Vec<String>,
}

#[derive(Serialize)]
pub struct QuoteResponse {
    pub from: String,
    pub to: String,
    pub price: f64,
    pub amount_out: f64,
}
