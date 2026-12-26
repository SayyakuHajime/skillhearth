//! Integration tests for SkillHearth's Rust MCP stdio server and Monty Python PTC sandbox.

use rusqlite::Connection;
use serde_json::{Value, json};
use skillhearth::config::HearthPaths;
use skillhearth::mcp::serve_stdio_with;
use skillhearth::sandbox::{SandboxOptions, run_python_sandbox};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn isolated_opts() -> SandboxOptions {
    SandboxOptions {
        worker_bin: Some(PathBuf::from(env!("CARGO_BIN_EXE_skillhearth"))),
        ..SandboxOptions::default()
    }
}

fn make_test_env(tmp: &Path) -> HearthPaths {
    let paths = HearthPaths::from_env_map(Some(tmp), None);
    fs::create_dir_all(paths.source_dir.join("memories")).unwrap();
    fs::create_dir_all(&paths.skills_dir).unwrap();
    fs::create_dir_all(&paths.hermes_dir).unwrap();
    fs::create_dir_all(&paths.claude_dir).unwrap();
    fs::create_dir_all(paths.gemini_dir.join("config")).unwrap();
    fs::create_dir_all(&paths.codex_dir).unwrap();
    fs::create_dir_all(&paths.opencode_config_dir).unwrap();

    fs::write(&paths.soul_md, "Be direct.").unwrap();
    fs::write(&paths.user_md, "Prefers Rust for runtimes.").unwrap();
    fs::write(&paths.memory_md, "Keep secrets out of outputs.").unwrap();

    let safe_skill = paths.skills_dir.join("coding/rust-helper");
    fs::create_dir_all(&safe_skill).unwrap();
    fs::write(
        safe_skill.join("SKILL.md"),
        "---\nname: rust-helper\ndescription: Rust helper skill\n---\n\nSafe instructions.\n",
    )
    .unwrap();

    // Seed a synthetic Hermes SQLite session DB containing a synthetic secret to verify redaction.
    let db_path = paths.hermes_dir.join("state.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, cwd TEXT, project_id TEXT, started_at REAL, last_activity_at REAL, hidden INTEGER DEFAULT 0);
         CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT, role TEXT, content TEXT, tool_name TEXT, timestamp REAL);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO sessions (id, title, cwd, project_id, started_at, last_activity_at, hidden) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
        ("sess-rust-001", "Migrate MCP to Rust", "/tmp/skillhearth", "", 1760000000.0_f64, 1760000100.0_f64),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO messages (session_id, role, content, tool_name, timestamp) VALUES (?1, ?2, ?3, ?4, ?5)",
        (
            "sess-rust-001",
            "user",
            "Please test secret redaction for sk-ant-FAKEKEY0123456789abcdef",
            Option::<String>::None,
            1760000010.0_f64,
        ),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO messages (session_id, role, content, tool_name, timestamp) VALUES (?1, ?2, ?3, ?4, ?5)",
        (
            "sess-rust-001",
            "assistant",
            "Done migrating SkillHearth MCP to Rust.",
            Some("terminal"),
            1760000050.0_f64,
        ),
    )
    .unwrap();

    paths
}

#[test]
fn test_sandbox_pure_python_and_inputs() {
    let tmp = TempDir::new().unwrap();
    let paths = make_test_env(tmp.path());
    let inputs = json!({"nums": [1, 2, 3, 4], "factor": 10})
        .as_object()
        .unwrap()
        .clone();
    let code = r#"
total = sum(n * factor for n in nums)
print(f"computed={total}")
{"total": total, "count": len(nums)}
"#;
    let res = run_python_sandbox(&paths, code, Some(&inputs), &isolated_opts());
    assert!(res.ok, "unexpected error: {:?}", res.error);
    assert_eq!(res.stdout.trim(), "computed=100");
    assert_eq!(res.result, json!({"total": 100, "count": 4}));
    assert_eq!(res.tool_calls, 0);

    // Without a configured worker binary in a library process, run_python_sandbox must fail closed.
    let closed = run_python_sandbox(&paths, "1 + 1", None, &SandboxOptions::default());
    assert!(!closed.ok, "library call without worker_bin must fail closed");
    assert!(
        closed
            .error
            .as_deref()
            .unwrap_or("")
            .contains("isolated sandbox worker binary unavailable"),
        "unexpected error: {:?}",
        closed.error
    );
}

#[test]
fn test_sandbox_denies_os_and_filesystem() {
    let tmp = TempDir::new().unwrap();
    let paths = make_test_env(tmp.path());

    let fs_code = r#"
from pathlib import Path
Path('/etc/passwd').read_text()
"#;
    let fs_res = run_python_sandbox(&paths, fs_code, None, &isolated_opts());
    assert!(!fs_res.ok, "filesystem read must be denied");
    assert!(
        fs_res
            .error
            .as_deref()
            .unwrap_or("")
            .contains("PermissionError"),
        "expected PermissionError, got: {:?}",
        fs_res.error
    );

    let env_code = r#"
import os
os.getenv('HOME')
"#;
    let env_res = run_python_sandbox(&paths, env_code, None, &isolated_opts());
    assert!(!env_res.ok, "os.getenv must be denied");
    assert!(
        env_res
            .error
            .as_deref()
            .unwrap_or("")
            .contains("PermissionError"),
        "expected PermissionError, got: {:?}",
        env_res.error
    );
}

#[test]
fn test_sandbox_enforces_timeout_and_call_cap() {
    let tmp = TempDir::new().unwrap();
    let paths = make_test_env(tmp.path());

    let loop_opts = SandboxOptions {
        timeout_ms: 100,
        ..isolated_opts()
    };
    let loop_res = run_python_sandbox(&paths, "while True:\n    pass", None, &loop_opts);
    assert!(!loop_res.ok, "infinite loop must terminate");

    let cap_opts = SandboxOptions {
        max_tool_calls: 2,
        ..isolated_opts()
    };
    let cap_code = r#"
for _ in range(5):
    audit_skills()
"#;
    let cap_res = run_python_sandbox(&paths, cap_code, None, &cap_opts);
    assert!(!cap_res.ok, "exceeding max_tool_calls must abort");
    assert!(
        cap_res
            .error
            .as_deref()
            .unwrap_or("")
            .contains("max host tool calls"),
        "expected max host tool calls error, got: {:?}",
        cap_res.error
    );
}

#[test]
fn test_sandbox_rejects_deep_nesting_and_exponential_dag_values() {
    let tmp = TempDir::new().unwrap();
    let paths = make_test_env(tmp.path());

    // Self-referential cycle must not crash/stack-overflow (Monty renders cycle as "[...]").
    let cyclic_res = run_python_sandbox(
        &paths,
        "a = []\na.append(a)\na",
        None,
        &isolated_opts(),
    );
    assert!(
        cyclic_res.ok,
        "self-referential list should serialize safely without crashing: {:?}",
        cyclic_res.error
    );

    // Deep nesting (> MAX_JSON_DEPTH) must fail cleanly with ValueError.
    let deep_res = run_python_sandbox(
        &paths,
        "a = 0\nfor _ in range(50):\n    a = [a]\na",
        None,
        &isolated_opts(),
    );
    assert!(!deep_res.ok, "deeply nested container must be rejected");
    assert!(
        deep_res
            .error
            .as_deref()
            .unwrap_or("")
            .contains("max nesting depth"),
        "expected max nesting depth ValueError, got: {:?}",
        deep_res.error
    );

    // Exponential shared DAG (depth 20 < 32, > 1M expanded nodes) must hit node budget.
    let dag_res = run_python_sandbox(
        &paths,
        "a = [0]\nfor _ in range(20):\n    a = [a, a]\na",
        None,
        &isolated_opts(),
    );
    assert!(!dag_res.ok, "exponential shared DAG return must fail safely");
    assert!(
        dag_res
            .error
            .as_deref()
            .unwrap_or("")
            .contains("max JSON node budget"),
        "expected max JSON node budget ValueError, got: {:?}",
        dag_res.error
    );

    // Deeply nested host-call argument must fail cleanly with ValueError.
    let deep_arg = run_python_sandbox(
        &paths,
        "a = 0\nfor _ in range(50):\n    a = [a]\nsessions_search(a)",
        None,
        &isolated_opts(),
    );
    assert!(!deep_arg.ok, "deeply nested host-call arg must fail safely");
    assert!(
        deep_arg
            .error
            .as_deref()
            .unwrap_or("")
            .contains("ValueError"),
        "expected ValueError for deeply nested host-call arg, got: {:?}",
        deep_arg.error
    );

    // Worker pool must remain healthy right after rejecting deep/DAG values.
    let ok_after = run_python_sandbox(&paths, "6 * 7", None, &isolated_opts());
    assert!(ok_after.ok, "worker should recover cleanly: {:?}", ok_after.error);
    assert_eq!(ok_after.result, json!(42));
}

#[test]
fn test_sandbox_ptc_host_tools_and_redaction() {
    let tmp = TempDir::new().unwrap();
    let paths = make_test_env(tmp.path());

    let code = r#"
audit = audit_skills()
status = sync_status()
matches = sessions_search("Rust", limit=5, source="hermes")
detail = sessions_read(matches[0]["id"], source="hermes")
brief = sessions_export(matches[0]["id"], source="hermes")
{
    "skills_scanned": audit["skills_scanned"],
    "high_findings": audit["high"],
    "source_present": status["harnesses"]["source"]["present"],
    "match_count": len(matches),
    "first_id": detail["id"],
    "redacted_read": "[REDACTED_API_KEY]" in detail["turns"][0]["text"],
    "leaked_read": "FAKEKEY" in detail["turns"][0]["text"],
    "redacted_export": "[REDACTED_API_KEY]" in brief,
    "leaked_export": "FAKEKEY" in brief,
}
"#;
    let res = run_python_sandbox(&paths, code, None, &isolated_opts());
    assert!(res.ok, "PTC script failed: {:?}", res.error);
    assert_eq!(res.tool_calls, 5);
    assert_eq!(res.result["skills_scanned"], json!(1));
    assert_eq!(res.result["high_findings"], json!(0));
    assert_eq!(res.result["source_present"], json!(true));
    assert_eq!(res.result["match_count"], json!(1));
    assert_eq!(res.result["first_id"], json!("sess-rust-001"));
    assert_eq!(res.result["redacted_read"], json!(true));
    assert_eq!(res.result["leaked_read"], json!(false));
    assert_eq!(res.result["redacted_export"], json!(true));
    assert_eq!(res.result["leaked_export"], json!(false));
}

#[test]
fn test_mcp_stdio_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let paths = make_test_env(tmp.path());

    let requests = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "clientInfo": { "name": "test" } }
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "sessions_recent",
                "arguments": {
                    "source": "hermes",
                    "limit": 5
                }
            }
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "sync_run",
                "arguments": {}
            }
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "unknown/method"
        })
        .to_string(),
        "{not valid json".to_string(),
    ];

    let input = format!("{}\n", requests.join("\n"));
    let mut out = Vec::new();
    serve_stdio_with(&paths, Cursor::new(input.as_bytes()), &mut out).unwrap();

    let lines: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect();

    // 7 input lines -> 6 responses (notifications/initialized produces no response).
    assert_eq!(lines.len(), 6);

    assert_eq!(lines[0]["id"], json!(1));
    assert_eq!(lines[0]["result"]["protocolVersion"], json!("2025-03-26"));
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], json!("skillhearth"));

    let tools = lines[1]["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "sessions_recent",
            "sessions_search",
            "sessions_read",
            "sessions_export",
            "audit_skills",
            "sync_status",
            "sync_run",
            "sandbox_python",
        ]
    );

    assert_eq!(lines[2]["id"], json!(3));
    assert_eq!(lines[2]["result"]["isError"], json!(false));
    assert_eq!(lines[2]["result"]["structuredContent"]["count"], json!(1));
    assert_eq!(
        lines[2]["result"]["structuredContent"]["sessions"][0]["id"],
        json!("sess-rust-001")
    );

    assert_eq!(lines[3]["id"], json!(4));
    assert_eq!(lines[3]["result"]["isError"], json!(false));
    assert_eq!(lines[3]["result"]["structuredContent"]["dry_run"], json!(true));

    assert_eq!(lines[4]["id"], json!(5));
    assert_eq!(lines[4]["error"]["code"], json!(-32601));

    assert_eq!(lines[5]["error"]["code"], json!(-32700));
}

#[test]
fn test_mcp_jsonrpc_conformance_and_version_negotiation() {
    let tmp = TempDir::new().unwrap();
    let paths = make_test_env(tmp.path());

    let requests = [
        // Unsupported protocolVersion negotiates to newest supported (2025-06-18).
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2099-01-01" }
        })
        .to_string(),
        // Missing jsonrpc field -> -32600.
        json!({ "id": 2, "method": "ping" }).to_string(),
        // Empty object (no method, no id) -> -32600 with id: null.
        json!({}).to_string(),
        // Invalid id type (null) -> -32600.
        json!({ "jsonrpc": "2.0", "id": null, "method": "ping" }).to_string(),
        // Unknown tool -> -32602.
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "does_not_exist", "arguments": {} }
        })
        .to_string(),
        // Non-object arguments -> -32602.
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "sync_status", "arguments": "not-an-object" }
        })
        .to_string(),
    ];

    let input = format!("{}\n", requests.join("\n"));
    let mut out = Vec::new();
    serve_stdio_with(&paths, Cursor::new(input.as_bytes()), &mut out).unwrap();

    let lines: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect();

    assert_eq!(lines.len(), 6);
    assert_eq!(lines[0]["result"]["protocolVersion"], json!("2025-06-18"));
    assert_eq!(lines[1]["error"]["code"], json!(-32600));
    assert_eq!(lines[1]["id"], json!(2));
    assert_eq!(lines[2]["error"]["code"], json!(-32600));
    assert_eq!(lines[2]["id"], Value::Null);
    assert_eq!(lines[3]["error"]["code"], json!(-32600));
    assert_eq!(lines[4]["error"]["code"], json!(-32602));
    assert_eq!(lines[4]["id"], json!(3));
    assert_eq!(lines[5]["error"]["code"], json!(-32602));
    assert_eq!(lines[5]["id"], json!(4));
}

#[test]
fn test_fts5_incremental_sync_and_secret_redaction() {
    use skillhearth::fts::{rebuild_index, search_sessions_fts};
    use skillhearth::sandbox::build_session_read_payload;
    use skillhearth::sessions::{load_session, render_handoff_markdown_opts};

    let tmp = TempDir::new().unwrap();
    let paths = make_test_env(tmp.path());

    // Initial indexed search finds our seeded session via FTS5 trigram.
    let hits = search_sessions_fts(&paths, "Migrate MCP", 10, "all").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "sess-rust-001");

    // Secrets must be redacted inside sessions-fts.db (must not match raw synthetic API key).
    let secret_hits = search_sessions_fts(&paths, "FAKEKEY012345", 10, "all").unwrap();
    assert!(secret_hits.is_empty(), "raw secrets must never be indexed in FTS5");

    // Seed a Claude JSONL session whose sessionId differs from its filename stem and includes a
    // secret straddling the 90-character title boundary (must redact BEFORE truncating!).
    let claude_proj = paths.claude_dir.join("projects/demo");
    fs::create_dir_all(&claude_proj).unwrap();
    let claude_file = claude_proj.join("filename-stem-alpha.jsonl");
    let turn1 = json!({
        "type": "user",
        "sessionId": "custom-session-uuid-999",
        "cwd": "/tmp/demo",
        "timestamp": "2026-10-01T12:00:00Z",
        "message": { "content": "Investigate alpha_v1_marker deployment pipeline issue around char seventy-five: sk-ant-BOUNDARYFAKEKEY9876543210abcdef" }
    });
    fs::write(&claude_file, format!("{turn1}\n")).unwrap();

    // First sync finds alpha_v1_marker, never leaks title secret prefix in list_recent/FTS5/read/export.
    let recent_claude = skillhearth::sessions::list_recent(&paths, 5, "claude", None);
    assert_eq!(recent_claude.len(), 1);
    assert!(
        !recent_claude[0].title.contains("BOUNDARY"),
        "list_recent leaked truncated secret prefix: {}",
        recent_claude[0].title
    );
    assert!(recent_claude[0].title.contains("[REDACTED"));

    let c1 = search_sessions_fts(&paths, "alpha_v1_marker", 10, "claude").unwrap();
    assert_eq!(c1.len(), 1);
    assert_eq!(c1[0].id, "custom-session-uuid-999");
    assert!(
        !c1[0].title.contains("BOUNDARY"),
        "FTS5 title leaked truncated secret prefix: {}",
        c1[0].title
    );
    assert!(
        search_sessions_fts(&paths, "BOUNDARYFAKE", 10, "claude")
            .unwrap()
            .is_empty()
    );
    let read_payload =
        build_session_read_payload(&paths, "custom-session-uuid-999", "claude", 10, 4000, true)
            .unwrap();
    assert!(!read_payload["title"].as_str().unwrap().contains("BOUNDARY"));
    let sess = load_session(&paths, "custom-session-uuid-999", "claude").unwrap();
    let md = render_handoff_markdown_opts(&sess, 10, 1500, true);
    assert!(!md.contains("BOUNDARY"));

    // Update the Claude JSONL file in place (size changes -> incremental update via ON CONFLICT DO UPDATE).
    let turn2 = json!({
        "type": "user",
        "sessionId": "custom-session-uuid-999",
        "cwd": "/tmp/demo",
        "timestamp": "2026-10-01T12:05:00Z",
        "message": { "content": "Updated content beta_v2_marker without old keyword" }
    });
    fs::write(&claude_file, format!("{turn2}\n")).unwrap();

    let c2_old = search_sessions_fts(&paths, "alpha_v1_marker", 10, "claude").unwrap();
    assert!(c2_old.is_empty(), "old postings must be purged on update");
    let c2_new = search_sessions_fts(&paths, "beta_v2_marker", 10, "claude").unwrap();
    assert_eq!(c2_new.len(), 1);

    // Assert FTS5 external-content integrity-check passes after incremental update,
    // and verify the cache lives in platform cache_dir (not inside canonical source_dir).
    let cache_db_path = paths.fts_cache_path();
    assert!(
        !paths.source_dir.join("sessions-fts.db").exists(),
        "sessions-fts.db must live in cache_dir, not inside canonical source_dir"
    );
    {
        let cache_conn = Connection::open(&cache_db_path).unwrap();
        cache_conn
            .execute("INSERT INTO session_fts(session_fts) VALUES('integrity-check')", [])
            .expect("FTS5 integrity-check must pass after incremental update");
    }

    // Delete the Claude JSONL file -> stale cleanup must remove exact doc_key even when sessionId != stem.
    fs::remove_file(&claude_file).unwrap();
    let c3 = search_sessions_fts(&paths, "beta_v2_marker", 10, "claude").unwrap();
    assert!(c3.is_empty(), "deleted Claude session must be removed from FTS5");
    {
        let cache_conn = Connection::open(&cache_db_path).unwrap();
        cache_conn
            .execute("INSERT INTO session_fts(session_fts) VALUES('integrity-check')", [])
            .expect("FTS5 integrity-check must pass after stale delete");
    }

    // Verify Unix 0o600 permissions on sessions-fts.db and any -wal / -shm siblings.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for suffix in ["", "-wal", "-shm"] {
            let mut os = cache_db_path.as_os_str().to_os_string();
            os.push(suffix);
            let p = Path::new(&os);
            if p.exists() {
                let mode = fs::metadata(p).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "expected 0600 on {}, got {:o}", p.display(), mode);
            }
        }
    }

    // Insert a brand-new session into Hermes state.db; incremental stamp check must detect it.
    let db_path = paths.hermes_dir.join("state.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute(
        "INSERT INTO sessions (id, title, cwd, project_id, started_at, last_activity_at, hidden) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
        ("sess-fts-002", "SQLite FTS5 Trigram Upgrade", "/tmp/skillhearth", "", 1760000200.0_f64, 1760000300.0_f64),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO messages (session_id, role, content, tool_name, timestamp) VALUES (?1, ?2, ?3, ?4, ?5)",
        ("sess-fts-002", "user", "Trigram lookup works in sub-5ms", Option::<String>::None, 1760000250.0_f64),
    )
    .unwrap();
    drop(conn);

    let hits2 = search_sessions_fts(&paths, "sub-5ms", 10, "hermes").unwrap();
    assert_eq!(hits2.len(), 1);
    assert_eq!(hits2[0].id, "sess-fts-002");

    // Mutate only sess-fts-002 (bump last_activity_at + add message) and verify per-session
    // incremental update preserves sess-rust-001 and passes FTS5 integrity-check.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT INTO messages (session_id, role, content, tool_name, timestamp) VALUES (?1, ?2, ?3, ?4, ?5)",
            ("sess-fts-002", "assistant", "Incremental delta upsert token delta_xyz_99", Option::<String>::None, 1760000350.0_f64),
        )
        .unwrap();
        conn.execute(
            "UPDATE sessions SET last_activity_at = ?1 WHERE id = ?2",
            (1760000400.0_f64, "sess-fts-002"),
        )
        .unwrap();
    }
    let hits3 = search_sessions_fts(&paths, "delta_xyz_99", 10, "hermes").unwrap();
    assert_eq!(hits3.len(), 1);
    assert_eq!(hits3[0].id, "sess-fts-002");
    assert_eq!(
        search_sessions_fts(&paths, "Migrate MCP", 10, "hermes").unwrap().len(),
        1
    );
    // Delete sess-fts-002 from Hermes DB and verify incremental delete removes it cleanly.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute("DELETE FROM sessions WHERE id = ?1", ["sess-fts-002"])
            .unwrap();
    }
    assert!(
        search_sessions_fts(&paths, "delta_xyz_99", 10, "hermes")
            .unwrap()
            .is_empty()
    );
    {
        let cache_conn = Connection::open(&cache_db_path).unwrap();
        cache_conn
            .execute("INSERT INTO session_fts(session_fts) VALUES('integrity-check')", [])
            .expect("FTS5 integrity-check must pass after incremental SQLite update & delete");
    }

    // Legacy cache inside source_dir should be cleaned up on rebuild_index.
    let legacy_cache = paths.source_dir.join("sessions-fts.db");
    fs::write(&legacy_cache, b"legacy").unwrap();
    let (count, cache_path) = rebuild_index(&paths).unwrap();
    assert_eq!(count, 1);
    assert_eq!(cache_path, cache_db_path);
    assert!(cache_path.exists());
    assert!(!legacy_cache.exists(), "rebuild_index must clean up legacy source_dir cache");
    {
        let cache_conn = Connection::open(&cache_db_path).unwrap();
        cache_conn
            .execute("INSERT INTO session_fts(session_fts) VALUES('integrity-check')", [])
            .expect("FTS5 integrity-check must pass after parallel bulk rebuild");
    }
}

#[test]
fn test_sandbox_watchdog_fail_closed_and_cli_read_redaction() {
    use std::process::Command;
    use std::time::Instant;

    let tmp = TempDir::new().unwrap();
    let paths = make_test_env(tmp.path());
    let bin = env!("CARGO_BIN_EXE_skillhearth");

    // 1. Fail-closed when isolated worker binary cannot be spawned.
    let fail_out = Command::new(bin)
        .args(["sandbox", "1 + 1", "--json"])
        .env("HOME", tmp.path())
        .env("SKILLHEARTH_HOME", &paths.source_dir)
        .env("SKILLHEARTH_WORKER_BIN", tmp.path().join("no-such-worker"))
        .output()
        .unwrap();
    assert!(!fail_out.status.success());
    let fail_json: Value = serde_json::from_slice(&fail_out.stdout).unwrap();
    assert_eq!(fail_json["ok"], json!(false));
    assert!(
        fail_json["error"]
            .as_str()
            .unwrap_or("")
            .contains("failed to spawn isolated sandbox worker"),
        "expected fail-closed spawn error, got: {fail_json}"
    );

    // 2. Parent-side hard watchdog kills a genuinely stalled worker process promptly.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let fake_worker = tmp.path().join("hang-worker.sh");
        fs::write(&fake_worker, "#!/bin/sh\nexec sleep 30\n").unwrap();
        fs::set_permissions(&fake_worker, fs::Permissions::from_mode(0o755)).unwrap();

        let started = Instant::now();
        let hang_out = Command::new(bin)
            .args(["sandbox", "1 + 1", "--timeout-ms", "100", "--json"])
            .env("HOME", tmp.path())
            .env("SKILLHEARTH_HOME", &paths.source_dir)
            .env("SKILLHEARTH_WORKER_BIN", &fake_worker)
            .output()
            .unwrap();
        let elapsed = started.elapsed();
        assert!(!hang_out.status.success());
        assert!(
            elapsed.as_secs() < 5,
            "watchdog took too long to kill hung worker: {elapsed:?}"
        );
        let hang_json: Value = serde_json::from_slice(&hang_out.stdout).unwrap();
        assert_eq!(hang_json["ok"], json!(false));
        assert!(
            hang_json["error"]
                .as_str()
                .unwrap_or("")
                .contains("TimeoutError"),
            "expected TimeoutError from watchdog, got: {hang_json}"
        );
    }

    // 3. `skillhearth sessions read` redacts secrets by default and honors `--no-redact`.
    let read_out = Command::new(bin)
        .args(["sessions", "read", "sess-rust-001", "--source", "hermes"])
        .env("HOME", tmp.path())
        .env("SKILLHEARTH_HOME", &paths.source_dir)
        .env("HERMES_HOME", &paths.hermes_dir)
        .output()
        .unwrap();
    assert!(read_out.status.success());
    let read_txt = String::from_utf8_lossy(&read_out.stdout);
    assert!(read_txt.contains("[REDACTED_API_KEY]"));
    assert!(!read_txt.contains("FAKEKEY"));

    let raw_out = Command::new(bin)
        .args([
            "sessions",
            "read",
            "sess-rust-001",
            "--source",
            "hermes",
            "--no-redact",
        ])
        .env("HOME", tmp.path())
        .env("SKILLHEARTH_HOME", &paths.source_dir)
        .env("HERMES_HOME", &paths.hermes_dir)
        .output()
        .unwrap();
    assert!(raw_out.status.success());
    let raw_txt = String::from_utf8_lossy(&raw_out.stdout);
    assert!(raw_txt.contains("FAKEKEY"));
}

#[test]
fn test_subprocess_worker_oom_isolation_and_recovery() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    let tmp = TempDir::new().unwrap();
    let paths = make_test_env(tmp.path());
    let bin = env!("CARGO_BIN_EXE_skillhearth");

    let mut child = Command::new(bin)
        .arg("mcp")
        .env("HOME", tmp.path())
        .env("SKILLHEARTH_HOME", &paths.source_dir)
        .env("HERMES_HOME", &paths.hermes_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let mut rpc = |req: Value| -> Value {
        writeln!(stdin, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(line.trim()).unwrap()
    };

    // 1. Trigger a hard memory limit blowup (allocate > 20 MiB with a 4 MiB cap).
    let oom_resp = rpc(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "sandbox_python",
            "arguments": {
                "code": "data = ['x' * 1024 for _ in range(30000)]\nlen(data)",
                "max_memory_mb": 4
            }
        }
    }));
    assert_eq!(oom_resp["result"]["isError"], json!(true));
    let err_txt = oom_resp["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(
        err_txt.contains("MemoryError") || err_txt.contains("memory limit"),
        "expected MemoryError, got: {err_txt}"
    );

    // 2. Same MCP server process MUST still be alive and recover by spawning a fresh warm worker!
    let ok_resp = rpc(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "sandbox_python",
            "arguments": {
                "code": "len(sessions_search('Migrate MCP', source='hermes')) + 41"
            }
        }
    }));
    assert_eq!(ok_resp["result"]["isError"], json!(false), "resp={ok_resp}");
    assert_eq!(ok_resp["result"]["structuredContent"]["result"], json!(42));
    assert_eq!(ok_resp["result"]["structuredContent"]["tool_calls"], json!(1));

    drop(stdin);
    let _ = child.wait();
}
