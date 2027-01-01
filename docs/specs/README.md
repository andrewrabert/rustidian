# Rustidian Client–Server Architecture Specifications

This directory contains the implementation specifications for evolving Rustidian from a single-process local desktop application into a unified **local-first, client–server** Markdown notebook platform spanning Desktop (Linux/macOS), Android, CLI, local daemon, remote multi-user server, and MCP (Model Context Protocol) clients.

## Core Thesis

Rustidian preserves its core promise—ordinary Markdown folders, zero `.obsidian/` writes, atomic conflict-checked saving, sub-second local startup, and native speed—while introducing a clean Rust trait seam (`rustidian-client`) so that the GUI and CLI are backend-blind across **Local Embedded**, **Local Daemon**, and **Remote Server** topologies.

## Specification Suite & Recommended Reading Order

Read the specifications in the following order:

| # | Document | Audience & Purpose |
| --- | --- | --- |
| 1 | [CLIENT_SERVER_ARCHITECTURE.md](./CLIENT_SERVER_ARCHITECTURE.md) | **Start here.** Goals, invariants, deployment topologies, target Cargo workspace, Rust trait seam (`ServerClient`, `VaultBackend`, `VaultSnapshot`, `AssetProvider`, `HistoryClient`, `ProfileClient`, `AccountClient`, `AdminClient`), egui frame integration, state ownership matrix, concurrency/CAS/SSE/Undo, plugin & Android boundaries, and phased migration plan. |
| 2 | [api/AUTH_AND_MCP.md](./api/AUTH_AND_MCP.md) | Security architecture, optional auth modes (`none`, single-user token, multi-user OAuth 2.1 AS/RS with PKCE & Dynamic Client Registration), RBAC/vault ACLs, audit logging, and MCP Streamable HTTP & stdio transport semantics. |
| 3 | [api/openapi.yaml](./api/openapi.yaml) | Normative OpenAPI 3.1 HTTP/JSON & SSE contract for `/v1/*` endpoints, RFC 9457 `ProblemDetails` errors, `ETag`/`If-Match` CAS headers, pagination, and `Last-Event-ID` event streaming. |
| 4 | [api/mcp-contract.json](./api/mcp-contract.json) | Machine-readable MCP tool, resource, prompt, and error contract exposed by `rustidian-server` over `/mcp` and `stdio`. |
| 5 | [USER_MANAGEMENT_UI.md](./USER_MANAGEMENT_UI.md) | Native GUI flows for server connections, sign-in/OAuth PKCE loopback & device/mobile flows, profile & account settings, and administrator panels (users, invites, vault grants, OAuth clients, audit logs) when multi-user mode is active. |
| 6 | [CLI_SURFACE.md](./CLI_SURFACE.md) | Command grammar, exit codes, JSON/human output formats, and backend-blind operation of `rustidian-cli` across local folders, local daemons, and remote servers. |
| 7 | [SURFACE_PARITY.md](./SURFACE_PARITY.md) | Cross-surface capability and feature parity matrix (Desktop GUI, Android GUI, CLI, REST API, MCP) with explicit capability gating and verification criteria. |

## Conventions Across All Specs

- **Vault paths** on the wire and across trait boundaries are normalized UTF-8 vault-relative POSIX paths (e.g., `Projects/Plan.md`) with no leading `/`, no `..` components, no NUL bytes, and symlink traversal rejected.
- **Identity keys** use opaque typed identifiers (`ServerId`, `VaultId`) rather than local filesystem paths (`PathBuf`).
- **Optimistic concurrency** uses opaque `Revision` tokens (mapped to HTTP `ETag` / `If-Match` / `If-None-Match`) so ordinary Markdown bytes are never silently overwritten.
- **Verification**: every phase in the migration plan must be verified with `cargo fmt --check`, `cargo clippy --workspace --all-targets`, `cargo test --workspace`, and—for GUI changes—the native harness in `tests/gui_smoke.py` as documented in [docs/VERIFYING.md](../VERIFYING.md).
