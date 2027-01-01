//! Embedded canonical MCP contract catalog loaded once from `docs/specs/api/mcp-contract.json`,
//! converting directly into official `rmcp::model` types with zero manual schema drift.

use crate::auth::AuthContext;
use crate::mcp::supports_structured_content;
use rmcp::model::{
    Annotations, JsonObject, Prompt, PromptArgument, ProtocolVersion, Resource, ResourceTemplate,
    Role, Tool, ToolAnnotations,
};
use rustidian_protocol::{AuthMode, OAuthScope};
use serde::Deserialize;
use std::{
    borrow::Cow,
    collections::HashMap,
    str::FromStr,
    sync::{Arc, OnceLock},
};

const CONTRACT_JSON: &str = include_str!("../../../../docs/specs/api/mcp-contract.json");

static CATALOG: OnceLock<McpCatalog> = OnceLock::new();

/// Returns the singleton parsed MCP catalog.
#[must_use]
pub fn catalog() -> &'static McpCatalog {
    CATALOG.get_or_init(|| {
        McpCatalog::from_json(CONTRACT_JSON)
            .expect("embedded docs/specs/api/mcp-contract.json must be valid")
    })
}

/// Dynamic visibility tier for MCP tools and static resources.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolVisibility {
    #[default]
    Always,
    AuthEnabledOnly,
    AuthAndAdminOnly,
}

/// 1:1 mapping from an MCP tool or resource to an internal `/v1/*` HTTP route.
#[derive(Clone, Debug, Deserialize)]
pub struct HttpMapping {
    pub method: String,
    pub path: String,
    pub operation_id: String,
}

/// Canonical server info embedded in the contract.
#[derive(Clone, Debug, Deserialize)]
pub struct ServerInfoDef {
    pub name: String,
    pub title: String,
    pub version: String,
    pub description: String,
    #[serde(rename = "websiteUrl")]
    pub website_url: String,
}

/// Definition of a single MCP tool (120 total).
#[derive(Clone, Debug)]
pub struct ToolDef {
    pub name: String,
    pub title: Option<String>,
    pub description: String,
    pub domain: String,
    pub http_mapping: HttpMapping,
    pub visibility: ToolVisibility,
    pub required_scopes: Vec<OAuthScope>,
    pub required_vault_permission: Option<String>,
    pub required_role: Option<String>,
    pub annotations: Option<ToolAnnotations>,
    pub input_schema: Arc<JsonObject>,
    pub output_schema: Option<Arc<JsonObject>>,
}

impl ToolDef {
    /// Dynamic `tools/list` visibility check per `AUTH_AND_MCP.md` §5 and `mcp-contract.json`.
    #[must_use]
    pub fn is_visible_to(&self, auth_mode: AuthMode, ctx: &AuthContext) -> bool {
        match self.visibility {
            ToolVisibility::Always => true,
            ToolVisibility::AuthEnabledOnly => auth_mode != AuthMode::None,
            ToolVisibility::AuthAndAdminOnly => {
                auth_mode != AuthMode::None
                    && ctx.role.is_admin()
                    && self.required_scopes.iter().all(|s| ctx.has_scope(*s))
            }
        }
    }

    /// Converts this catalog definition into an official `rmcp::model::Tool`,
    /// honoring `2025-03-26` downgrade rules (omitting `outputSchema` and `title`).
    #[must_use]
    pub fn to_rmcp_tool(&self, protocol_version: Option<&ProtocolVersion>) -> Tool {
        let mut tool = Tool::new(
            Cow::Owned(self.name.clone()),
            Cow::Owned(self.description.clone()),
            Arc::clone(&self.input_schema),
        );
        if supports_structured_content(protocol_version) {
            tool.title = self.title.clone();
            tool.output_schema = self.output_schema.clone();
        }
        tool.annotations = self.annotations.clone();
        tool
    }
}

/// Static MCP resource definition (5 total).
#[derive(Clone, Debug)]
pub struct StaticResourceDef {
    pub uri: String,
    pub name: String,
    pub title: Option<String>,
    pub description: String,
    pub mime_type: String,
    pub http_mapping: HttpMapping,
    pub required_scopes: Vec<OAuthScope>,
    pub visibility: ToolVisibility,
    pub subscribable: bool,
    pub annotations: Option<Annotations>,
}

impl StaticResourceDef {
    #[must_use]
    pub fn is_visible_to(&self, auth_mode: AuthMode, ctx: &AuthContext) -> bool {
        if self.visibility == ToolVisibility::AuthEnabledOnly && auth_mode == AuthMode::None {
            return false;
        }
        if self.visibility == ToolVisibility::AuthAndAdminOnly
            && (auth_mode == AuthMode::None || !ctx.role.is_admin())
        {
            return false;
        }
        if auth_mode != AuthMode::None {
            return self.required_scopes.iter().all(|s| ctx.has_scope(*s));
        }
        true
    }

    #[must_use]
    pub fn to_rmcp_resource(&self, protocol_version: Option<&ProtocolVersion>) -> Resource {
        let mut res = Resource::new(self.uri.clone(), self.name.clone())
            .with_description(self.description.clone())
            .with_mime_type(self.mime_type.clone());
        if supports_structured_content(protocol_version)
            && let Some(ref title) = self.title
        {
            res = res.with_title(title.clone());
        }
        if let Some(ref ann) = self.annotations {
            res = res.with_annotations(ann.clone());
        }
        res
    }
}

/// Parameterized MCP resource template definition (14 total).
#[derive(Clone, Debug)]
pub struct ResourceTemplateDef {
    pub uri_template: String,
    pub name: String,
    pub title: Option<String>,
    pub description: String,
    pub mime_type: String,
    pub dynamic_mime_type: bool,
    pub content_encoding: Option<String>,
    pub http_mapping: HttpMapping,
    pub required_scopes: Vec<OAuthScope>,
    pub required_vault_permission: Option<String>,
    pub subscribable: bool,
}

impl ResourceTemplateDef {
    #[must_use]
    pub fn to_rmcp_template(&self, protocol_version: Option<&ProtocolVersion>) -> ResourceTemplate {
        let mut tmpl = ResourceTemplate::new(self.uri_template.clone(), self.name.clone())
            .with_description(self.description.clone())
            .with_mime_type(self.mime_type.clone());
        if supports_structured_content(protocol_version)
            && let Some(ref title) = self.title
        {
            tmpl = tmpl.with_title(title.clone());
        }
        tmpl
    }
}

/// MCP prompt argument definition.
#[derive(Clone, Debug, Deserialize)]
pub struct PromptArgDef {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub required: bool,
}

/// MCP prompt message template entry.
#[derive(Clone, Debug, Deserialize)]
pub struct PromptMessageTemplate {
    pub role: String,
    pub content: PromptTextContent,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PromptTextContent {
    #[serde(rename = "type")]
    pub kind: String,
    pub text: String,
}

/// MCP prompt definition (5 total).
#[derive(Clone, Debug)]
pub struct PromptDef {
    pub name: String,
    pub title: Option<String>,
    pub description: String,
    pub required_scopes: Vec<OAuthScope>,
    pub arguments: Vec<PromptArgDef>,
    pub workflow_tools: Vec<String>,
    pub embedded_resources: Vec<String>,
    pub message_template: Vec<PromptMessageTemplate>,
}

impl PromptDef {
    #[must_use]
    pub fn to_rmcp_prompt(&self, protocol_version: Option<&ProtocolVersion>) -> Prompt {
        let args: Vec<PromptArgument> = self
            .arguments
            .iter()
            .map(|a| {
                PromptArgument::new(a.name.clone())
                    .with_description(a.description.clone())
                    .with_required(a.required)
            })
            .collect();
        let mut p = Prompt::new(
            self.name.clone(),
            Some(self.description.clone()),
            Some(args),
        );
        if supports_structured_content(protocol_version)
            && let Some(ref title) = self.title
        {
            p = p.with_title(title.clone());
        }
        p
    }
}

/// Notification rule in a server-event mapping.
#[derive(Clone, Debug, Deserialize)]
pub struct McpNotificationRule {
    pub method: String,
    #[serde(default)]
    pub affected_uris: Vec<String>,
    #[serde(default)]
    pub condition: Option<String>,
}

/// One of the 23 canonical server-event -> MCP notification mappings.
#[derive(Clone, Debug, Deserialize)]
pub struct EventMappingDef {
    pub server_event: String,
    #[serde(default)]
    pub payload_fields: Vec<String>,
    #[serde(default)]
    pub mcp_notifications: Vec<McpNotificationRule>,
}

/// Complete parsed MCP contract catalog.
pub struct McpCatalog {
    pub contract_version: String,
    pub mcp_protocol_versions: Vec<String>,
    pub server_info: ServerInfoDef,
    pub tools: Vec<ToolDef>,
    tools_by_name: HashMap<String, usize>,
    pub static_resources: Vec<StaticResourceDef>,
    pub resource_templates: Vec<ResourceTemplateDef>,
    pub prompts: Vec<PromptDef>,
    prompts_by_name: HashMap<String, usize>,
    pub event_mappings: Vec<EventMappingDef>,
}

impl McpCatalog {
    pub fn from_json(raw: &str) -> Result<Self, String> {
        let parsed: RawContract =
            serde_json::from_str(raw).map_err(|e| format!("parse mcp-contract.json: {e}"))?;

        let mut tools = Vec::with_capacity(parsed.tools.len());
        let mut tools_by_name = HashMap::with_capacity(parsed.tools.len());
        for t in parsed.tools {
            // Security invariant: `/v1/me/password` MUST never be exposed as an MCP tool.
            if t.http_mapping.path == "/v1/me/password" {
                return Err(format!(
                    "security violation: tool '{}' maps to /v1/me/password",
                    t.name
                ));
            }
            let scopes = parse_scopes(&t.required_scopes)?;
            let input_schema = match t.input_schema {
                serde_json::Value::Object(map) => Arc::new(map),
                _ => Arc::new(JsonObject::new()),
            };
            let output_schema = match t.output_schema {
                Some(serde_json::Value::Object(map)) => Some(Arc::new(map)),
                _ => None,
            };
            let annotations = t
                .annotations
                .and_then(|v| serde_json::from_value::<ToolAnnotations>(v).ok());

            let idx = tools.len();
            tools_by_name.insert(t.name.clone(), idx);
            tools.push(ToolDef {
                name: t.name,
                title: t.title,
                description: t.description,
                domain: t.domain.unwrap_or_default(),
                http_mapping: t.http_mapping,
                visibility: t.visibility,
                required_scopes: scopes,
                required_vault_permission: t.required_vault_permission,
                required_role: t.required_role,
                annotations,
                input_schema,
                output_schema,
            });
        }

        let mut static_resources = Vec::with_capacity(parsed.resources.r#static.len());
        for r in parsed.resources.r#static {
            let annotations = r.annotations.map(parse_resource_annotations);
            static_resources.push(StaticResourceDef {
                uri: r.uri,
                name: r.name,
                title: r.title,
                description: r.description,
                mime_type: r.mime_type,
                http_mapping: r.http_mapping,
                required_scopes: parse_scopes(&r.required_scopes)?,
                visibility: r.visibility,
                subscribable: r.subscribable,
                annotations,
            });
        }

        let mut resource_templates = Vec::with_capacity(parsed.resources.templates.len());
        for r in parsed.resources.templates {
            resource_templates.push(ResourceTemplateDef {
                uri_template: r.uri_template,
                name: r.name,
                title: r.title,
                description: r.description,
                mime_type: r.mime_type,
                dynamic_mime_type: r.dynamic_mime_type,
                content_encoding: r.content_encoding,
                http_mapping: r.http_mapping,
                required_scopes: parse_scopes(&r.required_scopes)?,
                required_vault_permission: r.required_vault_permission,
                subscribable: r.subscribable,
            });
        }

        let mut prompts = Vec::with_capacity(parsed.prompts.len());
        let mut prompts_by_name = HashMap::with_capacity(parsed.prompts.len());
        for p in parsed.prompts {
            let idx = prompts.len();
            prompts_by_name.insert(p.name.clone(), idx);
            prompts.push(PromptDef {
                name: p.name,
                title: p.title,
                description: p.description,
                required_scopes: parse_scopes(&p.required_scopes)?,
                arguments: p.arguments,
                workflow_tools: p.workflow_tools,
                embedded_resources: p.embedded_resources,
                message_template: p.message_template,
            });
        }

        Ok(Self {
            contract_version: parsed.contract_version,
            mcp_protocol_versions: parsed.mcp_protocol_versions,
            server_info: parsed.server_info,
            tools,
            tools_by_name,
            static_resources,
            resource_templates,
            prompts,
            prompts_by_name,
            event_mappings: parsed.subscriptions_and_notifications.server_event_mappings,
        })
    }

    #[must_use]
    pub fn tool(&self, name: &str) -> Option<&ToolDef> {
        self.tools_by_name.get(name).map(|&idx| &self.tools[idx])
    }

    #[must_use]
    pub fn prompt(&self, name: &str) -> Option<&PromptDef> {
        self.prompts_by_name
            .get(name)
            .map(|&idx| &self.prompts[idx])
    }

    #[must_use]
    pub fn static_resource(&self, uri: &str) -> Option<&StaticResourceDef> {
        self.static_resources.iter().find(|r| r.uri == uri)
    }
}

fn parse_resource_annotations(val: serde_json::Value) -> Annotations {
    let mut ann = Annotations::default();
    if let Some(arr) = val.get("audience").and_then(serde_json::Value::as_array) {
        let roles: Vec<Role> = arr
            .iter()
            .filter_map(serde_json::Value::as_str)
            .filter_map(|s| match s {
                "user" => Some(Role::User),
                "assistant" => Some(Role::Assistant),
                _ => None,
            })
            .collect();
        if !roles.is_empty() {
            ann = ann.with_audience(roles);
        }
    }
    if let Some(prio) = val.get("priority").and_then(serde_json::Value::as_f64) {
        ann = ann.with_priority(prio as f32);
    }
    ann
}

fn parse_scopes(raw: &[String]) -> Result<Vec<OAuthScope>, String> {
    raw.iter()
        .map(|s| OAuthScope::from_str(s).map_err(|_| format!("unknown OAuthScope '{s}'")))
        .collect()
}

#[derive(Deserialize)]
struct RawContract {
    contract_version: String,
    mcp_protocol_versions: Vec<String>,
    server_info: ServerInfoDef,
    tools: Vec<RawToolDef>,
    resources: RawResourcesSection,
    prompts: Vec<RawPromptDef>,
    subscriptions_and_notifications: RawSubscriptionsSection,
}

#[derive(Deserialize)]
struct RawToolDef {
    name: String,
    #[serde(default)]
    title: Option<String>,
    description: String,
    #[serde(default)]
    domain: Option<String>,
    http_mapping: HttpMapping,
    #[serde(default)]
    visibility: ToolVisibility,
    #[serde(default)]
    required_scopes: Vec<String>,
    #[serde(default)]
    required_vault_permission: Option<String>,
    #[serde(default)]
    required_role: Option<String>,
    #[serde(default)]
    annotations: Option<serde_json::Value>,
    #[serde(rename = "inputSchema")]
    input_schema: serde_json::Value,
    #[serde(default, rename = "outputSchema")]
    output_schema: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawResourcesSection {
    r#static: Vec<RawStaticResourceDef>,
    templates: Vec<RawResourceTemplateDef>,
}

#[derive(Deserialize)]
struct RawStaticResourceDef {
    uri: String,
    name: String,
    #[serde(default)]
    title: Option<String>,
    description: String,
    #[serde(rename = "mimeType")]
    mime_type: String,
    http_mapping: HttpMapping,
    #[serde(default)]
    required_scopes: Vec<String>,
    #[serde(default)]
    visibility: ToolVisibility,
    #[serde(default)]
    subscribable: bool,
    #[serde(default)]
    annotations: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawResourceTemplateDef {
    #[serde(rename = "uriTemplate")]
    uri_template: String,
    name: String,
    #[serde(default)]
    title: Option<String>,
    description: String,
    #[serde(rename = "mimeType")]
    mime_type: String,
    #[serde(default)]
    dynamic_mime_type: bool,
    #[serde(default)]
    content_encoding: Option<String>,
    http_mapping: HttpMapping,
    #[serde(default)]
    required_scopes: Vec<String>,
    #[serde(default)]
    required_vault_permission: Option<String>,
    #[serde(default)]
    subscribable: bool,
}

#[derive(Deserialize)]
struct RawPromptDef {
    name: String,
    #[serde(default)]
    title: Option<String>,
    description: String,
    #[serde(default)]
    required_scopes: Vec<String>,
    #[serde(default)]
    arguments: Vec<PromptArgDef>,
    #[serde(default)]
    workflow_tools: Vec<String>,
    #[serde(default)]
    embedded_resources: Vec<String>,
    #[serde(default)]
    message_template: Vec<PromptMessageTemplate>,
}

#[derive(Deserialize)]
struct RawSubscriptionsSection {
    server_event_mappings: Vec<EventMappingDef>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_matches_canonical_contract_counts() {
        let cat = catalog();
        assert_eq!(cat.tools.len(), 120);
        let always = cat
            .tools
            .iter()
            .filter(|t| t.visibility == ToolVisibility::Always)
            .count();
        let auth_only = cat
            .tools
            .iter()
            .filter(|t| t.visibility == ToolVisibility::AuthEnabledOnly)
            .count();
        let admin_only = cat
            .tools
            .iter()
            .filter(|t| t.visibility == ToolVisibility::AuthAndAdminOnly)
            .count();
        assert_eq!(always, 93);
        assert_eq!(auth_only, 9);
        assert_eq!(admin_only, 18);

        assert_eq!(cat.static_resources.len(), 5);
        assert_eq!(cat.resource_templates.len(), 14);
        assert_eq!(cat.prompts.len(), 5);
        assert_eq!(cat.event_mappings.len(), 23);

        // Hard security invariant: `POST /v1/me/password` is never exposed over MCP.
        assert!(
            cat.tools
                .iter()
                .all(|t| t.http_mapping.path != "/v1/me/password"),
            "POST /v1/me/password must never be present in the MCP tool catalog"
        );
    }
}
