//! Local [`HistoryClient`] wrapping `rustidian_core::recovery::History` (`redb`).

use crate::{
    error::ClientError,
    traits::{BoxFuture, HistoryClient},
};
use chrono::Utc;
use rustidian_core::{
    recovery::{self, Change, Config, History},
    snapshot::path_to_vault_path,
    vault::{Document, Vault},
};
use rustidian_protocol::{
    ConflictResolution, DiffChangeKind, DiffLineDto, NoteDocumentDto, ProblemDetails,
    RecoveryConfigDto, RecoveryDiffDto, RecoveryFileDto, RecoveryRestoreRequest,
    RecoveryVersionContentDto, RecoveryVersionDto, VaultPath,
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

pub(crate) type SettingsSaver =
    Arc<dyn Fn(RecoveryConfigDto) -> Result<(), ClientError> + Send + Sync>;
pub(crate) type NoteReader =
    Arc<dyn Fn(&VaultPath) -> Result<NoteDocumentDto, ClientError> + Send + Sync>;

pub struct LocalHistoryClient {
    history: History,
    vault: Arc<RwLock<Vault>>,
    config: Arc<RwLock<RecoveryConfigDto>>,
    settings_saver: SettingsSaver,
    note_reader: NoteReader,
}

impl LocalHistoryClient {
    pub(crate) fn new(
        db_path: PathBuf,
        vault: Arc<RwLock<Vault>>,
        config: Arc<RwLock<RecoveryConfigDto>>,
        settings_saver: SettingsSaver,
        note_reader: NoteReader,
    ) -> Self {
        Self {
            history: History::at(db_path),
            vault,
            config,
            settings_saver,
            note_reader,
        }
    }

    fn current_core_config(&self) -> Config {
        let cfg = *self.config.read().unwrap_or_else(|e| e.into_inner());
        Config {
            interval_minutes: cfg.interval_minutes,
            keep_days: cfg.keep_days,
        }
    }
}

impl HistoryClient for LocalHistoryClient {
    fn list_files(&self) -> BoxFuture<'_, Result<Vec<RecoveryFileDto>, ClientError>> {
        let result = (|| -> Result<Vec<RecoveryFileDto>, ClientError> {
            let paths = self
                .history
                .files()
                .map_err(ClientError::from_local_error)?;
            let mut out = Vec::with_capacity(paths.len());
            for path in paths {
                let versions = self
                    .history
                    .versions(&path)
                    .map_err(ClientError::from_local_error)?;
                if versions.is_empty() {
                    continue;
                }
                let Some(vp) = path_to_vault_path(&path) else {
                    continue;
                };
                let latest = &versions[0];
                let total_bytes = versions.iter().map(|v| v.bytes).sum();
                out.push(RecoveryFileDto {
                    path: vp,
                    version_count: versions.len() as u64,
                    latest_version_id: Some(latest.id),
                    latest_timestamp_ms: latest.timestamp_ms,
                    total_bytes,
                });
            }
            out.sort_by(|a, b| a.path.cmp(&b.path));
            Ok(out)
        })();
        Box::pin(async move { result })
    }

    fn list_versions(
        &self,
        path: &VaultPath,
    ) -> BoxFuture<'_, Result<Vec<RecoveryVersionDto>, ClientError>> {
        let result = self
            .history
            .versions(Path::new(path.as_str()))
            .map_err(ClientError::from_local_error)
            .map(|versions| {
                versions
                    .into_iter()
                    .map(|v| RecoveryVersionDto {
                        id: v.id,
                        timestamp_ms: v.timestamp_ms,
                        bytes: v.bytes,
                    })
                    .collect()
            });
        Box::pin(async move { result })
    }

    fn read_version(
        &self,
        path: &VaultPath,
        version_id: u64,
    ) -> BoxFuture<'_, Result<RecoveryVersionContentDto, ClientError>> {
        let path_owned = path.clone();
        let result = (|| -> Result<RecoveryVersionContentDto, ClientError> {
            let p = Path::new(path_owned.as_str());
            let versions = self
                .history
                .versions(p)
                .map_err(ClientError::from_local_error)?;
            let meta = versions
                .into_iter()
                .find(|v| v.id == version_id)
                .ok_or_else(|| {
                    ClientError::from_problem(ProblemDetails::not_found(format!(
                        "Recovery version {version_id} not found for '{path_owned}'"
                    )))
                })?;
            let content = self
                .history
                .content(p, version_id)
                .map_err(ClientError::from_local_error)?;
            Ok(RecoveryVersionContentDto {
                id: meta.id,
                timestamp_ms: meta.timestamp_ms,
                bytes: meta.bytes,
                path: path_owned,
                content,
            })
        })();
        Box::pin(async move { result })
    }

    fn diff_version(
        &self,
        path: &VaultPath,
        version_id: u64,
        against: Option<&str>,
    ) -> BoxFuture<'_, Result<RecoveryDiffDto, ClientError>> {
        let path_owned = path.clone();
        let against_owned = against.unwrap_or("current").to_owned();
        let result = (|| -> Result<RecoveryDiffDto, ClientError> {
            let p = Path::new(path_owned.as_str());
            let snapshot_text = self
                .history
                .content(p, version_id)
                .map_err(ClientError::from_local_error)?;
            let target_text = if against_owned == "current" {
                match (self.note_reader)(&path_owned) {
                    Ok(doc) => doc.content,
                    Err(err) if err.is_not_found() => String::new(),
                    Err(err) => return Err(err),
                }
            } else if let Ok(other_id) = against_owned.parse::<u64>() {
                self.history
                    .content(p, other_id)
                    .map_err(ClientError::from_local_error)?
            } else {
                return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                    format!(
                        "Unsupported diff target '{against_owned}'; use 'current' or a version ID."
                    ),
                )));
            };

            let raw_changes = recovery::changes(&snapshot_text, &target_text);
            let mut old_line = 1usize;
            let mut new_line = 1usize;
            let mut lines = Vec::with_capacity(raw_changes.len());
            for (change, text) in raw_changes {
                match change {
                    Change::Context => {
                        lines.push(DiffLineDto {
                            change: DiffChangeKind::Context,
                            old_line: Some(old_line),
                            new_line: Some(new_line),
                            text,
                        });
                        old_line += 1;
                        new_line += 1;
                    }
                    Change::Removed => {
                        lines.push(DiffLineDto {
                            change: DiffChangeKind::Removed,
                            old_line: Some(old_line),
                            new_line: None,
                            text,
                        });
                        old_line += 1;
                    }
                    Change::Added => {
                        lines.push(DiffLineDto {
                            change: DiffChangeKind::Added,
                            old_line: None,
                            new_line: Some(new_line),
                            text,
                        });
                        new_line += 1;
                    }
                }
            }
            Ok(RecoveryDiffDto {
                path: path_owned,
                from_version_id: version_id,
                against: against_owned,
                lines,
            })
        })();
        Box::pin(async move { result })
    }

    fn restore_version(
        &self,
        req: RecoveryRestoreRequest,
    ) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>> {
        let result = (|| -> Result<NoteDocumentDto, ClientError> {
            let p = Path::new(req.path.as_str());
            let now_ms = Utc::now().timestamp_millis();
            let core_cfg = self.current_core_config();

            let mut vault = self.vault.write().unwrap_or_else(|e| e.into_inner());
            let current_doc = match vault.open_document(p) {
                Ok(doc) => doc,
                Err(_) => Document::new(p.to_path_buf()),
            };

            let restored_path = match req.on_conflict {
                ConflictResolution::Copy if current_doc.saved_text().is_some() => {
                    let content = self
                        .history
                        .content(p, req.version_id)
                        .map_err(ClientError::from_local_error)?;
                    let mut draft = current_doc.clone();
                    draft.text = content;
                    let copied = vault
                        .resolve_save_conflict(&draft, true)
                        .map_err(ClientError::from_local_error)?;
                    path_to_vault_path(&copied.path).ok_or_else(|| {
                        ClientError::Protocol("restored conflict copy path invalid".into())
                    })?
                }
                _ => {
                    let restored = self
                        .history
                        .restore(&mut vault, &current_doc, req.version_id, now_ms, &core_cfg)
                        .map_err(ClientError::from_local_error)?;
                    path_to_vault_path(&restored.path)
                        .ok_or_else(|| ClientError::Protocol("restored note path invalid".into()))?
                }
            };
            drop(vault);
            (self.note_reader)(&restored_path)
        })();
        Box::pin(async move { result })
    }

    fn capture_snapshot(
        &self,
        path: &VaultPath,
        content: &str,
        force: bool,
    ) -> BoxFuture<'_, Result<bool, ClientError>> {
        let now_ms = Utc::now().timestamp_millis();
        let core_cfg = self.current_core_config();
        let result = self
            .history
            .record(Path::new(path.as_str()), content, now_ms, &core_cfg, force)
            .map_err(ClientError::from_local_error);
        Box::pin(async move { result })
    }

    fn configure(
        &self,
        config: RecoveryConfigDto,
    ) -> BoxFuture<'_, Result<RecoveryConfigDto, ClientError>> {
        let result = (|| -> Result<RecoveryConfigDto, ClientError> {
            let core_cfg = Config {
                interval_minutes: config.interval_minutes,
                keep_days: config.keep_days,
            };
            core_cfg.validate().map_err(ClientError::from_local_error)?;
            *self.config.write().unwrap_or_else(|e| e.into_inner()) = config;
            (self.settings_saver)(config)?;
            Ok(config)
        })();
        Box::pin(async move { result })
    }

    fn clear(&self) -> BoxFuture<'_, Result<(), ClientError>> {
        let result = self.history.clear().map_err(ClientError::from_local_error);
        Box::pin(async move { result })
    }
}
