//! Remote [`AssetProvider`] backed by [`BoundedReadCache`] and background HTTP fetches.

use crate::{
    error::ClientError,
    remote::{
        cache::{BoundedReadCache, CachedEntry},
        http::{HttpTransport, encode_path_segment, encode_vault_path_segments},
        runtime::TaskSpawner,
    },
    traits::{
        AssetBlob, AssetProvider, AssetState, BoxFuture, ExternalMediaHandle, ResolvedAssetTarget,
        WakeCallback,
    },
};
use http::Method;
use rustidian_core::snapshot::{VaultSnapshot, sha256_revision};
use rustidian_protocol::{Revision, VaultId, VaultPath};
#[cfg(not(target_arch = "wasm32"))]
use std::io::Write;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

/// Remote asset provider serving `bytes://rustidian/<vault_id>/<path>@<rev>` blobs
/// asynchronously with bounded LRU caching and repaint wake callbacks.
pub struct RemoteAssetProvider {
    http: HttpTransport,
    runtime: TaskSpawner,
    cache: Arc<BoundedReadCache>,
    in_flight: Arc<Mutex<HashSet<(VaultId, VaultPath)>>>,
    missing: Arc<Mutex<HashMap<(VaultId, VaultPath), String>>>,
    wake: Arc<Mutex<Option<WakeCallback>>>,
}

impl RemoteAssetProvider {
    #[must_use]
    pub fn new(http: HttpTransport, runtime: TaskSpawner, cache: Arc<BoundedReadCache>) -> Self {
        Self {
            http,
            runtime,
            cache,
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            missing: Arc::new(Mutex::new(HashMap::new())),
            wake: Arc::new(Mutex::new(None)),
        }
    }

    fn build_blob(vault_id: &VaultId, path: &VaultPath, entry: &CachedEntry) -> Arc<AssetBlob> {
        Arc::new(AssetBlob {
            uri: format!(
                "bytes://rustidian/{}/{}@{}",
                vault_id.as_str(),
                path.as_str(),
                entry.revision.as_str()
            ),
            mime: entry.mime.clone(),
            bytes: Arc::clone(&entry.bytes),
            revision: entry.revision.clone(),
        })
    }
}

impl AssetProvider for RemoteAssetProvider {
    fn poll_asset(&self, vault_id: &VaultId, path: &VaultPath) -> AssetState {
        if let Some(entry) = self.cache.get(vault_id, path) {
            return AssetState::Ready(Self::build_blob(vault_id, path, &entry));
        }

        let key = (vault_id.clone(), path.clone());
        if let Some(err) = self
            .missing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
        {
            return AssetState::Missing(err);
        }

        let mut flight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        if flight.insert(key.clone()) {
            let http = self.http.clone();
            let cache = Arc::clone(&self.cache);
            let in_flight = Arc::clone(&self.in_flight);
            let missing = Arc::clone(&self.missing);
            let wake = Arc::clone(&self.wake);
            let vid = vault_id.clone();
            let vp = path.clone();

            self.runtime.spawn(async move {
                let rel = format!(
                    "/v1/vaults/{}/attachments/{}",
                    encode_path_segment(vid.as_str()),
                    encode_vault_path_segments(&vp)
                );
                let result = http.send_raw(Method::GET, &rel, &[], None, None).await;
                match result {
                    Ok(resp) => {
                        let rev = resp
                            .header("etag")
                            .map(Revision::from_etag)
                            .unwrap_or_else(|| sha256_revision(&resp.body));
                        let mime = resp
                            .header("content-type")
                            .unwrap_or("application/octet-stream")
                            .to_owned();
                        cache.insert(
                            vid.clone(),
                            vp.clone(),
                            CachedEntry {
                                revision: rev,
                                mime,
                                bytes: Arc::from(resp.body),
                            },
                        );
                        missing
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&(vid.clone(), vp.clone()));
                    }
                    Err(err) => {
                        missing
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert((vid.clone(), vp.clone()), err.to_string());
                    }
                }
                in_flight
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&(vid, vp));
                if let Some(cb) = wake.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    cb();
                }
            });
        }

        AssetState::Loading
    }

    fn resolve_target(
        &self,
        snapshot: &VaultSnapshot,
        from: &VaultPath,
        target: &str,
    ) -> ResolvedAssetTarget {
        resolve_remote_target(snapshot, from, target)
    }

    fn prepare_external_media(
        &self,
        vault_id: &VaultId,
        path: &VaultPath,
    ) -> BoxFuture<'_, Result<ExternalMediaHandle, ClientError>> {
        let vid = vault_id.clone();
        let vp = path.clone();
        Box::pin(async move {
            let rel = format!(
                "/v1/vaults/{}/attachments/{}",
                encode_path_segment(vid.as_str()),
                encode_vault_path_segments(&vp)
            );
            #[cfg(target_arch = "wasm32")]
            {
                Ok(ExternalMediaHandle::StreamUrl {
                    url: self.http.full_url(&rel),
                })
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                let resp = self
                    .http
                    .send_raw(Method::GET, &rel, &[], None, None)
                    .await?;
                let ext = vp.extension().unwrap_or("bin");
                let mut temp = tempfile::Builder::new()
                    .prefix("rustidian-media-")
                    .suffix(&format!(".{ext}"))
                    .tempfile()?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(
                        temp.path(),
                        std::fs::Permissions::from_mode(0o600),
                    );
                }
                temp.write_all(&resp.body)?;
                temp.as_file().sync_all()?;
                let (_, staged_path) = temp
                    .keep()
                    .map_err(|e| ClientError::Io(e.error.to_string()))?;
                Ok(ExternalMediaHandle::StagedTempFile(staged_path))
            }
        })
    }

    fn invalidate(&self, vault_id: &VaultId, path: &VaultPath) {
        self.cache.invalidate(vault_id, path);
        self.missing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(vault_id.clone(), path.clone()));
    }

    fn set_wake_callback(&self, wake: Option<WakeCallback>) {
        *self.wake.lock().unwrap_or_else(|e| e.into_inner()) = wake;
    }
}

fn resolve_remote_target(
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
    if let Some(vp) = snapshot.resolve_attachment(from, trimmed) {
        return ResolvedAssetTarget::VaultAsset(vp);
    }
    if let Some(vp) = snapshot.resolve_link(from, trimmed) {
        return ResolvedAssetTarget::VaultAsset(vp);
    }
    ResolvedAssetTarget::Unresolved(trimmed.to_owned())
}
