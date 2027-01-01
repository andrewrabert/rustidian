//! Local [`AssetProvider`] backed by direct vault filesystem reads with
//! symlink rejection (`O_NOFOLLOW` semantics) and in-memory revision caching.

use crate::{
    error::ClientError,
    traits::{
        AssetBlob, AssetProvider, AssetState, BoxFuture, ExternalMediaHandle, ResolvedAssetTarget,
        WakeCallback,
    },
};
use rustidian_core::snapshot::{VaultSnapshot, sha256_revision};
use rustidian_protocol::{ProblemDetails, VaultId, VaultPath};
use std::{
    collections::HashMap,
    fs,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
};

/// Local asset provider serving vault media as `bytes://rustidian/<vault_id>/<path>@<rev>`.
pub struct LocalAssetProvider {
    vault_roots: RwLock<HashMap<VaultId, PathBuf>>,
    cache: RwLock<HashMap<(VaultId, VaultPath), Arc<AssetBlob>>>,
    wake: Mutex<Option<WakeCallback>>,
}

impl Default for LocalAssetProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalAssetProvider {
    #[must_use]
    pub fn new() -> Self {
        Self {
            vault_roots: RwLock::new(HashMap::new()),
            cache: RwLock::new(HashMap::new()),
            wake: Mutex::new(None),
        }
    }

    pub fn register_vault(&self, vault_id: VaultId, root: PathBuf) {
        let mut roots = self.vault_roots.write().unwrap_or_else(|e| e.into_inner());
        roots.insert(vault_id, root);
    }

    pub fn unregister_vault(&self, vault_id: &VaultId) {
        let mut roots = self.vault_roots.write().unwrap_or_else(|e| e.into_inner());
        roots.remove(vault_id);
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        cache.retain(|(vid, _), _| vid != vault_id);
    }

    fn resolve_safe_local_path(
        &self,
        vault_id: &VaultId,
        path: &VaultPath,
    ) -> Result<PathBuf, ClientError> {
        let root = {
            let roots = self.vault_roots.read().unwrap_or_else(|e| e.into_inner());
            roots.get(vault_id).cloned().ok_or_else(|| {
                ClientError::from_problem(ProblemDetails::not_found(format!(
                    "Vault '{vault_id}' is not registered with local asset provider"
                )))
            })?
        };
        safe_existing_file(&root, Path::new(path.as_str()))
    }
}

impl AssetProvider for LocalAssetProvider {
    fn poll_asset(&self, vault_id: &VaultId, path: &VaultPath) -> AssetState {
        let key = (vault_id.clone(), path.clone());
        if let Some(blob) = self
            .cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
        {
            return AssetState::Ready(blob);
        }

        let absolute = match self.resolve_safe_local_path(vault_id, path) {
            Ok(p) => p,
            Err(err) => return AssetState::Missing(err.to_string()),
        };

        let bytes = match fs::read(&absolute) {
            Ok(b) => b,
            Err(err) => return AssetState::Missing(err.to_string()),
        };
        let revision = sha256_revision(&bytes);
        let uri = format!(
            "bytes://rustidian/{}/{}@{}",
            vault_id.as_str(),
            path.as_str(),
            revision.as_str()
        );
        let mime = guess_mime_type(path.as_str()).to_owned();
        let blob = Arc::new(AssetBlob {
            uri,
            mime,
            bytes: Arc::from(bytes),
            revision,
        });
        self.cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, Arc::clone(&blob));
        if let Some(cb) = self.wake.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            cb();
        }
        AssetState::Ready(blob)
    }

    fn resolve_target(
        &self,
        snapshot: &VaultSnapshot,
        from: &VaultPath,
        target: &str,
    ) -> ResolvedAssetTarget {
        resolve_asset_target_pure(snapshot, from, target)
    }

    fn prepare_external_media(
        &self,
        vault_id: &VaultId,
        path: &VaultPath,
    ) -> BoxFuture<'_, Result<ExternalMediaHandle, ClientError>> {
        let result = self
            .resolve_safe_local_path(vault_id, path)
            .map(ExternalMediaHandle::LocalPath);
        Box::pin(async move { result })
    }

    fn invalidate(&self, vault_id: &VaultId, path: &VaultPath) {
        self.cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(vault_id.clone(), path.clone()));
    }

    fn set_wake_callback(&self, wake: Option<WakeCallback>) {
        *self.wake.lock().unwrap_or_else(|e| e.into_inner()) = wake;
    }
}

/// Pure, backend-blind target resolution shared by [`LocalAssetProvider`] and `RemoteAssetProvider`.
#[must_use]
pub(crate) fn resolve_asset_target_pure(
    snapshot: &VaultSnapshot,
    from: &VaultPath,
    target: &str,
) -> ResolvedAssetTarget {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return ResolvedAssetTarget::Unresolved(String::new());
    }
    if trimmed.starts_with("data:") {
        if let Some(uri) = rustidian_core::assets::data_image_uri(trimmed) {
            return ResolvedAssetTarget::DataUri(uri);
        }
        return ResolvedAssetTarget::Unresolved(trimmed.to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return ResolvedAssetTarget::ExternalUrl(trimmed.to_owned());
    }
    if let Some(vault_path) = snapshot.resolve_attachment(from, trimmed) {
        return ResolvedAssetTarget::VaultAsset(vault_path);
    }
    if let Some(vault_path) = snapshot.resolve_link(from, trimmed) {
        return ResolvedAssetTarget::VaultAsset(vault_path);
    }
    ResolvedAssetTarget::Unresolved(trimmed.to_owned())
}

/// Validates every ancestor component is an ordinary directory (never a symlink)
/// and the final target is an ordinary regular file (never a symlink).
pub(crate) fn safe_existing_file(root: &Path, relative: &Path) -> Result<PathBuf, ClientError> {
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(ClientError::from_problem(ProblemDetails::invalid_request(
            "Path must be a normalized relative path inside the vault.",
        )));
    }
    let mut cur = root.to_path_buf();
    let components: Vec<_> = relative.components().collect();
    for (idx, part) in components.iter().enumerate() {
        cur.push(part);
        let meta = fs::symlink_metadata(&cur)?;
        if meta.file_type().is_symlink() {
            return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                "Symlinks are not permitted inside vaults.",
            )));
        }
        let is_last = idx + 1 == components.len();
        if is_last {
            if !meta.is_file() {
                return Err(ClientError::from_problem(ProblemDetails::not_found(
                    format!("'{}' is not a regular file.", relative.display()),
                )));
            }
        } else if !meta.is_dir() {
            return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                "Parent path component is not a directory.",
            )));
        }
    }
    Ok(cur)
}

#[must_use]
pub(crate) fn guess_mime_type(path: &str) -> &'static str {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("bmp") => "image/bmp",
        Some("avif") => "image/avif",
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        Some("flac") => "audio/flac",
        Some("pdf") => "application/pdf",
        Some("md" | "markdown") => "text/markdown; charset=utf-8",
        Some("json" | "excalidraw") => "application/json",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
