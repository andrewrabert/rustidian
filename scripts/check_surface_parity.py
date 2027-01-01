#!/usr/bin/env python3
"""Automated 4-surface parity verification gate for Rustidian specs.

Validates cross-surface contract integrity across:
  - docs/specs/api/openapi.yaml
  - docs/specs/api/mcp-contract.json
  - docs/specs/SURFACE_PARITY.md
  - docs/specs/CLI_SURFACE.md

Zero network calls. Exits 0 when all checks pass, 1 on any violation.
See docs/specs/SURFACE_PARITY.md (§6.2) for the normative CI gate specification.
"""

from __future__ import annotations

import json
import re
import sys
from collections import Counter
from pathlib import Path
from typing import Any

try:
    import yaml  # type: ignore[import-untyped]
except ModuleNotFoundError:
    yaml = None

ROOT = Path(__file__).resolve().parent.parent
OPENAPI_PATH = ROOT / "docs/specs/api/openapi.yaml"
MCP_CONTRACT_PATH = ROOT / "docs/specs/api/mcp-contract.json"
SURFACE_PARITY_PATH = ROOT / "docs/specs/SURFACE_PARITY.md"
CLI_SURFACE_PATH = ROOT / "docs/specs/CLI_SURFACE.md"

HTTP_METHODS = frozenset({"get", "post", "put", "patch", "delete", "head", "options", "trace"})

# Expected OpenAPI inventory counts
EXPECTED_OPENAPI_PATHS = 101
EXPECTED_OPENAPI_OPS = 137
EXPECTED_OPENAPI_PREFIX_COUNTS = {
    "/v1/*": 125,
    "/.well-known/*": 4,
    "/oauth/*": 5,
    "/mcp": 3,
}
EXPECTED_PROBLEM_CODES = 17
EXPECTED_VAULT_EVENTS = 24

# Expected MCP inventory counts
EXPECTED_MCP_TOOLS = 120
EXPECTED_MCP_VISIBILITY_COUNTS = {
    "always": 93,
    "auth_enabled_only": 9,
    "auth_and_admin_only": 18,
}
EXPECTED_MCP_STATIC_RESOURCES = 5
EXPECTED_MCP_RESOURCE_TEMPLATES = 14
EXPECTED_MCP_PROMPTS = 5
EXPECTED_MCP_EVENT_MAPPINGS = 23
EXPECTED_KEEPALIVE_EVENTS = frozenset({"heartbeat"})

# Exact 17 OpenAPI operations intentionally not mapped 1:1 to MCP tools,
# paired with their normative DIFF-HM-* ledger entry in SURFACE_PARITY.md §4.
EXPECTED_UNMAPPED_HTTP_TO_DIFF: dict[tuple[str, str], str] = {
    ("GET", "/v1/health"): "DIFF-HM-01",
    ("GET", "/.well-known/oauth-protected-resource"): "DIFF-HM-02",
    ("GET", "/.well-known/oauth-protected-resource/mcp"): "DIFF-HM-02",
    ("GET", "/.well-known/oauth-authorization-server"): "DIFF-HM-02",
    ("GET", "/.well-known/jwks.json"): "DIFF-HM-02",
    ("POST", "/oauth/register"): "DIFF-HM-02",
    ("GET", "/oauth/authorize"): "DIFF-HM-02",
    ("POST", "/oauth/authorize"): "DIFF-HM-02",
    ("POST", "/oauth/token"): "DIFF-HM-02",
    ("POST", "/oauth/revoke"): "DIFF-HM-02",
    ("POST", "/v1/me/password"): "DIFF-HM-03",
    ("POST", "/v1/vaults/{vault_id}/workspaces"): "DIFF-HM-04",
    ("GET", "/v1/vaults/{vault_id}/events"): "DIFF-HM-05",
    ("POST", "/mcp"): "DIFF-HM-06",
    ("GET", "/mcp"): "DIFF-HM-06",
    ("DELETE", "/mcp"): "DIFF-HM-06",
    ("GET", "/v1/vaults/{vault_id}/collab/ws"): "DIFF-HM-15",
}

VALID_BADGES = {
    "`Full`": 0,
    "`Adapted`": 1,
    "`Partial`": 2,
    "`N/A (Surface-Intrinsic)`": 3,
}
DIFF_ID_RE = re.compile(r"\bDIFF-(?:GC|HM|LR)-\d+\b")


class ParityChecker:
    def __init__(self) -> None:
        self.failures: list[str] = []
        self.summaries: list[str] = []

    def fail(self, rule: str, detail: str) -> None:
        self.failures.append(f"FAIL [{rule}] {detail}")

    def ok(self, message: str) -> None:
        self.summaries.append(f"OK   {message}")


def split_md_row(line: str) -> list[str]:
    """Split a Markdown table row on unescaped `|` delimiters."""
    s = line.strip()
    if s.startswith("|"):
        s = s[1:]
    if s.endswith("|") and not s.endswith(r"\|"):
        s = s[:-1]
    return [cell.strip() for cell in re.split(r"(?<!\\)\|", s)]


def unquote_yaml_scalar(value: str) -> str:
    s = value.strip()
    if len(s) >= 2 and ((s[0] == '"' and s[-1] == '"') or (s[0] == "'" and s[-1] == "'")):
        return s[1:-1]
    return s


def parse_openapi_stdlib(text: str) -> dict[str, Any]:
    """Minimal indentation-based OpenAPI extractor used only if PyYAML is absent."""
    lines = text.splitlines()
    paths: dict[str, dict[str, dict[str, Any]]] = {}
    problem_codes: list[str] = []
    vault_events: list[str] = []

    section: str | None = None
    current_path: str | None = None
    current_method: str | None = None
    in_schemas = False
    current_schema: str | None = None
    enum_target: str | None = None
    enum_indent: int = -1

    for raw in lines:
        stripped = raw.strip()
        if not stripped or stripped.startswith("#"):
            continue
        indent = len(raw) - len(raw.lstrip(" "))

        if indent == 0:
            section = stripped.rstrip(":")
            current_path = None
            current_method = None
            in_schemas = False
            current_schema = None
            enum_target = None
            continue

        if section == "paths":
            if indent == 2 and stripped.endswith(":"):
                key = unquote_yaml_scalar(stripped[:-1])
                current_path = key
                paths.setdefault(key, {})
                current_method = None
            elif indent == 4 and current_path is not None and stripped.endswith(":"):
                key = unquote_yaml_scalar(stripped[:-1]).lower()
                if key in HTTP_METHODS:
                    current_method = key
                    paths[current_path][key] = {}
                else:
                    current_method = None
            elif indent == 6 and current_path is not None and current_method is not None:
                if stripped.startswith("operationId:"):
                    op_id = unquote_yaml_scalar(stripped.split(":", 1)[1])
                    paths[current_path][current_method]["operationId"] = op_id

        elif section == "components":
            if indent == 2:
                in_schemas = stripped == "schemas:"
                current_schema = None
                enum_target = None
            elif in_schemas:
                if indent == 4 and stripped.endswith(":"):
                    current_schema = unquote_yaml_scalar(stripped[:-1])
                    enum_target = None
                elif enum_target is not None:
                    if indent <= enum_indent:
                        enum_target = None
                    elif stripped.startswith("- "):
                        val = unquote_yaml_scalar(stripped[2:])
                        if enum_target == "ProblemCode":
                            problem_codes.append(val)
                        elif enum_target == "VaultEventEnvelope.event":
                            vault_events.append(val)
                        continue

                if current_schema == "ProblemCode" and indent == 6 and stripped == "enum:":
                    enum_target = "ProblemCode"
                    enum_indent = indent
                elif current_schema == "VaultEventEnvelope" and indent == 10 and stripped == "enum:":
                    enum_target = "VaultEventEnvelope.event"
                    enum_indent = indent

    return {
        "paths": paths,
        "components": {
            "schemas": {
                "ProblemCode": {"enum": problem_codes},
                "VaultEventEnvelope": {"properties": {"event": {"enum": vault_events}}},
            }
        },
    }


def load_openapi(path: Path) -> tuple[dict[str, Any], str]:
    text = path.read_text(encoding="utf-8")
    if yaml is not None:
        return yaml.safe_load(text), "PyYAML"
    return parse_openapi_stdlib(text), "stdlib-fallback"


def classify_prefix(path: str) -> str:
    if path.startswith("/v1/"):
        return "/v1/*"
    if path.startswith("/.well-known/"):
        return "/.well-known/*"
    if path.startswith("/oauth/"):
        return "/oauth/*"
    if path == "/mcp" or path.startswith("/mcp/"):
        return "/mcp"
    return f"other:{path}"


def find_password_properties(schema: Any, prefix: str = "") -> list[str]:
    """Recursively locate any JSON Schema property name containing 'password'."""
    hits: list[str] = []
    if isinstance(schema, dict):
        for key, value in schema.items():
            if key == "properties" and isinstance(value, dict):
                for prop_name, prop_schema in value.items():
                    full_name = f"{prefix}.{prop_name}" if prefix else prop_name
                    if "password" in prop_name.lower():
                        hits.append(full_name)
                    hits.extend(find_password_properties(prop_schema, full_name))
            else:
                hits.extend(find_password_properties(value, prefix))
    elif isinstance(schema, list):
        for item in schema:
            hits.extend(find_password_properties(item, prefix))
    return hits


def check_openapi(
    checker: ParityChecker,
) -> tuple[dict[tuple[str, str], str], list[str], list[str]]:
    data, parser_name = load_openapi(OPENAPI_PATH)
    paths_obj = data.get("paths") or {}
    if not isinstance(paths_obj, dict):
        checker.fail("openapi-paths", "openapi.yaml missing top-level 'paths' mapping")
        return {}, [], []

    path_count = len(paths_obj)
    if path_count != EXPECTED_OPENAPI_PATHS:
        checker.fail(
            "openapi-path-count",
            f"expected {EXPECTED_OPENAPI_PATHS} paths, found {path_count}",
        )

    ops: dict[tuple[str, str], str] = {}
    op_ids: list[str] = []
    prefix_counts: Counter[str] = Counter()

    for route, path_item in paths_obj.items():
        if not isinstance(path_item, dict):
            continue
        for method, op_spec in path_item.items():
            if method.lower() not in HTTP_METHODS:
                continue
            key = (method.upper(), route)
            op_id = op_spec.get("operationId") if isinstance(op_spec, dict) else None
            if not op_id or not isinstance(op_id, str):
                checker.fail("openapi-operation-id", f"{key[0]} {key[1]} is missing operationId")
                op_id = ""
            ops[key] = op_id
            op_ids.append(op_id)
            prefix_counts[classify_prefix(route)] += 1

    if len(ops) != EXPECTED_OPENAPI_OPS:
        checker.fail(
            "openapi-op-count",
            f"expected {EXPECTED_OPENAPI_OPS} operations, found {len(ops)}",
        )

    dup_op_ids = sorted(k for k, v in Counter(op_ids).items() if k and v > 1)
    if dup_op_ids:
        checker.fail("openapi-dup-operation-id", f"duplicate operationId(s): {', '.join(dup_op_ids)}")

    if dict(prefix_counts) != EXPECTED_OPENAPI_PREFIX_COUNTS:
        checker.fail(
            "openapi-prefix-breakdown",
            f"expected {EXPECTED_OPENAPI_PREFIX_COUNTS}, found {dict(prefix_counts)}",
        )

    schemas = (data.get("components") or {}).get("schemas") or {}
    problem_codes = list((schemas.get("ProblemCode") or {}).get("enum") or [])
    if len(problem_codes) != EXPECTED_PROBLEM_CODES or len(set(problem_codes)) != EXPECTED_PROBLEM_CODES:
        checker.fail(
            "openapi-problem-codes",
            f"expected {EXPECTED_PROBLEM_CODES} unique ProblemCode enum values, found {len(problem_codes)} "
            f"(unique={len(set(problem_codes))})",
        )

    vault_events = list(
        ((schemas.get("VaultEventEnvelope") or {}).get("properties") or {})
        .get("event", {})
        .get("enum")
        or []
    )
    if len(vault_events) != EXPECTED_VAULT_EVENTS or len(set(vault_events)) != EXPECTED_VAULT_EVENTS:
        checker.fail(
            "openapi-vault-events",
            f"expected {EXPECTED_VAULT_EVENTS} unique VaultEventEnvelope.event enum values, found {len(vault_events)} "
            f"(unique={len(set(vault_events))})",
        )

    checker.ok(
        f"openapi.yaml ({parser_name}): {path_count} paths, {len(ops)} ops "
        f"({prefix_counts['/v1/*']} /v1/* + {prefix_counts['/.well-known/*']} /.well-known/* + "
        f"{prefix_counts['/oauth/*']} /oauth/* + {prefix_counts['/mcp']} /mcp), "
        f"{len(problem_codes)} ProblemCodes, {len(vault_events)} VaultEventEnvelope.event values"
    )
    return ops, problem_codes, vault_events


def check_mcp_contract(
    checker: ParityChecker,
    oa_ops: dict[tuple[str, str], str],
    oa_problem_codes: list[str],
    oa_vault_events: list[str],
) -> tuple[dict[str, Any], dict[tuple[str, str], str], set[str]]:
    mcp = json.loads(MCP_CONTRACT_PATH.read_text(encoding="utf-8"))

    tools = mcp.get("tools") or []
    if len(tools) != EXPECTED_MCP_TOOLS:
        checker.fail("mcp-tool-count", f"expected {EXPECTED_MCP_TOOLS} tools, found {len(tools)}")

    tool_names = [t.get("name", "") for t in tools]
    dup_tools = sorted(k for k, v in Counter(tool_names).items() if v > 1)
    if dup_tools:
        checker.fail("mcp-dup-tool", f"duplicate MCP tool name(s): {', '.join(dup_tools)}")

    vis_counts = Counter(t.get("visibility") for t in tools)
    if dict(vis_counts) != EXPECTED_MCP_VISIBILITY_COUNTS:
        checker.fail(
            "mcp-visibility-breakdown",
            f"expected {EXPECTED_MCP_VISIBILITY_COUNTS}, found {dict(vis_counts)}",
        )

    resources = mcp.get("resources") or {}
    static_resources = resources.get("static") or []
    resource_templates = resources.get("templates") or []
    prompts = mcp.get("prompts") or []

    if len(static_resources) != EXPECTED_MCP_STATIC_RESOURCES:
        checker.fail(
            "mcp-static-resources",
            f"expected {EXPECTED_MCP_STATIC_RESOURCES} static resources, found {len(static_resources)}",
        )
    if len(resource_templates) != EXPECTED_MCP_RESOURCE_TEMPLATES:
        checker.fail(
            "mcp-resource-templates",
            f"expected {EXPECTED_MCP_RESOURCE_TEMPLATES} resource templates, found {len(resource_templates)}",
        )
    if len(prompts) != EXPECTED_MCP_PROMPTS:
        checker.fail(
            "mcp-prompts",
            f"expected {EXPECTED_MCP_PROMPTS} prompts, found {len(prompts)}",
        )

    # Validate resource uniqueness and http_mapping integrity
    static_uris = [r.get("uri") for r in static_resources]
    if len(static_uris) != len(set(static_uris)):
        checker.fail("mcp-dup-static-resource", "duplicate static resource URI in mcp-contract.json")
    template_uris = [r.get("uriTemplate") for r in resource_templates]
    if len(template_uris) != len(set(template_uris)):
        checker.fail("mcp-dup-resource-template", "duplicate resource uriTemplate in mcp-contract.json")
    prompt_names = [p.get("name") for p in prompts]
    if len(prompt_names) != len(set(prompt_names)):
        checker.fail("mcp-dup-prompt", "duplicate prompt name in mcp-contract.json")

    for kind, items in (("static", static_resources), ("template", resource_templates)):
        for item in items:
            hm = item.get("http_mapping")
            if not hm:
                continue
            key = (str(hm.get("method", "")).upper(), str(hm.get("path", "")))
            if key not in oa_ops:
                checker.fail(
                    "mcp-resource-http-mapping",
                    f"{kind} resource '{item.get('name')}' maps to unknown OpenAPI op {key[0]} {key[1]}",
                )
            elif hm.get("operation_id") != oa_ops[key]:
                checker.fail(
                    "mcp-resource-http-mapping",
                    f"{kind} resource '{item.get('name')}' operation_id '{hm.get('operation_id')}' "
                    f"does not match OpenAPI '{oa_ops[key]}' for {key[0]} {key[1]}",
                )

    # Notifications & canonical SSE events
    subs = mcp.get("subscriptions_and_notifications") or {}
    event_mappings = subs.get("server_event_mappings") or []
    keepalive_events = subs.get("transport_keepalive_events") or []

    mapped_event_names = [e.get("server_event") for e in event_mappings]
    keepalive_names = [e.get("server_event") for e in keepalive_events]

    if len(mapped_event_names) != EXPECTED_MCP_EVENT_MAPPINGS or len(set(mapped_event_names)) != EXPECTED_MCP_EVENT_MAPPINGS:
        checker.fail(
            "mcp-event-mappings",
            f"expected {EXPECTED_MCP_EVENT_MAPPINGS} unique server_event_mappings, found {len(mapped_event_names)}",
        )
    if set(keepalive_names) != EXPECTED_KEEPALIVE_EVENTS:
        checker.fail(
            "mcp-keepalive-events",
            f"expected transport_keepalive_events {sorted(EXPECTED_KEEPALIVE_EVENTS)}, found {keepalive_names}",
        )

    combined_events = set(mapped_event_names) | set(keepalive_names)
    oa_event_set = set(oa_vault_events)
    if combined_events != oa_event_set or len(mapped_event_names) + len(keepalive_names) != EXPECTED_VAULT_EVENTS:
        missing = sorted(oa_event_set - combined_events)
        extra = sorted(combined_events - oa_event_set)
        checker.fail(
            "mcp-sse-event-parity",
            f"MCP events + keepalive ({len(combined_events)}) do not match OpenAPI VaultEventEnvelope.event "
            f"({len(oa_event_set)}): missing={missing}, extra={extra}",
        )

    # Cross-check parity_summary inside mcp-contract.json
    summary = mcp.get("parity_summary") or {}
    domain_counts = dict(Counter(t.get("domain") for t in tools))
    expected_summary = {
        "total_tools": len(tools),
        "tools_by_domain": domain_counts,
        "static_resources": len(static_resources),
        "resource_templates": len(resource_templates),
        "prompts": len(prompts),
        "server_event_mappings": len(event_mappings),
        "canonical_sse_events": len(combined_events),
    }
    for field, expected_val in expected_summary.items():
        if summary.get(field) != expected_val:
            checker.fail(
                "mcp-parity-summary",
                f"parity_summary.{field}={summary.get(field)!r} does not match actual {expected_val!r}",
            )

    # Verify all 17 OpenAPI ProblemCodes are covered in error_codes.mappings
    err_mappings = (mcp.get("error_codes") or {}).get("mappings") or []
    mcp_err_codes = {m.get("code") for m in err_mappings if isinstance(m, dict)}
    missing_err_codes = sorted(set(oa_problem_codes) - mcp_err_codes)
    if missing_err_codes:
        checker.fail(
            "mcp-error-codes",
            f"OpenAPI ProblemCode(s) missing from mcp-contract.json error_codes.mappings: {missing_err_codes}",
        )

    # 1:1 tool -> OpenAPI http_mapping integrity
    mapped_ops: dict[tuple[str, str], str] = {}
    for tool in tools:
        tname = tool.get("name", "<unnamed>")
        hm = tool.get("http_mapping")
        if not isinstance(hm, dict):
            checker.fail("mcp-http-mapping", f"tool '{tname}' is missing http_mapping")
            continue
        method = str(hm.get("method", "")).upper()
        path = str(hm.get("path", ""))
        op_id = hm.get("operation_id")
        key = (method, path)
        if not path.startswith("/v1/"):
            checker.fail("mcp-http-mapping", f"tool '{tname}' maps to non-/v1/* path {method} {path}")
        if key not in oa_ops:
            checker.fail("mcp-http-mapping", f"tool '{tname}' maps to non-existent OpenAPI op {method} {path}")
            continue
        if op_id != oa_ops[key]:
            checker.fail(
                "mcp-http-mapping",
                f"tool '{tname}' operation_id '{op_id}' != OpenAPI '{oa_ops[key]}' for {method} {path}",
            )
        if key in mapped_ops:
            checker.fail(
                "mcp-http-mapping-dup",
                f"OpenAPI op {method} {path} mapped by multiple MCP tools: '{mapped_ops[key]}' and '{tname}'",
            )
        else:
            mapped_ops[key] = tname

    checker.ok(
        f"mcp-contract.json: {len(tools)} tools "
        f"({vis_counts['always']} always + {vis_counts['auth_enabled_only']} auth_enabled_only + "
        f"{vis_counts['auth_and_admin_only']} auth_and_admin_only), "
        f"{len(static_resources)} static resources, {len(resource_templates)} resource templates, "
        f"{len(prompts)} prompts, {len(mapped_event_names)} mapped events + {len(keepalive_names)} heartbeat = "
        f"{len(combined_events)} canonical SSE events"
    )
    return mcp, mapped_ops, set(tool_names)


def check_http_mcp_accounting_and_security(
    checker: ParityChecker,
    oa_ops: dict[tuple[str, str], str],
    mcp: dict[str, Any],
    mapped_ops: dict[tuple[str, str], str],
    defined_hm_diffs: set[str],
) -> None:
    # Exact 137 = 120 + 17 accounting
    unmapped_ops = set(oa_ops.keys()) - set(mapped_ops.keys())
    expected_unmapped = set(EXPECTED_UNMAPPED_HTTP_TO_DIFF.keys())

    if len(mapped_ops) != EXPECTED_MCP_TOOLS or len(unmapped_ops) != (EXPECTED_OPENAPI_OPS - EXPECTED_MCP_TOOLS):
        checker.fail(
            "http-mcp-accounting",
            f"expected {EXPECTED_OPENAPI_OPS} = {EXPECTED_MCP_TOOLS} mapped + "
            f"{EXPECTED_OPENAPI_OPS - EXPECTED_MCP_TOOLS} unmapped, got "
            f"{len(oa_ops)} = {len(mapped_ops)} mapped + {len(unmapped_ops)} unmapped",
        )

    unexpected_unmapped = sorted(unmapped_ops - expected_unmapped, key=lambda x: (x[1], x[0]))
    unexpected_mapped = sorted(expected_unmapped - unmapped_ops, key=lambda x: (x[1], x[0]))
    if unexpected_unmapped:
        formatted = ", ".join(f"{m} {p}" for m, p in unexpected_unmapped)
        checker.fail("http-mcp-unaccounted-op", f"unmapped OpenAPI op(s) without DIFF-HM-* allowlist: {formatted}")
    if unexpected_mapped:
        formatted = ", ".join(f"{m} {p}" for m, p in unexpected_mapped)
        checker.fail("http-mcp-stale-allowlist", f"allowlisted unmapped op(s) missing or now mapped: {formatted}")

    for (method, path), diff_id in sorted(EXPECTED_UNMAPPED_HTTP_TO_DIFF.items()):
        if diff_id not in defined_hm_diffs:
            checker.fail(
                "http-mcp-missing-diff",
                f"unmapped op {method} {path} cites {diff_id}, which is not defined in SURFACE_PARITY.md §4",
            )

    # Hard security assertion: POST /v1/me/password MUST NEVER be exposed as an MCP tool
    pw_op = ("POST", "/v1/me/password")
    if pw_op not in oa_ops:
        checker.fail("security-password-openapi", "expected POST /v1/me/password in openapi.yaml")
    if pw_op in mapped_ops:
        checker.fail(
            "security-password-mcp",
            f"SECURITY VIOLATION: POST /v1/me/password MUST NEVER be exposed as an MCP tool (found '{mapped_ops[pw_op]}')",
        )

    for tool in mcp.get("tools") or []:
        tname = str(tool.get("name", ""))
        hm = tool.get("http_mapping") or {}
        path = str(hm.get("path", ""))
        if path == "/v1/me/password" or path.endswith("/me/password"):
            checker.fail(
                "security-password-mcp",
                f"SECURITY VIOLATION: MCP tool '{tname}' targets forbidden path '{path}'",
            )
        is_admin_tool = tool.get("domain") == "admin" and tool.get("visibility") == "auth_and_admin_only"
        if not is_admin_tool:
            if "password" in tname.lower():
                checker.fail(
                    "security-password-mcp",
                    f"SECURITY VIOLATION: non-admin MCP tool '{tname}' name contains 'password'",
                )
            pw_props = find_password_properties(tool.get("inputSchema"))
            if pw_props:
                checker.fail(
                    "security-password-mcp",
                    f"SECURITY VIOLATION: non-admin MCP tool '{tname}' accepts password parameter(s): {pw_props}",
                )

    resources = mcp.get("resources") or {}
    for kind in ("static", "templates"):
        for res in resources.get(kind) or []:
            hm = res.get("http_mapping") or {}
            if str(hm.get("path", "")).endswith("/me/password"):
                checker.fail(
                    "security-password-mcp",
                    f"SECURITY VIOLATION: MCP resource '{res.get('name')}' maps to '{hm.get('path')}'",
                )

    checker.ok(
        f"HTTP <-> MCP integrity: 1:1 verified ({len(oa_ops)} = {len(mapped_ops)} tools + "
        f"{len(unmapped_ops)} documented DIFF-HM-* deltas); POST /v1/me/password strictly excluded from MCP"
    )


def check_surface_parity_md(
    checker: ParityChecker,
) -> tuple[set[str], set[str], set[str]]:
    text = SURFACE_PARITY_PATH.read_text(encoding="utf-8")

    # 1. Parse Section 1.3 Capability Scorecard
    scorecard_match = re.search(
        r"#### Capability Scorecard by Domain.*?(?=^---|\n> \*\*Key Takeaway\*\*)",
        text,
        re.M | re.S,
    )
    if not scorecard_match:
        checker.fail("parity-scorecard", "could not locate 'Capability Scorecard by Domain' in SURFACE_PARITY.md §1.3")
        return set(), set(), set()

    scorecard_domains: dict[int, tuple[str, int, tuple[tuple[int, int, int, int], ...]]] = {}
    scorecard_total: tuple[int, tuple[tuple[int, int, int, int], ...]] | None = None

    for line in scorecard_match.group(0).splitlines():
        if not line.startswith("|"):
            continue
        cells = split_md_row(line)
        if len(cells) != 7 or cells[0] == "#" or set(cells[0]) <= {":", "-"}:
            continue
        if cells[0] == "—":
            total_rows = int(re.sub(r"[^\d]", "", cells[2]))
            total_counts = tuple(
                tuple(int(n) for n in re.findall(r"\d+", cells[col]))
                for col in range(3, 7)
            )
            if any(len(c) != 4 for c in total_counts):
                checker.fail("parity-scorecard-total", f"malformed TOTAL scorecard row: {line}")
            else:
                scorecard_total = (total_rows, total_counts)  # type: ignore[assignment]
        else:
            dom_num = int(cells[0])
            dom_name = cells[1]
            rows = int(cells[2])
            counts = tuple(
                tuple(int(n) for n in re.findall(r"\d+", cells[col]))
                for col in range(3, 7)
            )
            if any(len(c) != 4 for c in counts):
                checker.fail("parity-scorecard-row", f"malformed scorecard row for domain {dom_num}: {line}")
                continue
            scorecard_domains[dom_num] = (dom_name, rows, counts)  # type: ignore[assignment]

    if scorecard_total is None:
        checker.fail("parity-scorecard-total", "missing TOTAL row in SURFACE_PARITY.md §1.3 scorecard")

    # 2. Parse Section 2 Capability Matrix
    sec2_match = re.search(r"^## 2\. .*?(?=^## 3\. )", text, re.M | re.S)
    if not sec2_match:
        checker.fail("parity-sec2", "could not locate Section 2 in SURFACE_PARITY.md")
        return set(), set(), set()

    parts = re.split(r"^### Domain (\d+):\s*(.+)$", sec2_match.group(0), flags=re.M)
    actual_domains: dict[int, tuple[int, tuple[tuple[int, int, int, int], ...]]] = {}
    cited_diffs: set[str] = set()
    total_matrix_rows = 0
    non_full_cells = 0

    for idx in range(1, len(parts), 3):
        dom_num = int(parts[idx])
        dom_body = parts[idx + 2]
        row_count = 0
        counts = [[0, 0, 0, 0] for _ in range(4)]

        for line in dom_body.splitlines():
            if not line.startswith("|"):
                continue
            cells = split_md_row(line)
            if len(cells) != 6 or cells[0] == "Capability" or set(cells[0]) <= {":", "-"}:
                continue
            row_count += 1
            total_matrix_rows += 1
            capability = cells[0]
            statuses = cells[1:5]
            notes = cells[5]

            row_diffs = DIFF_ID_RE.findall(notes)
            cited_diffs.update(row_diffs)

            has_non_full = False
            for s_idx, badge in enumerate(statuses):
                if badge not in VALID_BADGES:
                    checker.fail(
                        "parity-invalid-badge",
                        f"Domain {dom_num} '{capability}' has invalid status badge {badge!r}",
                    )
                    continue
                b_idx = VALID_BADGES[badge]
                counts[s_idx][b_idx] += 1
                if b_idx != 0:
                    has_non_full = True
                    non_full_cells += 1

            if has_non_full and not row_diffs:
                checker.fail(
                    "parity-missing-diff-citation",
                    f"Domain {dom_num} '{capability}' has non-Full cell(s) without a DIFF-* citation",
                )

        actual_domains[dom_num] = (row_count, tuple(tuple(c) for c in counts))  # type: ignore[assignment]

    # Compare Scorecard vs Section 2
    for dom_num in sorted(set(scorecard_domains) | set(actual_domains)):
        sc = scorecard_domains.get(dom_num)
        ac = actual_domains.get(dom_num)
        if sc is None:
            checker.fail("parity-scorecard-missing", f"Domain {dom_num} exists in §2 but is missing from §1.3 scorecard")
            continue
        if ac is None:
            checker.fail("parity-sec2-missing", f"Domain {dom_num} exists in §1.3 scorecard but is missing from §2")
            continue
        if sc[1] != ac[0] or sc[2] != ac[1]:
            checker.fail(
                "parity-scorecard-mismatch",
                f"Domain {dom_num} ({sc[0]}): §1.3 scorecard has rows={sc[1]} counts={sc[2]}, "
                f"but §2 has rows={ac[0]} counts={ac[1]}",
            )

    computed_total_rows = sum(v[0] for v in actual_domains.values())
    computed_total_counts = tuple(
        tuple(sum(actual_domains[d][1][s][b] for d in actual_domains) for b in range(4))
        for s in range(4)
    )
    if scorecard_total is not None and scorecard_total != (computed_total_rows, computed_total_counts):
        checker.fail(
            "parity-scorecard-total-mismatch",
            f"§1.3 TOTAL row has {scorecard_total}, but §2 sums to {(computed_total_rows, computed_total_counts)}",
        )

    # 3. Parse Difference Ledgers (Sections 3, 4, 5)
    ledger_specs = [
        (3, r"^## 3\. .*?(?=^## 4\. )", "DIFF-GC-"),
        (4, r"^## 4\. .*?(?=^## 5\. )", "DIFF-HM-"),
        (5, r"^## 5\. .*?(?=^## 6\. )", "DIFF-LR-"),
    ]
    all_defined: list[str] = []
    by_prefix: dict[str, set[str]] = {"DIFF-GC-": set(), "DIFF-HM-": set(), "DIFF-LR-": set()}

    for sec_num, pattern, expected_prefix in ledger_specs:
        sec_match = re.search(pattern, text, re.M | re.S)
        if not sec_match:
            checker.fail("parity-ledger-missing", f"could not locate Section {sec_num} ledger in SURFACE_PARITY.md")
            continue
        for line in sec_match.group(0).splitlines():
            if not line.startswith("|"):
                continue
            cells = split_md_row(line)
            if not cells:
                continue
            id_match = re.fullmatch(r"\*\*`(DIFF-(?:GC|HM|LR)-\d+)`\*\*", cells[0])
            if not id_match:
                continue
            diff_id = id_match.group(1)
            if not diff_id.startswith(expected_prefix):
                checker.fail(
                    "parity-ledger-prefix",
                    f"Section {sec_num} defines {diff_id}, expected prefix {expected_prefix}*",
                )
            all_defined.append(diff_id)
            by_prefix[expected_prefix].add(diff_id)

    dup_diffs = sorted(k for k, v in Counter(all_defined).items() if v > 1)
    if dup_diffs:
        checker.fail("parity-dup-diff", f"duplicate DIFF-* ID(s) in ledgers: {', '.join(dup_diffs)}")

    defined_set = set(all_defined)
    undefined_cited = sorted(cited_diffs - defined_set)
    if undefined_cited:
        checker.fail("parity-undefined-diff", f"DIFF-* ID(s) cited in §2 but not defined in §3-§5: {', '.join(undefined_cited)}")

    orphaned_defs = sorted(defined_set - cited_diffs)
    if orphaned_defs:
        checker.fail("parity-orphaned-diff", f"orphaned DIFF-* ID(s) defined in §3-§5 but never cited in §2: {', '.join(orphaned_defs)}")

    checker.ok(
        f"SURFACE_PARITY.md: {len(actual_domains)} domains, {total_matrix_rows} capability rows "
        f"({non_full_cells} non-Full cells all cited), scorecard §1.3 matches §2 exactly, "
        f"{len(defined_set)} DIFF-* IDs ({len(by_prefix['DIFF-GC-'])} GC + "
        f"{len(by_prefix['DIFF-HM-'])} HM + {len(by_prefix['DIFF-LR-'])} LR), 0 duplicates, 0 orphans"
    )
    return by_prefix["DIFF-GC-"], by_prefix["DIFF-HM-"], by_prefix["DIFF-LR-"]


def check_cli_surface(
    checker: ParityChecker,
    oa_ops: dict[tuple[str, str], str],
    mcp_tool_names: set[str],
    defined_gc_diffs: set[str],
) -> None:
    text = CLI_SURFACE_PATH.read_text(encoding="utf-8")
    sec4_match = re.search(r"^## 4\. .*?(?=^## 5\. )", text, re.M | re.S)
    if not sec4_match:
        checker.fail("cli-sec4", "could not locate Section 4 in CLI_SURFACE.md")
        return

    sec4 = sec4_match.group(0)
    oa_v1_ops = {op for op in oa_ops if op[1].startswith("/v1/")}

    cli_v1_ops: set[tuple[str, str]] = set()
    cli_excluded_ops: dict[tuple[str, str], list[str]] = {}
    cli_mcp_tools: set[str] = set()

    for line in sec4.splitlines():
        if not line.startswith("|"):
            continue
        cells = split_md_row(line)
        if len(cells) < 3 or cells[0] == "Command" or set(cells[0]) <= {":", "-"}:
            continue
        http_cell = cells[2]
        row_ops = re.findall(r"`(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\s+(/v1/[^`\s)]+)`", http_cell)
        row_gc_diffs = re.findall(r"\bDIFF-GC-\d+\b", line)
        for method, path in row_ops:
            op = (method, path)
            if "N/A" in cells[0] and row_gc_diffs:
                cli_excluded_ops[op] = row_gc_diffs
            else:
                cli_v1_ops.add(op)

        if len(cells) >= 4:
            for tok in re.findall(r"`([a-z][a-z0-9_]+)`", cells[3]):
                if tok in mcp_tool_names:
                    cli_mcp_tools.add(tok)

    # Validate any explicitly excluded ops cite defined DIFF-GC-* entries
    for op, diff_ids in sorted(cli_excluded_ops.items()):
        unknown_gc = [d for d in diff_ids if d not in defined_gc_diffs]
        if unknown_gc:
            checker.fail(
                "cli-unknown-diff",
                f"CLI exclusion for {op[0]} {op[1]} cites undefined DIFF-GC-* ID(s): {', '.join(unknown_gc)}",
            )

    covered_ops = cli_v1_ops | set(cli_excluded_ops.keys())
    missing_v1 = sorted(oa_v1_ops - covered_ops, key=lambda x: (x[1], x[0]))
    if missing_v1:
        formatted = ", ".join(f"{m} {p}" for m, p in missing_v1)
        checker.fail("cli-missing-v1-ops", f"/v1/* op(s) missing from CLI_SURFACE.md §4 (and not excluded via DIFF-GC-*): {formatted}")

    stale_v1 = sorted(covered_ops - oa_v1_ops, key=lambda x: (x[1], x[0]))
    if stale_v1:
        formatted = ", ".join(f"{m} {p}" for m, p in stale_v1)
        checker.fail("cli-stale-v1-ops", f"CLI_SURFACE.md §4 references unknown /v1/* op(s): {formatted}")

    missing_mcp = sorted(mcp_tool_names - cli_mcp_tools)
    if missing_mcp:
        checker.fail("cli-missing-mcp-refs", f"MCP tool(s) not referenced in CLI_SURFACE.md §4: {', '.join(missing_mcp)}")

    checker.ok(
        f"CLI_SURFACE.md: {len(cli_v1_ops)}/{len(oa_v1_ops)} /v1/* ops directly covered "
        f"({len(cli_excluded_ops)} DIFF-GC-* exclusions), {len(cli_mcp_tools)}/{len(mcp_tool_names)} MCP tools mapped"
    )


def main() -> int:
    checker = ParityChecker()
    try:
        oa_ops, oa_problem_codes, oa_vault_events = check_openapi(checker)
        mcp, mapped_ops, mcp_tool_names = check_mcp_contract(
            checker, oa_ops, oa_problem_codes, oa_vault_events
        )
        defined_gc, defined_hm, _defined_lr = check_surface_parity_md(checker)
        check_http_mcp_accounting_and_security(
            checker, oa_ops, mcp, mapped_ops, defined_hm
        )
        check_cli_surface(checker, oa_ops, mcp_tool_names, defined_gc)
    except Exception as exc:
        checker.fail("unexpected-error", f"{type(exc).__name__}: {exc}")

    for line in checker.summaries:
        print(line)
    for line in checker.failures:
        print(line, file=sys.stderr)

    status = "PASSED" if not checker.failures else "FAILED"
    print(f"surface-parity: {status} ({len(checker.failures)} failure(s))")
    return 1 if checker.failures else 0


if __name__ == "__main__":
    sys.exit(main())
