//! Rust-backed Python sandbox for Programmatic Tool Calling (PTC) powered by Pydantic Monty.
//!
//! Security & isolation model:
//! - Deny-by-default: zero ambient OS, filesystem, env, or network authority (`OsCall` is always denied).
//! - Subprocess crash & OOM isolation: executes untrusted Python inside a warm child worker process
//!   (`skillhearth __sandbox-worker`) armed with `monty-alloc`'s hard allocator memory ceiling
//!   (`OOM_EXIT_CODE = 65`) and a parent-side watchdog kill timer. If untrusted code triggers OOM
//!   or aborts, only the worker dies and the parent MCP/CLI process stays alive and respawns cleanly.
//! - Read-only host tools: exposes SkillHearth's session, audit, and status functions via JSON-line
//!   RPC back to the parent process so host tools run outside the worker's memory cap.

use crate::audit::{audit_skills, collect_skills_inventory, estimate_skill_budget};
use crate::config::HearthPaths;
use crate::sessions::{
    clean_redacted_title, clean_title, list_recent, load_session, redact_secrets,
    render_handoff_markdown_opts, search_sessions,
};
use crate::sync::{sync_mcp, sync_skills};
use monty::{MontyRun, RunProgress};
use monty_types::{
    CallArgs, CompileOptions, ExcType, ExtFunctionResult, MontyException, MontyObject,
    NameLookupResult, OOM_EXIT_CODE, ObjectRef, PrintWriter, ResourceLimits, ResourceTracker,
    memory_limit_with_headroom,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const DEFAULT_TIMEOUT_MS: u64 = 5_000;
pub const MAX_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_MAX_TOOL_CALLS: usize = 32;
pub const MAX_TOOL_CALLS_CAP: usize = 64;
pub const DEFAULT_MAX_MEMORY_MB: usize = 64;
pub const MIN_MAX_MEMORY_MB: usize = 4;
pub const MAX_MEMORY_MB_CAP: usize = 256;
pub const MAX_STDOUT_BYTES: usize = 256 * 1024;
pub const MAX_RECURSION_DEPTH: usize = 200;
const MAX_WORKER_LINE_BYTES: u64 = 16 * 1024 * 1024;
const WATCHDOG_GRACE_MS: u64 = 500;
const MAX_JSON_DEPTH: usize = 32;
const MAX_JSON_NODES: usize = 100_000;

static WORKER_CAPABLE: AtomicBool = AtomicBool::new(false);

/// Register that the current process is the `skillhearth` executable supporting
/// `__sandbox-worker` and `monty-alloc::LimitedAllocator`.
///
/// Called automatically by `skillhearth`'s `main()` so renamed binaries (for example
/// `skillhearth-linux-x86_64`) keep full subprocess isolation without relying on filename checks.
pub fn mark_worker_capable() {
    WORKER_CAPABLE.store(true, Ordering::Release);
}

/// Built-in read-only SkillHearth host functions available inside `sandbox_python`.
pub const SANDBOX_HOST_FUNCTIONS: &[(&str, &str)] = &[
    (
        "sessions_recent",
        "sessions_recent(limit=15, source='all', project=None) -> list[dict]",
    ),
    (
        "sessions_search",
        "sessions_search(query, limit=15, source='all') -> list[dict]",
    ),
    (
        "sessions_read",
        "sessions_read(id, source='all', tail=20, max_chars=4000) -> dict | None",
    ),
    (
        "sessions_export",
        "sessions_export(id, source='all', tail=12, max_chars=1500) -> str | None",
    ),
    (
        "audit_skills",
        "audit_skills() -> dict with skills_scanned, est_listing_tokens, duplicates, high, medium, findings",
    ),
    (
        "sync_status",
        "sync_status() -> dict with harnesses, skills budget/pending, and mcp status",
    ),
];

#[derive(Debug, Clone)]
pub struct SandboxOptions {
    pub timeout_ms: u64,
    pub max_tool_calls: usize,
    pub max_memory_mb: usize,
    pub max_stdout_bytes: usize,
    pub allow_host_tools: bool,
    /// Optional explicit path to the `skillhearth` executable used to spawn isolated
    /// `__sandbox-worker` subprocesses. When `None`, falls back to `SKILLHEARTH_WORKER_BIN`
    /// or `std::env::current_exe()` (when `mark_worker_capable()` was registered by `main()`).
    pub worker_bin: Option<PathBuf>,
}

impl Default for SandboxOptions {
    fn default() -> Self {
        Self {
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_tool_calls: DEFAULT_MAX_TOOL_CALLS,
            max_memory_mb: DEFAULT_MAX_MEMORY_MB,
            max_stdout_bytes: MAX_STDOUT_BYTES,
            allow_host_tools: true,
            worker_bin: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxResult {
    pub ok: bool,
    pub stdout: String,
    pub result: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub tool_calls: usize,
    pub duration_ms: u64,
}

fn json_to_monty(val: &Value) -> MontyObject {
    match val {
        Value::Null => MontyObject::none(),
        Value::Bool(b) => MontyObject::bool(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                MontyObject::int(i)
            } else if let Some(u) = n.as_u64() {
                if u <= i64::MAX as u64 {
                    MontyObject::int(u as i64)
                } else {
                    MontyObject::float(u as f64)
                }
            } else {
                MontyObject::float(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => MontyObject::string(s.clone()),
        Value::Array(arr) => MontyObject::list(arr.iter().map(json_to_monty)),
        Value::Object(map) => MontyObject::dict(
            map.iter()
                .map(|(k, v)| (MontyObject::string(k.clone()), json_to_monty(v))),
        ),
    }
}

fn object_ref_to_json_bounded(
    obj: &ObjectRef<'_>,
    depth: usize,
    remaining_nodes: &mut usize,
) -> Result<Value, String> {
    if depth > MAX_JSON_DEPTH {
        return Err(format!(
            "ValueError: sandbox value exceeded max nesting depth ({MAX_JSON_DEPTH}) (cyclic or deeply nested container)"
        ));
    }
    if *remaining_nodes == 0 {
        return Err(format!(
            "ValueError: sandbox value exceeded max JSON node budget ({MAX_JSON_NODES})"
        ));
    }
    *remaining_nodes -= 1;

    if obj.type_name() == "NoneType" {
        return Ok(Value::Null);
    }
    if let Some(b) = obj.as_bool() {
        return Ok(Value::Bool(b));
    }
    if let Some(i) = obj.as_int() {
        return Ok(json!(i));
    }
    if let Some(f) = obj.as_float() {
        return Ok(serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(f.to_string())));
    }
    if let Some(s) = obj.as_str() {
        return Ok(Value::String(s.to_string()));
    }
    if let Some(items) = obj.items() {
        let mut out = Vec::with_capacity(items.len().min(*remaining_nodes));
        for item in items.iter() {
            out.push(object_ref_to_json_bounded(
                item,
                depth + 1,
                remaining_nodes,
            )?);
        }
        return Ok(Value::Array(out));
    }
    if let Some(pairs) = obj.pairs() {
        let mut map = Map::new();
        for (k, v) in pairs {
            let key = k
                .as_str()
                .map(ToString::to_string)
                .unwrap_or_else(|| k.py_repr());
            let val = object_ref_to_json_bounded(&v, depth + 1, remaining_nodes)?;
            map.insert(key, val);
        }
        return Ok(Value::Object(map));
    }
    Ok(Value::String(obj.py_repr()))
}

fn monty_to_json(obj: &MontyObject) -> Result<Value, String> {
    let mut remaining = MAX_JSON_NODES;
    object_ref_to_json_bounded(&obj.as_ref(), 0, &mut remaining)
}

pub fn build_status_payload(paths: &HearthPaths) -> Value {
    let harnesses: [(&str, &Path); 7] = [
        ("source", &paths.source_dir),
        ("hermes", &paths.hermes_dir),
        ("t3", &paths.t3_dir),
        ("claude", &paths.claude_dir),
        ("gemini", &paths.gemini_dir),
        ("codex", &paths.codex_dir),
        ("opencode", &paths.opencode_config_dir),
    ];
    let skill_preview = sync_skills(paths, true);
    let (items, dups) = collect_skills_inventory(paths);
    let budget = estimate_skill_budget(&items, 220);
    let mcp_preview = sync_mcp(paths, true);
    let mut harness_map = Map::new();
    for (name, path) in harnesses {
        harness_map.insert(
            name.to_string(),
            json!({"present": path.exists(), "path": path.display().to_string()}),
        );
    }
    json!({
        "source_dir": paths.source_dir.display().to_string(),
        "is_hermes_source": paths.is_hermes_source(),
        "harnesses": harness_map,
        "skills": {
            "inventory_count": budget.count,
            "est_listing_tokens": budget.est_tokens,
            "duplicates": dups.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            "missing_description": budget.missing_desc.len(),
            "oversized": budget.oversized.len(),
            "pending": skill_preview,
        },
        "mcp": mcp_preview,
    })
}

pub fn build_audit_payload(paths: &HearthPaths) -> Value {
    let findings = audit_skills(paths);
    let (items, dups) = collect_skills_inventory(paths);
    let budget = estimate_skill_budget(&items, 220);
    let high_cnt = findings.iter().filter(|f| f.severity == "HIGH").count();
    let med_cnt = findings.iter().filter(|f| f.severity == "MEDIUM").count();
    json!({
        "skills_scanned": items.len(),
        "est_listing_tokens": budget.est_tokens,
        "duplicates": dups.iter().map(|(k, _)| k).collect::<Vec<_>>(),
        "high": high_cnt,
        "medium": med_cnt,
        "findings": findings,
    })
}

pub fn build_session_read_payload(
    paths: &HearthPaths,
    id: &str,
    source: &str,
    tail: usize,
    max_chars: usize,
    redact: bool,
) -> Option<Value> {
    let sess = load_session(paths, id, source)?;
    let total = sess.turns.len();
    let turns = if tail > 0 && total > tail {
        &sess.turns[total - tail..]
    } else {
        sess.turns.as_slice()
    };
    let rendered_turns: Vec<Value> = turns
        .iter()
        .map(|t| {
            let mut seen = HashSet::new();
            let uniq_tools: Vec<&str> = t
                .tools
                .iter()
                .filter(|x| seen.insert(x.as_str()))
                .map(String::as_str)
                .collect();
            let raw = if redact {
                redact_secrets(&t.text)
            } else {
                t.text.clone()
            };
            let text: String = raw.chars().take(max_chars).collect();
            json!({
                "role": t.role,
                "ts": t.ts,
                "tools": uniq_tools,
                "text": text,
            })
        })
        .collect();
    let title = if redact {
        clean_redacted_title(Some(&sess.title), 90)
    } else {
        clean_title(Some(&sess.title), 90)
    };
    Some(json!({
        "harness": sess.harness,
        "id": sess.id,
        "title": title,
        "project": sess.project,
        "updated": sess.updated,
        "total_turns": total,
        "turns": rendered_turns,
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SerializedCallArgs {
    args: Vec<Value>,
    kwargs: Map<String, Value>,
}

fn serialize_call_args(args: &CallArgs) -> Result<SerializedCallArgs, String> {
    let mut remaining = MAX_JSON_NODES;
    let mut pos = Vec::new();
    for a in args.args() {
        pos.push(object_ref_to_json_bounded(&a, 0, &mut remaining)?);
    }
    let mut kw = Map::new();
    for (k, v) in args.kwargs() {
        let key = k
            .as_str()
            .map(ToString::to_string)
            .unwrap_or_else(|| k.py_repr());
        let val = object_ref_to_json_bounded(&v, 0, &mut remaining)?;
        kw.insert(key, val);
    }
    Ok(SerializedCallArgs {
        args: pos,
        kwargs: kw,
    })
}

fn get_json_arg_str(call: &SerializedCallArgs, pos: usize, kw: &str) -> Option<String> {
    call.kwargs
        .get(kw)
        .or_else(|| call.args.get(pos))
        .and_then(|v| v.as_str().map(ToString::to_string))
}

fn get_json_arg_usize(
    call: &SerializedCallArgs,
    pos: usize,
    kw: &str,
    default: usize,
) -> Result<usize, (String, String)> {
    let Some(val) = call.kwargs.get(kw).or_else(|| call.args.get(pos)) else {
        return Ok(default);
    };
    if val.is_null() {
        return Ok(default);
    }
    let Some(i) = val.as_i64() else {
        return Err((
            "TypeError".to_string(),
            format!("argument '{kw}' must be an int"),
        ));
    };
    if i < 0 {
        return Err((
            "ValueError".to_string(),
            format!("argument '{kw}' must be >= 0"),
        ));
    }
    Ok(i as usize)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum HostDispatchOutcome {
    Return(Value),
    Error { exc_type: String, message: String },
    NotFound(String),
}

fn dispatch_host_function_json(
    paths: &HearthPaths,
    name: &str,
    call: &SerializedCallArgs,
) -> HostDispatchOutcome {
    match name {
        "sessions_recent" => {
            let limit = match get_json_arg_usize(call, 0, "limit", 15) {
                Ok(v) => v.min(200),
                Err((exc_type, message)) => {
                    return HostDispatchOutcome::Error { exc_type, message };
                }
            };
            let source =
                get_json_arg_str(call, 1, "source").unwrap_or_else(|| "all".to_string());
            let project = get_json_arg_str(call, 2, "project");
            let items = list_recent(paths, limit, &source, project.as_deref());
            HostDispatchOutcome::Return(json!(items))
        }
        "sessions_search" => {
            let Some(query) = get_json_arg_str(call, 0, "query") else {
                return HostDispatchOutcome::Error {
                    exc_type: "TypeError".to_string(),
                    message: "sessions_search() missing required argument 'query' (str)"
                        .to_string(),
                };
            };
            let limit = match get_json_arg_usize(call, 1, "limit", 15) {
                Ok(v) => v.min(200),
                Err((exc_type, message)) => {
                    return HostDispatchOutcome::Error { exc_type, message };
                }
            };
            let source =
                get_json_arg_str(call, 2, "source").unwrap_or_else(|| "all".to_string());
            let items = search_sessions(paths, &query, limit, &source);
            HostDispatchOutcome::Return(json!(items))
        }
        "sessions_read" => {
            let Some(id) = get_json_arg_str(call, 0, "id") else {
                return HostDispatchOutcome::Error {
                    exc_type: "TypeError".to_string(),
                    message: "sessions_read() missing required argument 'id' (str)".to_string(),
                };
            };
            let source =
                get_json_arg_str(call, 1, "source").unwrap_or_else(|| "all".to_string());
            let tail = match get_json_arg_usize(call, 2, "tail", 20) {
                Ok(v) => v.min(200),
                Err((exc_type, message)) => {
                    return HostDispatchOutcome::Error { exc_type, message };
                }
            };
            let max_chars = match get_json_arg_usize(call, 3, "max_chars", 4000) {
                Ok(v) => v.min(50_000),
                Err((exc_type, message)) => {
                    return HostDispatchOutcome::Error { exc_type, message };
                }
            };
            match build_session_read_payload(paths, &id, &source, tail, max_chars, true) {
                Some(v) => HostDispatchOutcome::Return(v),
                None => HostDispatchOutcome::Return(Value::Null),
            }
        }
        "sessions_export" => {
            let Some(id) = get_json_arg_str(call, 0, "id") else {
                return HostDispatchOutcome::Error {
                    exc_type: "TypeError".to_string(),
                    message: "sessions_export() missing required argument 'id' (str)".to_string(),
                };
            };
            let source =
                get_json_arg_str(call, 1, "source").unwrap_or_else(|| "all".to_string());
            let tail = match get_json_arg_usize(call, 2, "tail", 12) {
                Ok(v) => v.min(200),
                Err((exc_type, message)) => {
                    return HostDispatchOutcome::Error { exc_type, message };
                }
            };
            let max_chars = match get_json_arg_usize(call, 3, "max_chars", 1500) {
                Ok(v) => v.min(20_000),
                Err((exc_type, message)) => {
                    return HostDispatchOutcome::Error { exc_type, message };
                }
            };
            match load_session(paths, &id, &source) {
                Some(sess) => {
                    let md = render_handoff_markdown_opts(&sess, tail, max_chars, true);
                    HostDispatchOutcome::Return(Value::String(md))
                }
                None => HostDispatchOutcome::Return(Value::Null),
            }
        }
        "audit_skills" => HostDispatchOutcome::Return(build_audit_payload(paths)),
        "sync_status" => HostDispatchOutcome::Return(build_status_payload(paths)),
        _ => HostDispatchOutcome::NotFound(name.to_string()),
    }
}

fn outcome_to_ext_result(outcome: HostDispatchOutcome) -> ExtFunctionResult {
    match outcome {
        HostDispatchOutcome::Return(v) => ExtFunctionResult::Return(json_to_monty(&v)),
        HostDispatchOutcome::Error { exc_type, message } => {
            let ty = match exc_type.as_str() {
                "TypeError" => ExcType::TypeError,
                "ValueError" => ExcType::ValueError,
                "PermissionError" => ExcType::PermissionError,
                "TimeoutError" => ExcType::TimeoutError,
                _ => ExcType::RuntimeError,
            };
            ExtFunctionResult::Error(MontyException::new(ty, Some(message)))
        }
        HostDispatchOutcome::NotFound(n) => ExtFunctionResult::NotFound(n),
    }
}

/// Core Monty execution loop parameterized by a host-function callback.
fn execute_monty_core<F>(
    code: &str,
    inputs: Option<&Map<String, Value>>,
    opts: &SandboxOptions,
    arm_allocator_limit: bool,
    mut on_host_call: F,
) -> SandboxResult
where
    F: FnMut(&str, &SerializedCallArgs) -> HostDispatchOutcome,
{
    let started = Instant::now();
    let timeout_ms = opts.timeout_ms.clamp(50, MAX_TIMEOUT_MS);
    let max_calls = opts.max_tool_calls.min(MAX_TOOL_CALLS_CAP);
    let max_mem_bytes = opts
        .max_memory_mb
        .clamp(MIN_MAX_MEMORY_MB, MAX_MEMORY_MB_CAP)
        .saturating_mul(1024 * 1024);
    let max_stdout = opts.max_stdout_bytes.min(1024 * 1024);

    if arm_allocator_limit {
        let budget = memory_limit_with_headroom(Some(max_mem_bytes), false);
        if let Err(e) = monty_alloc::set_hard_limit(budget) {
            return SandboxResult {
                ok: false,
                stdout: String::new(),
                result: Value::Null,
                error: Some(format!(
                    "RuntimeError: failed to arm hard memory limit: {e}"
                )),
                tool_calls: 0,
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
    }

    let mut input_names = Vec::new();
    let mut input_vals = Vec::new();
    if let Some(map) = inputs {
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort();
        for k in keys {
            input_names.push(k.clone());
            input_vals.push(json_to_monty(&map[k]));
        }
    }

    let runner = match MontyRun::new(
        code.to_string(),
        "sandbox.py",
        input_names,
        CompileOptions::default(),
    ) {
        Ok(r) => r,
        Err(exc) => {
            if arm_allocator_limit {
                let _ = monty_alloc::set_hard_limit(None);
            }
            return SandboxResult {
                ok: false,
                stdout: String::new(),
                result: Value::Null,
                error: Some(exc.to_string()),
                tool_calls: 0,
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
    };

    let feed_limit = Duration::from_millis(timeout_ms);
    let turn_limit = feed_limit;
    let limits = ResourceLimits::default()
        .max_feed_duration(feed_limit)
        .max_turn_duration(turn_limit)
        .max_memory(max_mem_bytes)
        .max_recursion_depth(MAX_RECURSION_DEPTH)
        .max_suspensions(max_calls.saturating_add(16));
    let tracker = ResourceTracker::new(limits);

    let mut stdout = String::new();
    let mut tool_calls = 0usize;
    let mut suspensions = 0usize;
    let max_suspensions = max_calls.saturating_add(32);

    let mut step = runner.start(
        input_vals,
        tracker,
        PrintWriter::CollectString(&mut stdout, Some(max_stdout)),
    );

    let final_res = loop {
        match step {
            Ok(RunProgress::Complete(val)) => match monty_to_json(&val) {
                Ok(json_val) => {
                    break SandboxResult {
                        ok: true,
                        stdout,
                        result: json_val,
                        error: None,
                        tool_calls,
                        duration_ms: started.elapsed().as_millis() as u64,
                    };
                }
                Err(err_msg) => {
                    break SandboxResult {
                        ok: false,
                        stdout,
                        result: Value::Null,
                        error: Some(err_msg),
                        tool_calls,
                        duration_ms: started.elapsed().as_millis() as u64,
                    };
                }
            },
            Ok(RunProgress::NameLookup(lookup)) => {
                suspensions += 1;
                if suspensions > max_suspensions {
                    break SandboxResult {
                        ok: false,
                        stdout,
                        result: Value::Null,
                        error: Some(format!(
                            "RuntimeError: exceeded max sandbox suspension budget ({max_suspensions})"
                        )),
                        tool_calls,
                        duration_ms: started.elapsed().as_millis() as u64,
                    };
                }
                let res = if opts.allow_host_tools && lookup.object_id().is_none() {
                    if let Some((fname, doc)) = SANDBOX_HOST_FUNCTIONS
                        .iter()
                        .find(|(n, _)| *n == lookup.name)
                    {
                        NameLookupResult::Value(MontyObject::function(
                            (*fname).to_string(),
                            Some((*doc).to_string()),
                        ))
                    } else {
                        NameLookupResult::Undefined
                    }
                } else {
                    NameLookupResult::Undefined
                };
                step = lookup.resume(
                    res,
                    PrintWriter::CollectString(&mut stdout, Some(max_stdout)),
                );
            }
            Ok(RunProgress::FunctionCall(call)) => {
                if started.elapsed() > feed_limit {
                    break SandboxResult {
                        ok: false,
                        stdout,
                        result: Value::Null,
                        error: Some(format!(
                            "TimeoutError: sandbox exceeded {timeout_ms}ms wall limit"
                        )),
                        tool_calls,
                        duration_ms: started.elapsed().as_millis() as u64,
                    };
                }
                tool_calls += 1;
                if tool_calls > max_calls {
                    let exc = MontyException::new(
                        ExcType::RuntimeError,
                        Some(format!("exceeded max host tool calls ({max_calls})")),
                    );
                    step = call.abort(
                        exc,
                        PrintWriter::CollectString(&mut stdout, Some(max_stdout)),
                    );
                    continue;
                }
                let res = if opts.allow_host_tools && call.object_id.is_none() {
                    match serialize_call_args(&call.args) {
                        Ok(serialized) => {
                            outcome_to_ext_result(on_host_call(&call.function_name, &serialized))
                        }
                        Err(msg) => ExtFunctionResult::Error(MontyException::new(
                            ExcType::ValueError,
                            Some(msg),
                        )),
                    }
                } else {
                    ExtFunctionResult::NotFound(call.function_name.clone())
                };
                step = call.resume(
                    res,
                    PrintWriter::CollectString(&mut stdout, Some(max_stdout)),
                );
            }
            Ok(RunProgress::OsCall(os_call)) => {
                let exc = MontyException::new(
                    ExcType::PermissionError,
                    Some(
                        "OS, filesystem, environment, and network access are disabled in the SkillHearth Monty sandbox"
                            .to_string(),
                    ),
                );
                step = os_call.resume(
                    ExtFunctionResult::Error(exc),
                    PrintWriter::CollectString(&mut stdout, Some(max_stdout)),
                );
            }
            Ok(RunProgress::ResolveFutures(_)) => {
                break SandboxResult {
                    ok: false,
                    stdout,
                    result: Value::Null,
                    error: Some(
                        "NotImplementedError: async host futures are not supported in sandbox"
                            .to_string(),
                    ),
                    tool_calls,
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
            Err(exc) => {
                break SandboxResult {
                    ok: false,
                    stdout,
                    result: Value::Null,
                    error: Some(exc.to_string()),
                    tool_calls,
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
        }
    };

    if arm_allocator_limit {
        let _ = monty_alloc::set_hard_limit(None);
    }
    final_res
}

// ---------- SUBPROCESS WORKER PROTOCOL ----------

#[derive(Debug, Serialize, Deserialize)]
struct WorkerRunRequest {
    code: String,
    inputs: Option<Map<String, Value>>,
    timeout_ms: u64,
    max_tool_calls: usize,
    max_memory_mb: usize,
    max_stdout_bytes: usize,
    allow_host_tools: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WorkerOutbound {
    HostCall {
        name: String,
        call: SerializedCallArgs,
    },
    Done {
        result: SandboxResult,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct WorkerHostReply {
    outcome: HostDispatchOutcome,
}

/// Entry point for the hidden `skillhearth __sandbox-worker` subprocess.
/// Arms `monty-alloc` hard memory limits per run and proxies host calls to the parent.
pub fn run_sandbox_worker_stdio() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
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
        let Ok(req) = serde_json::from_str::<WorkerRunRequest>(trimmed) else {
            let err_res = SandboxResult {
                ok: false,
                stdout: String::new(),
                result: Value::Null,
                error: Some("RuntimeError: invalid sandbox worker request".to_string()),
                tool_calls: 0,
                duration_ms: 0,
            };
            writeln!(
                writer,
                "{}",
                serde_json::to_string(&WorkerOutbound::Done { result: err_res })?
            )?;
            writer.flush()?;
            continue;
        };

        let opts = SandboxOptions {
            timeout_ms: req.timeout_ms,
            max_tool_calls: req.max_tool_calls,
            max_memory_mb: req.max_memory_mb,
            max_stdout_bytes: req.max_stdout_bytes,
            allow_host_tools: req.allow_host_tools,
            worker_bin: None,
        };

        let res = execute_monty_core(
            &req.code,
            req.inputs.as_ref(),
            &opts,
            true,
            |name, call| {
                let outbound = WorkerOutbound::HostCall {
                    name: name.to_string(),
                    call: call.clone(),
                };
                if let Ok(encoded) = serde_json::to_string(&outbound)
                    && writeln!(writer, "{encoded}").is_ok()
                    && writer.flush().is_ok()
                {
                    let mut reply_line = String::new();
                    if let Ok(read_n) = reader.read_line(&mut reply_line)
                        && read_n > 0
                        && let Ok(reply) = serde_json::from_str::<WorkerHostReply>(reply_line.trim())
                    {
                        return reply.outcome;
                    }
                }
                HostDispatchOutcome::Error {
                    exc_type: "RuntimeError".to_string(),
                    message: "host RPC channel closed".to_string(),
                }
            },
        );

        let done = WorkerOutbound::Done { result: res };
        writeln!(writer, "{}", serde_json::to_string(&done)?)?;
        writer.flush()?;
    }

    Ok(())
}

enum WorkerReadMsg {
    Line(String),
    Oversized,
    Eof,
    Err,
}

enum WorkerWriteErr {
    Oversized,
    Timeout,
    BrokenPipe,
}

struct WarmWorker {
    exe: PathBuf,
    child: Child,
    write_tx: Option<Sender<String>>,
    write_ack_rx: Receiver<bool>,
    rx: Receiver<WorkerReadMsg>,
    reader_thread: Option<JoinHandle<()>>,
    writer_thread: Option<JoinHandle<()>>,
}

impl WarmWorker {
    fn spawn(exe: &Path) -> io::Result<Self> {
        let mut child = Command::new(exe)
            .arg("__sandbox-worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("missing worker stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing worker stdout"))?;

        let (write_tx, write_rx) = mpsc::channel::<String>();
        let (write_ack_tx, write_ack_rx) = mpsc::channel::<bool>();
        let writer_thread = thread::spawn(move || {
            while let Ok(payload) = write_rx.recv() {
                let ok = writeln!(stdin, "{payload}").is_ok() && stdin.flush().is_ok();
                let _ = write_ack_tx.send(ok);
                if !ok {
                    break;
                }
            }
        });

        let (tx, rx) = mpsc::channel();
        let reader_thread = thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                let res = (&mut reader)
                    .take(MAX_WORKER_LINE_BYTES + 1)
                    .read_until(b'\n', &mut buf);
                match res {
                    Ok(0) => {
                        let _ = tx.send(WorkerReadMsg::Eof);
                        break;
                    }
                    Ok(_) => {
                        if (buf.len() as u64) > MAX_WORKER_LINE_BYTES {
                            let _ = tx.send(WorkerReadMsg::Oversized);
                            break;
                        }
                        match String::from_utf8(std::mem::take(&mut buf)) {
                            Ok(line) => {
                                if tx.send(WorkerReadMsg::Line(line)).is_err() {
                                    break;
                                }
                            }
                            Err(_) => {
                                let _ = tx.send(WorkerReadMsg::Err);
                                break;
                            }
                        }
                    }
                    Err(_) => {
                        let _ = tx.send(WorkerReadMsg::Err);
                        break;
                    }
                }
            }
        });
        Ok(Self {
            exe: exe.to_path_buf(),
            child,
            write_tx: Some(write_tx),
            write_ack_rx,
            rx,
            reader_thread: Some(reader_thread),
            writer_thread: Some(writer_thread),
        })
    }

    fn write_line_deadline(&mut self, payload: &str, deadline: Instant) -> Result<(), WorkerWriteErr> {
        if (payload.len() as u64).saturating_add(1) > MAX_WORKER_LINE_BYTES {
            return Err(WorkerWriteErr::Oversized);
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(WorkerWriteErr::Timeout);
        };
        let Some(tx) = self.write_tx.as_ref() else {
            return Err(WorkerWriteErr::BrokenPipe);
        };
        if tx.send(payload.to_string()).is_err() {
            return Err(WorkerWriteErr::BrokenPipe);
        }
        match self.write_ack_rx.recv_timeout(remaining) {
            Ok(true) => Ok(()),
            Ok(false) | Err(RecvTimeoutError::Disconnected) => Err(WorkerWriteErr::BrokenPipe),
            Err(RecvTimeoutError::Timeout) => Err(WorkerWriteErr::Timeout),
        }
    }

    fn kill_and_reap(mut self) -> Option<i32> {
        self.write_tx.take();
        let _ = self.child.kill();
        let code = self.child.wait().ok().and_then(|s| s.code());
        // Detach IO helper threads on kill so a grandchild holding pipes open cannot
        // stall the parent; for the real `skillhearth __sandbox-worker` binary, killing
        // the child closes both pipes immediately and both threads exit right away.
        let _ = self.reader_thread.take();
        let _ = self.writer_thread.take();
        code
    }

    fn wait_exit_code(mut self) -> Option<i32> {
        self.write_tx.take();
        let deadline = Instant::now() + Duration::from_millis(250);
        let code = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => break status.code(),
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(5));
                }
                _ => {
                    let _ = self.child.kill();
                    break self.child.wait().ok().and_then(|s| s.code());
                }
            }
        };
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.writer_thread.take() {
            let _ = handle.join();
        }
        code
    }
}

fn worker_pool() -> &'static Mutex<Option<WarmWorker>> {
    static POOL: OnceLock<Mutex<Option<WarmWorker>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(None))
}

fn resolve_worker_exe(opts: &SandboxOptions) -> Option<PathBuf> {
    if let Some(ref explicit) = opts.worker_bin {
        return Some(explicit.clone());
    }
    if let Ok(override_path) = std::env::var("SKILLHEARTH_WORKER_BIN")
        && !override_path.trim().is_empty()
    {
        return Some(PathBuf::from(override_path));
    }
    if WORKER_CAPABLE.load(Ordering::Acquire) {
        return std::env::current_exe().ok();
    }
    None
}

/// Execute Python in-process without subprocess crash isolation, `monty-alloc` hard memory caps,
/// or a parent-side watchdog kill timer.
///
/// Only Monty's cooperative `ResourceTracker` (`timeout_ms`, recursion depth, stdout cap, call
/// cap) and deny-by-default `OsCall` blocking apply. Prefer [`run_python_sandbox`] with an
/// isolated worker binary for untrusted code.
pub fn run_python_sandbox_inprocess(
    paths: &HearthPaths,
    code: &str,
    inputs: Option<&Map<String, Value>>,
    opts: &SandboxOptions,
) -> SandboxResult {
    execute_monty_core(code, inputs, opts, false, |name, call| {
        dispatch_host_function_json(paths, name, call)
    })
}

fn sandbox_err(message: impl Into<String>, tool_calls: usize, started: Instant) -> SandboxResult {
    SandboxResult {
        ok: false,
        stdout: String::new(),
        result: Value::Null,
        error: Some(message.into()),
        tool_calls,
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

/// Execute Python inside an isolated warm `skillhearth __sandbox-worker` subprocess armed with
/// `monty-alloc` hard memory limits, bounded IPC reads/writes, and a parent-side watchdog kill
/// timer.
///
/// Fails closed if no worker executable can be resolved or spawned (never silently downgrades to
/// unisolated in-process execution). Inside the `skillhearth` CLI/MCP binary, [`mark_worker_capable`]
/// registers `std::env::current_exe()` automatically; library callers can supply
/// [`SandboxOptions::worker_bin`] or `SKILLHEARTH_WORKER_BIN`, or opt into
/// [`run_python_sandbox_inprocess`] explicitly.
pub fn run_python_sandbox(
    paths: &HearthPaths,
    code: &str,
    inputs: Option<&Map<String, Value>>,
    opts: &SandboxOptions,
) -> SandboxResult {
    let started = Instant::now();
    let Some(worker_exe) = resolve_worker_exe(opts) else {
        return sandbox_err(
            "RuntimeError: isolated sandbox worker binary unavailable; set SandboxOptions::worker_bin or SKILLHEARTH_WORKER_BIN, or call run_python_sandbox_inprocess explicitly",
            0,
            started,
        );
    };

    let mem_mb = opts
        .max_memory_mb
        .clamp(MIN_MAX_MEMORY_MB, MAX_MEMORY_MB_CAP);
    let timeout_ms = opts.timeout_ms.clamp(50, MAX_TIMEOUT_MS);
    let max_calls = opts.max_tool_calls.min(MAX_TOOL_CALLS_CAP);
    let feed_limit = Duration::from_millis(timeout_ms);
    let hard_deadline = started + Duration::from_millis(timeout_ms.saturating_add(WATCHDOG_GRACE_MS));

    let req = WorkerRunRequest {
        code: code.to_string(),
        inputs: inputs.cloned(),
        timeout_ms,
        max_tool_calls: max_calls,
        max_memory_mb: mem_mb,
        max_stdout_bytes: opts.max_stdout_bytes.min(1024 * 1024),
        allow_host_tools: opts.allow_host_tools,
    };
    let Ok(encoded_req) = serde_json::to_string(&req) else {
        return sandbox_err("RuntimeError: failed to encode sandbox request", 0, started);
    };

    let mut guard = worker_pool().lock().unwrap_or_else(|e| e.into_inner());
    let mut worker = match guard.take() {
        Some(mut w) if w.exe == worker_exe => match w.child.try_wait() {
            Ok(None) => w,
            _ => {
                let _ = w.wait_exit_code();
                match WarmWorker::spawn(&worker_exe) {
                    Ok(fresh) => fresh,
                    Err(e) => {
                        return sandbox_err(
                            format!("RuntimeError: failed to spawn isolated sandbox worker: {e}"),
                            0,
                            started,
                        );
                    }
                }
            }
        },
        Some(other) => {
            let _ = other.kill_and_reap();
            match WarmWorker::spawn(&worker_exe) {
                Ok(fresh) => fresh,
                Err(e) => {
                    return sandbox_err(
                        format!("RuntimeError: failed to spawn isolated sandbox worker: {e}"),
                        0,
                        started,
                    );
                }
            }
        }
        None => match WarmWorker::spawn(&worker_exe) {
            Ok(fresh) => fresh,
            Err(e) => {
                return sandbox_err(
                    format!("RuntimeError: failed to spawn isolated sandbox worker: {e}"),
                    0,
                    started,
                );
            }
        },
    };

    match worker.write_line_deadline(&encoded_req, hard_deadline) {
        Ok(()) => {}
        Err(WorkerWriteErr::Oversized) => {
            *guard = Some(worker);
            return sandbox_err(
                "RuntimeError: sandbox request exceeded IPC line limit",
                0,
                started,
            );
        }
        Err(WorkerWriteErr::Timeout) => {
            let _ = worker.kill_and_reap();
            return sandbox_err(
                format!("TimeoutError: sandbox exceeded {timeout_ms}ms hard watchdog limit"),
                0,
                started,
            );
        }
        Err(WorkerWriteErr::BrokenPipe) => {
            let _ = worker.kill_and_reap();
            worker = match WarmWorker::spawn(&worker_exe) {
                Ok(fresh) => fresh,
                Err(e) => {
                    return sandbox_err(
                        format!("RuntimeError: failed to spawn isolated sandbox worker: {e}"),
                        0,
                        started,
                    );
                }
            };
            match worker.write_line_deadline(&encoded_req, hard_deadline) {
                Ok(()) => {}
                Err(WorkerWriteErr::Timeout) => {
                    let _ = worker.kill_and_reap();
                    return sandbox_err(
                        format!("TimeoutError: sandbox exceeded {timeout_ms}ms hard watchdog limit"),
                        0,
                        started,
                    );
                }
                Err(_) => {
                    let _ = worker.kill_and_reap();
                    return sandbox_err(
                        "RuntimeError: failed to send request to sandbox worker",
                        0,
                        started,
                    );
                }
            }
        }
    }

    let mut tool_calls = 0usize;
    loop {
        let Some(remaining) = hard_deadline.checked_duration_since(Instant::now()) else {
            let _ = worker.kill_and_reap();
            return sandbox_err(
                format!("TimeoutError: sandbox exceeded {timeout_ms}ms hard watchdog limit"),
                tool_calls,
                started,
            );
        };
        match worker.rx.recv_timeout(remaining) {
            Err(RecvTimeoutError::Timeout) => {
                let _ = worker.kill_and_reap();
                return sandbox_err(
                    format!("TimeoutError: sandbox exceeded {timeout_ms}ms hard watchdog limit"),
                    tool_calls,
                    started,
                );
            }
            Ok(WorkerReadMsg::Oversized) => {
                let _ = worker.kill_and_reap();
                return sandbox_err(
                    "RuntimeError: sandbox worker output exceeded IPC line limit",
                    tool_calls,
                    started,
                );
            }
            Ok(WorkerReadMsg::Eof) | Ok(WorkerReadMsg::Err) | Err(RecvTimeoutError::Disconnected) => {
                let exit_code = worker.wait_exit_code();
                let err_msg = if exit_code == Some(OOM_EXIT_CODE) {
                    format!("MemoryError: sandbox exceeded hard memory limit ({mem_mb} MiB)")
                } else {
                    format!(
                        "RuntimeError: sandbox worker terminated unexpectedly (exit={exit_code:?})"
                    )
                };
                return sandbox_err(err_msg, tool_calls, started);
            }
            Ok(WorkerReadMsg::Line(line)) => {
                let Ok(event) = serde_json::from_str::<WorkerOutbound>(line.trim()) else {
                    let _ = worker.kill_and_reap();
                    return sandbox_err(
                        "RuntimeError: malformed message from sandbox worker",
                        tool_calls,
                        started,
                    );
                };
                match event {
                    WorkerOutbound::HostCall { name, call } => {
                        if started.elapsed() > feed_limit {
                            let _ = worker.kill_and_reap();
                            return sandbox_err(
                                format!("TimeoutError: sandbox exceeded {timeout_ms}ms wall limit"),
                                tool_calls,
                                started,
                            );
                        }
                        tool_calls += 1;
                        let outcome = if !opts.allow_host_tools {
                            HostDispatchOutcome::NotFound(name)
                        } else if tool_calls > max_calls {
                            HostDispatchOutcome::Error {
                                exc_type: "RuntimeError".to_string(),
                                message: format!("exceeded max host tool calls ({max_calls})"),
                            }
                        } else {
                            dispatch_host_function_json(paths, &name, &call)
                        };
                        let reply = WorkerHostReply { outcome };
                        let Ok(enc) = serde_json::to_string(&reply) else {
                            let _ = worker.kill_and_reap();
                            return sandbox_err(
                                "RuntimeError: failed to encode host tool reply",
                                tool_calls,
                                started,
                            );
                        };
                        match worker.write_line_deadline(&enc, hard_deadline) {
                            Ok(()) => continue,
                            Err(WorkerWriteErr::Timeout) => {
                                let _ = worker.kill_and_reap();
                                return sandbox_err(
                                    format!(
                                        "TimeoutError: sandbox exceeded {timeout_ms}ms hard watchdog limit"
                                    ),
                                    tool_calls,
                                    started,
                                );
                            }
                            Err(WorkerWriteErr::Oversized) => {
                                let _ = worker.kill_and_reap();
                                return sandbox_err(
                                    "RuntimeError: host tool reply exceeded IPC line limit",
                                    tool_calls,
                                    started,
                                );
                            }
                            Err(WorkerWriteErr::BrokenPipe) => {
                                let exit_code = worker.wait_exit_code();
                                let err_msg = if exit_code == Some(OOM_EXIT_CODE) {
                                    format!(
                                        "MemoryError: sandbox exceeded hard memory limit ({mem_mb} MiB)"
                                    )
                                } else {
                                    "RuntimeError: failed to send host tool reply to sandbox worker"
                                        .to_string()
                                };
                                return sandbox_err(err_msg, tool_calls, started);
                            }
                        }
                    }
                    WorkerOutbound::Done { mut result } => {
                        result.duration_ms = started.elapsed().as_millis() as u64;
                        *guard = Some(worker);
                        return result;
                    }
                }
            }
        }
    }
}
