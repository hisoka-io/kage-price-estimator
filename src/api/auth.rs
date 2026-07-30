//! EIP-191 personal_sign verification for /feed subscriptions.

use k256::ecdsa::{RecoveryId, Signature, VerifyingKey};
use sha3::{Digest, Keccak256};

/// Recover the lowercase 0x-address that personal_sign'ed `message`.
/// `signature` is the 65-byte r||s||v hex string wallets produce.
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
    let digest = Keccak256::new_with_prefix(format!(
        "\x19Ethereum Signed Message:\n{}{message}",
        message.len()
    ));
    let key = VerifyingKey::recover_from_digest(digest, &sig, recid)
        .map_err(|e| format!("recovery failed: {e}"))?;
    Ok(address_of(&key))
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
    use k256::ecdsa::SigningKey;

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
