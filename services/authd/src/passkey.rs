// services/authd/src/passkey.rs — FIDO2/WebAuthn-style Ed25519 Passkey Store
//
// Provides real Ed25519 credential generation, per-RP (Relying Party) assertion
// signing with monotonic sign counters, and strict signature verification for
// Indian & global identity/login flows.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use getrandom::getrandom;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PasskeyRecord {
    pub credential_id: String,
    pub rp_id: String,
    pub user_handle: String,
    pub public_key_hex: String,
    pub secret_seed_hex: String,
    pub sign_count: u32,
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PasskeySummary {
    pub credential_id: String,
    pub rp_id: String,
    pub user_handle: String,
    pub public_key_hex: String,
    pub sign_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PasskeyAssertion {
    pub credential_id: String,
    pub rp_id: String,
    pub authenticator_data: Vec<u8>,
    pub client_data_hash: [u8; 32],
    pub signature_hex: String,
    pub sign_count: u32,
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    if !s.len().is_multiple_of(2) {
        return Err("odd hex length".into());
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for i in (0..s.len()).step_by(2) {
        let b = u8::from_str_radix(&s[i..i + 2], 16).map_err(|e| e.to_string())?;
        out.push(b);
    }
    Ok(out)
}

fn build_authenticator_data(rp_id: &str, sign_count: u32) -> Vec<u8> {
    let mut auth_data = Vec::with_capacity(37);
    let rp_hash = Sha256::digest(rp_id.as_bytes());
    auth_data.extend_from_slice(&rp_hash);
    // Flags: bit 0 = User Present (UP), bit 2 = User Verified (UV) -> 0x05
    auth_data.push(0x05);
    auth_data.extend_from_slice(&sign_count.to_be_bytes());
    auth_data
}

pub struct PasskeyStore {
    storage_dir: PathBuf,
    records: Vec<PasskeyRecord>,
}

impl PasskeyStore {
    pub fn load(storage_dir: PathBuf) -> Self {
        let path = storage_dir.join("passkeys.json");
        let records = fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<PasskeyRecord>>(&s).ok())
            .unwrap_or_default();
        Self {
            storage_dir,
            records,
        }
    }

    fn save(&self) -> Result<(), String> {
        fs::create_dir_all(&self.storage_dir).map_err(|e| e.to_string())?;
        let path = self.storage_dir.join("passkeys.json");
        let tmp = self.storage_dir.join("passkeys.json.tmp");
        let json = serde_json::to_vec_pretty(&self.records).map_err(|e| e.to_string())?;
        fs::write(&tmp, json).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, &path).map_err(|e| e.to_string())
    }

    pub fn list_summaries(&self) -> Vec<PasskeySummary> {
        self.records
            .iter()
            .map(|r| PasskeySummary {
                credential_id: r.credential_id.clone(),
                rp_id: r.rp_id.clone(),
                user_handle: r.user_handle.clone(),
                public_key_hex: r.public_key_hex.clone(),
                sign_count: r.sign_count,
            })
            .collect()
    }

    pub fn register(&mut self, rp_id: &str, user_handle: &str) -> Result<PasskeySummary, String> {
        let rp = rp_id.trim();
        let user = user_handle.trim();
        if rp.is_empty() || user.is_empty() {
            return Err("rp_id and user_handle cannot be empty".into());
        }
        let mut seed = [0u8; 32];
        getrandom(&mut seed).map_err(|e| format!("CSPRNG error: {e}"))?;
        let mut id_bytes = [0u8; 16];
        getrandom(&mut id_bytes).map_err(|e| format!("CSPRNG error: {e}"))?;

        let signing = SigningKey::from_bytes(&seed);
        let verifying = signing.verifying_key();
        let created_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let rec = PasskeyRecord {
            credential_id: hex_encode(&id_bytes),
            rp_id: rp.to_string(),
            user_handle: user.to_string(),
            public_key_hex: hex_encode(verifying.as_bytes()),
            secret_seed_hex: hex_encode(&seed),
            sign_count: 0,
            created_at,
        };
        let summary = PasskeySummary {
            credential_id: rec.credential_id.clone(),
            rp_id: rec.rp_id.clone(),
            user_handle: rec.user_handle.clone(),
            public_key_hex: rec.public_key_hex.clone(),
            sign_count: rec.sign_count,
        };
        self.records.push(rec);
        self.save()?;
        Ok(summary)
    }

    pub fn sign_assertion(
        &mut self,
        rp_id: &str,
        challenge: &[u8],
    ) -> Result<PasskeyAssertion, String> {
        let idx = self
            .records
            .iter()
            .position(|r| r.rp_id == rp_id.trim())
            .ok_or_else(|| format!("no passkey enrolled for rp_id '{rp_id}'"))?;

        let next_count = self.records[idx].sign_count.saturating_add(1);
        let seed_bytes = hex_decode(&self.records[idx].secret_seed_hex)?;
        let seed_arr: [u8; 32] = seed_bytes
            .try_into()
            .map_err(|_| "corrupt passkey seed length".to_string())?;
        let signing = SigningKey::from_bytes(&seed_arr);

        let client_data_hash: [u8; 32] = Sha256::digest(challenge).into();
        let auth_data = build_authenticator_data(&self.records[idx].rp_id, next_count);
        let mut signed_msg = Vec::with_capacity(auth_data.len() + 32);
        signed_msg.extend_from_slice(&auth_data);
        signed_msg.extend_from_slice(&client_data_hash);

        let sig: Signature = signing.sign(&signed_msg);
        self.records[idx].sign_count = next_count;
        let assertion = PasskeyAssertion {
            credential_id: self.records[idx].credential_id.clone(),
            rp_id: self.records[idx].rp_id.clone(),
            authenticator_data: auth_data,
            client_data_hash,
            signature_hex: hex_encode(&sig.to_bytes()),
            sign_count: next_count,
        };
        self.save()?;
        Ok(assertion)
    }

    pub fn verify_assertion(&self, assertion: &PasskeyAssertion) -> Result<bool, String> {
        let rec = self
            .records
            .iter()
            .find(|r| r.credential_id == assertion.credential_id && r.rp_id == assertion.rp_id)
            .ok_or_else(|| "unknown credential_id or rp_id".to_string())?;

        let pk_bytes = hex_decode(&rec.public_key_hex)?;
        let pk_arr: [u8; 32] = pk_bytes
            .try_into()
            .map_err(|_| "invalid public key length".to_string())?;
        let verifying = VerifyingKey::from_bytes(&pk_arr).map_err(|e| e.to_string())?;

        let sig_bytes = hex_decode(&assertion.signature_hex)?;
        let sig_arr: [u8; 64] = sig_bytes
            .try_into()
            .map_err(|_| "invalid signature length".to_string())?;
        let sig = Signature::from_bytes(&sig_arr);

        let mut signed_msg = Vec::with_capacity(
            assertion.authenticator_data.len() + assertion.client_data_hash.len(),
        );
        signed_msg.extend_from_slice(&assertion.authenticator_data);
        signed_msg.extend_from_slice(&assertion.client_data_hash);

        Ok(verifying.verify_strict(&signed_msg, &sig).is_ok())
    }

    pub fn storage_path(&self) -> &Path {
        &self.storage_dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passkey_register_sign_and_verify_roundtrip() {
        let dir = std::env::temp_dir().join(format!("onuron_passkey_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let mut store = PasskeyStore::load(dir.clone());
        let summary = store
            .register("upi.npci.org.in", "joy@onuron")
            .expect("register passkey");
        assert_eq!(summary.sign_count, 0);

        let mut assertion = store
            .sign_assertion("upi.npci.org.in", b"challenge-nonce-12345")
            .expect("sign assertion");
        assert_eq!(assertion.sign_count, 1);
        assert!(store.verify_assertion(&assertion).unwrap());

        // Reload from disk and verify counter persistence & tamper detection
        let reloaded = PasskeyStore::load(dir.clone());
        assert_eq!(reloaded.list_summaries()[0].sign_count, 1);
        assert!(reloaded.verify_assertion(&assertion).unwrap());

        assertion.client_data_hash[0] ^= 0xff;
        assert!(!reloaded.verify_assertion(&assertion).unwrap());

        let _ = fs::remove_dir_all(&dir);
    }
}
