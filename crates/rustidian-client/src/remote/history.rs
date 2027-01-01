//! Remote [`HistoryClient`] mapping `/v1/vaults/{vault_id}/recovery/*`.

use crate::{
    error::ClientError,
    remote::http::{HttpTransport, append_query, encode_path_segment},
    traits::{BoxFuture, HistoryClient},
};
use http::Method;
use rustidian_protocol::{
    NoteDocumentDto, RecoveryConfigDto, RecoveryDiffDto, RecoveryFileDto, RecoveryRestoreRequest,
    RecoveryVersionContentDto, RecoveryVersionDto, VaultId, VaultPath, VaultSettingsDto,
    VaultSettingsPatch,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct ItemsWrapper<T> {
    items: Vec<T>,
}

/// Remote implementation of [`HistoryClient`] targeting `/v1/vaults/{vault_id}/recovery/*`.
#[derive(Clone)]
pub struct RemoteHistoryClient {
    http: HttpTransport,
    vault_id: VaultId,
}

impl RemoteHistoryClient {
    #[must_use]
    pub fn new(http: HttpTransport, vault_id: VaultId) -> Self {
        Self { http, vault_id }
    }

    fn base(&self) -> String {
        format!(
            "/v1/vaults/{}/recovery",
            encode_path_segment(self.vault_id.as_str())
        )
    }
}

impl HistoryClient for RemoteHistoryClient {
    fn list_files(&self) -> BoxFuture<'_, Result<Vec<RecoveryFileDto>, ClientError>> {
        let path = format!("{}/files", self.base());
        Box::pin(async move {
            let resp = self
                .http
                .send_raw(Method::GET, &path, &[], None, None)
                .await?;
            if let Ok(list) = serde_json::from_slice::<Vec<RecoveryFileDto>>(&resp.body) {
                return Ok(list);
            }
            let wrapped: ItemsWrapper<RecoveryFileDto> = serde_json::from_slice(&resp.body)?;
            Ok(wrapped.items)
        })
    }

    fn list_versions(
        &self,
        path: &VaultPath,
    ) -> BoxFuture<'_, Result<Vec<RecoveryVersionDto>, ClientError>> {
        let url = format!(
            "{}/files/{}/versions",
            self.base(),
            encode_path_segment(path.as_str())
        );
        Box::pin(async move {
            let resp = self
                .http
                .send_raw(Method::GET, &url, &[], None, None)
                .await?;
            if let Ok(list) = serde_json::from_slice::<Vec<RecoveryVersionDto>>(&resp.body) {
                return Ok(list);
            }
            let wrapped: ItemsWrapper<RecoveryVersionDto> = serde_json::from_slice(&resp.body)?;
            Ok(wrapped.items)
        })
    }

    fn read_version(
        &self,
        path: &VaultPath,
        version_id: u64,
    ) -> BoxFuture<'_, Result<RecoveryVersionContentDto, ClientError>> {
        let url = format!(
            "{}/files/{}/versions/{version_id}",
            self.base(),
            encode_path_segment(path.as_str())
        );
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn diff_version(
        &self,
        path: &VaultPath,
        version_id: u64,
        against: Option<&str>,
    ) -> BoxFuture<'_, Result<RecoveryDiffDto, ClientError>> {
        let base = format!(
            "{}/files/{}/versions/{version_id}/diff",
            self.base(),
            encode_path_segment(path.as_str())
        );
        let mut params = Vec::new();
        if let Some(target) = against {
            params.push(("against", target.to_owned()));
        }
        let url = append_query(&base, &params);
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn restore_version(
        &self,
        req: RecoveryRestoreRequest,
    ) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>> {
        let url = format!(
            "{}/files/{}/versions/{}/restore",
            self.base(),
            encode_path_segment(req.path.as_str()),
            req.version_id
        );
        let body = serde_json::json!({ "on_conflict": req.on_conflict });
        Box::pin(async move { self.http.post_json(&url, &body).await })
    }

    fn capture_snapshot(
        &self,
        path: &VaultPath,
        content: &str,
        force: bool,
    ) -> BoxFuture<'_, Result<bool, ClientError>> {
        let url = format!(
            "{}/files/{}/versions",
            self.base(),
            encode_path_segment(path.as_str())
        );
        let body = serde_json::json!({ "content": content, "force": force });
        Box::pin(async move {
            let resp = self
                .http
                .send_raw(
                    Method::POST,
                    &url,
                    &[],
                    Some(serde_json::to_vec(&body)?),
                    Some("application/json"),
                )
                .await?;
            if resp.body.is_empty() {
                return Ok(true);
            }
            let val: serde_json::Value = serde_json::from_slice(&resp.body)?;
            Ok(val
                .get("captured")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(true))
        })
    }

    fn configure(
        &self,
        config: RecoveryConfigDto,
    ) -> BoxFuture<'_, Result<RecoveryConfigDto, ClientError>> {
        let url = format!(
            "/v1/vaults/{}/settings",
            encode_path_segment(self.vault_id.as_str())
        );
        let patch = VaultSettingsPatch {
            recovery_config: Some(config),
            ..VaultSettingsPatch::default()
        };
        Box::pin(async move {
            let updated: VaultSettingsDto = self.http.patch_json(&url, &[], &patch).await?;
            Ok(updated.recovery_config)
        })
    }

    fn clear(&self) -> BoxFuture<'_, Result<(), ClientError>> {
        let url = self.base();
        Box::pin(async move { self.http.delete_empty(&url).await })
    }
}
