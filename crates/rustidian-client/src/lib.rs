//! Backend-blind Rust client traits, Mode 1 (`LocalClient`), Mode 2/3 (`RemoteClient`
//! + `RemoteCollabClient`), credential storage, and server profile registry for Rustidian.

pub mod conformance;
pub mod credentials;
pub mod error;
#[cfg(feature = "local")]
pub mod local;
pub mod registry;
#[cfg(any(feature = "remote", feature = "web"))]
pub mod remote;
pub mod traits;

#[cfg(not(target_arch = "wasm32"))]
pub use credentials::EncryptedFileCredentialStore;
pub use credentials::{CredentialStore, MemoryCredentialStore, SecretString, StoredCredential};
pub use error::ClientError;
#[cfg(feature = "local")]
pub use local::LocalClient;
pub use registry::{
    ClientRegistry, DefaultVaultTarget, ServerProfile, ServerTransport, ValidatedServerUrl,
    VaultsRegistryV2, validate_server_url,
};
#[cfg(any(feature = "remote", feature = "web"))]
pub use remote::{RemoteClient, RemoteClientConfig};
pub use rustidian_core::snapshot::{NoteEntry, VaultSnapshot};
pub use rustidian_protocol;
pub use traits::*;
