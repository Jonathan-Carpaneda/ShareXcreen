//! Encrypted local account vault, friend codes (`sxc-friend://`), and cryptographic allowlists.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

use crate::account::MAX_AVATAR_BYTES;

pub const FRIEND_CODE_PREFIX: &str = "sxc-friend://";
pub const INVITE_PREFIX: &str = "sxc-invite://";
const KDF_ITERATIONS: u32 = 50_000;

/// Encrypted session invite bundling the room ticket and one-time 256-bit session token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteBundle {
    pub ticket: String,
    pub token: String,
}

impl InviteBundle {
    pub fn encode(&self) -> Result<String, SecurityError> {
        let json = serde_json::to_vec(self)?;
        Ok(format!("{INVITE_PREFIX}{}", URL_SAFE_NO_PAD.encode(json)))
    }

    /// Decodes an `sxc-invite://...` bundle, or accepts a raw `sxc://...` ticket with empty token.
    pub fn decode(raw: &str) -> Result<Self, SecurityError> {
        let trimmed = raw.trim();
        if let Some(b64) = trimmed.strip_prefix(INVITE_PREFIX) {
            let bytes = URL_SAFE_NO_PAD
                .decode(b64)
                .map_err(|e| SecurityError::Decode(e.to_string()))?;
            let parsed: Self = serde_json::from_slice(&bytes)?;
            return Ok(parsed);
        }
        if trimmed.starts_with("sxc://") {
            return Ok(Self {
                ticket: trimmed.to_string(),
                token: String::new(),
            });
        }
        Err(SecurityError::Decode(
            "Convite inválido (use sxc-invite:// ou sxc://)".to_string(),
        ))
    }
}

pub fn generate_secret_key() -> [u8; 32] {
    let mut sk = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut sk);
    sk
}

pub fn generate_session_token() -> String {
    let bytes = generate_secret_key();
    encode_hex_32(&bytes)
}

#[derive(Debug, Error)]
pub enum SecurityError {
    #[error("Nome de usuário não pode ficar vazio")]
    EmptyUsername,
    #[error("A senha deve ter pelo menos 4 caracteres")]
    PasswordTooShort,
    #[error("Usuário ou senha incorretos")]
    InvalidCredentials,
    #[error("Código de amigo inválido (esperado prefixo {FRIEND_CODE_PREFIX})")]
    InvalidFriendCodePrefix,
    #[error("Chave pública inválida no código de amigo")]
    InvalidPublicKey,
    #[error("Você não pode adicionar sua própria conta como amigo")]
    CannotAddSelf,
    #[error("Erro ao decodificar código de amigo: {0}")]
    Decode(String),
    #[error("Erro de E/S: {0}")]
    Io(#[from] std::io::Error),
    #[error("Erro JSON: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FriendEntry {
    pub public_key_hex: String,
    pub nickname: String,
    pub virtual_ip: String,
    pub added_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FriendCode {
    pub nickname: String,
    pub public_key_hex: String,
    pub virtual_ip: String,
}

impl FriendCode {
    pub fn encode(&self) -> Result<String, SecurityError> {
        let key_bytes = parse_hex_32(&self.public_key_hex).ok_or(SecurityError::InvalidPublicKey)?;
        let normalized = FriendCode {
            nickname: self.nickname.trim().to_string(),
            public_key_hex: encode_hex_32(&key_bytes),
            virtual_ip: self.virtual_ip.trim().to_string(),
        };
        if normalized.nickname.is_empty() {
            return Err(SecurityError::EmptyUsername);
        }
        let json = serde_json::to_vec(&normalized)?;
        Ok(format!("{FRIEND_CODE_PREFIX}{}", URL_SAFE_NO_PAD.encode(json)))
    }

    pub fn decode(raw: &str) -> Result<Self, SecurityError> {
        let trimmed = raw.trim();
        let b64 = trimmed
            .strip_prefix(FRIEND_CODE_PREFIX)
            .ok_or(SecurityError::InvalidFriendCodePrefix)?;
        let bytes = URL_SAFE_NO_PAD
            .decode(b64)
            .map_err(|e| SecurityError::Decode(e.to_string()))?;
        let mut parsed: Self = serde_json::from_slice(&bytes)?;
        let key_bytes =
            parse_hex_32(&parsed.public_key_hex).ok_or(SecurityError::InvalidPublicKey)?;
        parsed.public_key_hex = encode_hex_32(&key_bytes);
        parsed.nickname = parsed.nickname.trim().to_string();
        parsed.virtual_ip = parsed.virtual_ip.trim().to_string();
        if parsed.nickname.is_empty() {
            return Err(SecurityError::EmptyUsername);
        }
        Ok(parsed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountVault {
    pub username: String,
    pub public_key_hex: String,
    pub virtual_ip: String,
    pub avatar_png: Option<Vec<u8>>,
    pub salt: [u8; 16],
    pub nonce: [u8; 24],
    pub encrypted_secret_key: [u8; 32],
    pub vault_mac: [u8; 32],
    pub friends: Vec<FriendEntry>,
    pub allow_self_test: bool,
}

impl AccountVault {
    pub fn default_path() -> PathBuf {
        if let Ok(appdata) = std::env::var("APPDATA") {
            PathBuf::from(appdata).join("ShareXcreen").join("vault.json")
        } else {
            PathBuf::from("sharexcreen_vault.json")
        }
    }

    /// Creates a new encrypted account vault. The plaintext password is never persisted.
    pub fn create(
        username: &str,
        password: &str,
        secret_key: [u8; 32],
        public_key_hex: &str,
        virtual_ip: &str,
        avatar_png: Option<Vec<u8>>,
    ) -> Result<Self, SecurityError> {
        let clean_user = username.trim().to_string();
        if clean_user.is_empty() {
            return Err(SecurityError::EmptyUsername);
        }
        if password.len() < 4 {
            return Err(SecurityError::PasswordTooShort);
        }
        let pk_bytes = parse_hex_32(public_key_hex).ok_or(SecurityError::InvalidPublicKey)?;
        let clean_pk_hex = encode_hex_32(&pk_bytes);

        let mut salt = [0u8; 16];
        let mut nonce = [0u8; 24];
        let mut rng = rand::thread_rng();
        rng.fill_bytes(&mut salt);
        rng.fill_bytes(&mut nonce);

        let (enc_key, mac_key) = derive_vault_keys(&clean_user, password, &salt);
        let encrypted_secret_key = xor_keystream_32(&secret_key, &enc_key, &nonce);
        let vault_mac = compute_vault_mac(
            &mac_key,
            &nonce,
            &encrypted_secret_key,
            &clean_user,
            &clean_pk_hex,
        );

        let clean_avatar = avatar_png.filter(|b| !b.is_empty() && b.len() <= MAX_AVATAR_BYTES);

        Ok(Self {
            username: clean_user,
            public_key_hex: clean_pk_hex,
            virtual_ip: virtual_ip.trim().to_string(),
            avatar_png: clean_avatar,
            salt,
            nonce,
            encrypted_secret_key,
            vault_mac,
            friends: Vec::new(),
            allow_self_test: true,
        })
    }

    /// Verifies username + password in constant time and returns the decrypted 32-byte Ed25519 secret key.
    pub fn unlock(&self, username: &str, password: &str) -> Result<[u8; 32], SecurityError> {
        let clean_user = username.trim();
        if clean_user != self.username {
            return Err(SecurityError::InvalidCredentials);
        }
        let (enc_key, mac_key) = derive_vault_keys(clean_user, password, &self.salt);
        let expected_mac = compute_vault_mac(
            &mac_key,
            &self.nonce,
            &self.encrypted_secret_key,
            &self.username,
            &self.public_key_hex,
        );
        if !constant_time_eq(&expected_mac, &self.vault_mac) {
            return Err(SecurityError::InvalidCredentials);
        }
        Ok(xor_keystream_32(
            &self.encrypted_secret_key,
            &enc_key,
            &self.nonce,
        ))
    }

    pub fn load(path: &Path) -> Option<Self> {
        let raw = std::fs::read_to_string(path).ok()?;
        let mut vault = serde_json::from_str::<Self>(&raw).ok()?;
        if let Some(bytes) = &vault.avatar_png {
            if bytes.is_empty() || bytes.len() > MAX_AVATAR_BYTES {
                vault.avatar_png = None;
            }
        }
        Some(vault)
    }

    pub fn save(&self, path: &Path) -> Result<(), SecurityError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(path, json)?;
        Ok(())
    }

    pub fn friend_code(&self) -> Result<String, SecurityError> {
        FriendCode {
            nickname: self.username.clone(),
            public_key_hex: self.public_key_hex.clone(),
            virtual_ip: self.virtual_ip.clone(),
        }
        .encode()
    }

    pub fn add_friend(&mut self, code: FriendCode) -> Result<bool, SecurityError> {
        let key_bytes =
            parse_hex_32(&code.public_key_hex).ok_or(SecurityError::InvalidPublicKey)?;
        let pk_hex = encode_hex_32(&key_bytes);
        if pk_hex == self.public_key_hex {
            return Err(SecurityError::CannotAddSelf);
        }
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        if let Some(existing) = self
            .friends
            .iter_mut()
            .find(|f| f.public_key_hex == pk_hex)
        {
            existing.nickname = code.nickname.trim().to_string();
            existing.virtual_ip = code.virtual_ip.trim().to_string();
            return Ok(false);
        }

        self.friends.push(FriendEntry {
            public_key_hex: pk_hex,
            nickname: code.nickname.trim().to_string(),
            virtual_ip: code.virtual_ip.trim().to_string(),
            added_unix_ms: now_ms,
        });
        Ok(true)
    }

    pub fn remove_friend(&mut self, public_key_hex: &str) -> bool {
        let before = self.friends.len();
        self.friends
            .retain(|f| !f.public_key_hex.eq_ignore_ascii_case(public_key_hex));
        self.friends.len() != before
    }

    /// Builds the cryptographic allowlist (`[u8; 32]` Ed25519 public keys) of invited friends,
    /// optionally including this account's own key for local self-testing.
    pub fn allowed_friend_key_set(
        &self,
        invited_hex: &HashSet<String>,
        include_self: bool,
    ) -> HashSet<[u8; 32]> {
        let mut set = HashSet::new();
        for friend in &self.friends {
            if invited_hex.contains(&friend.public_key_hex) {
                if let Some(pk) = parse_hex_32(&friend.public_key_hex) {
                    set.insert(pk);
                }
            }
        }
        if include_self {
            if let Some(pk) = parse_hex_32(&self.public_key_hex) {
                set.insert(pk);
            }
        }
        set
    }
}

pub fn encode_hex_32(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn parse_hex_32(hex: &str) -> Option<[u8; 32]> {
    let clean = hex.trim();
    if clean.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        let pair = &clean[i * 2..i * 2 + 2];
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

fn derive_vault_keys(username: &str, password: &str, salt: &[u8; 16]) -> ([u8; 32], [u8; 32]) {
    let mut seed_hasher = blake3::Hasher::new();
    seed_hasher.update(b"sharexcreen-vault-kdf-v1");
    seed_hasher.update(salt);
    seed_hasher.update(&(username.len() as u32).to_be_bytes());
    seed_hasher.update(username.as_bytes());
    seed_hasher.update(password.as_bytes());
    let mut state: [u8; 32] = *seed_hasher.finalize().as_bytes();

    for round in 0..KDF_ITERATIONS {
        let mut iter_hasher = blake3::Hasher::new_keyed(&state);
        iter_hasher.update(&round.to_le_bytes());
        iter_hasher.update(salt);
        state = *iter_hasher.finalize().as_bytes();
    }

    let enc_key = blake3::derive_key("sharexcreen-vault-enc-v1", &state);
    let mac_key = blake3::derive_key("sharexcreen-vault-mac-v1", &state);
    (enc_key, mac_key)
}

fn xor_keystream_32(input: &[u8; 32], key: &[u8; 32], nonce: &[u8; 24]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_keyed(key);
    hasher.update(b"enc-stream");
    hasher.update(nonce);
    let mut reader = hasher.finalize_xof();
    let mut stream = [0u8; 32];
    reader.fill(&mut stream);

    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = input[i] ^ stream[i];
    }
    out
}

fn compute_vault_mac(
    mac_key: &[u8; 32],
    nonce: &[u8; 24],
    ciphertext: &[u8; 32],
    username: &str,
    public_key_hex: &str,
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_keyed(mac_key);
    hasher.update(b"vault-mac-v1");
    hasher.update(nonce);
    hasher.update(ciphertext);
    hasher.update(&(username.len() as u32).to_be_bytes());
    hasher.update(username.as_bytes());
    hasher.update(public_key_hex.as_bytes());
    *hasher.finalize().as_bytes()
}

fn constant_time_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_create_save_unlock_and_reject_bad_password_or_tamper() {
        let dir = std::env::temp_dir().join(format!(
            "sxc_vault_test_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("vault.json");

        let secret = [0x42u8; 32];
        let pk_hex = encode_hex_32(&[0x77u8; 32]);
        let vault = AccountVault::create(
            "Snow3K",
            "SenhaSegura123",
            secret,
            &pk_hex,
            "26.10.20.30",
            None,
        )
        .expect("vault creation should succeed");
        vault.save(&path).expect("vault save should succeed");

        let loaded = AccountVault::load(&path).expect("vault load should succeed");
        let unlocked = loaded
            .unlock("Snow3K", "SenhaSegura123")
            .expect("unlock with correct credentials must succeed");
        assert_eq!(unlocked, secret);

        // Wrong password and wrong username must fail
        assert!(matches!(
            loaded.unlock("Snow3K", "SenhaErrada"),
            Err(SecurityError::InvalidCredentials)
        ));
        assert!(matches!(
            loaded.unlock("OutroUsuario", "SenhaSegura123"),
            Err(SecurityError::InvalidCredentials)
        ));

        // Tampering ciphertext invalidates MAC
        let mut tampered = loaded.clone();
        tampered.encrypted_secret_key[0] ^= 0xFF;
        assert!(matches!(
            tampered.unlock("Snow3K", "SenhaSegura123"),
            Err(SecurityError::InvalidCredentials)
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn friend_code_roundtrip_and_allowlist_filtering() {
        let pk1 = [0x11u8; 32];
        let pk2 = [0x22u8; 32];
        let pk_self = [0x99u8; 32];

        let code = FriendCode {
            nickname: "Amigo1".to_string(),
            public_key_hex: encode_hex_32(&pk1),
            virtual_ip: "26.1.2.3".to_string(),
        }
        .encode()
        .unwrap();
        assert!(code.starts_with(FRIEND_CODE_PREFIX));
        let decoded = FriendCode::decode(&code).unwrap();
        assert_eq!(decoded.nickname, "Amigo1");
        assert_eq!(decoded.public_key_hex, encode_hex_32(&pk1));

        assert!(FriendCode::decode("sxc-invalid://abc").is_err());

        let mut vault = AccountVault::create(
            "HostUser",
            "pass1234",
            [0x55u8; 32],
            &encode_hex_32(&pk_self),
            "26.9.9.9",
            None,
        )
        .unwrap();
        assert!(vault.add_friend(decoded.clone()).unwrap());
        assert!(!vault.add_friend(decoded).unwrap()); // deduplicates
        assert!(vault
            .add_friend(FriendCode {
                nickname: "Amigo2".to_string(),
                public_key_hex: encode_hex_32(&pk2),
                virtual_ip: "26.4.5.6".to_string(),
            })
            .unwrap());

        let mut invited = HashSet::new();
        invited.insert(encode_hex_32(&pk1));
        let allow = vault.allowed_friend_key_set(&invited, false);
        assert!(allow.contains(&pk1));
        assert!(!allow.contains(&pk2));
        assert!(!allow.contains(&pk_self));

        let allow_with_self = vault.allowed_friend_key_set(&invited, true);
        assert!(allow_with_self.contains(&pk_self));

        assert!(matches!(
            vault.add_friend(FriendCode {
                nickname: "Self".to_string(),
                public_key_hex: encode_hex_32(&pk_self),
                virtual_ip: "26.9.9.9".to_string(),
            }),
            Err(SecurityError::CannotAddSelf)
        ));

        assert!(vault.remove_friend(&encode_hex_32(&pk1)));
        assert_eq!(vault.friends.len(), 1);
    }

    #[test]
    fn invite_bundle_encode_decode_roundtrip() {
        let tok = generate_session_token();
        assert_eq!(tok.len(), 64);
        let bundle = InviteBundle {
            ticket: "sxc://abc123".to_string(),
            token: tok.clone(),
        };
        let encoded = bundle.encode().unwrap();
        assert!(encoded.starts_with(INVITE_PREFIX));
        let decoded = InviteBundle::decode(&encoded).unwrap();
        assert_eq!(decoded, bundle);

        let raw_fallback = InviteBundle::decode("sxc://legacy").unwrap();
        assert_eq!(raw_fallback.ticket, "sxc://legacy");
        assert!(raw_fallback.token.is_empty());
    }
}
