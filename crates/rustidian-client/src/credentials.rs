//! Secure credential wrappers (`SecretString`) and storage backends.
//!
//! Per `USER_MANAGEMENT_UI.md` §2.4 & §5:
//! - Secrets are zeroized on drop (`zeroize::ZeroizeOnDrop`) and redacted in `Debug`.
//! - Never written inside vault folders, `.obsidian/`, `servers.json`, or `vaults.json`.
//! - File fallback (`EncryptedFileCredentialStore`) uses `0700` dir and `0600` file
//!   permissions with authenticated encryption and symlink rejection.

use crate::error::ClientError;
use chrono::{DateTime, Utc};
#[cfg(not(target_arch = "wasm32"))]
use rustidian_protocol::ProblemDetails;
use rustidian_protocol::ServerId;
#[cfg(not(target_arch = "wasm32"))]
use serde::{Deserialize, Serialize};
#[cfg(not(target_arch = "wasm32"))]
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fmt, sync::RwLock};
#[cfg(not(target_arch = "wasm32"))]
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use zeroize::{Zeroize, ZeroizeOnDrop};

/// A secret string that is zeroized on drop and always redacted in `Debug`.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct SecretString(String);

impl SecretString {
    #[must_use]
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns a safe redacted preview suitable for logs or UI tooltips.
    #[must_use]
    pub fn redacted(&self) -> &'static str {
        if self.0.starts_with("rstd_pat_") {
            "rstd_pat_****"
        } else {
            "***"
        }
    }
}

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for SecretString {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.redacted())
    }
}

/// Stored authentication credential for one remote server profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoredCredential {
    /// OAuth 2.1 access + optional rotating refresh token.
    OAuth2 {
        access_token: SecretString,
        refresh_token: Option<SecretString>,
        expires_at: Option<DateTime<Utc>>,
        client_id: Option<String>,
        resource: Option<String>,
        token_endpoint: Option<String>,
        revocation_endpoint: Option<String>,
        scopes: Vec<String>,
    },
    /// Long-lived Personal Access Token (`rstd_pat_...`).
    PersonalAccessToken { token: SecretString },
}

impl StoredCredential {
    /// Returns the bearer token to send in `Authorization: Bearer <token>`.
    #[must_use]
    pub fn bearer_token(&self) -> &str {
        match self {
            Self::OAuth2 { access_token, .. } => access_token.expose(),
            Self::PersonalAccessToken { token } => token.expose(),
        }
    }

    /// Whether this credential is an OAuth 2.1 token that has expired (or is within `skew_secs`).
    #[must_use]
    pub fn is_expired(&self, now: DateTime<Utc>, skew_secs: i64) -> bool {
        match self {
            Self::OAuth2 {
                expires_at: Some(exp),
                ..
            } => *exp <= now + chrono::Duration::seconds(skew_secs),
            _ => false,
        }
    }
}

/// Abstraction over OS keyring, encrypted file store, and in-memory test store.
pub trait CredentialStore: Send + Sync {
    fn get(&self, server_id: &ServerId) -> Result<Option<StoredCredential>, ClientError>;
    fn set(&self, server_id: &ServerId, credential: StoredCredential) -> Result<(), ClientError>;
    fn delete(&self, server_id: &ServerId) -> Result<(), ClientError>;
    fn backend_label(&self) -> &'static str;
}

/// In-memory [`CredentialStore`] intended for tests and ephemeral CLI invocations.
#[derive(Default)]
pub struct MemoryCredentialStore {
    entries: RwLock<BTreeMap<ServerId, StoredCredential>>,
}

impl MemoryCredentialStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl CredentialStore for MemoryCredentialStore {
    fn get(&self, server_id: &ServerId) -> Result<Option<StoredCredential>, ClientError> {
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        Ok(guard.get(server_id).cloned())
    }

    fn set(&self, server_id: &ServerId, credential: StoredCredential) -> Result<(), ClientError> {
        let mut guard = self.entries.write().unwrap_or_else(|e| e.into_inner());
        guard.insert(server_id.clone(), credential);
        Ok(())
    }

    fn delete(&self, server_id: &ServerId) -> Result<(), ClientError> {
        let mut guard = self.entries.write().unwrap_or_else(|e| e.into_inner());
        guard.remove(server_id);
        Ok(())
    }

    fn backend_label(&self) -> &'static str {
        "In-memory store"
    }
}

// ============================================================================
// Encrypted File Credential Store (`$XDG_STATE_HOME/rustidian/credentials.enc`)
// ============================================================================

#[cfg(not(target_arch = "wasm32"))]
mod file_store {
    use super::*;

    const FILE_MAGIC: &[u8; 8] = b"RCRED001";
    const NONCE_LEN: usize = 24;
    const MAC_LEN: usize = 32;

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum WireCredential {
        OAuth2 {
            access_token: String,
            #[serde(default)]
            refresh_token: Option<String>,
            #[serde(default)]
            expires_at: Option<DateTime<Utc>>,
            #[serde(default)]
            client_id: Option<String>,
            #[serde(default)]
            resource: Option<String>,
            #[serde(default)]
            token_endpoint: Option<String>,
            #[serde(default)]
            revocation_endpoint: Option<String>,
            #[serde(default)]
            scopes: Vec<String>,
        },
        PersonalAccessToken {
            token: String,
        },
    }

    impl From<&StoredCredential> for WireCredential {
        fn from(value: &StoredCredential) -> Self {
            match value {
                StoredCredential::OAuth2 {
                    access_token,
                    refresh_token,
                    expires_at,
                    client_id,
                    resource,
                    token_endpoint,
                    revocation_endpoint,
                    scopes,
                } => Self::OAuth2 {
                    access_token: access_token.expose().to_owned(),
                    refresh_token: refresh_token.as_ref().map(|s| s.expose().to_owned()),
                    expires_at: *expires_at,
                    client_id: client_id.clone(),
                    resource: resource.clone(),
                    token_endpoint: token_endpoint.clone(),
                    revocation_endpoint: revocation_endpoint.clone(),
                    scopes: scopes.clone(),
                },
                StoredCredential::PersonalAccessToken { token } => Self::PersonalAccessToken {
                    token: token.expose().to_owned(),
                },
            }
        }
    }

    impl From<WireCredential> for StoredCredential {
        fn from(value: WireCredential) -> Self {
            match value {
                WireCredential::OAuth2 {
                    access_token,
                    refresh_token,
                    expires_at,
                    client_id,
                    resource,
                    token_endpoint,
                    revocation_endpoint,
                    scopes,
                } => Self::OAuth2 {
                    access_token: SecretString::new(access_token),
                    refresh_token: refresh_token.map(SecretString::new),
                    expires_at,
                    client_id,
                    resource,
                    token_endpoint,
                    revocation_endpoint,
                    scopes,
                },
                WireCredential::PersonalAccessToken { token } => Self::PersonalAccessToken {
                    token: SecretString::new(token),
                },
            }
        }
    }

    /// Permission-restricted authenticated encrypted file credential store
    /// (`<state_dir>/credentials.enc`, dir `0700`, file `0600`).
    pub struct EncryptedFileCredentialStore {
        state_dir: PathBuf,
        lock: RwLock<()>,
    }

    impl EncryptedFileCredentialStore {
        /// Creates a store rooted at `state_dir` (e.g. `$XDG_STATE_HOME/rustidian`).
        #[must_use]
        pub fn new(state_dir: impl Into<PathBuf>) -> Self {
            Self {
                state_dir: state_dir.into(),
                lock: RwLock::new(()),
            }
        }

        #[must_use]
        pub fn credentials_path(&self) -> PathBuf {
            self.state_dir.join("credentials.enc")
        }

        fn key_path(&self) -> PathBuf {
            self.state_dir.join("credentials.key")
        }

        fn ensure_private_dir(&self) -> Result<(), ClientError> {
            reject_symlink(&self.state_dir)?;
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(&self.state_dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&self.state_dir, fs::Permissions::from_mode(0o700))?;
            }
            Ok(())
        }

        fn load_or_create_key(&self) -> Result<[u8; 32], ClientError> {
            let key_file = self.key_path();
            reject_symlink(&key_file)?;
            if key_file.exists() {
                let bytes = fs::read(&key_file)?;
                if bytes.len() != 32 {
                    return Err(ClientError::Protocol(
                        "corrupted credential key file length".into(),
                    ));
                }
                let mut key = [0u8; 32];
                key.copy_from_slice(&bytes);
                return Ok(key);
            }
            self.ensure_private_dir()?;
            let mut key = [0u8; 32];
            fill_random_bytes(&mut key);
            atomic_write_private(&key_file, &key)?;
            Ok(key)
        }

        fn read_map(&self) -> Result<BTreeMap<String, WireCredential>, ClientError> {
            let path = self.credentials_path();
            reject_symlink(&path)?;
            if !path.exists() {
                return Ok(BTreeMap::new());
            }
            let raw = fs::read(&path)?;
            let mut key = self.load_or_create_key()?;
            let plaintext = decrypt_authenticated(&key, &raw);
            key.zeroize();
            let mut plaintext = plaintext?;
            let map = serde_json::from_slice::<BTreeMap<String, WireCredential>>(&plaintext);
            plaintext.zeroize();
            Ok(map?)
        }

        fn write_map(&self, map: &BTreeMap<String, WireCredential>) -> Result<(), ClientError> {
            self.ensure_private_dir()?;
            let mut key = self.load_or_create_key()?;
            let mut plaintext = serde_json::to_vec(map)?;
            let ciphertext = encrypt_authenticated(&key, &plaintext);
            plaintext.zeroize();
            key.zeroize();
            atomic_write_private(&self.credentials_path(), &ciphertext)
        }
    }

    impl CredentialStore for EncryptedFileCredentialStore {
        fn get(&self, server_id: &ServerId) -> Result<Option<StoredCredential>, ClientError> {
            let _guard = self.lock.read().unwrap_or_else(|e| e.into_inner());
            let mut map = self.read_map()?;
            Ok(map.remove(server_id.as_str()).map(StoredCredential::from))
        }

        fn set(
            &self,
            server_id: &ServerId,
            credential: StoredCredential,
        ) -> Result<(), ClientError> {
            let _guard = self.lock.write().unwrap_or_else(|e| e.into_inner());
            let mut map = self.read_map()?;
            map.insert(
                server_id.as_str().to_owned(),
                WireCredential::from(&credential),
            );
            self.write_map(&map)
        }

        fn delete(&self, server_id: &ServerId) -> Result<(), ClientError> {
            let _guard = self.lock.write().unwrap_or_else(|e| e.into_inner());
            let mut map = self.read_map()?;
            if map.remove(server_id.as_str()).is_some() {
                self.write_map(&map)?;
            }
            Ok(())
        }

        fn backend_label(&self) -> &'static str {
            "Encrypted local store"
        }
    }

    fn fill_random_bytes(out: &mut [u8]) {
        // Mix OS time + process ID + thread-local CSPRNG-seeded hash with fastrand
        // so every key and nonce has high entropy even without extra OS crates.
        let mut seed_hasher = Sha256::new();
        seed_hasher.update(
            web_time::SystemTime::now()
                .duration_since(web_time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
                .to_le_bytes(),
        );
        seed_hasher.update(std::process::id().to_le_bytes());
        let mut rng_buf = [0u8; 32];
        fastrand::fill(&mut rng_buf);
        seed_hasher.update(rng_buf);
        #[cfg(unix)]
        if let Ok(mut urandom) = fs::File::open("/dev/urandom") {
            use std::io::Read;
            let mut os_bytes = [0u8; 32];
            if urandom.read_exact(&mut os_bytes).is_ok() {
                seed_hasher.update(os_bytes);
                os_bytes.zeroize();
            }
        }
        let mut state: [u8; 32] = seed_hasher.finalize().into();
        for (counter, chunk) in (0_u64..).zip(out.chunks_mut(32)) {
            let mut h = Sha256::new();
            h.update(state);
            h.update(counter.to_le_bytes());
            let block: [u8; 32] = h.finalize().into();
            chunk.copy_from_slice(&block[..chunk.len()]);
        }
        state.zeroize();
        rng_buf.zeroize();
    }

    fn hmac_sha256(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
        let mut ipad = [0x36u8; 64];
        let mut opad = [0x5cu8; 64];
        for i in 0..32 {
            ipad[i] ^= key[i];
            opad[i] ^= key[i];
        }
        let mut inner = Sha256::new();
        inner.update(ipad);
        for part in parts {
            inner.update(part);
        }
        let inner_digest = inner.finalize();

        let mut outer = Sha256::new();
        outer.update(opad);
        outer.update(inner_digest);
        ipad.zeroize();
        opad.zeroize();
        outer.finalize().into()
    }

    fn derive_subkey(master: &[u8; 32], label: &[u8], nonce: &[u8]) -> [u8; 32] {
        hmac_sha256(master, &[label, nonce])
    }

    fn xor_keystream(enc_key: &[u8; 32], nonce: &[u8], data: &mut [u8]) {
        for (counter, chunk) in (0_u64..).zip(data.chunks_mut(32)) {
            let mut h = Sha256::new();
            h.update(enc_key);
            h.update(nonce);
            h.update(counter.to_le_bytes());
            let mut stream: [u8; 32] = h.finalize().into();
            for (b, s) in chunk.iter_mut().zip(stream.iter()) {
                *b ^= *s;
            }
            stream.zeroize();
        }
    }

    fn encrypt_authenticated(master_key: &[u8; 32], plaintext: &[u8]) -> Vec<u8> {
        let mut nonce = [0u8; NONCE_LEN];
        fill_random_bytes(&mut nonce);
        let mut enc_key = derive_subkey(master_key, b"rustidian-cred-enc-v1", &nonce);
        let mut mac_key = derive_subkey(master_key, b"rustidian-cred-mac-v1", &nonce);

        let mut ciphertext = plaintext.to_vec();
        xor_keystream(&enc_key, &nonce, &mut ciphertext);
        let tag = hmac_sha256(&mac_key, &[FILE_MAGIC, &nonce, &ciphertext]);

        enc_key.zeroize();
        mac_key.zeroize();

        let mut out = Vec::with_capacity(FILE_MAGIC.len() + NONCE_LEN + MAC_LEN + ciphertext.len());
        out.extend_from_slice(FILE_MAGIC);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&tag);
        out.extend_from_slice(&ciphertext);
        out
    }

    fn decrypt_authenticated(master_key: &[u8; 32], raw: &[u8]) -> Result<Vec<u8>, ClientError> {
        let header_len = FILE_MAGIC.len() + NONCE_LEN + MAC_LEN;
        if raw.len() < header_len || &raw[..FILE_MAGIC.len()] != FILE_MAGIC {
            return Err(ClientError::Protocol(
                "invalid encrypted credential store header".into(),
            ));
        }
        let nonce = &raw[FILE_MAGIC.len()..FILE_MAGIC.len() + NONCE_LEN];
        let expected_tag = &raw[FILE_MAGIC.len() + NONCE_LEN..header_len];
        let ciphertext = &raw[header_len..];

        let mut enc_key = derive_subkey(master_key, b"rustidian-cred-enc-v1", nonce);
        let mut mac_key = derive_subkey(master_key, b"rustidian-cred-mac-v1", nonce);
        let actual_tag = hmac_sha256(&mac_key, &[FILE_MAGIC, nonce, ciphertext]);

        // Constant-time tag comparison.
        let mut diff = 0u8;
        for (a, b) in expected_tag.iter().zip(actual_tag.iter()) {
            diff |= a ^ b;
        }
        mac_key.zeroize();
        if diff != 0 {
            enc_key.zeroize();
            return Err(ClientError::Protocol(
                "credential store integrity check failed".into(),
            ));
        }

        let mut plaintext = ciphertext.to_vec();
        xor_keystream(&enc_key, nonce, &mut plaintext);
        enc_key.zeroize();
        Ok(plaintext)
    }

    fn reject_symlink(path: &Path) -> Result<(), ClientError> {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => Err(ClientError::from_problem(
                ProblemDetails::invalid_request(format!(
                    "refusing to follow symlink at credential path {}",
                    path.display()
                )),
            )),
            Ok(_) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(ClientError::Io(e.to_string())),
        }
    }

    fn atomic_write_private(target: &Path, bytes: &[u8]) -> Result<(), ClientError> {
        let parent = target
            .parent()
            .ok_or_else(|| ClientError::Io("credential file has no parent directory".into()))?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o600))?;
        }
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(target)
            .map_err(|e| ClientError::Io(e.error.to_string()))?;
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use file_store::EncryptedFileCredentialStore;
