//! Salted BLAKE3 Remote Assistance Code (Zero-Plaintext Challenge-Response).
//!
//! Security guarantees:
//! 1. Host stores only `(salt, salted_hash = blake3("qlink-salt-v1" || salt || normalized_code))`.
//! 2. Each connecting Viewer receives a fresh 16-byte random `nonce` + `salt` in `AuthChallenge`.
//! 3. Viewer computes `proof = blake3("qlink-assist-v1" || nonce || blake3("qlink-salt-v1" || salt || normalized_code))`.
//! 4. Plaintext code NEVER crosses the wire; captured proofs cannot be replayed on new sessions.
//! 5. Constant-time comparison + 5-failure lockout blocks brute-force guessing.

use qlink_proto::control::{AuthChallenge, AuthResponse};
use rand::RngCore;

const MAX_FAILED_ATTEMPTS: u32 = 5;

/// Normalizes human-entered assistance codes (strips dashes/spaces, ASCII uppercase).
pub fn normalize_code(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Generates a human-friendly 6-digit one-time assistance code formatted as `XXX-XXX`.
pub fn generate_random_code() -> String {
    let mut bytes = [0u8; 4];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let num = u32::from_le_bytes(bytes) % 1_000_000;
    format!("{:03}-{:03}", num / 1000, num % 1000)
}

fn derive_salted_hash(salt: &[u8], code: &str) -> [u8; 32] {
    let norm = normalize_code(code);
    let mut h = blake3::Hasher::new();
    h.update(b"qlink-salt-v1:");
    h.update(salt);
    h.update(b":");
    h.update(norm.as_bytes());
    *h.finalize().as_bytes()
}

fn derive_proof_bytes(nonce: &[u8], salted_hash: &[u8; 32]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"qlink-assist-v1:");
    h.update(nonce);
    h.update(b":");
    h.update(salted_hash);
    *h.finalize().as_bytes()
}

/// Constant-time 32-byte equality check (no early-exit timing leak).
fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Host-side credential store (never retains plaintext code).
#[derive(Clone)]
pub struct AssistCodeStore {
    salt: [u8; 16],
    salted_hash: [u8; 32],
}

impl AssistCodeStore {
    pub fn from_code(code: &str) -> Self {
        let mut salt = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut salt);
        let salted_hash = derive_salted_hash(&salt, code);
        Self { salt, salted_hash }
    }

    /// Creates a fresh per-session challenge with an independent random 16-byte nonce.
    pub fn begin_challenge(&self) -> PendingChallenge {
        let mut nonce = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        PendingChallenge {
            salt: self.salt,
            nonce,
            expected_proof: derive_proof_bytes(&nonce, &self.salted_hash),
            failed_attempts: 0,
        }
    }
}

/// Per-session Host challenge verifier with built-in brute-force lockout.
pub struct PendingChallenge {
    salt: [u8; 16],
    nonce: [u8; 16],
    expected_proof: [u8; 32],
    failed_attempts: u32,
}

impl PendingChallenge {
    pub fn to_wire(&self) -> AuthChallenge {
        AuthChallenge {
            required: true,
            salt: self.salt.to_vec(),
            nonce: self.nonce.to_vec(),
        }
    }

    pub fn verify(&mut self, resp: &AuthResponse) -> Result<(), &'static str> {
        if self.failed_attempts >= MAX_FAILED_ATTEMPTS {
            return Err("too many failed assistance code attempts; session locked");
        }
        let Ok(decoded) = hex::decode(resp.proof_hex.trim()) else {
            self.failed_attempts += 1;
            return Err("malformed auth proof hex");
        };
        if decoded.len() != 32 {
            self.failed_attempts += 1;
            return Err("invalid auth proof length");
        }
        let mut got = [0u8; 32];
        got.copy_from_slice(&decoded);
        if ct_eq_32(&got, &self.expected_proof) {
            Ok(())
        } else {
            self.failed_attempts += 1;
            Err("incorrect remote assistance code")
        }
    }
}

/// Viewer-side helper: answers a Host's `AuthChallenge` using the user-supplied code.
pub fn answer_challenge(challenge: &AuthChallenge, code: &str) -> AuthResponse {
    let salted = derive_salted_hash(&challenge.salt, code);
    let proof = derive_proof_bytes(&challenge.nonce, &salted);
    AuthResponse {
        proof_hex: hex::encode(proof),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: generated `XXX-XXX` codes must normalize to the 4~16 alphanumeric form
    /// that desktop/host input validators accept (the dash used to be rejected outright).
    #[test]
    fn generated_codes_normalize_to_valid_alnum() {
        for _ in 0..200 {
            let raw = generate_random_code();
            assert_eq!(raw.len(), 7);
            let n = normalize_code(&raw);
            assert_eq!(n.len(), 6);
            assert!(n.chars().all(|c| c.is_ascii_digit()));
        }
        assert_eq!(normalize_code(" ab-12 c "), "AB12C");
        // Dash-formatted and plain inputs derive the same proof.
        let store = AssistCodeStore::from_code("511523");
        let mut ch = store.begin_challenge();
        assert!(ch
            .verify(&answer_challenge(&ch.to_wire(), "511-523"))
            .is_ok());
    }

    #[test]
    fn salted_blake3_challenge_response_rejects_wrong_and_replay() {
        let store = AssistCodeStore::from_code("849-271");
        let mut c1 = store.begin_challenge();
        let mut c2 = store.begin_challenge();

        // Correct code (even without dash / with whitespace) succeeds
        let r1 = answer_challenge(&c1.to_wire(), " 849271 ");
        assert!(c1.verify(&r1).is_ok());

        // Replaying r1 against a new session challenge c2 MUST FAIL!
        assert!(c2.verify(&r1).is_err());

        // Wrong code fails and eventually locks out after 5 failures
        let bad = answer_challenge(&c2.to_wire(), "000-000");
        for _ in 0..4 {
            assert!(c2.verify(&bad).is_err());
        }
        // Even the real code is rejected once locked out!
        let good_late = answer_challenge(&c2.to_wire(), "849-271");
        assert!(c2.verify(&good_late).is_err());
    }
}
