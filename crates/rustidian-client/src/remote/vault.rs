//! Remote [`VaultBackend`] mapping every vault endpoint in `openapi.yaml`.

use crate::{
    error::ClientError,
    remote::{
        cache::{BoundedReadCache, CachedEntry},
        collab::RemoteCollabClient,
        history::RemoteHistoryClient,
        http::{HttpTransport, append_query, encode_path_segment, encode_vault_path_segments},
        runtime::TaskSpawner,
        sse::spawn_sse_subscription,
    },
    traits::{
        AttachmentBytes, BookmarkUpdateRequest, BoxFuture, CancellationToken, CollabClient,
        EventStream, HistoryClient, NoteListFilter, PagedNoteChunk, PagedNoteStream, PlannedRename,
        RenameExecutionResult, SyncStream, SyncUpdate, VaultBackend,
    },
};
use chrono::NaiveDate;
use http::Method;
use rustidian_core::snapshot::{NoteEntry, VaultSnapshot, sha256_hex, sha256_revision};
use rustidian_protocol::{
    AttachmentSummary, BacklinksDto, BookmarkItemDto, BookmarksDto, CopyEntryRequest,
    CopyEntryResponse, CreateDrawingRequest, CreateFolderRequest, CreateNoteRequest,
    DailyNoteRequest, DataviewOutcomeDto, DataviewRequest, ExplorerOrderDto, FileMatchDto,
    FileSearchResponseDto, FolderEntryDto, GraphDto, GraphFacetsDto, GraphOptionsDto,
    ImportAttachmentRequest, ImportHtmlRequest, LocalGraphRequestDto, MoveEntriesRequest,
    MoveEntriesResult, NodeTimestamps, NoteAidDocumentDto, NoteBlocksDto, NoteDocumentDto,
    NoteLinksDto, NoteOutlineDto, NotePatchRequest, NotePatchResponse, NotePropertiesDto,
    NoteSummary, PaginatedResponse, PeriodicGranularity, PeriodicNoteRequest, ProblemDetails,
    PropertyPatchRequest, QueryRequest, QueryResultDto, RandomNoteResponse, RenameEntryRequest,
    RenameOutcomeDto, RenamePlanDto, ResolveConflictRequest, ResolveLinkRequest,
    ResolveLinkResponse, Revision, SaveNoteRequest, SaveNoteResult, TableLayoutsDto,
    TemplateRenderRequest, TemplateRenderResponse, TemplateSummaryDto, TrashEntriesRequest,
    TrashEntryDto, TrashReceipt, TrashRestoreRequest, TrashRestoreResult, UniqueNoteRequest,
    UniqueNoteResponse, UpdateLinksMode, VaultConfigDto, VaultIdentity, VaultPath,
    VaultSettingsDto, VaultSettingsPatch, VaultStatusDto, VaultTreeDto, WorkspaceEntryDto,
    WorkspaceLayoutDto, WorkspaceListDto,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::PathBuf, sync::Arc};

#[derive(Deserialize)]
struct ItemsWrapper<T> {
    items: Vec<T>,
}

#[derive(Serialize, Deserialize)]
struct RemoteRenameToken {
    from: VaultPath,
    to: VaultPath,
}

/// Remote implementation of [`VaultBackend`] communicating over `/v1/vaults/{vault_id}/*`.
pub struct RemoteVaultBackend {
    identity: VaultIdentity,
    http: HttpTransport,
    runtime: TaskSpawner,
    cache: Arc<BoundedReadCache>,
    history: RemoteHistoryClient,
    collab: Option<RemoteCollabClient>,
}

impl RemoteVaultBackend {
    #[must_use]
    pub fn new(
        identity: VaultIdentity,
        http: HttpTransport,
        runtime: TaskSpawner,
        cache: Arc<BoundedReadCache>,
        wal_dir: Option<PathBuf>,
    ) -> Self {
        let history = RemoteHistoryClient::new(http.clone(), identity.id.clone());
        let collab =
            if identity.capabilities.realtime_collab || identity.capabilities.advisory_locks {
                Some(RemoteCollabClient::new(
                    http.clone(),
                    runtime.clone(),
                    identity.id.clone(),
                    wal_dir,
                ))
            } else {
                None
            };
        Self {
            identity,
            http,
            runtime,
            cache,
            history,
            collab,
        }
    }

    fn base(&self) -> String {
        format!(
            "/v1/vaults/{}",
            encode_path_segment(self.identity.id.as_str())
        )
    }
}

impl VaultBackend for RemoteVaultBackend {
    fn identity(&self) -> &VaultIdentity {
        &self.identity
    }

    fn start_sync(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SyncStream, ClientError>> {
        let (tx, rx) = async_channel::unbounded();
        let http = self.http.clone();
        let identity = self.identity.clone();
        let base = self.base();

        self.runtime.spawn(async move {
            if cancel.is_cancelled() {
                let _ = tx.send(Err(ClientError::Cancelled)).await;
                return;
            }
            let tree: VaultTreeDto = match http.get_json(&format!("{base}/tree")).await {
                Ok(t) => t,
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            };
            if cancel.is_cancelled() {
                let _ = tx.send(Err(ClientError::Cancelled)).await;
                return;
            }

            let mut timestamps = HashMap::with_capacity(tree.notes.len() + tree.attachments.len());
            let mut phase1_notes = Vec::with_capacity(tree.notes.len());
            for item in &tree.notes {
                let ts = NodeTimestamps {
                    created_ms: item.created_at.map(|t| t.timestamp_millis()),
                    modified_ms: item.modified_at.map(|t| t.timestamp_millis()),
                    size_bytes: item.bytes,
                };
                timestamps.insert(item.path.clone(), ts);
                phase1_notes.push(Arc::new(NoteEntry::path_only(
                    item.path.clone(),
                    item.revision.clone(),
                    ts,
                )));
            }
            let mut attachments = Vec::with_capacity(tree.attachments.len());
            for att in &tree.attachments {
                let ts = NodeTimestamps {
                    created_ms: att.created_at.map(|t| t.timestamp_millis()),
                    modified_ms: att.modified_at.map(|t| t.timestamp_millis()),
                    size_bytes: att.bytes,
                };
                timestamps.insert(att.path.clone(), ts);
                attachments.push(att.path.clone());
            }

            let phase1 = Arc::new(VaultSnapshot::from_parts(
                identity.clone(),
                tree.revision,
                false,
                phase1_notes,
                attachments.clone(),
                tree.folders.clone(),
                Vec::new(),
                timestamps.clone(),
                tree.warnings.clone(),
            ));
            if tx.send(Ok(SyncUpdate::Phase1(phase1))).await.is_err() {
                return;
            }

            // Phase 2: paginate note summaries (aliases, tags, revisions, timestamps).
            let mut full_notes: Vec<Arc<NoteEntry>> = Vec::with_capacity(tree.notes.len());
            let mut cursor: Option<String> = None;
            let total = tree.notes.len();
            loop {
                if cancel.is_cancelled() {
                    let _ = tx.send(Err(ClientError::Cancelled)).await;
                    return;
                }
                let mut params = vec![("limit", "500".to_owned())];
                if let Some(c) = cursor.as_ref() {
                    params.push(("cursor", c.clone()));
                }
                let path = append_query(&format!("{base}/notes"), &params);
                let page: PaginatedResponse<NoteSummary> = match http.get_json(&path).await {
                    Ok(p) => p,
                    Err(err) => {
                        let _ = tx.send(Err(err)).await;
                        return;
                    }
                };
                for n in page.items {
                    let ts = NodeTimestamps {
                        created_ms: n.created_at.map(|t| t.timestamp_millis()),
                        modified_ms: Some(n.modified_at.timestamp_millis()),
                        size_bytes: n.bytes,
                    };
                    timestamps.insert(n.path.clone(), ts);
                    full_notes.push(Arc::new(NoteEntry::new(
                        n.path,
                        Some(n.revision),
                        None,
                        Arc::from(n.aliases),
                        Arc::from(n.tags),
                        ts,
                    )));
                }
                let _ = tx
                    .send(Ok(SyncUpdate::Progress {
                        indexed: full_notes.len(),
                        total: total.max(full_notes.len()),
                    }))
                    .await;
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }

            let complete = Arc::new(VaultSnapshot::from_parts(
                identity,
                tree.revision,
                true,
                full_notes,
                attachments,
                tree.folders,
                Vec::new(),
                timestamps,
                tree.warnings,
            ));
            let _ = tx.send(Ok(SyncUpdate::Complete(complete))).await;
        });

        Box::pin(async move { Ok(SyncStream::new(rx)) })
    }

    fn subscribe_events(
        &self,
        last_event_id: Option<&str>,
    ) -> BoxFuture<'_, Result<EventStream, ClientError>> {
        let stream = spawn_sse_subscription(
            &self.runtime,
            self.http.clone(),
            self.identity.id.clone(),
            last_event_id.map(ToOwned::to_owned),
        );
        Box::pin(async move { Ok(stream) })
    }

    fn vault_status(&self) -> BoxFuture<'_, Result<VaultStatusDto, ClientError>> {
        let url = format!("{}/status", self.base());
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn reindex(&self, force: bool) -> BoxFuture<'_, Result<VaultStatusDto, ClientError>> {
        let url = format!("{}/reindex", self.base());
        let body = serde_json::json!({ "force": force });
        Box::pin(async move { self.http.post_json(&url, &body).await })
    }

    fn vault_tree(&self) -> BoxFuture<'_, Result<VaultTreeDto, ClientError>> {
        let url = format!("{}/tree", self.base());
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn list_notes(
        &self,
        filter: NoteListFilter,
    ) -> BoxFuture<'_, Result<PaginatedResponse<NoteSummary>, ClientError>> {
        let mut params = Vec::new();
        if let Some(p) = filter.prefix {
            params.push(("prefix", p.into_inner()));
        }
        if let Some(t) = filter.tag {
            params.push(("tag", t));
        }
        if let Some(c) = filter.cursor {
            params.push(("cursor", c));
        }
        if let Some(l) = filter.limit {
            params.push(("limit", l.to_string()));
        }
        let url = append_query(&format!("{}/notes", self.base()), &params);
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn read_note(&self, path: &VaultPath) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>> {
        let url = format!("{}/notes/{}", self.base(), encode_vault_path_segments(path));
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn read_note_paged(
        &self,
        path: &VaultPath,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<PagedNoteStream, ClientError>> {
        let (tx, rx) = async_channel::unbounded();
        let http = self.http.clone();
        let base_url = format!("{}/notes/{}", self.base(), encode_vault_path_segments(path));

        self.runtime.spawn(async move {
            if cancel.is_cancelled() {
                let _ = tx.send(Err(ClientError::Cancelled)).await;
                return;
            }
            let preview_url = append_query(
                &base_url,
                &[("offset", "0".into()), ("limit", "16384".into())],
            );
            let first: NoteDocumentDto = match http.get_json(&preview_url).await {
                Ok(doc) => doc,
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            };
            if !first.truncated {
                let _ = tx.send(Ok(PagedNoteChunk::Complete(Box::new(first)))).await;
                return;
            }
            if tx
                .send(Ok(PagedNoteChunk::Preview {
                    text: first.content.clone(),
                    total_bytes: first.total_bytes,
                }))
                .await
                .is_err()
            {
                return;
            }
            if cancel.is_cancelled() {
                let _ = tx.send(Err(ClientError::Cancelled)).await;
                return;
            }
            let full: Result<NoteDocumentDto, ClientError> = http.get_json(&base_url).await;
            let _ = tx
                .send(full.map(|doc| PagedNoteChunk::Complete(Box::new(doc))))
                .await;
        });

        Box::pin(async move { Ok(PagedNoteStream::new(rx)) })
    }

    fn save_note(
        &self,
        req: SaveNoteRequest,
    ) -> BoxFuture<'_, Result<SaveNoteResult, ClientError>> {
        Box::pin(async move {
            let path = req.path.as_ref().ok_or_else(|| {
                ClientError::from_problem(ProblemDetails::invalid_request(
                    "SaveNoteRequest.path is required.",
                ))
            })?;
            let url = format!("{}/notes/{}", self.base(), encode_vault_path_segments(path));
            let mut headers = Vec::new();
            match &req.expected_revision {
                Some(rev) => headers.push(("If-Match".to_owned(), rev.to_etag())),
                None => headers.push(("If-None-Match".to_owned(), "*".to_owned())),
            }
            if let Some(lid) = &req.lock_id {
                headers.push(("X-Rustidian-Lock-Id".to_owned(), lid.clone()));
            }
            if let Some(mid) = &req.mutation_id {
                headers.push((
                    "X-Rustidian-Mutation-Id".to_owned(),
                    mid.as_str().to_owned(),
                ));
            }
            self.http.put_json(&url, &headers, &req).await
        })
    }

    fn patch_note(
        &self,
        req: NotePatchRequest,
    ) -> BoxFuture<'_, Result<NotePatchResponse, ClientError>> {
        Box::pin(async move {
            let path = req.path.as_ref().ok_or_else(|| {
                ClientError::from_problem(ProblemDetails::invalid_request(
                    "NotePatchRequest.path is required.",
                ))
            })?;
            let url = format!("{}/notes/{}", self.base(), encode_vault_path_segments(path));
            let mut headers = vec![("If-Match".to_owned(), req.base_revision.to_etag())];
            if let Some(lid) = &req.lock_id {
                headers.push(("X-Rustidian-Lock-Id".to_owned(), lid.clone()));
            }
            if let Some(mid) = &req.mutation_id {
                headers.push((
                    "X-Rustidian-Mutation-Id".to_owned(),
                    mid.as_str().to_owned(),
                ));
            }
            self.http.patch_json(&url, &headers, &req).await
        })
    }

    fn resolve_conflict(
        &self,
        req: ResolveConflictRequest,
    ) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>> {
        Box::pin(async move {
            let url = format!(
                "{}/notes/{}",
                self.base(),
                encode_vault_path_segments(&req.path)
            );
            let mut headers = Vec::new();
            if let Some(mid) = &req.mutation_id {
                headers.push((
                    "X-Rustidian-Mutation-Id".to_owned(),
                    mid.as_str().to_owned(),
                ));
            }
            let save_req = SaveNoteRequest {
                path: Some(req.path.clone()),
                content: req.content,
                expected_revision: None,
                on_conflict: req.resolution,
                mutation_id: req.mutation_id,
                lock_id: None,
            };
            let saved: SaveNoteResult = self.http.put_json(&url, &headers, &save_req).await?;
            self.read_note(&saved.path).await
        })
    }

    fn create_note(
        &self,
        req: CreateNoteRequest,
    ) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>> {
        let url = format!("{}/notes", self.base());
        Box::pin(async move { self.http.post_json(&url, &req).await })
    }

    fn duplicate_note(&self, path: &VaultPath) -> BoxFuture<'_, Result<VaultPath, ClientError>> {
        let url = format!(
            "{}/notes/{}:duplicate",
            self.base(),
            encode_path_segment(path.as_str())
        );
        Box::pin(async move {
            let resp: serde_json::Value = self.http.post_json(&url, &serde_json::json!({})).await?;
            let target = resp
                .get("path")
                .or_else(|| resp.get("to"))
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| ClientError::Protocol("duplicate response missing 'path'".into()))?;
            Ok(VaultPath::new(target)?)
        })
    }

    fn import_html(
        &self,
        req: ImportHtmlRequest,
    ) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>> {
        let placeholder_path = req
            .folder
            .as_ref()
            .filter(|f| !f.is_root())
            .map(|f| format!("{}/import.html", f.as_str()))
            .unwrap_or_else(|| "import.html".to_owned());
        let url = format!(
            "{}/notes/{}:import-html",
            self.base(),
            encode_path_segment(&placeholder_path)
        );
        Box::pin(async move { self.http.post_json(&url, &req).await })
    }

    fn note_outline(&self, path: &VaultPath) -> BoxFuture<'_, Result<NoteOutlineDto, ClientError>> {
        let url = format!(
            "{}/notes/{}:outline",
            self.base(),
            encode_path_segment(path.as_str())
        );
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn note_blocks(
        &self,
        path: &VaultPath,
        fragment: Option<&str>,
    ) -> BoxFuture<'_, Result<NoteBlocksDto, ClientError>> {
        let base = format!(
            "{}/notes/{}:blocks",
            self.base(),
            encode_path_segment(path.as_str())
        );
        let mut params = Vec::new();
        if let Some(frag) = fragment {
            params.push(("fragment", frag.to_owned()));
        }
        let url = append_query(&base, &params);
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn note_links(&self, path: &VaultPath) -> BoxFuture<'_, Result<NoteLinksDto, ClientError>> {
        let url = format!(
            "{}/notes/{}:links",
            self.base(),
            encode_path_segment(path.as_str())
        );
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn note_backlinks(&self, path: &VaultPath) -> BoxFuture<'_, Result<BacklinksDto, ClientError>> {
        let url = format!(
            "{}/notes/{}:backlinks",
            self.base(),
            encode_path_segment(path.as_str())
        );
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn note_properties(
        &self,
        path: &VaultPath,
    ) -> BoxFuture<'_, Result<NotePropertiesDto, ClientError>> {
        let url = format!(
            "{}/notes/{}:properties",
            self.base(),
            encode_path_segment(path.as_str())
        );
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn patch_note_property(
        &self,
        path: &VaultPath,
        key: &str,
        value: serde_json::Value,
        expected_revision: Option<&Revision>,
    ) -> BoxFuture<'_, Result<NotePropertiesDto, ClientError>> {
        let url = format!(
            "{}/notes/{}:properties/{}",
            self.base(),
            encode_path_segment(path.as_str()),
            encode_path_segment(key)
        );
        let mut headers = Vec::new();
        if let Some(rev) = expected_revision {
            headers.push(("If-Match".to_owned(), rev.to_etag()));
        }
        let body = PropertyPatchRequest { value };
        Box::pin(async move { self.http.patch_json(&url, &headers, &body).await })
    }

    fn delete_note_property(
        &self,
        path: &VaultPath,
        key: &str,
        expected_revision: Option<&Revision>,
    ) -> BoxFuture<'_, Result<NotePropertiesDto, ClientError>> {
        let url = format!(
            "{}/notes/{}:properties/{}",
            self.base(),
            encode_path_segment(path.as_str()),
            encode_path_segment(key)
        );
        let mut headers = Vec::new();
        if let Some(rev) = expected_revision {
            headers.push(("If-Match".to_owned(), rev.to_etag()));
        }
        Box::pin(async move {
            self.http
                .request_json::<(), NotePropertiesDto>(Method::DELETE, &url, &headers, None)
                .await
        })
    }

    fn create_folder(&self, path: &VaultPath) -> BoxFuture<'_, Result<VaultPath, ClientError>> {
        let url = format!("{}/folders", self.base());
        let body = CreateFolderRequest {
            path: path.clone(),
            parents: true,
        };
        Box::pin(async move {
            let entry: FolderEntryDto = self.http.post_json(&url, &body).await?;
            Ok(entry.path)
        })
    }

    fn create_drawing(
        &self,
        req: CreateDrawingRequest,
    ) -> BoxFuture<'_, Result<NoteDocumentDto, ClientError>> {
        let url = format!("{}/drawings", self.base());
        Box::pin(async move { self.http.post_json(&url, &req).await })
    }

    fn duplicate_entry(
        &self,
        source: &VaultPath,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<VaultPath, ClientError>> {
        let parent = source.parent().unwrap_or_else(VaultPath::root);
        let source_owned = source.clone();
        Box::pin(async move {
            let res = self
                .copy_entry(&source_owned, &parent, CancellationToken::new())
                .await?;
            Ok(res.to)
        })
    }

    fn copy_entry(
        &self,
        source: &VaultPath,
        target_parent: &VaultPath,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<CopyEntryResponse, ClientError>> {
        let url = format!("{}/folders/copy", self.base());
        let body = CopyEntryRequest {
            from: source.clone(),
            target_parent: Some(target_parent.clone()),
        };
        Box::pin(async move { self.http.post_json(&url, &body).await })
    }

    fn plan_rename(
        &self,
        from: &VaultPath,
        to: &VaultPath,
    ) -> BoxFuture<'_, Result<PlannedRename, ClientError>> {
        let url = format!("{}/entries/rename", self.base());
        let req = RenameEntryRequest {
            from: from.clone(),
            to: to.clone(),
            update_links: UpdateLinksMode::PlanOnly,
            expected_revision: None,
        };
        let token_payload = RemoteRenameToken {
            from: from.clone(),
            to: to.clone(),
        };
        Box::pin(async move {
            let plan: RenamePlanDto = self.http.post_json(&url, &req).await?;
            let plan_token = serde_json::to_string(&token_payload)?;
            Ok(PlannedRename { plan, plan_token })
        })
    }

    fn execute_rename(
        &self,
        plan_token: &str,
        update_links: bool,
    ) -> BoxFuture<'_, Result<RenameExecutionResult, ClientError>> {
        let token_str = plan_token.to_owned();
        let url = format!("{}/entries/rename", self.base());
        Box::pin(async move {
            let tok: RemoteRenameToken = serde_json::from_str(&token_str)?;
            let req = RenameEntryRequest {
                from: tok.from,
                to: tok.to,
                update_links: if update_links {
                    UpdateLinksMode::Yes
                } else {
                    UpdateLinksMode::No
                },
                expected_revision: None,
            };
            let outcome: RenameOutcomeDto = self.http.post_json(&url, &req).await?;
            Ok(RenameExecutionResult {
                path: outcome.path,
                updated_notes: outcome.updated_notes,
                updated_note_paths: outcome.updated_note_paths,
                pending_link_updates_token: None,
                warnings: outcome.warnings,
            })
        })
    }

    fn move_entries(
        &self,
        sources: &[VaultPath],
        target_folder: &VaultPath,
        create_folder: bool,
        update_links: bool,
    ) -> BoxFuture<'_, Result<MoveEntriesResult, ClientError>> {
        let url = format!("{}/entries/move", self.base());
        let req = MoveEntriesRequest {
            paths: sources.to_vec(),
            target_folder: target_folder.clone(),
            create_folder,
            update_links: if update_links {
                UpdateLinksMode::Yes
            } else {
                UpdateLinksMode::No
            },
        };
        Box::pin(async move { self.http.post_json(&url, &req).await })
    }

    fn finish_link_updates(
        &self,
        _pending_token: &str,
    ) -> BoxFuture<'_, Result<RenameOutcomeDto, ClientError>> {
        Box::pin(async {
            Err(ClientError::from_problem(
                ProblemDetails::capability_unsupported(
                    "Remote servers commit link updates atomically during execute_rename.",
                ),
            ))
        })
    }

    fn trash_entries(
        &self,
        paths: &[VaultPath],
    ) -> BoxFuture<'_, Result<TrashReceipt, ClientError>> {
        let url = format!("{}/entries/trash", self.base());
        let req = TrashEntriesRequest {
            paths: paths.to_vec(),
            expected_revisions: Default::default(),
        };
        Box::pin(async move { self.http.post_json(&url, &req).await })
    }

    fn restore_trash(
        &self,
        receipt: &TrashReceipt,
        overwrite: bool,
    ) -> BoxFuture<'_, Result<TrashRestoreResult, ClientError>> {
        let url = format!(
            "{}/trash/{}/restore",
            self.base(),
            encode_path_segment(receipt.trash_id.as_str())
        );
        let body = TrashRestoreRequest {
            trash_id: receipt.trash_id.clone(),
            overwrite,
        };
        Box::pin(async move { self.http.post_json(&url, &body).await })
    }

    fn list_trash(&self) -> BoxFuture<'_, Result<Vec<TrashEntryDto>, ClientError>> {
        let url = format!("{}/trash", self.base());
        Box::pin(async move {
            let resp = self
                .http
                .send_raw(Method::GET, &url, &[], None, None)
                .await?;
            if let Ok(list) = serde_json::from_slice::<Vec<TrashEntryDto>>(&resp.body) {
                return Ok(list);
            }
            let wrapped: ItemsWrapper<TrashEntryDto> = serde_json::from_slice(&resp.body)?;
            Ok(wrapped.items)
        })
    }

    fn list_attachments(&self) -> BoxFuture<'_, Result<Vec<AttachmentSummary>, ClientError>> {
        let url = format!("{}/attachments", self.base());
        Box::pin(async move {
            let resp = self
                .http
                .send_raw(Method::GET, &url, &[], None, None)
                .await?;
            if let Ok(list) = serde_json::from_slice::<Vec<AttachmentSummary>>(&resp.body) {
                return Ok(list);
            }
            let wrapped: ItemsWrapper<AttachmentSummary> = serde_json::from_slice(&resp.body)?;
            Ok(wrapped.items)
        })
    }

    fn import_attachment(
        &self,
        req: ImportAttachmentRequest,
    ) -> BoxFuture<'_, Result<AttachmentSummary, ClientError>> {
        let url = format!("{}/attachments", self.base());
        Box::pin(async move { self.http.post_json(&url, &req).await })
    }

    fn read_attachment(
        &self,
        path: &VaultPath,
    ) -> BoxFuture<'_, Result<AttachmentBytes, ClientError>> {
        let path_owned = path.clone();
        let url = format!(
            "{}/attachments/{}",
            self.base(),
            encode_vault_path_segments(path)
        );
        Box::pin(async move {
            let resp = self
                .http
                .send_raw(Method::GET, &url, &[], None, None)
                .await?;
            let content_type = resp
                .header("content-type")
                .unwrap_or("application/octet-stream")
                .to_owned();
            let sha256 = sha256_hex(&resp.body);
            let revision = resp
                .header("etag")
                .map(Revision::from_etag)
                .unwrap_or_else(|| sha256_revision(&resp.body));
            self.cache.insert(
                self.identity.id.clone(),
                path_owned.clone(),
                CachedEntry {
                    revision: revision.clone(),
                    mime: content_type.clone(),
                    bytes: Arc::from(resp.body.as_slice()),
                },
            );
            Ok(AttachmentBytes {
                path: path_owned,
                content_type,
                revision,
                sha256,
                bytes: resp.body,
            })
        })
    }

    fn put_attachment(
        &self,
        path: &VaultPath,
        bytes: Vec<u8>,
        content_type: Option<&str>,
        expected_revision: Option<&Revision>,
        lock_id: Option<&str>,
    ) -> BoxFuture<'_, Result<AttachmentSummary, ClientError>> {
        let url = format!(
            "{}/attachments/{}",
            self.base(),
            encode_vault_path_segments(path)
        );
        let ct = content_type
            .unwrap_or("application/octet-stream")
            .to_owned();
        let mut headers = Vec::new();
        if let Some(rev) = expected_revision {
            headers.push(("If-Match".to_owned(), rev.to_etag()));
        }
        if let Some(lid) = lock_id {
            headers.push(("X-Rustidian-Lock-Id".to_owned(), lid.to_owned()));
        }
        let path_owned = path.clone();
        Box::pin(async move {
            let resp = self
                .http
                .send_raw(Method::PUT, &url, &headers, Some(bytes), Some(&ct))
                .await?;
            self.cache.invalidate(&self.identity.id, &path_owned);
            Ok(serde_json::from_slice(&resp.body)?)
        })
    }

    fn search_files(
        &self,
        query: &str,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<FileMatchDto>, ClientError>> {
        let url = append_query(
            &format!("{}/search/files", self.base()),
            &[("q", query.to_owned()), ("limit", limit.to_string())],
        );
        Box::pin(async move {
            let resp: FileSearchResponseDto = self.http.get_json(&url).await?;
            Ok(resp.matches)
        })
    }

    fn run_query(
        &self,
        query: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> BoxFuture<'_, Result<QueryResultDto, ClientError>> {
        let url = format!("{}/search/query", self.base());
        let body = QueryRequest {
            query: query.to_owned(),
            limit,
            cursor: cursor.map(ToOwned::to_owned),
        };
        Box::pin(async move { self.http.post_json(&url, &body).await })
    }

    fn evaluate_dataview(
        &self,
        source: &str,
        _today: NaiveDate,
    ) -> BoxFuture<'_, Result<DataviewOutcomeDto, ClientError>> {
        let url = format!("{}/dataview/evaluate", self.base());
        let body = DataviewRequest {
            query: source.to_owned(),
            source_path: None,
        };
        Box::pin(async move { self.http.post_json(&url, &body).await })
    }

    fn resolve_link(
        &self,
        from: Option<&VaultPath>,
        target: &str,
    ) -> BoxFuture<'_, Result<ResolveLinkResponse, ClientError>> {
        let url = format!("{}/links/resolve", self.base());
        let body = ResolveLinkRequest {
            source_path: from.cloned(),
            target: target.to_owned(),
        };
        Box::pin(async move { self.http.post_json(&url, &body).await })
    }

    fn graph_global(
        &self,
        options: &GraphOptionsDto,
    ) -> BoxFuture<'_, Result<GraphDto, ClientError>> {
        let url = format!("{}/graph", self.base());
        let opts = options.clone();
        Box::pin(async move { self.http.post_json(&url, &opts).await })
    }

    fn graph_local(
        &self,
        req: &LocalGraphRequestDto,
    ) -> BoxFuture<'_, Result<GraphDto, ClientError>> {
        let url = format!("{}/graph/local", self.base());
        let body = req.clone();
        Box::pin(async move { self.http.post_json(&url, &body).await })
    }

    fn graph_facets(&self) -> BoxFuture<'_, Result<GraphFacetsDto, ClientError>> {
        let url = format!("{}/graph/facets", self.base());
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn list_templates(&self) -> BoxFuture<'_, Result<Vec<TemplateSummaryDto>, ClientError>> {
        let url = format!("{}/templates", self.base());
        Box::pin(async move {
            let resp = self
                .http
                .send_raw(Method::GET, &url, &[], None, None)
                .await?;
            if let Ok(list) = serde_json::from_slice::<Vec<TemplateSummaryDto>>(&resp.body) {
                return Ok(list);
            }
            let wrapped: ItemsWrapper<TemplateSummaryDto> = serde_json::from_slice(&resp.body)?;
            Ok(wrapped.items)
        })
    }

    fn expand_template(
        &self,
        template: &VaultPath,
        title: &str,
    ) -> BoxFuture<'_, Result<String, ClientError>> {
        let url = format!("{}/templates/render", self.base());
        let body = TemplateRenderRequest {
            template_path: Some(template.clone()),
            snippet: None,
            title: title.to_owned(),
            now: None,
        };
        Box::pin(async move {
            let resp: TemplateRenderResponse = self.http.post_json(&url, &body).await?;
            Ok(resp.rendered)
        })
    }

    fn open_or_create_daily(
        &self,
        date: NaiveDate,
    ) -> BoxFuture<'_, Result<NoteAidDocumentDto, ClientError>> {
        let url = format!("{}/daily", self.base());
        let body = DailyNoteRequest {
            date: Some(date),
            now: None,
        };
        Box::pin(async move { self.http.post_json(&url, &body).await })
    }

    fn open_or_create_periodic(
        &self,
        granularity: PeriodicGranularity,
        date: NaiveDate,
    ) -> BoxFuture<'_, Result<NoteAidDocumentDto, ClientError>> {
        let period_str = match granularity {
            PeriodicGranularity::Weekly => "weekly",
            PeriodicGranularity::Monthly => "monthly",
            PeriodicGranularity::Quarterly => "quarterly",
            PeriodicGranularity::Yearly => "yearly",
        };
        let url = format!("{}/periodic/{period_str}", self.base());
        let body = PeriodicNoteRequest {
            granularity,
            date: Some(date),
            now: None,
        };
        Box::pin(async move { self.http.post_json(&url, &body).await })
    }

    fn create_unique_note(
        &self,
        req: UniqueNoteRequest,
    ) -> BoxFuture<'_, Result<UniqueNoteResponse, ClientError>> {
        let url = format!("{}/unique", self.base());
        Box::pin(async move { self.http.post_json(&url, &req).await })
    }

    fn pick_random_note(
        &self,
        exclude: Option<&VaultPath>,
    ) -> BoxFuture<'_, Result<Option<VaultPath>, ClientError>> {
        let base = format!("{}/random", self.base());
        let mut params = Vec::new();
        if let Some(ex) = exclude {
            params.push(("exclude", ex.as_str().to_owned()));
        }
        let url = append_query(&base, &params);
        Box::pin(async move {
            let resp: RandomNoteResponse = self.http.get_json(&url).await?;
            Ok(resp.path)
        })
    }

    fn vault_config(&self) -> BoxFuture<'_, Result<VaultConfigDto, ClientError>> {
        let url = format!("{}/config", self.base());
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn vault_settings(&self) -> BoxFuture<'_, Result<VaultSettingsDto, ClientError>> {
        let url = format!("{}/settings", self.base());
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn update_vault_settings(
        &self,
        patch: VaultSettingsPatch,
    ) -> BoxFuture<'_, Result<VaultSettingsDto, ClientError>> {
        let url = format!("{}/settings", self.base());
        Box::pin(async move { self.http.patch_json(&url, &[], &patch).await })
    }

    fn history(&self) -> &dyn HistoryClient {
        &self.history
    }

    fn collab(&self) -> Option<&dyn CollabClient> {
        self.collab.as_ref().map(|c| c as &dyn CollabClient)
    }

    fn get_bookmarks(&self) -> BoxFuture<'_, Result<BookmarksDto, ClientError>> {
        let url = format!("{}/bookmarks", self.base());
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn add_bookmark(
        &self,
        item: BookmarkItemDto,
    ) -> BoxFuture<'_, Result<BookmarksDto, ClientError>> {
        let url = format!("{}/bookmarks", self.base());
        Box::pin(async move { self.http.post_json(&url, &item).await })
    }

    fn put_bookmarks(
        &self,
        bookmarks: Vec<BookmarkItemDto>,
        expected_revision: Option<&Revision>,
    ) -> BoxFuture<'_, Result<BookmarksDto, ClientError>> {
        let url = format!("{}/bookmarks", self.base());
        let mut headers = Vec::new();
        if let Some(rev) = expected_revision {
            headers.push(("If-Match".to_owned(), rev.to_etag()));
        }
        let body = serde_json::json!({ "items": bookmarks });
        Box::pin(async move { self.http.put_json(&url, &headers, &body).await })
    }

    fn update_bookmark(
        &self,
        index: usize,
        patch: BookmarkUpdateRequest,
    ) -> BoxFuture<'_, Result<BookmarksDto, ClientError>> {
        let url = format!("{}/bookmarks/{index}", self.base());
        let body = serde_json::json!({
            "title": patch.title,
            "new_index": patch.new_index,
        });
        Box::pin(async move { self.http.patch_json(&url, &[], &body).await })
    }

    fn delete_bookmark(&self, index: usize) -> BoxFuture<'_, Result<BookmarksDto, ClientError>> {
        let url = format!("{}/bookmarks/{index}", self.base());
        Box::pin(async move {
            self.http
                .request_json::<(), BookmarksDto>(Method::DELETE, &url, &[], None)
                .await
        })
    }

    fn get_explorer_order(&self) -> BoxFuture<'_, Result<ExplorerOrderDto, ClientError>> {
        let url = format!("{}/explorer-order", self.base());
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn put_explorer_order(
        &self,
        order: ExplorerOrderDto,
        expected_revision: Option<&Revision>,
    ) -> BoxFuture<'_, Result<ExplorerOrderDto, ClientError>> {
        let url = format!("{}/explorer-order", self.base());
        let mut headers = Vec::new();
        if let Some(rev) = expected_revision {
            headers.push(("If-Match".to_owned(), rev.to_etag()));
        }
        Box::pin(async move { self.http.put_json(&url, &headers, &order).await })
    }

    fn list_workspaces(&self) -> BoxFuture<'_, Result<WorkspaceListDto, ClientError>> {
        let url = format!("{}/workspaces", self.base());
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn get_workspace(&self, name: &str) -> BoxFuture<'_, Result<WorkspaceEntryDto, ClientError>> {
        let url = format!("{}/workspaces/{}", self.base(), encode_path_segment(name));
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn save_workspace(
        &self,
        name: &str,
        layout: WorkspaceLayoutDto,
    ) -> BoxFuture<'_, Result<WorkspaceEntryDto, ClientError>> {
        let url = format!("{}/workspaces/{}", self.base(), encode_path_segment(name));
        let body = serde_json::json!({ "layout": layout });
        Box::pin(async move { self.http.put_json(&url, &[], &body).await })
    }

    fn delete_workspace(&self, name: &str) -> BoxFuture<'_, Result<(), ClientError>> {
        let url = format!("{}/workspaces/{}", self.base(), encode_path_segment(name));
        Box::pin(async move { self.http.delete_empty(&url).await })
    }

    fn activate_workspace(
        &self,
        name: &str,
    ) -> BoxFuture<'_, Result<WorkspaceEntryDto, ClientError>> {
        let url = format!(
            "{}/workspaces/{}/activate",
            self.base(),
            encode_path_segment(name)
        );
        Box::pin(async move { self.http.post_json(&url, &serde_json::json!({})).await })
    }

    fn get_table_layouts(&self) -> BoxFuture<'_, Result<TableLayoutsDto, ClientError>> {
        let url = format!("{}/table-layouts", self.base());
        Box::pin(async move { self.http.get_json(&url).await })
    }

    fn put_table_layouts(
        &self,
        layouts: TableLayoutsDto,
        expected_revision: Option<&Revision>,
    ) -> BoxFuture<'_, Result<TableLayoutsDto, ClientError>> {
        let url = format!("{}/table-layouts", self.base());
        let mut headers = Vec::new();
        if let Some(rev) = expected_revision {
            headers.push(("If-Match".to_owned(), rev.to_etag()));
        }
        Box::pin(async move { self.http.put_json(&url, &headers, &layouts).await })
    }
}
