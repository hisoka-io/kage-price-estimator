//! EIP-191 signing and recovery for executable quotes.

#[cfg(test)]
use k256::ecdsa::{RecoveryId, Signature};
use k256::ecdsa::{SigningKey, VerifyingKey};
use sha3::{Digest, Keccak256};

fn eip191_digest(message: &str) -> Keccak256 {
    Keccak256::new_with_prefix(format!(
        "\x19Ethereum Signed Message:\n{}{message}",
        message.len()
    ))
}

/// Recover the lowercase 0x-address that personal_sign'ed `message`.
/// `signature` is the 65-byte r||s||v hex string wallets produce.
#[cfg(test)]
pub fn recover_eip191(message: &str, signature: &str) -> Result<String, String> {
    let sig = hex_decode(signature.trim_start_matches("0x"))?;
    if sig.len() != 65 {
        return Err(format!("signature must be 65 bytes, got {}", sig.len()));
    }
    let v = match sig[64] {
        v @ (27 | 28) => v - 27,
        v @ (0 | 1) => v,
        v => return Err(format!("bad recovery id {v}")),
    };
    let recid = RecoveryId::try_from(v).map_err(|e| e.to_string())?;
    let sig = Signature::from_slice(&sig[..64]).map_err(|e| format!("bad signature: {e}"))?;
    let key = VerifyingKey::recover_from_digest(eip191_digest(message), &sig, recid)
        .map_err(|e| format!("recovery failed: {e}"))?;
    Ok(address_of(&key))
}

/// personal_sign `message`, returning the 65-byte r||s||v hex signature
/// (v = 27/28) that `recover_eip191` accepts.
pub fn sign_eip191(key: &SigningKey, message: &str) -> String {
    let (sig, recid) = key
        .sign_digest_recoverable(eip191_digest(message))
        .expect("signing cannot fail with a valid key");
    let mut bytes = sig.to_bytes().to_vec();
    bytes.push(recid.to_byte() + 27);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("0x{hex}")
}

/// Parse a 32-byte hex private key (with or without 0x) into a signing key,
/// returning it with its lowercase 0x-address.
pub fn parse_signing_key(hex: &str) -> Result<(SigningKey, String), String> {
    let bytes = hex_decode(hex.trim_start_matches("0x"))?;
    let key = SigningKey::from_slice(&bytes).map_err(|e| format!("bad signing key: {e}"))?;
    let address = address_of(key.verifying_key());
    Ok((key, address))
}

fn address_of(key: &VerifyingKey) -> String {
    // Address = last 20 bytes of keccak256(uncompressed pubkey minus 0x04 tag).
    let point = key.to_encoded_point(false);
    let hash = Keccak256::digest(&point.as_bytes()[1..]);
    let hex: String = hash[12..].iter().map(|b| format!("{b:02x}")).collect();
    format!("0x{hex}")
}

fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    if !s.is_ascii() || s.len() % 2 != 0 {
        return Err("invalid hex".into());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| "invalid hex".into()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_then_recover_roundtrips() {
        let (key, address) = parse_signing_key(&"07".repeat(32)).unwrap();
        let message = "kage-quote-v2:ETH:USDC:3200500000000000000000:1000000000000000000:3200500000000000000000:0:1786200000";
        let sig = sign_eip191(&key, message);
        assert_eq!(recover_eip191(message, &sig).unwrap(), address);
        // Tampered payload must not recover to the signer.
        assert_ne!(
            recover_eip191("kage-quote-v2:ETH:USDC:3200500000000000000000:1000000000000000000:9999:0:1786200000", &sig).ok(),
            Some(address)
        );
    }

    #[test]
    fn rejects_bad_signing_key() {
        assert!(parse_signing_key("1234").is_err());
        assert!(parse_signing_key(&"00".repeat(32)).is_err()); // zero is not a valid scalar
    }

    #[test]
    fn recovers_signer_address() {
        let key = SigningKey::from_slice(&[7u8; 32]).unwrap();
        let message = "kage-feed:1753862400";
        let digest = Keccak256::new_with_prefix(format!(
            "\x19Ethereum Signed Message:\n{}{message}",
            message.len()
        ));
        let (sig, recid) = key.sign_digest_recoverable(digest).unwrap();
        let mut bytes = sig.to_bytes().to_vec();
        bytes.push(recid.to_byte() + 27); // wallets emit v = 27/28
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();

        let recovered = recover_eip191(message, &format!("0x{hex}")).unwrap();
        assert_eq!(recovered, address_of(key.verifying_key()));
    }

    #[test]
    fn rejects_garbage() {
        assert!(recover_eip191("m", "0x1234").is_err());
        assert!(recover_eip191("m", "zz").is_err());
        assert!(recover_eip191("m", &"ab".repeat(65)).is_err()); // v = 0xab invalid
    }

    #[test]
    fn tampered_message_recovers_different_address() {
        let key = SigningKey::from_slice(&[7u8; 32]).unwrap();
        let digest = Keccak256::new_with_prefix("\x19Ethereum Signed Message:\n1a");
        let (sig, recid) = key.sign_digest_recoverable(digest).unwrap();
        let mut bytes = sig.to_bytes().to_vec();
        bytes.push(recid.to_byte() + 27);
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();

        let recovered = recover_eip191("b", &format!("0x{hex}"));
        assert_ne!(recovered.ok(), Some(address_of(key.verifying_key())));
    }
}
