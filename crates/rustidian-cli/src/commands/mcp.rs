//! `mcp` commands: `serve --stdio` (built directly on official `rmcp` stdio transport),
//! `tools`, and `resources`.
//!
//! - Against Mode 2 (Local Daemon) and Mode 3 (Remote Server): proxies MCP requests
//!   transparently over `HttpTransport` to `/mcp` (forwarding Bearer/PAT/OAuth tokens,
//!   `Mcp-Session-Id`, and `MCP-Protocol-Version`, and sending `DELETE /mcp` on EOF).
//! - Against Mode 1 (Local Embedded): serves a backend-blind `rmcp::ServerHandler`
//!   over `Box<dyn ServerClient>` + `Box<dyn VaultBackend>`.

#![allow(deprecated)]

use crate::{
    cli::McpCommand,
    context::{CliContext, parse_vault_path},
    error::{CliError, CliResult},
    output::{OutputFormat, print_json, print_ndjson_items, print_table, reject_raw},
};
use http::Method;
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, CompleteRequestParams,
        CompleteResult, ContentBlock, ErrorCode, GetPromptRequestParams, GetPromptResponse,
        GetPromptResult, Implementation, InitializeRequestParams, InitializeResult,
        ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult, ListToolsResult,
        PaginatedRequestParams, ProtocolVersion, ReadResourceRequestParams, ReadResourceResponse,
        ReadResourceResult, Resource, ResourceContents, ResourceTemplate, ServerCapabilities,
        ServerConfig as RmcpServerConfig, SetLevelRequestParams, SubscribeRequestParams, Tool,
        ToolAnnotations, UnsubscribeRequestParams,
    },
    serve_server,
    service::RequestContext,
};
use rustidian_client::{NoteListFilter, ServerClient, remote::http::HttpTransport};
use rustidian_protocol::{
    ConflictResolution, CreateNoteRequest, GraphOptionsDto, NotePatchRequest, Revision,
    SaveNoteRequest, VaultId,
};
use serde_json::{Map, Value, json};
use std::{
    borrow::Cow,
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::RwLock;

const SUPPORTED_VERSIONS: &[ProtocolVersion] = &[
    ProtocolVersion::V_2025_11_25,
    ProtocolVersion::V_2025_06_18,
    ProtocolVersion::V_2025_03_26,
];

pub async fn run(ctx: &CliContext, cmd: McpCommand) -> CliResult {
    match cmd {
        McpCommand::Serve {
            stdio: _,
            read_only,
            protocol_version,
        } => {
            let preferred_version = match protocol_version {
                Some(ref v) => Some(parse_protocol_version(v)?),
                None => None,
            };
            let conn = ctx.connect()?;
            if let Some(http) = conn.remote_http {
                let handler = RemoteMcpProxyHandler::new(
                    http,
                    read_only,
                    ctx.config.vault_selector.clone(),
                    preferred_version,
                );
                let session_handle = handler.session_ref();
                let running = serve_server(handler, rmcp::transport::io::stdio())
                    .await
                    .map_err(|e| CliError::internal(format!("rmcp stdio handshake failed: {e}")))?;
                let _ = running.waiting().await;
                session_handle.close_remote_session().await;
                Ok(())
            } else {
                let default_vid = conn.local_default_vault.clone();
                let handler = LocalMcpHandler::new(
                    Arc::from(conn.client),
                    default_vid,
                    read_only,
                    preferred_version,
                );
                let running = serve_server(handler, rmcp::transport::io::stdio())
                    .await
                    .map_err(|e| CliError::internal(format!("rmcp stdio handshake failed: {e}")))?;
                let _ = running.waiting().await;
                Ok(())
            }
        }
        McpCommand::Tools { domain, schemas } => {
            reject_raw(ctx.format(), "mcp tools")?;
            let conn = ctx.connect()?;
            let mut tools = if let Some(http) = conn.remote_http {
                let proxy = RemoteMcpProxyHandler::new(http, false, None, None);
                proxy
                    .ensure_initialized(None)
                    .await
                    .map_err(mcp_err_to_cli)?;
                let res = proxy.fetch_all_tools().await.map_err(mcp_err_to_cli)?;
                proxy.session_ref().close_remote_session().await;
                res
            } else {
                build_local_tools(false)
            };

            if let Some(ref dom) = domain {
                let prefix = format!("{}_", dom.to_ascii_lowercase());
                tools.retain(|t| t.name.starts_with(&prefix) || t.name.as_ref() == dom);
            }

            match ctx.format() {
                OutputFormat::Json => {
                    if schemas {
                        print_json(&json!({ "tools": tools }))
                    } else {
                        let compact: Vec<Value> = tools
                            .iter()
                            .map(|t| {
                                json!({
                                    "name": t.name,
                                    "description": t.description,
                                    "read_only": t.annotations.as_ref().and_then(|a| a.read_only_hint),
                                })
                            })
                            .collect();
                        print_json(&json!({ "tools": compact }))
                    }
                }
                OutputFormat::Ndjson => print_ndjson_items(&tools),
                OutputFormat::Text => {
                    let rows: Vec<Vec<String>> = tools
                        .iter()
                        .map(|t| {
                            let ro = t
                                .annotations
                                .as_ref()
                                .and_then(|a| a.read_only_hint)
                                .map_or("-", |b| if b { "read" } else { "write" });
                            vec![
                                t.name.to_string(),
                                ro.to_owned(),
                                t.description.as_deref().unwrap_or("").to_owned(),
                            ]
                        })
                        .collect();
                    print_table(&["NAME", "ACCESS", "DESCRIPTION"], &rows)
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        McpCommand::Resources { templates } => {
            reject_raw(ctx.format(), "mcp resources")?;
            let conn = ctx.connect()?;
            let (resources, res_templates) = if let Some(http) = conn.remote_http {
                let proxy = RemoteMcpProxyHandler::new(http, false, None, None);
                proxy
                    .ensure_initialized(None)
                    .await
                    .map_err(mcp_err_to_cli)?;
                let res = proxy.fetch_resources().await.map_err(mcp_err_to_cli)?;
                let tmpls = if templates {
                    proxy
                        .fetch_resource_templates()
                        .await
                        .map_err(mcp_err_to_cli)?
                } else {
                    Vec::new()
                };
                proxy.session_ref().close_remote_session().await;
                (res, tmpls)
            } else {
                (
                    build_local_resources(),
                    if templates {
                        build_local_resource_templates()
                    } else {
                        Vec::new()
                    },
                )
            };

            match ctx.format() {
                OutputFormat::Json => {
                    if templates {
                        print_json(&json!({
                            "resources": resources,
                            "resource_templates": res_templates,
                        }))
                    } else {
                        print_json(&json!({ "resources": resources }))
                    }
                }
                OutputFormat::Ndjson => {
                    print_ndjson_items(&resources)?;
                    if templates {
                        print_ndjson_items(&res_templates)?;
                    }
                    Ok(())
                }
                OutputFormat::Text => {
                    let rows: Vec<Vec<String>> = resources
                        .iter()
                        .map(|r| {
                            vec![
                                r.uri.clone(),
                                r.name.clone(),
                                r.mime_type.clone().unwrap_or_else(|| "-".into()),
                            ]
                        })
                        .collect();
                    if !rows.is_empty() {
                        print_table(&["URI", "NAME", "MIME"], &rows)?;
                    }
                    if templates && !res_templates.is_empty() {
                        let trows: Vec<Vec<String>> = res_templates
                            .iter()
                            .map(|t| {
                                vec![
                                    t.uri_template.clone(),
                                    t.name.clone(),
                                    t.mime_type.clone().unwrap_or_else(|| "-".into()),
                                ]
                            })
                            .collect();
                        print_table(&["URI_TEMPLATE", "NAME", "MIME"], &trows)?;
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

fn parse_protocol_version(raw: &str) -> CliResult<ProtocolVersion> {
    match raw.trim() {
        "2025-11-25" => Ok(ProtocolVersion::V_2025_11_25),
        "2025-06-18" => Ok(ProtocolVersion::V_2025_06_18),
        "2025-03-26" => Ok(ProtocolVersion::V_2025_03_26),
        other => Err(CliError::usage(format!(
            "Unsupported MCP protocol version '{other}'. Supported: 2025-11-25, 2025-06-18, 2025-03-26."
        ))),
    }
}

fn mcp_err_to_cli(err: McpError) -> CliError {
    if let Some(ref data) = err.data
        && let Ok(problem) =
            serde_json::from_value::<rustidian_protocol::ProblemDetails>(data.clone())
    {
        return CliError::from_problem(problem);
    }
    match err.code.0 {
        -32001 => CliError::unauthorized(err.message.to_string()),
        -32003 => CliError::forbidden(err.message.to_string()),
        -32602 => CliError::usage(err.message.to_string()),
        _ => CliError::internal(err.message.to_string()),
    }
}

// ============================================================================
// Remote Streamable HTTP `/mcp` Proxy (`rmcp::ServerHandler`)
// ============================================================================

#[derive(Clone)]
struct RemoteSessionHandle {
    http: HttpTransport,
    session_id: Arc<RwLock<Option<String>>>,
    protocol_version: Arc<RwLock<String>>,
}

impl RemoteSessionHandle {
    async fn close_remote_session(&self) {
        let sid = self.session_id.read().await.clone();
        let proto = self.protocol_version.read().await.clone();
        if let Some(sid) = sid {
            let headers = vec![
                ("Mcp-Session-Id".to_owned(), sid),
                ("MCP-Protocol-Version".to_owned(), proto),
            ];
            let _ = self
                .http
                .send_raw(Method::DELETE, "/mcp", &headers, None, None)
                .await;
        }
    }
}

struct RemoteMcpProxyHandler {
    http: HttpTransport,
    read_only: bool,
    pinned_vault: Option<String>,
    preferred_version: Option<ProtocolVersion>,
    session_id: Arc<RwLock<Option<String>>>,
    protocol_version: Arc<RwLock<String>>,
    next_id: AtomicU64,
    read_only_tools: RwLock<HashSet<String>>,
}

impl RemoteMcpProxyHandler {
    fn new(
        http: HttpTransport,
        read_only: bool,
        pinned_vault: Option<String>,
        preferred_version: Option<ProtocolVersion>,
    ) -> Self {
        let init_ver = preferred_version
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| ProtocolVersion::V_2025_11_25.to_string());
        Self {
            http,
            read_only,
            pinned_vault,
            preferred_version,
            session_id: Arc::new(RwLock::new(None)),
            protocol_version: Arc::new(RwLock::new(init_ver)),
            next_id: AtomicU64::new(1),
            read_only_tools: RwLock::new(HashSet::new()),
        }
    }

    fn session_ref(&self) -> RemoteSessionHandle {
        RemoteSessionHandle {
            http: self.http.clone(),
            session_id: Arc::clone(&self.session_id),
            protocol_version: Arc::clone(&self.protocol_version),
        }
    }

    async fn ensure_initialized(
        &self,
        client_params: Option<&InitializeRequestParams>,
    ) -> Result<InitializeResult, McpError> {
        let version_str = if let Some(ref pref) = self.preferred_version {
            pref.to_string()
        } else if let Some(p) = client_params {
            p.protocol_version.to_string()
        } else {
            ProtocolVersion::V_2025_11_25.to_string()
        };

        let init_params = match client_params {
            Some(p) => {
                let mut val = serde_json::to_value(p).unwrap_or_else(|_| json!({}));
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("protocolVersion".into(), Value::String(version_str.clone()));
                }
                val
            }
            None => json!({
                "protocolVersion": version_str,
                "capabilities": {},
                "clientInfo": {
                    "name": "rustidian-cli",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }),
        };

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": init_params,
        });
        let body = serde_json::to_vec(&payload)
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let headers = vec![(
            "Accept".to_owned(),
            "application/json, text/event-stream".to_owned(),
        )];
        let resp = self
            .http
            .send_raw(
                Method::POST,
                "/mcp",
                &headers,
                Some(body),
                Some("application/json"),
            )
            .await
            .map_err(client_err_to_mcp)?;

        if let Some(sid) = resp.header("mcp-session-id") {
            *self.session_id.write().await = Some(sid.to_owned());
        }

        let rpc = parse_mcp_http_payload(resp.header("content-type"), &resp.body)?;
        let result_val = extract_jsonrpc_result(rpc)?;
        let init_res: InitializeResult = serde_json::from_value(result_val).map_err(|e| {
            McpError::internal_error(format!("Invalid initialize result: {e}"), None)
        })?;
        *self.protocol_version.write().await = init_res.protocol_version.to_string();

        // Send notifications/initialized
        let notif = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        }))
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let mut nheaders = vec![
            (
                "Accept".to_owned(),
                "application/json, text/event-stream".to_owned(),
            ),
            (
                "MCP-Protocol-Version".to_owned(),
                init_res.protocol_version.to_string(),
            ),
        ];
        if let Some(ref sid) = *self.session_id.read().await {
            nheaders.push(("Mcp-Session-Id".to_owned(), sid.clone()));
        }
        let _ = self
            .http
            .send_raw(
                Method::POST,
                "/mcp",
                &nheaders,
                Some(notif),
                Some("application/json"),
            )
            .await;

        Ok(init_res)
    }

    async fn forward_rpc(&self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let body = serde_json::to_vec(&payload)
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let mut headers = vec![
            (
                "Accept".to_owned(),
                "application/json, text/event-stream".to_owned(),
            ),
            (
                "MCP-Protocol-Version".to_owned(),
                self.protocol_version.read().await.clone(),
            ),
        ];
        if let Some(ref sid) = *self.session_id.read().await {
            headers.push(("Mcp-Session-Id".to_owned(), sid.clone()));
        }
        let resp = self
            .http
            .send_raw(
                Method::POST,
                "/mcp",
                &headers,
                Some(body),
                Some("application/json"),
            )
            .await
            .map_err(client_err_to_mcp)?;
        let rpc = parse_mcp_http_payload(resp.header("content-type"), &resp.body)?;
        extract_jsonrpc_result(rpc)
    }

    async fn fetch_all_tools(&self) -> Result<Vec<Tool>, McpError> {
        let val = self.forward_rpc("tools/list", json!({})).await?;
        let res: ListToolsResult = serde_json::from_value(val)
            .map_err(|e| McpError::internal_error(format!("Decode tools/list: {e}"), None))?;
        Ok(res.tools)
    }

    async fn fetch_resources(&self) -> Result<Vec<Resource>, McpError> {
        let val = self.forward_rpc("resources/list", json!({})).await?;
        let res: ListResourcesResult = serde_json::from_value(val)
            .map_err(|e| McpError::internal_error(format!("Decode resources/list: {e}"), None))?;
        Ok(res.resources)
    }

    async fn fetch_resource_templates(&self) -> Result<Vec<ResourceTemplate>, McpError> {
        let val = self
            .forward_rpc("resources/templates/list", json!({}))
            .await?;
        let res: ListResourceTemplatesResult = serde_json::from_value(val).map_err(|e| {
            McpError::internal_error(format!("Decode resources/templates/list: {e}"), None)
        })?;
        Ok(res.resource_templates)
    }
}

impl ServerHandler for RemoteMcpProxyHandler {
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(SUPPORTED_VERSIONS)
    }

    fn get_info(&self) -> RmcpServerConfig {
        let caps = ServerCapabilities::builder()
            .enable_tools()
            .enable_resources()
            .enable_resources_subscribe()
            .enable_prompts()
            .enable_logging()
            .enable_completions()
            .build();
        RmcpServerConfig::new(caps)
            .with_protocol_version(ProtocolVersion::V_2025_11_25)
            .with_server_info(Implementation::new(
                "rustidian-cli-mcp-bridge",
                env!("CARGO_PKG_VERSION"),
            ))
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, McpError> {
        context.peer.set_peer_info(request.clone());
        self.ensure_initialized(Some(&request)).await
    }

    async fn ping(&self, _context: RequestContext<RoleServer>) -> Result<(), McpError> {
        let _ = self.forward_rpc("ping", json!({})).await?;
        Ok(())
    }

    async fn set_level(
        &self,
        request: SetLevelRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        let params = serde_json::to_value(&request).unwrap_or_else(|_| json!({}));
        let _ = self.forward_rpc("logging/setLevel", params).await?;
        Ok(())
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let params = request
            .map(|r| serde_json::to_value(r).unwrap_or_else(|_| json!({})))
            .unwrap_or_else(|| json!({}));
        let val = self.forward_rpc("tools/list", params).await?;
        let mut res: ListToolsResult = serde_json::from_value(val)
            .map_err(|e| McpError::internal_error(format!("Decode tools/list: {e}"), None))?;
        if self.read_only {
            res.tools.retain(|t| {
                t.annotations
                    .as_ref()
                    .and_then(|a| a.read_only_hint)
                    .unwrap_or(false)
            });
            let mut set = self.read_only_tools.write().await;
            set.clear();
            for t in &res.tools {
                set.insert(t.name.to_string());
            }
        }
        Ok(res)
    }

    async fn call_tool(
        &self,
        mut request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        if self.read_only {
            if self.read_only_tools.read().await.is_empty() {
                let tools = self.fetch_all_tools().await?;
                let mut set = self.read_only_tools.write().await;
                for t in tools {
                    if t.annotations
                        .as_ref()
                        .and_then(|a| a.read_only_hint)
                        .unwrap_or(false)
                    {
                        set.insert(t.name.to_string());
                    }
                }
            }
            if !self
                .read_only_tools
                .read()
                .await
                .contains(request.name.as_ref())
            {
                return Err(McpError::new(
                    ErrorCode(-32003),
                    format!(
                        "Tool '{}' is disabled because rustidian-cli mcp serve was started with --read-only.",
                        request.name
                    ),
                    None,
                ));
            }
        }
        if let Some(ref pinned) = self.pinned_vault {
            let args = request.arguments.get_or_insert_with(Map::new);
            args.entry("vault_id".to_owned())
                .or_insert_with(|| Value::String(pinned.clone()));
        }
        let params = serde_json::to_value(&request)
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let val = self.forward_rpc("tools/call", params).await?;
        let result: CallToolResult = serde_json::from_value(val)
            .map_err(|e| McpError::internal_error(format!("Decode tools/call: {e}"), None))?;
        Ok(CallToolResponse::Complete(result))
    }

    async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let params = request
            .map(|r| serde_json::to_value(r).unwrap_or_else(|_| json!({})))
            .unwrap_or_else(|| json!({}));
        let val = self.forward_rpc("resources/list", params).await?;
        serde_json::from_value(val)
            .map_err(|e| McpError::internal_error(format!("Decode resources/list: {e}"), None))
    }

    async fn list_resource_templates(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        let params = request
            .map(|r| serde_json::to_value(r).unwrap_or_else(|_| json!({})))
            .unwrap_or_else(|| json!({}));
        let val = self.forward_rpc("resources/templates/list", params).await?;
        serde_json::from_value(val).map_err(|e| {
            McpError::internal_error(format!("Decode resources/templates/list: {e}"), None)
        })
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let params = serde_json::to_value(&request).unwrap_or_else(|_| json!({}));
        let val = self.forward_rpc("resources/read", params).await?;
        let result: ReadResourceResult = serde_json::from_value(val)
            .map_err(|e| McpError::internal_error(format!("Decode resources/read: {e}"), None))?;
        Ok(ReadResourceResponse::Complete(result))
    }

    async fn subscribe(
        &self,
        request: SubscribeRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        let params = serde_json::to_value(&request).unwrap_or_else(|_| json!({}));
        let _ = self.forward_rpc("resources/subscribe", params).await?;
        Ok(())
    }

    async fn unsubscribe(
        &self,
        request: UnsubscribeRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        let params = serde_json::to_value(&request).unwrap_or_else(|_| json!({}));
        let _ = self.forward_rpc("resources/unsubscribe", params).await?;
        Ok(())
    }

    async fn list_prompts(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, McpError> {
        let params = request
            .map(|r| serde_json::to_value(r).unwrap_or_else(|_| json!({})))
            .unwrap_or_else(|| json!({}));
        let val = self.forward_rpc("prompts/list", params).await?;
        serde_json::from_value(val)
            .map_err(|e| McpError::internal_error(format!("Decode prompts/list: {e}"), None))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, McpError> {
        let params = serde_json::to_value(&request).unwrap_or_else(|_| json!({}));
        let val = self.forward_rpc("prompts/get", params).await?;
        let result: GetPromptResult = serde_json::from_value(val)
            .map_err(|e| McpError::internal_error(format!("Decode prompts/get: {e}"), None))?;
        Ok(GetPromptResponse::Complete(result))
    }

    async fn complete(
        &self,
        request: CompleteRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CompleteResult, McpError> {
        let params = serde_json::to_value(&request).unwrap_or_else(|_| json!({}));
        let val = self.forward_rpc("completion/complete", params).await?;
        serde_json::from_value(val)
            .map_err(|e| McpError::internal_error(format!("Decode completion/complete: {e}"), None))
    }
}

fn parse_mcp_http_payload(content_type: Option<&str>, body: &[u8]) -> Result<Value, McpError> {
    let ct = content_type.unwrap_or("").to_ascii_lowercase();
    let text = String::from_utf8_lossy(body);
    if ct.contains("text/event-stream") {
        let mut last_json: Option<Value> = None;
        for line in text.lines() {
            if let Some(data) = line.strip_prefix("data:") {
                let trimmed = data.trim();
                if !trimmed.is_empty()
                    && let Ok(v) = serde_json::from_str::<Value>(trimmed)
                {
                    last_json = Some(v);
                }
            }
        }
        last_json.ok_or_else(|| {
            McpError::internal_error(
                "Remote /mcp SSE response contained no JSON-RPC frame.",
                None,
            )
        })
    } else {
        serde_json::from_slice(body)
            .map_err(|e| McpError::internal_error(format!("Invalid remote /mcp JSON: {e}"), None))
    }
}

fn extract_jsonrpc_result(rpc: Value) -> Result<Value, McpError> {
    if let Some(err) = rpc.get("error") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32603) as i32;
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Remote MCP error")
            .to_owned();
        let data = err.get("data").cloned();
        return Err(McpError::new(ErrorCode(code), msg, data));
    }
    Ok(rpc.get("result").cloned().unwrap_or(Value::Null))
}

fn client_err_to_mcp(err: rustidian_client::ClientError) -> McpError {
    if let Some(p) = err.problem() {
        let code = match p.status {
            401 => ErrorCode(-32001),
            403 => ErrorCode(-32003),
            400 | 422 => ErrorCode(-32602),
            _ => ErrorCode(-32603),
        };
        return McpError::new(
            code,
            p.detail.clone().unwrap_or_else(|| p.title.clone()),
            serde_json::to_value(p).ok(),
        );
    }
    McpError::internal_error(err.to_string(), None)
}

// ============================================================================
// Mode 1 Local Embedded `rmcp::ServerHandler` (Backend-Blind via ServerClient)
// ============================================================================

struct LocalMcpHandler {
    client: Arc<dyn ServerClient>,
    default_vault: Option<VaultId>,
    read_only: bool,
    preferred_version: Option<ProtocolVersion>,
}

impl LocalMcpHandler {
    fn new(
        client: Arc<dyn ServerClient>,
        default_vault: Option<VaultId>,
        read_only: bool,
        preferred_version: Option<ProtocolVersion>,
    ) -> Self {
        Self {
            client,
            default_vault,
            read_only,
            preferred_version,
        }
    }

    async fn resolve_vault(&self, args: &Map<String, Value>) -> Result<VaultId, McpError> {
        if let Some(vid) = args.get("vault_id").and_then(Value::as_str) {
            return VaultId::validated(vid)
                .map_err(|e| McpError::invalid_params(e.to_owned(), None));
        }
        if let Some(ref vid) = self.default_vault {
            return Ok(vid.clone());
        }
        let vaults = self.client.list_vaults().await.map_err(client_err_to_mcp)?;
        vaults
            .into_iter()
            .next()
            .map(|v| v.id)
            .ok_or_else(|| McpError::invalid_params("No vault available.", None))
    }
}

impl ServerHandler for LocalMcpHandler {
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(SUPPORTED_VERSIONS)
    }

    fn get_info(&self) -> RmcpServerConfig {
        let caps = ServerCapabilities::builder()
            .enable_tools()
            .enable_resources()
            .build();
        RmcpServerConfig::new(caps)
            .with_protocol_version(
                self.preferred_version
                    .clone()
                    .unwrap_or(ProtocolVersion::V_2025_11_25),
            )
            .with_server_info(Implementation::new(
                "rustidian-cli-local-mcp",
                env!("CARGO_PKG_VERSION"),
            ))
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, McpError> {
        context.peer.set_peer_info(request.clone());
        let mut info = self.get_info();
        if self.preferred_version.is_none()
            && SUPPORTED_VERSIONS.contains(&request.protocol_version)
        {
            info.protocol_version = request.protocol_version;
        }
        Ok(info)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(build_local_tools(
            self.read_only,
        )))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let name = request.name.as_ref();
        let args = request.arguments.unwrap_or_default();

        let is_write = matches!(
            name,
            "note_write"
                | "note_create"
                | "note_patch"
                | "note_property_set"
                | "note_property_remove"
        );
        if self.read_only && is_write {
            return Err(McpError::new(
                ErrorCode(-32003),
                format!("Tool '{name}' is disabled in --read-only mode."),
                None,
            ));
        }

        let value: Value = match name {
            "server_capabilities" => serde_json::to_value(
                self.client
                    .capabilities()
                    .await
                    .map_err(client_err_to_mcp)?,
            )
            .unwrap_or(Value::Null),
            "vault_list" => {
                let items = self.client.list_vaults().await.map_err(client_err_to_mcp)?;
                json!({ "items": items })
            }
            "vault_status" => {
                let vid = self.resolve_vault(&args).await?;
                let backend = self
                    .client
                    .open_vault(&vid)
                    .await
                    .map_err(client_err_to_mcp)?;
                serde_json::to_value(backend.vault_status().await.map_err(client_err_to_mcp)?)
                    .unwrap_or(Value::Null)
            }
            "vault_tree" => {
                let vid = self.resolve_vault(&args).await?;
                let backend = self
                    .client
                    .open_vault(&vid)
                    .await
                    .map_err(client_err_to_mcp)?;
                serde_json::to_value(backend.vault_tree().await.map_err(client_err_to_mcp)?)
                    .unwrap_or(Value::Null)
            }
            "note_list" => {
                let vid = self.resolve_vault(&args).await?;
                let backend = self
                    .client
                    .open_vault(&vid)
                    .await
                    .map_err(client_err_to_mcp)?;
                let page = backend
                    .list_notes(NoteListFilter::default())
                    .await
                    .map_err(client_err_to_mcp)?;
                serde_json::to_value(page).unwrap_or(Value::Null)
            }
            "note_read" => {
                let vid = self.resolve_vault(&args).await?;
                let path_s = args
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| McpError::invalid_params("Missing 'path'.", None))?;
                let vp = parse_vault_path(path_s)
                    .map_err(|e| McpError::invalid_params(e.to_string(), None))?;
                let backend = self
                    .client
                    .open_vault(&vid)
                    .await
                    .map_err(client_err_to_mcp)?;
                let doc = backend.read_note(&vp).await.map_err(client_err_to_mcp)?;
                serde_json::to_value(doc).unwrap_or(Value::Null)
            }
            "note_write" => {
                let vid = self.resolve_vault(&args).await?;
                let path_s = args
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| McpError::invalid_params("Missing 'path'.", None))?;
                let content = args
                    .get("content")
                    .and_then(Value::as_str)
                    .ok_or_else(|| McpError::invalid_params("Missing 'content'.", None))?;
                let vp = parse_vault_path(path_s)
                    .map_err(|e| McpError::invalid_params(e.to_string(), None))?;
                let expected = args
                    .get("expected_revision")
                    .and_then(Value::as_str)
                    .map(Revision::from_etag);
                let backend = self
                    .client
                    .open_vault(&vid)
                    .await
                    .map_err(client_err_to_mcp)?;
                let res = backend
                    .save_note(SaveNoteRequest {
                        path: Some(vp),
                        content: content.to_owned(),
                        expected_revision: expected,
                        on_conflict: ConflictResolution::Fail,
                        mutation_id: None,
                        lock_id: None,
                    })
                    .await
                    .map_err(client_err_to_mcp)?;
                serde_json::to_value(res).unwrap_or(Value::Null)
            }
            "note_create" => {
                let vid = self.resolve_vault(&args).await?;
                let path = match args.get("path").and_then(Value::as_str) {
                    Some(p) => Some(
                        parse_vault_path(p)
                            .map_err(|e| McpError::invalid_params(e.to_string(), None))?,
                    ),
                    None => None,
                };
                let content = args
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let backend = self
                    .client
                    .open_vault(&vid)
                    .await
                    .map_err(client_err_to_mcp)?;
                let doc = backend
                    .create_note(CreateNoteRequest {
                        path,
                        folder: None,
                        content,
                        on_conflict: ConflictResolution::Fail,
                    })
                    .await
                    .map_err(client_err_to_mcp)?;
                serde_json::to_value(doc).unwrap_or(Value::Null)
            }
            "note_patch" => {
                let vid = self.resolve_vault(&args).await?;
                let req: NotePatchRequest =
                    serde_json::from_value(Value::Object(args)).map_err(|e| {
                        McpError::invalid_params(format!("Invalid patch args: {e}"), None)
                    })?;
                let backend = self
                    .client
                    .open_vault(&vid)
                    .await
                    .map_err(client_err_to_mcp)?;
                let resp = backend.patch_note(req).await.map_err(client_err_to_mcp)?;
                serde_json::to_value(resp).unwrap_or(Value::Null)
            }
            "search_query" => {
                let vid = self.resolve_vault(&args).await?;
                let query = args
                    .get("query")
                    .and_then(Value::as_str)
                    .ok_or_else(|| McpError::invalid_params("Missing 'query'.", None))?;
                let backend = self
                    .client
                    .open_vault(&vid)
                    .await
                    .map_err(client_err_to_mcp)?;
                let res = backend
                    .run_query(query, None, None)
                    .await
                    .map_err(client_err_to_mcp)?;
                serde_json::to_value(res).unwrap_or(Value::Null)
            }
            "graph_global" => {
                let vid = self.resolve_vault(&args).await?;
                let backend = self
                    .client
                    .open_vault(&vid)
                    .await
                    .map_err(client_err_to_mcp)?;
                let g = backend
                    .graph_global(&GraphOptionsDto::default())
                    .await
                    .map_err(client_err_to_mcp)?;
                serde_json::to_value(g).unwrap_or(Value::Null)
            }
            _ => {
                return Err(McpError::invalid_params(
                    format!("Unknown local MCP tool '{name}'."),
                    None,
                ));
            }
        };

        let text = serde_json::to_string_pretty(&value).unwrap_or_default();
        let mut res = CallToolResult::success(vec![ContentBlock::text(text)]);
        res.structured_content = Some(value);
        Ok(CallToolResponse::Complete(res))
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        Ok(ListResourcesResult::with_all_items(build_local_resources()))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        Ok(ListResourceTemplatesResult::with_all_items(
            build_local_resource_templates(),
        ))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let uri = request.uri.as_str();
        if uri == "rustidian://vaults" {
            let vaults = self.client.list_vaults().await.map_err(client_err_to_mcp)?;
            let text = serde_json::to_string_pretty(&vaults).unwrap_or_default();
            return Ok(ReadResourceResponse::Complete(ReadResourceResult::new(
                vec![ResourceContents::text(text, uri).with_mime_type("application/json")],
            )));
        }
        if let Some(rest) = uri.strip_prefix("rustidian://vault/")
            && let Some((vid_str, tail)) = rest.split_once('/')
        {
            let vid = VaultId::validated(vid_str)
                .map_err(|e| McpError::invalid_params(e.to_owned(), None))?;
            let backend = self
                .client
                .open_vault(&vid)
                .await
                .map_err(client_err_to_mcp)?;
            if tail == "tree" {
                let tree = backend.vault_tree().await.map_err(client_err_to_mcp)?;
                let text = serde_json::to_string_pretty(&tree).unwrap_or_default();
                return Ok(ReadResourceResponse::Complete(ReadResourceResult::new(
                    vec![ResourceContents::text(text, uri).with_mime_type("application/json")],
                )));
            }
            if let Some(note_path) = tail.strip_prefix("note/") {
                let vp = parse_vault_path(note_path)
                    .map_err(|e| McpError::invalid_params(e.to_string(), None))?;
                let doc = backend.read_note(&vp).await.map_err(client_err_to_mcp)?;
                return Ok(ReadResourceResponse::Complete(ReadResourceResult::new(
                    vec![ResourceContents::text(doc.content, uri).with_mime_type("text/markdown")],
                )));
            }
        }
        Err(McpError::resource_not_found(
            format!("Unknown resource URI '{uri}'."),
            None,
        ))
    }
}

fn make_tool(
    name: &'static str,
    description: &'static str,
    read_only: bool,
    schema: Value,
) -> Tool {
    let schema_map = schema.as_object().cloned().unwrap_or_default();
    let ann = ToolAnnotations::new()
        .read_only(read_only)
        .destructive(!read_only)
        .idempotent(read_only);
    Tool::new(name, description, Arc::new(schema_map)).with_annotations(ann)
}

fn build_local_tools(read_only: bool) -> Vec<Tool> {
    let mut tools = vec![
        make_tool(
            "server_capabilities",
            "Return backend version, capabilities, and limits",
            true,
            json!({ "type": "object", "properties": {} }),
        ),
        make_tool(
            "vault_list",
            "List accessible vaults",
            true,
            json!({ "type": "object", "properties": {} }),
        ),
        make_tool(
            "vault_status",
            "Return vault index status",
            true,
            json!({ "type": "object", "properties": { "vault_id": { "type": "string" } } }),
        ),
        make_tool(
            "vault_tree",
            "Return full vault file/folder hierarchy",
            true,
            json!({ "type": "object", "properties": { "vault_id": { "type": "string" } } }),
        ),
        make_tool(
            "note_list",
            "List notes in the vault",
            true,
            json!({ "type": "object", "properties": { "vault_id": { "type": "string" } } }),
        ),
        make_tool(
            "note_read",
            "Read a note's exact UTF-8 Markdown bytes and metadata",
            true,
            json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "vault_id": { "type": "string" },
                    "path": { "type": "string" }
                }
            }),
        ),
        make_tool(
            "search_query",
            "Run Rustidian full-text search query",
            true,
            json!({
                "type": "object",
                "required": ["query"],
                "properties": {
                    "vault_id": { "type": "string" },
                    "query": { "type": "string" }
                }
            }),
        ),
        make_tool(
            "graph_global",
            "Compute global vault knowledge graph",
            true,
            json!({ "type": "object", "properties": { "vault_id": { "type": "string" } } }),
        ),
    ];

    if !read_only {
        tools.push(make_tool(
            "note_create",
            "Create a new Markdown note atomically",
            false,
            json!({
                "type": "object",
                "properties": {
                    "vault_id": { "type": "string" },
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                }
            }),
        ));
        tools.push(make_tool(
            "note_write",
            "Write exact UTF-8 note bytes atomically with CAS",
            false,
            json!({
                "type": "object",
                "required": ["path", "content"],
                "properties": {
                    "vault_id": { "type": "string" },
                    "path": { "type": "string" },
                    "content": { "type": "string" },
                    "expected_revision": { "type": "string" }
                }
            }),
        ));
        tools.push(make_tool(
            "note_patch",
            "Apply surgical byte-range edits to a note",
            false,
            json!({
                "type": "object",
                "required": ["path", "base_revision"],
                "properties": {
                    "vault_id": { "type": "string" },
                    "path": { "type": "string" },
                    "base_revision": { "type": "string" },
                    "edits": { "type": "array" },
                    "three_way_text": { "type": "string" }
                }
            }),
        ));
    }

    tools
}

fn build_local_resources() -> Vec<Resource> {
    vec![
        Resource::new("rustidian://vaults", "Accessible Vaults").with_mime_type("application/json"),
    ]
}

fn build_local_resource_templates() -> Vec<ResourceTemplate> {
    vec![
        ResourceTemplate::new("rustidian://vault/{vault_id}/tree", "Vault Tree")
            .with_mime_type("application/json"),
        ResourceTemplate::new("rustidian://vault/{vault_id}/note/{path}", "Vault Note")
            .with_mime_type("text/markdown"),
    ]
}
