//! Minimal, zero-bloat MCP JSON-RPC 2.0 server over stdio (`skillhearth mcp`).
//!
//! Exposes SkillHearth's native Rust capabilities (cross-harness sessions, security audit,
//! sync status/run, and a Monty-backed Python PTC sandbox) with a compact 8-tool catalog.

use crate::config::HearthPaths;
use crate::sandbox::{
    DEFAULT_MAX_MEMORY_MB, DEFAULT_MAX_TOOL_CALLS, DEFAULT_TIMEOUT_MS, SandboxOptions,
    build_audit_payload, build_session_read_payload, build_status_payload, run_python_sandbox,
};
use crate::sessions::{list_recent, load_session, render_handoff_markdown_opts, search_sessions};
use crate::sync::run_sync;
use serde_json::{Map, Value, json};
use std::io::{self, BufRead, Write};

const SUPPORTED_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";

fn tool_definitions() -> Value {
    json!([
        {
            "name": "sessions_recent",
            "description": "List recent AI coding sessions across Hermes, T3 Code, Claude Code, Codex, and OpenCode (read-only).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "default": 15 },
                    "source": {
                        "type": "string",
                        "enum": ["all", "hermes", "t3", "claude", "codex", "opencode"],
                        "default": "all"
                    },
                    "project": { "type": "string", "description": "Optional substring filter on project/CWD." }
                }
            }
        },
        {
            "name": "sessions_search",
            "description": "Search session titles and messages across all local AI coding harnesses (read-only).",
            "inputSchema": {
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "description": "Search query string." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "default": 15 },
                    "source": {
                        "type": "string",
                        "enum": ["all", "hermes", "t3", "claude", "codex", "opencode"],
                        "default": "all"
                    }
                }
            }
        },
        {
            "name": "sessions_read",
            "description": "Read recent turns of a specific session by ID or prefix (secret-redacted by default).",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "description": "Session ID or unique prefix." },
                    "source": {
                        "type": "string",
                        "enum": ["all", "hermes", "t3", "claude", "codex", "opencode"],
                        "default": "all"
                    },
                    "tail": { "type": "integer", "minimum": 0, "maximum": 200, "default": 20 },
                    "max_chars": { "type": "integer", "minimum": 100, "maximum": 50000, "default": 4000 }
                }
            }
        },
        {
            "name": "sessions_export",
            "description": "Export a compact, secret-redacted markdown handoff brief for continuing a session in another harness.",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "description": "Session ID or unique prefix." },
                    "source": {
                        "type": "string",
                        "enum": ["all", "hermes", "t3", "claude", "codex", "opencode"],
                        "default": "all"
                    },
                    "tail": { "type": "integer", "minimum": 0, "maximum": 200, "default": 12 },
                    "max_chars": { "type": "integer", "minimum": 100, "maximum": 20000, "default": 1500 }
                }
            }
        },
        {
            "name": "audit_skills",
            "description": "Scan active SKILL.md files in Rust for prompt injection, hidden Unicode, unsafe commands, duplicates, and token budget.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "sync_status",
            "description": "Inspect read-only SkillHearth sync status across harnesses, skill listing token budget, and MCP state.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "sync_run",
            "description": "Run SkillHearth cross-harness sync for rules, skills, and MCP. Defaults to dry_run=true for safety.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "dry_run": { "type": "boolean", "default": true }
                }
            }
        },
        {
            "name": "sandbox_python",
            "description": "Execute Python inside a subprocess-isolated, deny-by-default Rust Monty sandbox (hard memory cap via monty-alloc, no OS/FS/network). Built-in read-only PTC host functions: sessions_recent, sessions_search, sessions_read, sessions_export, audit_skills, sync_status.",
            "inputSchema": {
                "type": "object",
                "required": ["code"],
                "properties": {
                    "code": { "type": "string", "description": "Python script to run inside the Monty sandbox." },
                    "inputs": { "type": "object", "description": "Optional JSON object bound as global variables in Python." },
                    "timeout_ms": { "type": "integer", "minimum": 50, "maximum": 30000, "default": 5000 },
                    "max_memory_mb": { "type": "integer", "minimum": 4, "maximum": 256, "default": 64 },
                    "max_tool_calls": { "type": "integer", "minimum": 0, "maximum": 64, "default": 32 }
                }
            }
        }
    ])
}

fn json_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn json_err(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        },
    })
}

fn tool_ok(payload: Value) -> Value {
    let text = match &payload {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    };
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": if payload.is_object() { payload } else { json!({ "value": payload }) },
        "isError": false,
    })
}

fn tool_err(message: impl Into<String>, details: Option<Value>) -> Value {
    let msg = message.into();
    let mut out = json!({
        "content": [{ "type": "text", "text": msg }],
        "isError": true,
    });
    if let Some(d) = details
        && d.is_object()
    {
        out["structuredContent"] = d;
    }
    out
}

fn arg_str<'a>(args: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn arg_usize(args: &Map<String, Value>, key: &str, default: usize) -> usize {
    args.get(key)
        .and_then(Value::as_u64)
        .map(|v| v as usize)
        .unwrap_or(default)
}

fn arg_u64(args: &Map<String, Value>, key: &str, default: u64) -> u64 {
    args.get(key).and_then(Value::as_u64).unwrap_or(default)
}

fn call_tool(paths: &HearthPaths, name: &str, args: &Map<String, Value>) -> Option<Value> {
    let out = match name {
        "sessions_recent" => {
            let limit = arg_usize(args, "limit", 15).clamp(1, 200);
            let source = arg_str(args, "source").unwrap_or("all");
            let project = arg_str(args, "project");
            let items = list_recent(paths, limit, source, project);
            tool_ok(json!({ "count": items.len(), "sessions": items }))
        }
        "sessions_search" => {
            let Some(query) = arg_str(args, "query") else {
                return Some(tool_err("Missing required parameter 'query'", None));
            };
            let limit = arg_usize(args, "limit", 15).clamp(1, 200);
            let source = arg_str(args, "source").unwrap_or("all");
            let items = search_sessions(paths, query, limit, source);
            tool_ok(json!({ "query": query, "count": items.len(), "sessions": items }))
        }
        "sessions_read" => {
            let Some(id) = arg_str(args, "id") else {
                return Some(tool_err("Missing required parameter 'id'", None));
            };
            let source = arg_str(args, "source").unwrap_or("all");
            let tail = arg_usize(args, "tail", 20).min(200);
            let max_chars = arg_usize(args, "max_chars", 4000).clamp(100, 50_000);
            match build_session_read_payload(paths, id, source, tail, max_chars, true) {
                Some(payload) => tool_ok(payload),
                None => tool_err(format!("Session not found: {id}"), None),
            }
        }
        "sessions_export" => {
            let Some(id) = arg_str(args, "id") else {
                return Some(tool_err("Missing required parameter 'id'", None));
            };
            let source = arg_str(args, "source").unwrap_or("all");
            let tail = arg_usize(args, "tail", 12).min(200);
            let max_chars = arg_usize(args, "max_chars", 1500).clamp(100, 20_000);
            match load_session(paths, id, source) {
                Some(sess) => {
                    let md = render_handoff_markdown_opts(&sess, tail, max_chars, true);
                    tool_ok(Value::String(md))
                }
                None => tool_err(format!("Session not found: {id}"), None),
            }
        }
        "audit_skills" => tool_ok(build_audit_payload(paths)),
        "sync_status" => tool_ok(build_status_payload(paths)),
        "sync_run" => {
            let dry_run = args
                .get("dry_run")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let report = run_sync(paths, dry_run);
            tool_ok(json!({ "dry_run": dry_run, "report": report }))
        }
        "sandbox_python" => {
            let Some(code) = arg_str(args, "code") else {
                return Some(tool_err("Missing required parameter 'code'", None));
            };
            let inputs = args.get("inputs").and_then(Value::as_object);
            let opts = SandboxOptions {
                timeout_ms: arg_u64(args, "timeout_ms", DEFAULT_TIMEOUT_MS),
                max_memory_mb: arg_usize(args, "max_memory_mb", DEFAULT_MAX_MEMORY_MB),
                max_tool_calls: arg_usize(args, "max_tool_calls", DEFAULT_MAX_TOOL_CALLS),
                ..SandboxOptions::default()
            };
            let res = run_python_sandbox(paths, code, inputs, &opts);
            let val = json!(res);
            if res.ok {
                tool_ok(val)
            } else {
                let err_msg = res
                    .error
                    .clone()
                    .unwrap_or_else(|| "Sandbox execution failed".to_string());
                tool_err(err_msg, Some(val))
            }
        }
        _ => return None,
    };
    Some(out)
}

/// Handle a single parsed JSON-RPC 2.0 request. Returns `None` for notifications or responses.
pub fn handle_rpc_message(paths: &HearthPaths, msg: &Value) -> Option<Value> {
    let Some(obj) = msg.as_object() else {
        return Some(json_err(
            Value::Null,
            -32600,
            "Invalid Request: expected JSON object",
        ));
    };

    let id = match obj.get("id") {
        None => None,
        Some(v) if v.is_string() || v.is_number() => Some(v.clone()),
        Some(_) => {
            return Some(json_err(
                Value::Null,
                -32600,
                "Invalid Request: 'id' must be a string or number",
            ));
        }
    };

    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(json_err(
            id.unwrap_or(Value::Null),
            -32600,
            "Invalid Request: 'jsonrpc' must be '2.0'",
        ));
    }

    let method = match obj.get("method") {
        Some(Value::String(m)) => m.as_str(),
        Some(_) => {
            return Some(json_err(
                id.unwrap_or(Value::Null),
                -32600,
                "Invalid Request: 'method' must be a string",
            ));
        }
        None => {
            if obj.contains_key("result") || obj.contains_key("error") {
                return None;
            }
            return Some(json_err(
                id.unwrap_or(Value::Null),
                -32600,
                "Invalid Request: missing 'method'",
            ));
        }
    };

    // Notifications (no id) receive no response per JSON-RPC 2.0 / MCP spec.
    let id = id?;

    match method {
        "initialize" => {
            let requested = obj
                .get("params")
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Value::as_str);
            let negotiated = requested
                .filter(|v| SUPPORTED_VERSIONS.contains(v))
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            Some(json_ok(
                id,
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "skillhearth",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "instructions": "SkillHearth native Rust MCP server. Use sessions_* for read-only cross-harness chat search/handoffs, audit_skills for static security checks, sync_status/sync_run for harness sync, and sandbox_python for fast isolated Python PTC over those tools."
                }),
            ))
        }
        "ping" => Some(json_ok(id, json!({}))),
        "tools/list" => Some(json_ok(id, json!({ "tools": tool_definitions() }))),
        "tools/call" => {
            let Some(params) = obj.get("params").and_then(Value::as_object) else {
                return Some(json_err(id, -32602, "Invalid params: expected object"));
            };
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(json_err(id, -32602, "Invalid params: missing tool 'name'"));
            };
            let empty = Map::new();
            let args = match params.get("arguments") {
                None | Some(Value::Null) => &empty,
                Some(Value::Object(map)) => map,
                Some(_) => {
                    return Some(json_err(
                        id,
                        -32602,
                        "Invalid params: 'arguments' must be an object",
                    ));
                }
            };
            match call_tool(paths, name, args) {
                Some(res) => Some(json_ok(id, res)),
                None => Some(json_err(id, -32602, format!("Unknown tool: {name}"))),
            }
        }
        other => Some(json_err(id, -32601, format!("Method not found: {other}"))),
    }
}

/// Serve MCP JSON-RPC 2.0 over arbitrary `BufRead`/`Write` streams (newline-delimited JSON).
pub fn serve_stdio_with<R: BufRead, W: Write>(
    paths: &HearthPaths,
    mut reader: R,
    mut writer: W,
) -> io::Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<Value>(trimmed) {
            Ok(val) => handle_rpc_message(paths, &val),
            Err(e) => Some(json_err(Value::Null, -32700, format!("Parse error: {e}"))),
        };
        if let Some(reply) = resp {
            let encoded = serde_json::to_string(&reply)?;
            writeln!(writer, "{encoded}")?;
            writer.flush()?;
        }
    }
    Ok(())
}

/// Serve MCP over process stdin/stdout.
pub fn run_mcp_stdio(paths: &HearthPaths) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_stdio_with(paths, stdin.lock(), stdout.lock())
}
