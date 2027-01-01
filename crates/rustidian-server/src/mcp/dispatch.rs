//! `rmcp::ServerHandler` implementation routing all 120 tools, 5 static resources,
//! 14 resource templates, 5 prompts, completions, subscriptions, and 23 live server-event
//! notifications directly into the internal `/v1/*` Axum router (zero business-logic duplication).

// `logging/setLevel` and `resources/subscribe` are normative for MCP 2025-11-25/06-18/03-26
// (deprecated in rmcp 3.17 only for upcoming 2026-07-28).
#![allow(deprecated)]

use crate::{
    auth::{AuthContext, AuthRevocationEvent},
    mcp::{
        SUPPORTED_PROTOCOL_VERSIONS,
        catalog::{ToolDef, ToolVisibility, catalog},
        session::map_server_event_to_mcp,
        supports_structured_content,
    },
    routes::build_v1_router,
    state::AppState,
};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use base64::Engine as _;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use rmcp::{
    ErrorData as McpError, Peer, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, CompleteRequestParams,
        CompleteResult, CompletionInfo, ContentBlock, ErrorCode, GetPromptRequestParams,
        GetPromptResponse, GetPromptResult, Implementation, InitializeRequestParams,
        InitializeResult, ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult,
        ListToolsResult, LoggingLevel, MetaObject, PaginatedRequestParams, PromptMessage,
        ProtocolVersion, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult,
        Reference, Resource, ResourceContents, ResourceListChangedNotification,
        ResourceUpdatedNotification, ResourceUpdatedNotificationParam, Role, ServerCapabilities,
        ServerConfig as RmcpServerConfig, ServerNotification, SetLevelRequestParams,
        SubscribeRequestParams, Tool, ToolListChangedNotification, UnsubscribeRequestParams,
    },
    service::{NotificationContext, RequestContext},
};
use rustidian_protocol::{AuthMode, OAuthScope, ProblemDetails, VaultId, VaultPermission};
use serde_json::{Map, Value, json};
use std::{
    borrow::Cow,
    collections::HashSet,
    str::FromStr,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::broadcast;
use tower::ServiceExt;

/// Characters preserved unencoded inside a single URL path segment (RFC 3986 unreserved).
const PATH_SEGMENT_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// Default max inline bytes for `attachment_read` before falling back to `resource_link`.
const DEFAULT_MAX_INLINE_BYTES: usize = 256 * 1024;

/// Maximum completion candidates returned by `completion/complete`.
const MAX_COMPLETION_VALUES: usize = 100;

/// Per-session `rmcp::ServerHandler` backing both Streamable HTTP (`/mcp`) and local `stdio`.
pub struct RustidianMcpHandler {
    state: Arc<AppState>,
    default_ctx: AuthContext,
    latest_ctx: Arc<RwLock<AuthContext>>,
    subscriptions: Arc<RwLock<HashSet<String>>>,
    log_level: Arc<RwLock<LoggingLevel>>,
    bridge_started: AtomicBool,
}

impl RustidianMcpHandler {
    #[must_use]
    pub fn new(state: Arc<AppState>, default_ctx: AuthContext) -> Self {
        Self {
            state,
            latest_ctx: Arc::new(RwLock::new(default_ctx.clone())),
            default_ctx,
            subscriptions: Arc::new(RwLock::new(HashSet::new())),
            log_level: Arc::new(RwLock::new(LoggingLevel::Info)),
            bridge_started: AtomicBool::new(false),
        }
    }

    /// Extracts the authenticated `AuthContext` injected by the `/mcp` HTTP layer into
    /// `http::request::Parts::extensions`, falling back to `default_ctx` on `stdio`.
    fn caller_context(&self, ctx: &RequestContext<RoleServer>) -> AuthContext {
        if let Some(parts) = ctx.extensions.get::<axum::http::request::Parts>()
            && let Some(auth_ctx) = parts.extensions.get::<AuthContext>()
        {
            *self.latest_ctx.write().unwrap_or_else(|e| e.into_inner()) = auth_ctx.clone();
            return auth_ctx.clone();
        }
        self.default_ctx.clone()
    }

    /// Spawns this session's 23-event + revocation notification bridge to `peer`.
    fn ensure_notification_bridge(&self, peer: Peer<RoleServer>) {
        if self.bridge_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let state = Arc::clone(&self.state);
        let latest_ctx = Arc::clone(&self.latest_ctx);
        let subscriptions = Arc::clone(&self.subscriptions);
        let mut event_rx = state.events.subscribe_all();
        let mut rev_rx = state.auth.subscribe_revocations();
        let mut shutdown_rx = state.shutdown_tx.subscribe();

        tokio::spawn(async move {
            loop {
                if peer.is_transport_closed() {
                    break;
                }
                tokio::select! {
                    res = event_rx.recv() => {
                        match res {
                            Ok(env) => {
                                if !deliver_server_event(&state, &latest_ctx, &subscriptions, &peer, &env).await {
                                    break;
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {}
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                    res = rev_rx.recv() => {
                        match res {
                            Ok(rev) => {
                                if !deliver_revocation(&latest_ctx, &subscriptions, &peer, &rev).await {
                                    break;
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {}
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                    _ = shutdown_rx.recv() => break,
                }
            }
        });
    }
}

#[allow(deprecated)]
impl ServerHandler for RustidianMcpHandler {
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(SUPPORTED_PROTOCOL_VERSIONS)
    }

    fn get_info(&self) -> RmcpServerConfig {
        let cat = catalog();
        let capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_tool_list_changed()
            .enable_resources()
            .enable_resources_subscribe()
            .enable_resources_list_changed()
            .enable_prompts()
            .enable_prompts_list_changed()
            .enable_logging()
            .enable_completions()
            .build();
        let server_info =
            Implementation::new(cat.server_info.name.clone(), env!("CARGO_PKG_VERSION"))
                .with_title(cat.server_info.title.clone())
                .with_description(cat.server_info.description.clone())
                .with_website_url(cat.server_info.website_url.clone());

        RmcpServerConfig::new(capabilities)
            .with_protocol_version(ProtocolVersion::V_2025_11_25)
            .with_server_info(server_info)
            .with_instructions(
                "Rustidian MCP server providing byte-exact Markdown vault access, optimistic \
                 concurrency (expected_revision), collaborative patching (note_patch), advisory \
                 locks, search, Dataview, graph, recovery, and administration.",
            )
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, McpError> {
        let _ = self.caller_context(&context);
        let peer = context.peer.clone();
        context.peer.set_peer_info(request.clone());
        let mut info = self.get_info();
        if SUPPORTED_PROTOCOL_VERSIONS.contains(&request.protocol_version) {
            info.protocol_version = request.protocol_version;
        }
        self.ensure_notification_bridge(peer);
        Ok(info)
    }

    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        self.ensure_notification_bridge(context.peer);
    }

    async fn ping(&self, _context: RequestContext<RoleServer>) -> Result<(), McpError> {
        Ok(())
    }

    async fn set_level(
        &self,
        request: SetLevelRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        *self.log_level.write().unwrap_or_else(|e| e.into_inner()) = request.level;
        Ok(())
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        catalog()
            .tool(name)
            .map(|t| t.to_rmcp_tool(Some(&ProtocolVersion::V_2025_11_25)))
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let caller = self.caller_context(&context);
        let proto = context.protocol_version();
        let cat = catalog();
        let visible: Vec<&ToolDef> = cat
            .tools
            .iter()
            .filter(|t| t.is_visible_to(self.state.config.auth_mode, &caller))
            .collect();

        let offset = request
            .as_ref()
            .and_then(|p| p.cursor.as_deref())
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0);
        let page_size = 200usize;

        let tools: Vec<Tool> = visible
            .iter()
            .skip(offset)
            .take(page_size)
            .map(|t| t.to_rmcp_tool(proto.as_ref()))
            .collect();
        let next_cursor = if offset + tools.len() < visible.len() {
            Some((offset + tools.len()).to_string())
        } else {
            None
        };

        let mut res = ListToolsResult::with_all_items(tools);
        res.next_cursor = next_cursor;
        Ok(res)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let caller = self.caller_context(&context);
        let proto = context.protocol_version();
        let tool_name = request.name.as_ref();

        let Some(tool) = catalog().tool(tool_name) else {
            return Err(McpError::invalid_params(
                format!("Unknown tool '{tool_name}'."),
                None,
            ));
        };

        // Hard security defense-in-depth: never allow invoking `/v1/me/password`.
        if tool.http_mapping.path == "/v1/me/password" {
            return Err(McpError::new(
                ErrorCode(-32003),
                "Password change is forbidden over MCP.",
                None,
            ));
        }

        if self.state.config.auth_mode == AuthMode::None
            && tool.visibility != ToolVisibility::Always
        {
            let problem = ProblemDetails::auth_disabled(format!(
                "Tool '{}' requires authentication (auth_mode != 'none').",
                tool.name
            ));
            return Ok(CallToolResponse::Complete(format_tool_error(
                &problem,
                proto.as_ref(),
            )));
        }

        if self.state.config.auth_mode != AuthMode::None {
            let missing_scopes: Vec<OAuthScope> = tool
                .required_scopes
                .iter()
                .copied()
                .filter(|s| !caller.has_scope(*s))
                .collect();
            if !missing_scopes.is_empty() {
                let problem = ProblemDetails::insufficient_scope(
                    format!("Tool '{}' requires additional OAuth scope(s).", tool.name),
                    missing_scopes,
                );
                return Err(McpError::new(
                    ErrorCode(-32003),
                    problem
                        .detail
                        .clone()
                        .unwrap_or_else(|| problem.title.clone()),
                    serde_json::to_value(&problem).ok(),
                ));
            }
            if tool.visibility == ToolVisibility::AuthAndAdminOnly && !caller.role.is_admin() {
                let problem = ProblemDetails::forbidden(format!(
                    "Tool '{}' requires administrator privileges.",
                    tool.name
                ));
                return Ok(CallToolResponse::Complete(format_tool_error(
                    &problem,
                    proto.as_ref(),
                )));
            }
        }

        let args = request.arguments.unwrap_or_default();
        let req = build_v1_request_for_tool(tool, &args)
            .map_err(|msg| McpError::invalid_params(msg, None))?;

        let (status, resp_headers, resp_bytes) = dispatch_internal_v1(&self.state, &caller, req)
            .await
            .map_err(|e| McpError::internal_error(format!("Internal dispatch error: {e}"), None))?;

        if !status.is_success() {
            let problem = parse_problem_or_fallback(status, &resp_bytes);
            return Ok(CallToolResponse::Complete(format_tool_error(
                &problem,
                proto.as_ref(),
            )));
        }

        if tool.name == "attachment_read" {
            return Ok(CallToolResponse::Complete(format_attachment_read_result(
                &args,
                &resp_headers,
                &resp_bytes,
                proto.as_ref(),
            )));
        }

        if tool.name == "note_read"
            && let Ok(mut doc) = serde_json::from_slice::<Value>(&resp_bytes)
        {
            if args.get("unit").and_then(Value::as_str) == Some("lines")
                && let Some(content) = doc
                    .get("content")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            {
                let lines: Vec<&str> = content.split_inclusive('\n').collect();
                let total_lines = lines.len();
                let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
                let limit = args
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|l| l as usize)
                    .unwrap_or(total_lines);
                let slice: String = lines.iter().skip(offset).take(limit).copied().collect();
                let returned = lines.iter().skip(offset).take(limit).count();
                if let Some(obj) = doc.as_object_mut() {
                    obj.insert("content".into(), Value::String(slice));
                    obj.insert("total_lines".into(), json!(total_lines));
                    obj.insert("offset".into(), json!(offset));
                    obj.insert("returned".into(), json!(returned));
                    obj.insert("unit".into(), Value::String("lines".into()));
                    obj.insert("has_more".into(), json!(offset + returned < total_lines));
                }
            }
            if let (Some(vid), Some(path)) = (
                args.get("vault_id").and_then(Value::as_str),
                args.get("path").and_then(Value::as_str),
            ) && let Some(obj) = doc.as_object_mut()
            {
                obj.insert(
                    "resource_uri".into(),
                    Value::String(format!("rustidian://vault/{vid}/note/{path}")),
                );
            }
            return Ok(CallToolResponse::Complete(format_tool_success(
                doc,
                proto.as_ref(),
            )));
        }

        if resp_bytes.is_empty() {
            let payload = synthesize_empty_success(tool, &args);
            return Ok(CallToolResponse::Complete(format_tool_success(
                payload,
                proto.as_ref(),
            )));
        }

        let raw_val: Value = match serde_json::from_slice(&resp_bytes) {
            Ok(v) => v,
            Err(_) => json!({ "text": String::from_utf8_lossy(&resp_bytes).into_owned() }),
        };
        let structured = normalize_structured_output(tool, &args, raw_val);
        Ok(CallToolResponse::Complete(format_tool_success(
            structured,
            proto.as_ref(),
        )))
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let caller = self.caller_context(&context);
        let proto = context.protocol_version();
        let items: Vec<Resource> = catalog()
            .static_resources
            .iter()
            .filter(|r| r.is_visible_to(self.state.config.auth_mode, &caller))
            .map(|r| r.to_rmcp_resource(proto.as_ref()))
            .collect();
        Ok(ListResourcesResult::with_all_items(items))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        let proto = context.protocol_version();
        let items = catalog()
            .resource_templates
            .iter()
            .map(|t| t.to_rmcp_template(proto.as_ref()))
            .collect();
        Ok(ListResourceTemplatesResult::with_all_items(items))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let caller = self.caller_context(&context);
        let uri = request.uri.as_str();

        let Some(resolved) = resolve_resource_uri(uri) else {
            return Err(McpError::resource_not_found(
                format!("Unknown resource URI '{uri}'."),
                None,
            ));
        };

        if resolved.auth_enabled_only && self.state.config.auth_mode == AuthMode::None {
            return Err(McpError::resource_not_found(
                "Resource requires authentication (auth_mode != 'none').",
                None,
            ));
        }

        let req_body = if resolved.method == Method::POST {
            Body::from(b"{}".as_slice())
        } else {
            Body::empty()
        };
        let mut builder = Request::builder()
            .method(resolved.method)
            .uri(&resolved.v1_path);
        if resolved.v1_path.ends_with("/graph") {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
        }
        let req = builder
            .body(req_body)
            .map_err(|e| McpError::internal_error(format!("Build resource request: {e}"), None))?;

        let (status, resp_headers, resp_bytes) = dispatch_internal_v1(&self.state, &caller, req)
            .await
            .map_err(|e| McpError::internal_error(format!("Read resource failed: {e}"), None))?;

        if !status.is_success() {
            let problem = parse_problem_or_fallback(status, &resp_bytes);
            let detail = problem
                .detail
                .clone()
                .unwrap_or_else(|| problem.title.clone());
            let data = serde_json::to_value(&problem).ok();
            return Err(match status {
                StatusCode::NOT_FOUND => McpError::resource_not_found(detail, data),
                StatusCode::FORBIDDEN => McpError::new(ErrorCode(-32003), detail, data),
                StatusCode::UNAUTHORIZED => McpError::new(ErrorCode(-32001), detail, data),
                _ => McpError::internal_error(detail, data),
            });
        }

        let contents = if resolved.is_binary {
            let mime = resp_headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or(resolved.mime_type)
                .to_owned();
            let rev = resp_headers
                .get(header::ETAG)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.trim_matches('"').to_owned());
            let blob = base64::engine::general_purpose::STANDARD.encode(&resp_bytes);
            let mut meta_map = Map::new();
            meta_map.insert("revision".into(), json!(rev));
            meta_map.insert("bytes".into(), json!(resp_bytes.len()));
            ResourceContents::blob(blob, uri)
                .with_mime_type(mime)
                .with_meta(MetaObject(meta_map))
        } else if resolved.is_note_markdown {
            let doc: Value = serde_json::from_slice(&resp_bytes).unwrap_or(Value::Null);
            let content = doc
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let mut meta_map = Map::new();
            meta_map.insert(
                "revision".into(),
                doc.get("revision").cloned().unwrap_or(Value::Null),
            );
            meta_map.insert(
                "sha256".into(),
                doc.get("sha256").cloned().unwrap_or(Value::Null),
            );
            meta_map.insert(
                "bytes".into(),
                doc.get("bytes").cloned().unwrap_or(Value::Null),
            );
            ResourceContents::text(content, uri)
                .with_mime_type("text/markdown")
                .with_meta(MetaObject(meta_map))
        } else {
            let text = String::from_utf8_lossy(&resp_bytes).into_owned();
            ResourceContents::text(text, uri).with_mime_type(resolved.mime_type)
        };

        Ok(ReadResourceResponse::Complete(ReadResourceResult::new(
            vec![contents],
        )))
    }

    async fn subscribe(
        &self,
        request: SubscribeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        let caller = self.caller_context(&context);
        let uri = request.uri.as_str();
        let Some(resolved) = resolve_resource_uri(uri) else {
            return Err(McpError::resource_not_found(
                format!("Cannot subscribe to unknown resource URI '{uri}'."),
                None,
            ));
        };

        if self.state.config.auth_mode != AuthMode::None
            && let Some(vid_str) = resolved.vault_id.as_deref()
        {
            let vid = VaultId::new(vid_str.to_owned());
            let default_perm = match self.state.store.get_vault(&vid) {
                Ok(Some(rec)) => rec.default_permission,
                Ok(None) => {
                    return Err(McpError::resource_not_found(
                        format!("Vault '{vid_str}' not found."),
                        None,
                    ));
                }
                Err(_) => VaultPermission::None,
            };
            let perm = self
                .state
                .auth
                .effective_vault_permission(
                    caller.role,
                    &caller.user_id,
                    &vid,
                    default_perm,
                    caller.vault_ids_allowlist.as_deref(),
                )
                .unwrap_or(VaultPermission::None);
            if perm < VaultPermission::Read {
                return Err(McpError::resource_not_found(
                    format!("Resource '{uri}' not accessible."),
                    None,
                ));
            }
        }

        self.subscriptions
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request.uri);
        Ok(())
    }

    async fn unsubscribe(
        &self,
        request: UnsubscribeRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        self.subscriptions
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&request.uri);
        Ok(())
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, McpError> {
        let proto = context.protocol_version();
        let prompts = catalog()
            .prompts
            .iter()
            .map(|p| p.to_rmcp_prompt(proto.as_ref()))
            .collect();
        Ok(ListPromptsResult::with_all_items(prompts))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, McpError> {
        let caller = self.caller_context(&context);
        let name = request.name.as_str();
        let Some(prompt) = catalog().prompt(name) else {
            return Err(McpError::invalid_params(
                format!("Unknown prompt '{name}'."),
                None,
            ));
        };

        let args = request.arguments.unwrap_or_default();
        for req_arg in &prompt.arguments {
            if req_arg.required
                && args
                    .get(&req_arg.name)
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
            {
                return Err(McpError::invalid_params(
                    format!(
                        "Missing required argument '{}' for prompt '{}'.",
                        req_arg.name, prompt.name
                    ),
                    None,
                ));
            }
        }

        let mut messages: Vec<PromptMessage> = Vec::new();
        for tmpl in &prompt.message_template {
            let role = match tmpl.role.as_str() {
                "assistant" => Role::Assistant,
                _ => Role::User,
            };
            let rendered = render_prompt_placeholders(&tmpl.content.text, &args);
            messages.push(PromptMessage::new_text(role, rendered));
        }

        if let Some(vault_id) = args.get("vault_id").and_then(Value::as_str)
            && let Some(context_text) =
                gather_prompt_live_context(&self.state, &caller, name, vault_id, &args).await
        {
            messages.push(PromptMessage::new_text(Role::User, context_text));
        }

        Ok(GetPromptResponse::Complete(
            GetPromptResult::new(messages).with_description(prompt.description.clone()),
        ))
    }

    async fn complete(
        &self,
        request: CompleteRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CompleteResult, McpError> {
        let caller = self.caller_context(&context);
        let arg_name = request.argument.name.as_str();
        let prefix_lower = request.argument.value.to_ascii_lowercase();

        let vault_id = request
            .context
            .as_ref()
            .and_then(|c| c.arguments.as_ref())
            .and_then(|m| m.get("vault_id"))
            .map(String::as_str)
            .or_else(|| match &request.r#ref {
                Reference::Resource(r) => r
                    .uri
                    .strip_prefix("rustidian://vault/")
                    .and_then(|rest| rest.split('/').next())
                    .filter(|seg| !seg.starts_with('{')),
                Reference::Prompt(_) | _ => None,
            });

        let mut candidates: Vec<String> = Vec::new();
        match arg_name {
            "vault_id" => {
                if let Some(Value::Array(vaults)) =
                    internal_get_json(&self.state, &caller, "/v1/vaults").await
                {
                    for v in vaults {
                        if let Some(vid) = v.get("id").and_then(Value::as_str) {
                            candidates.push(vid.to_owned());
                        }
                    }
                }
            }
            "template_path" => {
                if let Some(vid) = resolve_completion_vault(&self.state, &caller, vault_id).await {
                    let vid_enc = utf8_percent_encode(&vid, PATH_SEGMENT_ENCODE_SET).to_string();
                    if let Some(Value::Array(tmpls)) = internal_get_json(
                        &self.state,
                        &caller,
                        &format!("/v1/vaults/{vid_enc}/templates"),
                    )
                    .await
                    {
                        for t in tmpls {
                            if let Some(p) = t.get("path").and_then(Value::as_str) {
                                candidates.push(p.to_owned());
                            }
                        }
                    }
                }
            }
            "folder" => {
                if let Some(vid) = resolve_completion_vault(&self.state, &caller, vault_id).await {
                    let vid_enc = utf8_percent_encode(&vid, PATH_SEGMENT_ENCODE_SET).to_string();
                    if let Some(tree) = internal_get_json(
                        &self.state,
                        &caller,
                        &format!("/v1/vaults/{vid_enc}/tree"),
                    )
                    .await
                        && let Some(folders) = tree.get("folders").and_then(Value::as_array)
                    {
                        for f in folders {
                            if let Some(s) = f.as_str() {
                                candidates.push(s.to_owned());
                            }
                        }
                    }
                }
            }
            "path" | "scope_path" => {
                if let Some(vid) = resolve_completion_vault(&self.state, &caller, vault_id).await {
                    let vid_enc = utf8_percent_encode(&vid, PATH_SEGMENT_ENCODE_SET).to_string();
                    if let Some(tree) = internal_get_json(
                        &self.state,
                        &caller,
                        &format!("/v1/vaults/{vid_enc}/tree"),
                    )
                    .await
                    {
                        if let Some(notes) = tree.get("notes").and_then(Value::as_array) {
                            for n in notes {
                                if let Some(p) = n.get("path").and_then(Value::as_str) {
                                    candidates.push(p.to_owned());
                                }
                            }
                        }
                        if arg_name == "scope_path"
                            && let Some(folders) = tree.get("folders").and_then(Value::as_array)
                        {
                            for f in folders {
                                if let Some(s) = f.as_str() {
                                    candidates.push(s.to_owned());
                                }
                            }
                        }
                        if let Some(atts) = tree.get("attachments").and_then(Value::as_array) {
                            for a in atts {
                                if let Some(p) = a.get("path").and_then(Value::as_str) {
                                    candidates.push(p.to_owned());
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }

        candidates.retain(|c| c.to_ascii_lowercase().starts_with(&prefix_lower));
        candidates.sort();
        candidates.dedup();
        let total = candidates.len() as u32;
        let has_more = candidates.len() > MAX_COMPLETION_VALUES;
        candidates.truncate(MAX_COMPLETION_VALUES);

        let info = CompletionInfo::with_all_values(candidates)
            .map(|mut ci| {
                ci.total = Some(total);
                ci.has_more = Some(has_more);
                ci
            })
            .unwrap_or_default();
        Ok(CompleteResult::new(info))
    }
}

// ============================================================================
// HTTP Pre-Flight OAuth Scope Inspection (for HTTP 403 `insufficient_scope` step-up)
// ============================================================================

/// Inspects an incoming JSON-RPC `POST /mcp` body to determine the OAuth scopes required
/// before `StreamableHttpService` commits an SSE `200 OK` stream, enabling RFC 9728
/// HTTP `403 Forbidden` + `WWW-Authenticate: Bearer ..., error="insufficient_scope"` step-up.
#[must_use]
pub fn required_scopes_for_jsonrpc_body(body: &[u8]) -> Option<Vec<OAuthScope>> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    let method = parsed.get("method").and_then(Value::as_str)?;
    let params = parsed.get("params")?;
    match method {
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str)?;
            let tool = catalog().tool(name)?;
            let mut scopes = tool.required_scopes.clone();
            // `collab_note_sync` with non-empty `updates_b64` or `flush: true` also needs `notes:write`.
            if tool.name == "collab_note_sync"
                && let Some(args) = params.get("arguments").and_then(Value::as_object)
            {
                let has_updates = args
                    .get("updates_b64")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty());
                let flush = args.get("flush").and_then(Value::as_bool).unwrap_or(false);
                if (has_updates || flush) && !scopes.contains(&OAuthScope::NotesWrite) {
                    scopes.push(OAuthScope::NotesWrite);
                }
            }
            Some(scopes)
        }
        "resources/read" | "resources/subscribe" => {
            let uri = params.get("uri").and_then(Value::as_str)?;
            resolve_resource_uri(uri).map(|r| r.required_scopes)
        }
        "prompts/get" => {
            let name = params.get("name").and_then(Value::as_str)?;
            catalog().prompt(name).map(|p| p.required_scopes.clone())
        }
        _ => None,
    }
}

// ============================================================================
// Per-Session Live 23-Event Notification Delivery via `rmcp::Peer<RoleServer>`
// ============================================================================

async fn deliver_server_event(
    state: &AppState,
    latest_ctx: &RwLock<AuthContext>,
    subscriptions: &RwLock<HashSet<String>>,
    peer: &Peer<RoleServer>,
    env: &rustidian_protocol::EventEnvelope,
) -> bool {
    let mapped = map_server_event_to_mcp(env);
    if mapped.updated_uris.is_empty()
        && !mapped.resources_list_changed
        && !mapped.tools_list_changed
        && !mapped.clear_recovery_prefix
    {
        return true;
    }

    if mapped.vault_scoped && state.config.auth_mode != AuthMode::None {
        let ctx = latest_ctx.read().unwrap_or_else(|e| e.into_inner()).clone();
        let vault_default_perm = state
            .store
            .get_vault(&env.vault_id)
            .ok()
            .flatten()
            .map(|r| r.default_permission)
            .unwrap_or(VaultPermission::None);
        let perm = state
            .auth
            .effective_vault_permission(
                ctx.role,
                &ctx.user_id,
                &env.vault_id,
                vault_default_perm,
                ctx.vault_ids_allowlist.as_deref(),
            )
            .unwrap_or(VaultPermission::None);
        if perm < VaultPermission::Read {
            let prefix = format!("rustidian://vault/{}/", env.vault_id.as_str());
            subscriptions
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|u| !u.starts_with(&prefix));
            return true;
        }
    }

    let matched_uris: Vec<String> = {
        let guard = subscriptions.read().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<String> = mapped
            .updated_uris
            .iter()
            .filter(|u| guard.contains(*u))
            .cloned()
            .collect();
        if mapped.clear_recovery_prefix {
            let prefix = format!("rustidian://vault/{}/recovery/", env.vault_id.as_str());
            for u in guard.iter() {
                if u.starts_with(&prefix) && !out.contains(u) {
                    out.push(u.clone());
                }
            }
        }
        out
    };

    for uri in matched_uris {
        let notif = ServerNotification::ResourceUpdatedNotification(
            ResourceUpdatedNotification::new(ResourceUpdatedNotificationParam::new(uri)),
        );
        if peer.send_notification(notif).await.is_err() {
            return false;
        }
    }
    if mapped.resources_list_changed {
        let notif = ServerNotification::ResourceListChangedNotification(
            ResourceListChangedNotification::default(),
        );
        if peer.send_notification(notif).await.is_err() {
            return false;
        }
    }
    if mapped.tools_list_changed {
        let notif =
            ServerNotification::ToolListChangedNotification(ToolListChangedNotification::default());
        if peer.send_notification(notif).await.is_err() {
            return false;
        }
    }
    true
}

async fn deliver_revocation(
    latest_ctx: &RwLock<AuthContext>,
    subscriptions: &RwLock<HashSet<String>>,
    peer: &Peer<RoleServer>,
    rev: &AuthRevocationEvent,
) -> bool {
    let ctx = latest_ctx.read().unwrap_or_else(|e| e.into_inner()).clone();
    let affected = match rev {
        AuthRevocationEvent::UserRevoked { user_id, .. }
        | AuthRevocationEvent::VaultGrantChanged { user_id, .. } => ctx.user_id == *user_id,
        AuthRevocationEvent::SessionRevoked { session_id, .. } => {
            ctx.session_id.as_deref() == Some(session_id.as_str())
        }
        AuthRevocationEvent::PatRevoked { pat_id, .. } => {
            ctx.pat_id.as_deref() == Some(pat_id.as_str())
        }
        AuthRevocationEvent::OAuthClientRevoked {
            client_id, user_id, ..
        } => {
            ctx.client_id.as_deref() == Some(client_id.as_str())
                && user_id.as_ref().is_none_or(|u| *u == ctx.user_id)
        }
        AuthRevocationEvent::AdminDisconnectCollabSession { .. } => false,
    };
    if !affected {
        return true;
    }

    if let AuthRevocationEvent::VaultGrantChanged {
        vault_id,
        new_permission,
        ..
    } = rev
        && *new_permission < VaultPermission::Read
    {
        let prefix = format!("rustidian://vault/{}/", vault_id.as_str());
        subscriptions
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|u| !u.starts_with(&prefix));
    }

    if peer
        .send_notification(ServerNotification::ToolListChangedNotification(
            ToolListChangedNotification::default(),
        ))
        .await
        .is_err()
    {
        return false;
    }
    if peer
        .send_notification(ServerNotification::ResourceListChangedNotification(
            ResourceListChangedNotification::default(),
        ))
        .await
        .is_err()
    {
        return false;
    }
    let static_uris: Vec<String> = {
        let guard = subscriptions.read().unwrap_or_else(|e| e.into_inner());
        [
            "rustidian://account/me",
            "rustidian://vaults",
            "rustidian://server/capabilities",
        ]
        .into_iter()
        .filter(|u| guard.contains(*u))
        .map(ToOwned::to_owned)
        .collect()
    };
    for uri in static_uris {
        let notif = ServerNotification::ResourceUpdatedNotification(
            ResourceUpdatedNotification::new(ResourceUpdatedNotificationParam::new(uri)),
        );
        if peer.send_notification(notif).await.is_err() {
            return false;
        }
    }
    true
}

// ============================================================================
// Result Formatting Helpers (with `2025-03-26` downgrade compliance)
// ============================================================================

fn format_tool_success(
    structured: Value,
    protocol_version: Option<&ProtocolVersion>,
) -> CallToolResult {
    let text = serde_json::to_string(&structured).unwrap_or_else(|_| "{}".to_owned());
    let mut res = CallToolResult::success(vec![ContentBlock::text(text)]);
    if supports_structured_content(protocol_version) {
        res.structured_content = Some(structured);
    }
    res
}

fn format_tool_error(
    problem: &ProblemDetails,
    protocol_version: Option<&ProtocolVersion>,
) -> CallToolResult {
    let structured = serde_json::to_value(problem).unwrap_or_else(|_| {
        json!({
            "code": "internal_error",
            "status": 500,
            "title": "Internal error",
            "detail": "Failed to serialize error details.",
        })
    });
    let text = serde_json::to_string(&structured).unwrap_or_else(|_| problem.to_string());
    let mut res = CallToolResult::error(vec![ContentBlock::text(text)]);
    if supports_structured_content(protocol_version) {
        res.structured_content = Some(structured);
    }
    res
}

fn format_attachment_read_result(
    args: &Map<String, Value>,
    headers: &HeaderMap,
    bytes: &[u8],
    protocol_version: Option<&ProtocolVersion>,
) -> CallToolResult {
    let vid = args
        .get("vault_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let path = args.get("path").and_then(Value::as_str).unwrap_or_default();
    let mime = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let revision = headers
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim_matches('"').to_owned())
        .unwrap_or_default();
    let resource_uri = format!("rustidian://vault/{vid}/attachment/{path}");
    let inline_mode = args
        .get("inline_mode")
        .and_then(Value::as_str)
        .unwrap_or("auto");
    let max_inline = args
        .get("max_inline_bytes")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_MAX_INLINE_BYTES);

    let emit_inline = match inline_mode {
        "inline" => true,
        "link_only" => false,
        _ => bytes.len() <= max_inline,
    };

    let (encoding, data_b64) = if emit_inline {
        (
            "base64",
            Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
        )
    } else {
        ("resource_link", None)
    };

    let structured = json!({
        "path": path,
        "mime_type": mime,
        "size_bytes": bytes.len(),
        "revision": revision,
        "encoding": encoding,
        "data_base64": data_b64,
        "resource_uri": resource_uri,
    });
    let text = serde_json::to_string(&structured).unwrap_or_else(|_| "{}".to_owned());

    let mut content = vec![ContentBlock::text(text)];
    if !emit_inline && supports_structured_content(protocol_version) {
        let link = Resource::new(resource_uri, path).with_mime_type(mime);
        content.push(ContentBlock::resource_link(link));
    }

    let mut res = CallToolResult::success(content);
    if supports_structured_content(protocol_version) {
        res.structured_content = Some(structured);
    }
    res
}

fn synthesize_empty_success(tool: &ToolDef, args: &Map<String, Value>) -> Value {
    match tool.name.as_str() {
        "vault_delete" => json!({
            "vault_id": args.get("vault_id").cloned().unwrap_or(Value::Null),
            "deleted": true,
            "files_deleted": args.get("delete_files").and_then(Value::as_bool).unwrap_or(false),
        }),
        "recovery_clear" => json!({
            "vault_id": args.get("vault_id").cloned().unwrap_or(Value::Null),
            "cleared": true,
        }),
        "workspace_delete" => json!({
            "vault_id": args.get("vault_id").cloned().unwrap_or(Value::Null),
            "name": args.get("name").cloned().unwrap_or(Value::Null),
            "deleted": true,
        }),
        "presence_set" => json!({
            "vault_id": args.get("vault_id").cloned().unwrap_or(Value::Null),
            "ok": true,
        }),
        "lock_release" => json!({
            "vault_id": args.get("vault_id").cloned().unwrap_or(Value::Null),
            "path": args.get("path").cloned().unwrap_or(Value::Null),
            "lock_id": args.get("lock_id").cloned().unwrap_or(Value::Null),
            "released": true,
            "forced": args.get("force").and_then(Value::as_bool).unwrap_or(false),
        }),
        "frecency_record" => json!({ "recorded": true }),
        "account_session_revoke" => json!({
            "session_id": args.get("session_id").cloned().unwrap_or(Value::Null),
            "revoked": true,
        }),
        "account_token_revoke" => json!({
            "token_id": args.get("token_id").cloned().unwrap_or(Value::Null),
            "revoked": true,
        }),
        "account_oauth_consent_revoke" => json!({
            "client_id": args.get("client_id").cloned().unwrap_or(Value::Null),
            "revoked": true,
        }),
        "admin_user_delete" => json!({
            "user_id": args.get("user_id").cloned().unwrap_or(Value::Null),
            "deleted": true,
        }),
        "admin_user_revoke_sessions" => json!({
            "user_id": args.get("user_id").cloned().unwrap_or(Value::Null),
            "revoked": true,
        }),
        "admin_vault_grant_remove" => json!({
            "user_id": args.get("user_id").cloned().unwrap_or(Value::Null),
            "vault_id": args.get("vault_id").cloned().unwrap_or(Value::Null),
            "removed": true,
        }),
        "admin_invite_revoke" => json!({
            "invite_id": args.get("invite_id").cloned().unwrap_or(Value::Null),
            "revoked": true,
        }),
        "admin_oauth_client_revoke" => json!({
            "client_id": args.get("client_id").cloned().unwrap_or(Value::Null),
            "revoked": true,
        }),
        "admin_collab_session_disconnect" => json!({
            "session_id": args.get("session_id").cloned().unwrap_or(Value::Null),
            "disconnected": true,
        }),
        _ => json!({ "ok": true }),
    }
}

fn normalize_structured_output(tool: &ToolDef, args: &Map<String, Value>, val: Value) -> Value {
    match val {
        Value::Object(_) => val,
        Value::Array(items) => {
            let key = match tool.name.as_str() {
                "vault_list" => "vaults",
                "trash_list" => "items",
                "attachment_list" => "attachments",
                "template_list" => "templates",
                "recovery_files_list" => "files",
                "recovery_versions_list" => "versions",
                "account_sessions_list" => "sessions",
                "account_tokens_list" => "tokens",
                "account_oauth_consents_list" => "consents",
                "admin_vault_grants_list" => "grants",
                _ => "items",
            };
            let mut obj = Map::new();
            if tool.name == "recovery_versions_list"
                && let Some(p) = args.get("path")
            {
                obj.insert("path".into(), p.clone());
            }
            if tool.name == "admin_vault_grants_list"
                && let Some(uid) = args.get("user_id")
            {
                obj.insert("user_id".into(), uid.clone());
            }
            obj.insert(key.into(), Value::Array(items));
            Value::Object(obj)
        }
        other => json!({ "value": other }),
    }
}

// ============================================================================
// Tool -> Internal `/v1/*` Request Translation
// ============================================================================

fn build_v1_request_for_tool(
    tool: &ToolDef,
    args: &Map<String, Value>,
) -> Result<Request<Body>, String> {
    let method = Method::from_str(&tool.http_mapping.method)
        .map_err(|_| format!("invalid HTTP method '{}'", tool.http_mapping.method))?;

    let mut consumed_path_params: Vec<String> = Vec::new();
    let encoded_path =
        expand_path_template(&tool.http_mapping.path, args, &mut consumed_path_params)?;

    let mut headers_to_set: Vec<(String, String)> = Vec::new();
    if let Some(rev) = args
        .get("expected_revision")
        .or_else(|| args.get("if_match"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let etag = if rev.starts_with('"') && rev.ends_with('"') {
            rev.to_owned()
        } else {
            format!("\"{rev}\"")
        };
        headers_to_set.push((header::IF_MATCH.as_str().to_owned(), etag));
    }
    if args.get("if_not_exists").and_then(Value::as_bool) == Some(true)
        || args
            .get("if_none_match")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    {
        let val = args
            .get("if_none_match")
            .and_then(Value::as_str)
            .unwrap_or("*");
        headers_to_set.push((header::IF_NONE_MATCH.as_str().to_owned(), val.to_owned()));
    }
    if let Some(lock_id) = args
        .get("lock_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        headers_to_set.push(("x-rustidian-lock-id".to_owned(), lock_id.to_owned()));
    }
    if let Some(mut_id) = args
        .get("mutation_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        headers_to_set.push(("x-rustidian-mutation-id".to_owned(), mut_id.to_owned()));
    }

    let mut uri = encoded_path;
    if matches!(method, Method::GET | Method::DELETE) {
        let mut query_pairs: Vec<(String, String)> = Vec::new();
        for (k, v) in args {
            if consumed_path_params.contains(k) {
                continue;
            }
            if matches!(
                k.as_str(),
                "expected_revision"
                    | "if_match"
                    | "if_not_exists"
                    | "if_none_match"
                    | "on_conflict"
                    | "mutation_id"
                    | "inline_mode"
                    | "max_inline_bytes"
                    | "unit"
                    | "include_metadata"
            ) {
                continue;
            }
            if k == "lock_id" && tool.name != "lock_release" {
                continue;
            }
            if tool.name == "note_read"
                && args.get("unit").and_then(Value::as_str) == Some("lines")
                && matches!(k.as_str(), "offset" | "limit")
            {
                continue;
            }
            if let Some(val_str) = scalar_to_query_string(v) {
                query_pairs.push((k.clone(), val_str));
            }
        }
        if !query_pairs.is_empty() {
            let qs: String = query_pairs
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{}={}",
                        utf8_percent_encode(k, PATH_SEGMENT_ENCODE_SET),
                        utf8_percent_encode(v, PATH_SEGMENT_ENCODE_SET),
                    )
                })
                .collect::<Vec<_>>()
                .join("&");
            uri.push('?');
            uri.push_str(&qs);
        }
    }

    let (content_type, body) = if matches!(method, Method::POST | Method::PUT | Method::PATCH) {
        build_body_for_tool(tool, args, &consumed_path_params)?
    } else {
        (None, Body::empty())
    };

    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(ct) = content_type {
        builder = builder.header(header::CONTENT_TYPE, ct);
    }
    for (k, v) in headers_to_set {
        builder = builder.header(k.as_str(), v);
    }
    builder
        .body(body)
        .map_err(|e| format!("failed to construct internal /v1 request: {e}"))
}

fn expand_path_template(
    template: &str,
    args: &Map<String, Value>,
    consumed: &mut Vec<String>,
) -> Result<String, String> {
    let mut out = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            return Err(format!("malformed path template '{template}'"));
        };
        let param_name = &after_open[..close];
        let trailing = &after_open[close + 1..];

        let raw_val = args
            .get(param_name)
            .and_then(scalar_to_query_string)
            .ok_or_else(|| format!("missing required parameter '{param_name}'"))?;
        consumed.push(param_name.to_owned());

        let is_colon_or_recovery_path = param_name == "path"
            && (trailing.starts_with(':') || template.contains("/recovery/files/{path}/"));

        if param_name == "path" && !is_colon_or_recovery_path {
            let encoded = raw_val
                .split('/')
                .map(|seg| utf8_percent_encode(seg, PATH_SEGMENT_ENCODE_SET).to_string())
                .collect::<Vec<_>>()
                .join("/");
            out.push_str(&encoded);
        } else {
            let encoded = utf8_percent_encode(&raw_val, PATH_SEGMENT_ENCODE_SET).to_string();
            out.push_str(&encoded);
        }

        rest = trailing;
    }
    out.push_str(rest);
    Ok(out)
}

fn scalar_to_query_string(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn convert_update_links_value(val: &Value) -> Value {
    match val {
        Value::Bool(true) => Value::String("yes".into()),
        Value::Bool(false) => Value::String("no".into()),
        other => other.clone(),
    }
}

fn decode_base64_arg(args: &Map<String, Value>) -> Result<Vec<u8>, String> {
    let raw = args
        .get("data_base64")
        .or_else(|| args.get("content_base64"))
        .or_else(|| args.get("bytes_base64"))
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required base64 payload ('data_base64')".to_owned())?;
    base64::engine::general_purpose::STANDARD
        .decode(raw.trim())
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(raw.trim()))
        .map_err(|e| format!("invalid base64 payload: {e}"))
}

fn build_body_for_tool(
    tool: &ToolDef,
    args: &Map<String, Value>,
    consumed_path_params: &[String],
) -> Result<(Option<String>, Body), String> {
    if tool.name == "attachment_write" {
        let bytes = decode_base64_arg(args)?;
        let ct = args
            .get("mime_type")
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream")
            .to_owned();
        return Ok((Some(ct), Body::from(bytes)));
    }

    let mut map = Map::new();
    for (k, v) in args {
        if consumed_path_params.contains(k) {
            continue;
        }
        if matches!(k.as_str(), "if_match" | "if_none_match" | "if_not_exists") {
            continue;
        }
        map.insert(k.clone(), v.clone());
    }

    match tool.name.as_str() {
        "vault_create" => {
            if !map.contains_key("id")
                && let Some(slug) = map.remove("slug")
            {
                map.insert("id".into(), slug);
            }
        }
        "note_write" => {
            if !map.contains_key("content")
                && let Some(txt) = map.remove("text")
            {
                map.insert("content".into(), txt);
            }
            if args.get("if_not_exists").and_then(Value::as_bool) == Some(true) {
                map.remove("expected_revision");
                map.insert("on_conflict".into(), Value::String("fail".into()));
            }
        }
        "note_patch" => {
            if !map.contains_key("base_revision")
                && let Some(exp) = map.get("expected_revision").cloned()
            {
                map.insert("base_revision".into(), exp);
            }
        }
        "note_import_html" => {
            if !map.contains_key("title")
                && let Some(p) = args.get("path").and_then(Value::as_str)
            {
                let stem = p
                    .rsplit('/')
                    .next()
                    .unwrap_or(p)
                    .trim_end_matches(".md")
                    .to_owned();
                if !stem.is_empty() {
                    map.insert("title".into(), Value::String(stem));
                }
                if let Some((dir, _)) = p.rsplit_once('/')
                    && !dir.is_empty()
                    && !map.contains_key("folder")
                {
                    map.insert("folder".into(), Value::String(dir.to_owned()));
                }
            }
        }
        "folder_create" => {
            if let Some(cp) = map.remove("create_parents") {
                map.insert("parents".into(), cp);
            }
        }
        "folder_copy" => {
            if let Some(p) = map.remove("path") {
                map.insert("from".into(), p);
            }
            if let Some(tp) = map.remove("target_path") {
                map.insert("target_parent".into(), tp);
            }
        }
        "entry_rename" => {
            if let Some(fp) = map.remove("from_path") {
                map.insert("from".into(), fp);
            }
            if let Some(tp) = map.remove("to_path") {
                map.insert("to".into(), tp);
            }
            if let Some(ul) = map.get("update_links").cloned() {
                map.insert("update_links".into(), convert_update_links_value(&ul));
            }
        }
        "entry_move" => {
            if let Some(ul) = map.get("update_links").cloned() {
                map.insert("update_links".into(), convert_update_links_value(&ul));
            }
        }
        "trash_restore" => {
            if let Some(tid) = args.get("trash_id") {
                map.insert("trash_id".into(), tid.clone());
            }
            map.entry("overwrite").or_insert(Value::Bool(false));
        }
        "attachment_import" => {
            let bytes = decode_base64_arg(args)?;
            map.remove("data_base64");
            map.remove("content_base64");
            map.remove("bytes_base64");
            map.insert(
                "bytes".into(),
                Value::Array(bytes.into_iter().map(Value::from).collect()),
            );
            if let Some(fnm) = map.remove("filename") {
                map.insert("file_name".into(), fnm);
            }
            if let Some(mt) = map.remove("mime_type") {
                map.insert("content_type".into(), mt);
            }
            if let Some(src) = map.remove("for_note_path") {
                map.insert("source_note".into(), src);
            }
        }
        "dataview_evaluate" => {
            if let Some(src) = map.remove("source_note_path") {
                map.insert("source_path".into(), src);
            }
        }
        "link_resolve" => {
            if let Some(fp) = map.remove("from_path") {
                map.insert("source_path".into(), fp);
            }
        }
        "graph_local" => {
            if let Some(p) = map.remove("path") {
                map.insert("root".into(), p);
            }
        }
        "template_render" => {
            if let Some(ts) = map.remove("timestamp") {
                map.insert("now".into(), ts);
            }
            map.entry("title")
                .or_insert_with(|| Value::String(String::new()));
        }
        "periodic_note_open_or_create" => {
            if let Some(p) = args.get("periodicity") {
                map.insert("granularity".into(), p.clone());
            }
        }
        "vault_settings_update" => {
            if let Some(v) = map.remove("auto_update_links") {
                map.insert("always_update_links".into(), v);
            }
            if let Some(v) = map.remove("recovery") {
                map.insert("recovery_config".into(), v);
            }
        }
        "presence_set" => {
            if let Some(act) = map.remove("activity") {
                map.insert("activity_label".into(), act);
            }
            map.entry("client_kind")
                .or_insert_with(|| Value::String("mcp".into()));
        }
        "explorer_order_set" => {
            let rev = args
                .get("expected_revision")
                .and_then(Value::as_str)
                .unwrap_or_default();
            map.entry("revision")
                .or_insert_with(|| Value::String(rev.to_owned()));
        }
        "table_layouts_set" => {
            let rev = args
                .get("expected_revision")
                .and_then(Value::as_str)
                .unwrap_or_default();
            map.entry("revision")
                .or_insert_with(|| Value::String(rev.to_owned()));
        }
        "profile_preferences_update" => {
            if let Some(Value::Object(inner)) = map.remove("preferences") {
                map = inner;
            }
        }
        "home_note_set" => {
            let vid = map.remove("vault_id").filter(|v| !v.is_null());
            let np = map
                .remove("note_path")
                .or_else(|| map.remove("path"))
                .filter(|v| !v.is_null());
            let target = if vid.is_none() && np.is_none() {
                Value::Null
            } else {
                json!({
                    "vault_id": vid,
                    "path": np,
                })
            };
            map = Map::new();
            map.insert("target".into(), target);
        }
        "frecency_record" => {
            let vid = map
                .remove("vault_id")
                .ok_or_else(|| "missing required parameter 'vault_id'".to_owned())?;
            let path = map
                .remove("path")
                .ok_or_else(|| "missing required parameter 'path'".to_owned())?;
            let opened = map.remove("opened_at_s");
            let mut item = Map::new();
            item.insert("vault_id".into(), vid);
            item.insert("path".into(), path);
            if let Some(ts) = opened {
                item.insert("opened_at_epoch".into(), ts);
            }
            map = Map::new();
            map.insert("opens".into(), Value::Array(vec![Value::Object(item)]));
        }
        "drawing_library_set" => {
            let items = map
                .remove("libraryItems")
                .or_else(|| map.remove("library_items"))
                .unwrap_or_else(|| Value::Array(Vec::new()));
            let rev = args
                .get("expected_revision")
                .and_then(Value::as_str)
                .unwrap_or_default();
            map = Map::new();
            map.insert("revision".into(), Value::String(rev.to_owned()));
            map.insert("type".into(), Value::String("excalidrawlib".into()));
            map.insert("version".into(), json!(2));
            map.insert("library_items".into(), items);
        }
        _ => {}
    }

    let payload = serde_json::to_vec(&Value::Object(map))
        .map_err(|e| format!("failed to serialize request body: {e}"))?;
    Ok((Some("application/json".to_owned()), Body::from(payload)))
}

// ============================================================================
// Resource URI Resolution, Prompt Context & Completion Helpers
// ============================================================================

struct ResolvedResourceUri {
    method: Method,
    v1_path: String,
    mime_type: &'static str,
    is_binary: bool,
    is_note_markdown: bool,
    vault_id: Option<String>,
    required_scopes: Vec<OAuthScope>,
    auth_enabled_only: bool,
}

fn resolve_resource_uri(uri: &str) -> Option<ResolvedResourceUri> {
    match uri {
        "rustidian://server/capabilities" => {
            return Some(ResolvedResourceUri {
                method: Method::GET,
                v1_path: "/v1/capabilities".into(),
                mime_type: "application/json",
                is_binary: false,
                is_note_markdown: false,
                vault_id: None,
                required_scopes: vec![],
                auth_enabled_only: false,
            });
        }
        "rustidian://vaults" => {
            return Some(ResolvedResourceUri {
                method: Method::GET,
                v1_path: "/v1/vaults".into(),
                mime_type: "application/json",
                is_binary: false,
                is_note_markdown: false,
                vault_id: None,
                required_scopes: vec![OAuthScope::VaultsRead],
                auth_enabled_only: false,
            });
        }
        "rustidian://profile/home-note" => {
            return Some(ResolvedResourceUri {
                method: Method::GET,
                v1_path: "/v1/profile/home-note".into(),
                mime_type: "application/json",
                is_binary: false,
                is_note_markdown: false,
                vault_id: None,
                required_scopes: vec![OAuthScope::ProfileRead],
                auth_enabled_only: false,
            });
        }
        "rustidian://profile/preferences" => {
            return Some(ResolvedResourceUri {
                method: Method::GET,
                v1_path: "/v1/profile/preferences".into(),
                mime_type: "application/json",
                is_binary: false,
                is_note_markdown: false,
                vault_id: None,
                required_scopes: vec![OAuthScope::ProfileRead],
                auth_enabled_only: false,
            });
        }
        "rustidian://account/me" => {
            return Some(ResolvedResourceUri {
                method: Method::GET,
                v1_path: "/v1/me".into(),
                mime_type: "application/json",
                is_binary: false,
                is_note_markdown: false,
                vault_id: None,
                required_scopes: vec![OAuthScope::ProfileRead],
                auth_enabled_only: true,
            });
        }
        _ => {}
    }

    let after_vault = uri.strip_prefix("rustidian://vault/")?;
    let (vault_id, sub) = after_vault.split_once('/')?;
    if vault_id.is_empty() || sub.is_empty() {
        return None;
    }
    let vid_enc = utf8_percent_encode(vault_id, PATH_SEGMENT_ENCODE_SET).to_string();

    let simple_routes: &[(&str, Method, &str, OAuthScope)] = &[
        ("tree", Method::GET, "tree", OAuthScope::VaultsRead),
        ("graph", Method::POST, "graph", OAuthScope::NotesRead),
        (
            "bookmarks",
            Method::GET,
            "bookmarks",
            OAuthScope::VaultsRead,
        ),
        (
            "workspaces",
            Method::GET,
            "workspaces",
            OAuthScope::VaultsRead,
        ),
        ("trash", Method::GET, "trash", OAuthScope::NotesRead),
        (
            "collab/sessions",
            Method::GET,
            "collab/sessions",
            OAuthScope::NotesRead,
        ),
        ("presence", Method::GET, "presence", OAuthScope::NotesRead),
        ("locks", Method::GET, "locks", OAuthScope::NotesRead),
    ];
    for (pat, method, suffix, scope) in simple_routes {
        if sub == *pat {
            return Some(ResolvedResourceUri {
                method: method.clone(),
                v1_path: format!("/v1/vaults/{vid_enc}/{suffix}"),
                mime_type: "application/json",
                is_binary: false,
                is_note_markdown: false,
                vault_id: Some(vault_id.to_owned()),
                required_scopes: vec![*scope],
                auth_enabled_only: false,
            });
        }
    }

    if let Some(att_path) = sub.strip_prefix("attachment/")
        && !att_path.is_empty()
    {
        let encoded = att_path
            .split('/')
            .map(|seg| utf8_percent_encode(seg, PATH_SEGMENT_ENCODE_SET).to_string())
            .collect::<Vec<_>>()
            .join("/");
        return Some(ResolvedResourceUri {
            method: Method::GET,
            v1_path: format!("/v1/vaults/{vid_enc}/attachments/{encoded}"),
            mime_type: "application/octet-stream",
            is_binary: true,
            is_note_markdown: false,
            vault_id: Some(vault_id.to_owned()),
            required_scopes: vec![OAuthScope::NotesRead],
            auth_enabled_only: false,
        });
    }
    if let Some(rec_path) = sub.strip_prefix("recovery/")
        && !rec_path.is_empty()
    {
        let encoded = utf8_percent_encode(rec_path, PATH_SEGMENT_ENCODE_SET).to_string();
        return Some(ResolvedResourceUri {
            method: Method::GET,
            v1_path: format!("/v1/vaults/{vid_enc}/recovery/files/{encoded}/versions"),
            mime_type: "application/json",
            is_binary: false,
            is_note_markdown: false,
            vault_id: Some(vault_id.to_owned()),
            required_scopes: vec![OAuthScope::RecoveryRead],
            auth_enabled_only: false,
        });
    }
    if let Some(note_rest) = sub.strip_prefix("note/")
        && !note_rest.is_empty()
    {
        for (suffix, colon) in [
            ("/properties", ":properties"),
            ("/backlinks", ":backlinks"),
            ("/outline", ":outline"),
        ] {
            if let Some(note_path) = note_rest.strip_suffix(suffix)
                && !note_path.is_empty()
            {
                let encoded = utf8_percent_encode(note_path, PATH_SEGMENT_ENCODE_SET).to_string();
                return Some(ResolvedResourceUri {
                    method: Method::GET,
                    v1_path: format!("/v1/vaults/{vid_enc}/notes/{encoded}{colon}"),
                    mime_type: "application/json",
                    is_binary: false,
                    is_note_markdown: false,
                    vault_id: Some(vault_id.to_owned()),
                    required_scopes: vec![OAuthScope::NotesRead],
                    auth_enabled_only: false,
                });
            }
        }
        let encoded = note_rest
            .split('/')
            .map(|seg| utf8_percent_encode(seg, PATH_SEGMENT_ENCODE_SET).to_string())
            .collect::<Vec<_>>()
            .join("/");
        return Some(ResolvedResourceUri {
            method: Method::GET,
            v1_path: format!("/v1/vaults/{vid_enc}/notes/{encoded}"),
            mime_type: "text/markdown",
            is_binary: false,
            is_note_markdown: true,
            vault_id: Some(vault_id.to_owned()),
            required_scopes: vec![OAuthScope::NotesRead],
            auth_enabled_only: false,
        });
    }

    None
}

fn render_prompt_placeholders(template: &str, args: &Map<String, Value>) -> String {
    let mut out = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        let Some(close) = after.find("}}") else {
            out.push_str("{{");
            rest = after;
            continue;
        };
        let expr = &after[..close];
        let (key, default_val) = match expr.split_once('|') {
            Some((k, d)) => (k.trim(), d.trim()),
            None => (expr.trim(), ""),
        };
        let replacement = args
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_val);
        out.push_str(replacement);
        rest = &after[close + 2..];
    }
    out.push_str(rest);
    out
}

async fn gather_prompt_live_context(
    state: &Arc<AppState>,
    ctx: &AuthContext,
    prompt_name: &str,
    vault_id: &str,
    args: &Map<String, Value>,
) -> Option<String> {
    let vid_enc = utf8_percent_encode(vault_id, PATH_SEGMENT_ENCODE_SET).to_string();
    let mut sections: Vec<String> = Vec::new();

    match prompt_name {
        "daily_briefing" => {
            if let Some(notes) =
                internal_get_json(state, ctx, &format!("/v1/vaults/{vid_enc}/notes?limit=15")).await
            {
                sections.push(format!("Recent vault notes:\n{notes}"));
            }
            if let Some(bm) =
                internal_get_json(state, ctx, &format!("/v1/vaults/{vid_enc}/bookmarks")).await
            {
                sections.push(format!("Vault bookmarks:\n{bm}"));
            }
        }
        "synthesize_topic" => {
            if let Some(topic) = args.get("topic").and_then(Value::as_str) {
                let q_enc = utf8_percent_encode(topic, PATH_SEGMENT_ENCODE_SET).to_string();
                if let Some(files) = internal_get_json(
                    state,
                    ctx,
                    &format!("/v1/vaults/{vid_enc}/search/files?q={q_enc}&limit=10"),
                )
                .await
                {
                    sections.push(format!("Candidate notes matching '{topic}':\n{files}"));
                }
            }
        }
        "audit_backlinks" => {
            if let Some(facets) =
                internal_get_json(state, ctx, &format!("/v1/vaults/{vid_enc}/graph/facets")).await
            {
                sections.push(format!("Vault graph facets:\n{facets}"));
            }
        }
        "apply_template" => {
            if let Some(templates) =
                internal_get_json(state, ctx, &format!("/v1/vaults/{vid_enc}/templates")).await
            {
                sections.push(format!("Available templates:\n{templates}"));
            }
        }
        "dataview_query_helper" => {
            let folder = args.get("folder").and_then(Value::as_str).unwrap_or("");
            let prefix_q = if folder.is_empty() {
                String::new()
            } else {
                format!(
                    "&prefix={}",
                    utf8_percent_encode(folder, PATH_SEGMENT_ENCODE_SET)
                )
            };
            if let Some(notes) = internal_get_json(
                state,
                ctx,
                &format!("/v1/vaults/{vid_enc}/notes?limit=10{prefix_q}"),
            )
            .await
            {
                sections.push(format!("Sample notes for Dataview schema:\n{notes}"));
            }
        }
        _ => {}
    }

    if sections.is_empty() {
        None
    } else {
        Some(format!(
            "Live vault context for '{vault_id}':\n\n{}",
            sections.join("\n\n")
        ))
    }
}

async fn resolve_completion_vault(
    state: &Arc<AppState>,
    ctx: &AuthContext,
    explicit: Option<&str>,
) -> Option<String> {
    if let Some(v) = explicit.filter(|s| !s.is_empty()) {
        return Some(v.to_owned());
    }
    if let Some(Value::Array(vaults)) = internal_get_json(state, ctx, "/v1/vaults").await {
        return vaults
            .first()
            .and_then(|v| v.get("id"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
    }
    None
}

// ============================================================================
// Internal `/v1/*` Router Dispatch Helpers
// ============================================================================

struct TicketCleanupGuard {
    state: Arc<AppState>,
    ticket: String,
}

impl Drop for TicketCleanupGuard {
    fn drop(&mut self) {
        self.state.auth.revoke_mcp_dispatch_ticket(&self.ticket);
    }
}

async fn dispatch_internal_v1(
    state: &Arc<AppState>,
    ctx: &AuthContext,
    mut req: Request<Body>,
) -> Result<(StatusCode, HeaderMap, Vec<u8>), String> {
    let _guard = if state.config.auth_mode != AuthMode::None {
        let ticket = state.auth.issue_mcp_dispatch_ticket(ctx.clone());
        let auth_val = axum::http::HeaderValue::from_str(&format!("Bearer {ticket}"))
            .map_err(|e| e.to_string())?;
        req.headers_mut().insert(header::AUTHORIZATION, auth_val);
        Some(TicketCleanupGuard {
            state: Arc::clone(state),
            ticket,
        })
    } else {
        None
    };

    let router = build_v1_router(Arc::clone(state));
    let response = router
        .oneshot(req)
        .await
        .map_err(|e| format!("oneshot router error: {e}"))?;
    let status = response.status();
    let headers = response.headers().clone();
    let max_bytes = (state
        .config
        .limits
        .max_attachment_bytes
        .max(state.config.limits.max_note_bytes) as usize)
        .saturating_add(2 * 1024 * 1024);
    let body = to_bytes(response.into_body(), max_bytes)
        .await
        .map_err(|e| format!("read internal response body: {e}"))?;
    Ok((status, headers, body.to_vec()))
}

async fn internal_get_json(state: &Arc<AppState>, ctx: &AuthContext, path: &str) -> Option<Value> {
    let req = Request::builder()
        .method(Method::GET)
        .uri(path)
        .body(Body::empty())
        .ok()?;
    let (status, _, bytes) = dispatch_internal_v1(state, ctx, req).await.ok()?;
    if !status.is_success() {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn parse_problem_or_fallback(status: StatusCode, body: &[u8]) -> ProblemDetails {
    if let Ok(p) = serde_json::from_slice::<ProblemDetails>(body) {
        return p;
    }
    let detail = String::from_utf8_lossy(body).trim().to_owned();
    let msg = if detail.is_empty() {
        format!("Upstream request failed with HTTP {}.", status.as_u16())
    } else {
        detail
    };
    match status {
        StatusCode::BAD_REQUEST => ProblemDetails::invalid_request(msg),
        StatusCode::UNAUTHORIZED => ProblemDetails::unauthorized(msg),
        StatusCode::FORBIDDEN => ProblemDetails::forbidden(msg),
        StatusCode::NOT_FOUND => ProblemDetails::not_found(msg),
        StatusCode::CONFLICT => ProblemDetails::conflict(msg),
        StatusCode::PAYLOAD_TOO_LARGE => ProblemDetails::payload_too_large(msg),
        StatusCode::UNPROCESSABLE_ENTITY => ProblemDetails::unprocessable_entity(msg),
        StatusCode::NOT_IMPLEMENTED => ProblemDetails::capability_unsupported(msg),
        _ => ProblemDetails::internal_error(msg),
    }
}
