//! Deterministic fixed-point output calculation shared by orderbooks and solvers.
//!
//! Callers choose the pricing policy. For a conservative user-facing output,
//! pass the input asset's minimum fresh price and the output asset's maximum
//! fresh price from the same [`crate::domain::PairSnapshot`].

use crate::domain::PriceE18;

const BPS_SCALE: u16 = 10_000;
pub const MAX_TOKEN_DECIMALS: u8 = 38;

mod wide {
    #![allow(clippy::assign_op_pattern, clippy::manual_div_ceil)]

    uint::construct_uint! {
        pub struct U512(8);
    }
}

use wide::U512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputCalculation {
    /// Output before the fee, in the output token's atomic units.
    pub gross_amount_out: u128,
    /// Fee deducted from `gross_amount_out`, in output-token atomic units.
    pub fee_amount: u128,
    /// Exact output after the fee, rounded down to output-token atomic units.
    pub amount_out: u128,
    pub fee_bps: u16,
}

#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub enum OutputCalculationError {
    #[error("amount_in must be greater than zero")]
    ZeroAmount,
    #[error("fee_bps must be less than 10000")]
    InvalidFee,
    #[error("token decimals {decimals} exceed the supported maximum of {MAX_TOKEN_DECIMALS}")]
    UnsupportedDecimals { decimals: u8 },
    #[error("output calculation overflow")]
    Overflow,
    #[error("amount is too small to produce one output-token atomic unit")]
    AmountTooSmall,
}

/// Calculates exact output using integer-only arithmetic.
///
/// The conversion first floors the gross output to the output token's atomic
/// units, then applies and floors the fee. This two-stage rule is deliberate
/// and must be mirrored byte-for-byte by non-Rust clients.
pub fn calculate_output(
    amount_in: u128,
    decimals_in: u8,
    decimals_out: u8,
    price_in_usd: PriceE18,
    price_out_usd: PriceE18,
    fee_bps: u16,
) -> Result<OutputCalculation, OutputCalculationError> {
    if amount_in == 0 {
        return Err(OutputCalculationError::ZeroAmount);
    }
    if fee_bps >= BPS_SCALE {
        return Err(OutputCalculationError::InvalidFee);
    }
    for decimals in [decimals_in, decimals_out] {
        if decimals > MAX_TOKEN_DECIMALS {
            return Err(OutputCalculationError::UnsupportedDecimals { decimals });
        }
    }

    // amount_out_atomic = floor(
    //   amount_in_atomic * price_in_e18 * 10^decimals_out
    //   / (price_out_e18 * 10^decimals_in)
    // )
    let numerator = U512::from(amount_in)
        .checked_mul(U512::from(price_in_usd.raw()))
        .and_then(|value| value.checked_mul(pow10(decimals_out)?))
        .ok_or(OutputCalculationError::Overflow)?;
    let denominator = U512::from(price_out_usd.raw())
        .checked_mul(pow10(decimals_in).ok_or(OutputCalculationError::Overflow)?)
        .ok_or(OutputCalculationError::Overflow)?;
    let gross_amount_out = to_u128(numerator / denominator)?;
    if gross_amount_out == 0 {
        return Err(OutputCalculationError::AmountTooSmall);
    }

    let retained_bps = BPS_SCALE - fee_bps;
    let amount_out = to_u128(
        U512::from(gross_amount_out)
            .checked_mul(U512::from(retained_bps))
            .ok_or(OutputCalculationError::Overflow)?
            / U512::from(BPS_SCALE),
    )?;
    if amount_out == 0 {
        return Err(OutputCalculationError::AmountTooSmall);
    }

    Ok(OutputCalculation {
        gross_amount_out,
        fee_amount: gross_amount_out - amount_out,
        amount_out,
        fee_bps,
    })
}

fn pow10(decimals: u8) -> Option<U512> {
    (0..decimals).try_fold(U512::one(), |value, _| value.checked_mul(U512::from(10_u8)))
}

fn to_u128(value: U512) -> Result<u128, OutputCalculationError> {
    if value > U512::from(u128::MAX) {
        return Err(OutputCalculationError::Overflow);
    }
    Ok(value.as_u128())
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    struct Vector {
        name: String,
        amount_in: String,
        decimals_in: u8,
        decimals_out: u8,
        price_in_e18: String,
        price_out_e18: String,
        fee_bps: u16,
        gross_amount_out: String,
        fee_amount: String,
        amount_out: String,
    }

    fn price(value: &str) -> PriceE18 {
        PriceE18::new(value.parse().unwrap()).unwrap()
    }

    #[test]
    fn shared_json_vectors_match() {
        let vectors: Vec<Vector> =
            serde_json::from_str(include_str!("../test-vectors/output-calculation.json")).unwrap();

        for vector in vectors {
            let actual = calculate_output(
                vector.amount_in.parse().unwrap(),
                vector.decimals_in,
                vector.decimals_out,
                price(&vector.price_in_e18),
                price(&vector.price_out_e18),
                vector.fee_bps,
            )
            .unwrap_or_else(|error| panic!("{}: {error}", vector.name));
            assert_eq!(
                actual.gross_amount_out.to_string(),
                vector.gross_amount_out,
                "{} gross output",
                vector.name
            );
            assert_eq!(
                actual.fee_amount.to_string(),
                vector.fee_amount,
                "{} fee",
                vector.name
            );
            assert_eq!(
                actual.amount_out.to_string(),
                vector.amount_out,
                "{} net output",
                vector.name
            );
        }
    }

    #[test]
    fn rejects_invalid_inputs_and_overflow() {
        let one = PriceE18::parse_decimal("1").unwrap();
        assert_eq!(
            calculate_output(0, 18, 18, one, one, 0),
            Err(OutputCalculationError::ZeroAmount)
        );
        assert_eq!(
            calculate_output(1, 18, 18, one, one, 10_000),
            Err(OutputCalculationError::InvalidFee)
        );
        assert_eq!(
            calculate_output(1, 39, 18, one, one, 0),
            Err(OutputCalculationError::UnsupportedDecimals { decimals: 39 })
        );
        assert_eq!(
            calculate_output(1, 18, 18, one, PriceE18::new(u128::MAX).unwrap(), 0),
            Err(OutputCalculationError::AmountTooSmall)
        );
        assert_eq!(
            calculate_output(u128::MAX, 0, 38, PriceE18::new(u128::MAX).unwrap(), one, 0,),
            Err(OutputCalculationError::Overflow)
        );
    }

    #[test]
    fn rounds_down_at_conversion_and_fee_boundaries() {
        let one = PriceE18::parse_decimal("1").unwrap();
        let three = PriceE18::parse_decimal("3").unwrap();
        let result = calculate_output(1_000_000, 6, 6, one, three, 10).unwrap();
        assert_eq!(result.gross_amount_out, 333_333);
        assert_eq!(result.amount_out, 332_999);
        assert_eq!(result.fee_amount, 334);
    }
}
