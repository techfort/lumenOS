use ed25519_dalek::{Signer, SigningKey};
use rand::rngs::OsRng;

use crate::types::IdentityRecord;

/// Generate a new Ed25519 keypair and return an IdentityRecord.
pub fn generate_identity(display_name: &str) -> IdentityRecord {
    let signing_key = SigningKey::generate(&mut OsRng);
    let public_key = signing_key.verifying_key().to_bytes();
    let secret_key: [u8; 32] = signing_key.to_bytes();
    let created_at = now_secs();
    IdentityRecord { public_key, secret_key, created_at, display_name: display_name.to_string() }
}

/// Sign arbitrary bytes with the identity's signing key. Returns 64-byte signature as Vec.
pub fn sign(record: &IdentityRecord, msg: &[u8]) -> anyhow::Result<Vec<u8>> {
    let sk = SigningKey::from_bytes(&record.secret_key);
    let sig = sk.sign(msg);
    Ok(sig.to_bytes().to_vec())
}

/// Return current Unix timestamp in seconds.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
