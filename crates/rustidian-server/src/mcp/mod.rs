//! Model Context Protocol (MCP) server built on the official `rmcp` Rust SDK:
//! - Canonical 120-tool / 5-resource / 14-template / 5-prompt / 23-event catalog (`catalog`)
//! - `rmcp::ServerHandler` implementation routing 1:1 into `/v1/*` (`dispatch`)
//! - `rmcp::transport::streamable_http_server::StreamableHttpService` mounted at `/mcp` (`http`)
//! - `LocalSessionManager` + caller-ownership binding + 23-event mapper (`session`)
//! - `rmcp::transport::io::stdio()` local transport for `rustidian-server --stdio` (`stdio`)

pub mod catalog;
pub mod dispatch;
pub mod http;
pub mod session;
pub mod stdio;

use rmcp::model::ProtocolVersion;

/// Supported MCP protocol versions ordered newest-first.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[ProtocolVersion] = &[
    ProtocolVersion::V_2025_11_25,
    ProtocolVersion::V_2025_06_18,
    ProtocolVersion::V_2025_03_26,
];

/// Returns `true` when `version` supports `structuredContent`, `outputSchema`, and `resource_link`.
#[must_use]
pub fn supports_structured_content(version: Option<&ProtocolVersion>) -> bool {
    version.is_none_or(|v| v != &ProtocolVersion::V_2025_03_26)
}
