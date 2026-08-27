use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
pub struct QuoteParams {
    pub from: String,
    pub to: String,
    /// Positive decimal amount with at most 18 fractional digits.
    pub amount: String,
}

#[derive(Deserialize)]
pub struct FeedParams {
    pub assets: Vec<String>,
}

/// Executable quote. Verifiers check the EIP-191 `signature` over the exact
/// `payload` bytes and parse the terms from `payload` — never reconstruct it.
#[derive(Serialize)]
pub struct QuoteResponse {
    pub from: String,
    pub to: String,
    /// Cross-rate with 18 implied decimals, encoded as a JSON string.
    pub price_e18: String,
    /// Input amount with 18 implied decimals, encoded as a JSON string.
    pub amount_in_e18: String,
    /// Net output amount with 18 implied decimals, encoded as a JSON string.
    pub amount_out_e18: String,
    pub fee_bps: u16,
    pub expires_at: u64,
    /// "kage-quote-v2:<from>:<to>:<price_e18>:<amount_in_e18>:<amount_out_e18>:<fee_bps>:<expires_at>"
    pub payload: String,
    /// 65-byte r||s||v hex, personal_sign'ed by the server key.
    pub signature: String,
}
