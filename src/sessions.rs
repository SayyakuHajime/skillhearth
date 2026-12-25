//! Read-only cross-harness session browser, searcher, reader, and compact handoff exporter.

use crate::config::HearthPaths;
use jiff::{Timestamp, tz::TimeZone};
use regex::bytes::RegexBuilder as BytesRegexBuilder;
use rusqlite::{Connection, OpenFlags, params, types::ValueRef};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

pub const SOURCES: &[&str] = &["all", "hermes", "t3", "claude", "codex", "opencode"];

#[derive(Debug, Clone, Serialize)]
pub struct SessionSummary {
    pub harness: String,
    pub id: String,
    pub title: String,
    pub project: String,
    pub ts: String,
    pub epoch: f64,
}

#[derive(Debug, Clone)]
pub struct SessionTurn {
    pub role: String,
    pub ts: String,
    pub text: String,
    pub tools: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct SessionDetail {
    pub harness: String,
    pub id: String,
    pub title: String,
    pub project: String,
    pub updated: String,
    pub turns: Vec<SessionTurn>,
}

fn encode_sqlite_uri_path(path: &Path) -> String {
    path.display()
        .to_string()
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23")
}

pub(crate) fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub(crate) fn open_ro(path: &Path) -> Option<Connection> {
    if !path.exists() {
        return None;
    }
    let uri = format!("file:{}?mode=ro", encode_sqlite_uri_path(path));
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(uri, flags).ok()?;
    let _ = conn.busy_timeout(Duration::from_secs(5));
    Some(conn)
}

#[derive(Debug, Clone)]
pub(crate) enum TsVal {
    None,
    Num(f64),
    Str(String),
}

pub(crate) fn read_ts_col(row: &rusqlite::Row<'_>, idx: usize) -> TsVal {
    match row.get_ref(idx) {
        Ok(ValueRef::Integer(i)) => TsVal::Num(i as f64),
        Ok(ValueRef::Real(f)) => TsVal::Num(f),
        Ok(ValueRef::Text(b)) => TsVal::Str(String::from_utf8_lossy(b).into_owned()),
        _ => TsVal::None,
    }
}

pub(crate) fn norm_epoch(val: &TsVal) -> f64 {
    match val {
        TsVal::None => 0.0,
        TsVal::Num(v) => {
            if *v > 1e12 {
                *v / 1000.0
            } else {
                *v
            }
        }
        TsVal::Str(s) => s
            .parse::<Timestamp>()
            .map(|dt| dt.as_second() as f64)
            .unwrap_or(0.0),
    }
}

fn fmt_epoch(epoch: f64) -> String {
    let secs = epoch as i64;
    match Timestamp::from_second(secs) {
        Ok(ts) => ts
            .to_zoned_datetime(TimeZone::system())
            .strftime("%Y-%m-%d %H:%M")
            .to_string(),
        Err(_) => format!("{epoch}"),
    }
}

pub(crate) fn fmt_ts(val: &TsVal) -> String {
    match val {
        TsVal::None => "?".to_string(),
        TsVal::Num(_) => fmt_epoch(norm_epoch(val)),
        TsVal::Str(s) => s.chars().take(16).collect::<String>().replace('T', " "),
    }
}

pub(crate) fn clean_title(text: Option<&str>, max_len: usize) -> String {
    let line: String = text
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if line.is_empty() {
        return "(untitled)".to_string();
    }
    let count = line.chars().count();
    if count > max_len {
        let mut s: String = line.chars().take(max_len.saturating_sub(1)).collect();
        s.push('…');
        s
    } else {
        line
    }
}

pub(crate) fn clean_redacted_title(text: Option<&str>, max_len: usize) -> String {
    let redacted = redact_secrets(text.unwrap_or(""));
    clean_title(Some(&redacted), max_len)
}

fn clean_raw_title(text: Option<&str>) -> String {
    let line: String = text
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if line.is_empty() {
        "(untitled)".to_string()
    } else {
        line
    }
}

pub(crate) fn get_opt_str(row: &rusqlite::Row<'_>, idx: usize) -> String {
    match row.get_ref(idx) {
        Ok(ValueRef::Text(b)) => String::from_utf8_lossy(b).into_owned(),
        Ok(ValueRef::Integer(i)) => i.to_string(),
        Ok(ValueRef::Real(f)) => f.to_string(),
        _ => String::new(),
    }
}

pub(crate) fn pick_ts(a: TsVal, b: TsVal) -> TsVal {
    match a {
        TsVal::None => b,
        TsVal::Str(ref s) if s.is_empty() => b,
        TsVal::Num(0.0) => b,
        other => other,
    }
}

fn matches_project(filter: Option<&str>, proj: &str, title: &str) -> bool {
    let Some(f) = filter else {
        return true;
    };
    let fl = f.to_lowercase();
    proj.to_lowercase().contains(&fl) || title.to_lowercase().contains(&fl)
}

// ---------- HERMES ----------

fn load_hermes_projects(paths: &HearthPaths) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(conn) = open_ro(&paths.hermes_projects_db()) else {
        return map;
    };
    let Ok(mut stmt) = conn.prepare("SELECT id, name, primary_path FROM projects") else {
        return map;
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((get_opt_str(r, 0), get_opt_str(r, 1), get_opt_str(r, 2)))
    }) else {
        return map;
    };
    for row in rows.flatten() {
        map.insert(row.0, format!("{} ({})", row.1, row.2));
    }
    map
}

fn fetch_hermes_recent(
    paths: &HearthPaths,
    limit: usize,
    project_filter: Option<&str>,
) -> Vec<SessionSummary> {
    let Some(conn) = open_ro(&paths.hermes_db()) else {
        return Vec::new();
    };
    let pmap = load_hermes_projects(paths);
    let sql_limit = if project_filter.is_some() {
        (limit * 4) as i64
    } else {
        limit as i64
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, title, cwd, project_id, started_at, last_activity_at
         FROM sessions
         WHERE COALESCE(hidden, 0) = 0
         ORDER BY COALESCE(last_activity_at, started_at) DESC
         LIMIT ?1",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![sql_limit], |r| {
        Ok((
            get_opt_str(r, 0),
            get_opt_str(r, 1),
            get_opt_str(r, 2),
            get_opt_str(r, 3),
            read_ts_col(r, 4),
            read_ts_col(r, 5),
        ))
    }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (id, title, cwd, proj_id, started, last_act) in rows.flatten() {
        let ts = pick_ts(last_act, started);
        let proj = pmap.get(&proj_id).cloned().unwrap_or(cwd);
        let safe_title = clean_redacted_title(Some(&title), 90);
        if !matches_project(project_filter, &proj, &safe_title) {
            continue;
        }
        out.push(SessionSummary {
            harness: "hermes".to_string(),
            id,
            title: safe_title,
            project: proj,
            ts: fmt_ts(&ts),
            epoch: norm_epoch(&ts),
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn search_hermes(paths: &HearthPaths, query: &str, limit: usize) -> Vec<SessionSummary> {
    let Some(conn) = open_ro(&paths.hermes_db()) else {
        return Vec::new();
    };
    let q = format!("%{}%", escape_like(query));
    let Ok(mut stmt) = conn.prepare(
        "SELECT DISTINCT s.id, s.title, s.cwd, COALESCE(s.last_activity_at, s.started_at) AS ts
         FROM sessions s
         LEFT JOIN messages m ON m.session_id = s.id AND m.role IN ('user', 'assistant')
         WHERE s.title LIKE ?1 ESCAPE '\\' OR m.content LIKE ?2 ESCAPE '\\'
         ORDER BY ts DESC
         LIMIT ?3",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![q, q, limit as i64], |r| {
        Ok((
            get_opt_str(r, 0),
            get_opt_str(r, 1),
            get_opt_str(r, 2),
            read_ts_col(r, 3),
        ))
    }) else {
        return Vec::new();
    };
    rows.flatten()
        .map(|(id, title, cwd, ts)| SessionSummary {
            harness: "hermes".to_string(),
            id,
            title: clean_redacted_title(Some(&title), 90),
            project: cwd,
            ts: fmt_ts(&ts),
            epoch: norm_epoch(&ts),
        })
        .collect()
}

fn load_hermes_session(paths: &HearthPaths, target: &str) -> Option<SessionDetail> {
    let conn = open_ro(&paths.hermes_db())?;
    let prefix = format!("{}%", escape_like(target));
    let (id, title, cwd, started, last_act) = conn
        .query_row(
            "SELECT id, title, cwd, started_at, last_activity_at FROM sessions WHERE id = ?1 OR id LIKE ?2 ESCAPE '\\' LIMIT 1",
            params![target, prefix],
            |r| {
                Ok((
                    get_opt_str(r, 0),
                    get_opt_str(r, 1),
                    get_opt_str(r, 2),
                    read_ts_col(r, 3),
                    read_ts_col(r, 4),
                ))
            },
        )
        .ok()?;
    let mut stmt = conn
        .prepare("SELECT role, timestamp, content FROM messages WHERE session_id = ?1 AND role IN ('user', 'assistant') ORDER BY id ASC")
        .ok()?;
    let turns = stmt
        .query_map(params![&id], |r| {
            Ok((get_opt_str(r, 0), read_ts_col(r, 1), get_opt_str(r, 2)))
        })
        .ok()?
        .flatten()
        .filter_map(|(role, ts, content)| {
            let text = content.trim().to_string();
            if text.is_empty() {
                None
            } else {
                Some(SessionTurn {
                    role,
                    ts: fmt_ts(&ts),
                    text,
                    tools: Vec::new(),
                })
            }
        })
        .collect();
    Some(SessionDetail {
        harness: "hermes".to_string(),
        id,
        title: clean_raw_title(Some(&title)),
        project: cwd,
        updated: fmt_ts(&pick_ts(last_act, started)),
        turns,
    })
}

// ---------- T3 CODE ----------

fn fetch_t3_recent(
    paths: &HearthPaths,
    limit: usize,
    project_filter: Option<&str>,
) -> Vec<SessionSummary> {
    let Some(conn) = open_ro(&paths.t3_db()) else {
        return Vec::new();
    };
    let sql_limit = if project_filter.is_some() {
        (limit * 4) as i64
    } else {
        limit as i64
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT t.thread_id, t.title, t.default_provider, t.updated_at, t.created_at,
                p.title AS project_title, p.workspace_root
         FROM orchestration_v2_projection_threads t
         LEFT JOIN projection_projects p ON p.project_id = t.project_id
         WHERE t.deleted_at IS NULL
           AND t.thread_id NOT LIKE 'thread:subagent:%'
         ORDER BY COALESCE(t.updated_at, t.created_at) DESC
         LIMIT ?1",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![sql_limit], |r| {
        Ok((
            get_opt_str(r, 0),
            get_opt_str(r, 1),
            get_opt_str(r, 2),
            read_ts_col(r, 3),
            read_ts_col(r, 4),
            get_opt_str(r, 5),
            get_opt_str(r, 6),
        ))
    }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (id, title, prov, upd, cre, ptitle, wroot) in rows.flatten() {
        let ts = pick_ts(upd, cre);
        let ptitle_s = if ptitle.is_empty() {
            "No project".to_string()
        } else {
            ptitle
        };
        let proj = format!("{ptitle_s} ({wroot})");
        let safe_title = clean_redacted_title(Some(&title), 90);
        if !matches_project(project_filter, &proj, &safe_title) {
            continue;
        }
        let prov_s = if prov.is_empty() { "?".to_string() } else { prov };
        out.push(SessionSummary {
            harness: format!("t3:{prov_s}"),
            id,
            title: safe_title,
            project: proj,
            ts: fmt_ts(&ts),
            epoch: norm_epoch(&ts),
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn search_t3(paths: &HearthPaths, query: &str, limit: usize) -> Vec<SessionSummary> {
    let Some(conn) = open_ro(&paths.t3_db()) else {
        return Vec::new();
    };
    let q = format!("%{}%", escape_like(query));
    let Ok(mut stmt) = conn.prepare(
        "SELECT DISTINCT t.thread_id, t.title, t.default_provider,
                COALESCE(t.updated_at, t.created_at) AS ts,
                p.title AS project_title, p.workspace_root
         FROM orchestration_v2_projection_threads t
         LEFT JOIN projection_projects p ON p.project_id = t.project_id
         LEFT JOIN orchestration_v2_projection_messages m
           ON m.thread_id = t.thread_id AND m.role IN ('user', 'assistant')
         WHERE t.deleted_at IS NULL
           AND (t.title LIKE ?1 ESCAPE '\\' OR m.payload_json LIKE ?2 ESCAPE '\\')
         ORDER BY ts DESC
         LIMIT ?3",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![q, q, limit as i64], |r| {
        Ok((
            get_opt_str(r, 0),
            get_opt_str(r, 1),
            get_opt_str(r, 2),
            read_ts_col(r, 3),
            get_opt_str(r, 4),
            get_opt_str(r, 5),
        ))
    }) else {
        return Vec::new();
    };
    rows.flatten()
        .map(|(id, title, prov, ts, ptitle, wroot)| {
            let ptitle_s = if ptitle.is_empty() {
                "No project".to_string()
            } else {
                ptitle
            };
            let prov_s = if prov.is_empty() { "?".to_string() } else { prov };
            SessionSummary {
                harness: format!("t3:{prov_s}"),
                id,
                title: clean_redacted_title(Some(&title), 90),
                project: format!("{ptitle_s} ({wroot})"),
                ts: fmt_ts(&ts),
                epoch: norm_epoch(&ts),
            }
        })
        .collect()
}

fn load_t3_session(paths: &HearthPaths, target: &str) -> Option<SessionDetail> {
    let conn = open_ro(&paths.t3_db())?;
    let prefix = format!("{}%", escape_like(target));
    let (id, title, prov, upd, ptitle, wroot) = conn
        .query_row(
            "SELECT t.thread_id, t.title, t.default_provider, t.updated_at,
                    p.title AS project_title, p.workspace_root
             FROM orchestration_v2_projection_threads t
             LEFT JOIN projection_projects p ON p.project_id = t.project_id
             WHERE t.thread_id = ?1 OR t.thread_id LIKE ?2 ESCAPE '\\'
             LIMIT 1",
            params![target, prefix],
            |r| {
                Ok((
                    get_opt_str(r, 0),
                    get_opt_str(r, 1),
                    get_opt_str(r, 2),
                    read_ts_col(r, 3),
                    get_opt_str(r, 4),
                    get_opt_str(r, 5),
                ))
            },
        )
        .ok()?;
    let mut stmt = conn
        .prepare("SELECT role, created_at, payload_json FROM orchestration_v2_projection_messages WHERE thread_id = ?1 AND role IN ('user', 'assistant') ORDER BY created_at ASC")
        .ok()?;
    let turns = stmt
        .query_map(params![&id], |r| {
            Ok((get_opt_str(r, 0), read_ts_col(r, 1), get_opt_str(r, 2)))
        })
        .ok()?
        .flatten()
        .filter_map(|(role, ts, payload)| {
            let v: Value = serde_json::from_str(&payload).ok()?;
            let text = v.get("text")?.as_str()?.trim().to_string();
            if text.is_empty() {
                None
            } else {
                Some(SessionTurn {
                    role,
                    ts: fmt_ts(&ts),
                    text,
                    tools: Vec::new(),
                })
            }
        })
        .collect();
    let ptitle_s = if ptitle.is_empty() {
        "No project".to_string()
    } else {
        ptitle
    };
    let prov_s = if prov.is_empty() { "?".to_string() } else { prov };
    Some(SessionDetail {
        harness: format!("t3:{prov_s}"),
        id,
        title: clean_raw_title(Some(&title)),
        project: format!("{ptitle_s} ({wroot})"),
        updated: fmt_ts(&upd),
        turns,
    })
}

// ---------- CLAUDE CODE (streaming BufReader) ----------

pub(crate) fn claude_jsonl_files(paths: &HearthPaths) -> Vec<(PathBuf, f64)> {
    let pdir = paths.claude_dir.join("projects");
    let Ok(proj_entries) = fs::read_dir(&pdir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for pe in proj_entries.flatten() {
        let p = pe.path();
        if !p.is_dir() {
            continue;
        }
        let Ok(sub) = fs::read_dir(&p) else {
            continue;
        };
        for fe in sub.flatten() {
            let fp = fe.path();
            if fp.is_file() && fp.extension().is_some_and(|e| e == "jsonl") {
                let mtime = fp
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                files.push((fp, mtime));
            }
        }
    }
    files.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    files
}

pub(crate) fn extract_claude_content(content: Option<&Value>) -> (String, Vec<String>) {
    let Some(c) = content else {
        return (String::new(), Vec::new());
    };
    if let Some(s) = c.as_str() {
        return (s.trim().to_string(), Vec::new());
    }
    let mut texts = Vec::new();
    let mut tools = Vec::new();
    if let Some(arr) = c.as_array() {
        for blk in arr {
            let Some(bt) = blk.get("type").and_then(|v| v.as_str()) else {
                continue;
            };
            if bt == "text"
                && let Some(t) = blk.get("text").and_then(|v| v.as_str())
                && !t.trim().is_empty()
            {
                texts.push(t.trim().to_string());
            } else if bt == "tool_use"
                && let Some(n) = blk.get("name").and_then(|v| v.as_str())
            {
                tools.push(n.to_string());
            }
        }
    }
    (texts.join("\n").trim().to_string(), tools)
}

fn claude_meta_with_raw_title(path: &Path, mtime: f64) -> (SessionSummary, String) {
    let mut title = String::new();
    let mut cwd = String::new();
    let mut session_id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();

    if let Ok(file) = File::open(path) {
        let reader = BufReader::new(file);
        for (i, line) in reader.lines().enumerate() {
            if i > 120 && !title.is_empty() && !cwd.is_empty() {
                break;
            }
            let Ok(line) = line else { continue };
            let Ok(obj) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if cwd.is_empty()
                && let Some(c) = obj.get("cwd").and_then(|v| v.as_str())
            {
                cwd = c.to_string();
            }
            if let Some(sid) = obj.get("sessionId").and_then(|v| v.as_str()) {
                session_id = sid.to_string();
            }
            match obj.get("type").and_then(|v| v.as_str()) {
                Some("custom-title") => {
                    if let Some(ct) = obj.get("customTitle").and_then(|v| v.as_str()) {
                        title = ct.to_string();
                    }
                }
                Some("user") if title.is_empty() => {
                    let (txt, _) = extract_claude_content(
                        obj.get("message").and_then(|m| m.get("content")),
                    );
                    if !txt.is_empty() && !txt.starts_with('<') {
                        title = txt;
                    }
                }
                _ => {}
            }
        }
    }

    let project = if cwd.is_empty() {
        path.parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string()
    } else {
        cwd
    };

    let raw_title = clean_raw_title(Some(&title));
    let summary = SessionSummary {
        harness: "claude".to_string(),
        id: session_id,
        title: clean_redacted_title(Some(&title), 90),
        project,
        ts: fmt_epoch(mtime),
        epoch: mtime,
    };
    (summary, raw_title)
}

pub(crate) fn claude_meta(path: &Path, mtime: f64) -> SessionSummary {
    claude_meta_with_raw_title(path, mtime).0
}

fn build_ci_matcher(query: &str) -> Option<regex::bytes::Regex> {
    BytesRegexBuilder::new(&regex::escape(query))
        .case_insensitive(true)
        .unicode(false)
        .build()
        .ok()
}

fn file_contains_ci(path: &Path, matcher: &regex::bytes::Regex, query_len: usize) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let overlap = query_len.max(256);
    let buf_size = (256 * 1024).max(overlap * 2 + 4096);
    let mut buf = vec![0u8; buf_size];
    let mut carry = 0usize;
    loop {
        let Ok(n) = file.read(&mut buf[carry..]) else {
            return false;
        };
        if n == 0 {
            return false;
        }
        let total = carry + n;
        if matcher.is_match(&buf[..total]) {
            return true;
        }
        if total > overlap {
            buf.copy_within(total - overlap..total, 0);
            carry = overlap;
        } else {
            carry = total;
        }
    }
}

fn fetch_claude_recent(
    paths: &HearthPaths,
    limit: usize,
    project_filter: Option<&str>,
) -> Vec<SessionSummary> {
    let cap = if project_filter.is_some() {
        limit * 8
    } else {
        limit * 2
    };
    let mut out = Vec::new();
    for (path, mtime) in claude_jsonl_files(paths).into_iter().take(cap) {
        let meta = claude_meta(&path, mtime);
        if !matches_project(project_filter, &meta.project, &meta.title) {
            continue;
        }
        out.push(meta);
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn search_claude(paths: &HearthPaths, query: &str, limit: usize) -> Vec<SessionSummary> {
    let Some(matcher) = build_ci_matcher(query) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (path, mtime) in claude_jsonl_files(paths).into_iter().take(200) {
        if file_contains_ci(&path, &matcher, query.len()) {
            out.push(claude_meta(&path, mtime));
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

fn load_claude_session(paths: &HearthPaths, target: &str) -> Option<SessionDetail> {
    let files = claude_jsonl_files(paths);
    let (path, meta, raw_title) = if let Some((p, m)) = files.iter().find(|(p, _)| {
        p.file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| stem == target || stem.starts_with(target))
    }) {
        let (meta, raw_title) = claude_meta_with_raw_title(p, *m);
        (p.clone(), meta, raw_title)
    } else {
        files.into_iter().take(200).find_map(|(p, m)| {
            let (meta, raw_title) = claude_meta_with_raw_title(&p, m);
            if meta.id == target || meta.id.starts_with(target) {
                Some((p, meta, raw_title))
            } else {
                None
            }
        })?
    };
    let file = File::open(&path).ok()?;
    let reader = BufReader::new(file);
    let mut turns = Vec::new();
    for line in reader.lines().map_while(Result::ok) {
        let Ok(obj) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(t) = obj.get("type").and_then(|v| v.as_str()) else {
            continue;
        };
        if t != "user" && t != "assistant" {
            continue;
        }
        let (text, tools) =
            extract_claude_content(obj.get("message").and_then(|m| m.get("content")));
        if !text.is_empty() || !tools.is_empty() {
            let ts = obj
                .get("timestamp")
                .and_then(|v| v.as_str())
                .map(|s| TsVal::Str(s.to_string()))
                .unwrap_or(TsVal::None);
            turns.push(SessionTurn {
                role: t.to_string(),
                ts: fmt_ts(&ts),
                text,
                tools,
            });
        }
    }
    Some(SessionDetail {
        harness: "claude".to_string(),
        id: meta.id,
        title: raw_title,
        project: meta.project,
        updated: meta.ts,
        turns,
    })
}

// ---------- CODEX ----------

fn fetch_codex_recent(
    paths: &HearthPaths,
    limit: usize,
    project_filter: Option<&str>,
) -> Vec<SessionSummary> {
    let Some(conn) = open_ro(&paths.codex_db()) else {
        return Vec::new();
    };
    let sql_limit = if project_filter.is_some() {
        (limit * 4) as i64
    } else {
        limit as i64
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, title, cwd, updated_at, created_at
         FROM threads
         WHERE COALESCE(archived, 0) = 0
         ORDER BY COALESCE(updated_at, created_at) DESC
         LIMIT ?1",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![sql_limit], |r| {
        Ok((
            get_opt_str(r, 0),
            get_opt_str(r, 1),
            get_opt_str(r, 2),
            read_ts_col(r, 3),
            read_ts_col(r, 4),
        ))
    }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (id, title, cwd, upd, cre) in rows.flatten() {
        let ts = pick_ts(upd, cre);
        let safe_title = clean_redacted_title(Some(&title), 90);
        if !matches_project(project_filter, &cwd, &safe_title) {
            continue;
        }
        out.push(SessionSummary {
            harness: "codex".to_string(),
            id,
            title: safe_title,
            project: cwd,
            ts: fmt_ts(&ts),
            epoch: norm_epoch(&ts),
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn search_codex(paths: &HearthPaths, query: &str, limit: usize) -> Vec<SessionSummary> {
    let Some(conn) = open_ro(&paths.codex_db()) else {
        return Vec::new();
    };
    let ql = query.to_lowercase();
    let matcher = build_ci_matcher(query);
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, title, cwd, rollout_path, updated_at, created_at, first_user_message
         FROM threads
         ORDER BY COALESCE(updated_at, created_at) DESC
         LIMIT 150",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            get_opt_str(r, 0),
            get_opt_str(r, 1),
            get_opt_str(r, 2),
            get_opt_str(r, 3),
            read_ts_col(r, 4),
            read_ts_col(r, 5),
            get_opt_str(r, 6),
        ))
    }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (id, title, cwd, rpath, upd, cre, first_msg) in rows.flatten() {
        let mut matched =
            title.to_lowercase().contains(&ql) || first_msg.to_lowercase().contains(&ql);
        if !matched
            && !rpath.is_empty()
            && let Some(ref m) = matcher
        {
            matched = file_contains_ci(Path::new(&rpath), m, query.len());
        }
        if matched {
            let ts = pick_ts(upd, cre);
            out.push(SessionSummary {
                harness: "codex".to_string(),
                id,
                title: clean_redacted_title(Some(&title), 90),
                project: cwd,
                ts: fmt_ts(&ts),
                epoch: norm_epoch(&ts),
            });
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

fn load_codex_session(paths: &HearthPaths, target: &str) -> Option<SessionDetail> {
    let conn = open_ro(&paths.codex_db())?;
    let prefix = format!("{}%", escape_like(target));
    let (id, title, cwd, rpath_s, upd, cre) = conn
        .query_row(
            "SELECT id, title, cwd, rollout_path, updated_at, created_at FROM threads WHERE id = ?1 OR id LIKE ?2 ESCAPE '\\' LIMIT 1",
            params![target, prefix],
            |r| {
                Ok((
                    get_opt_str(r, 0),
                    get_opt_str(r, 1),
                    get_opt_str(r, 2),
                    get_opt_str(r, 3),
                    read_ts_col(r, 4),
                    read_ts_col(r, 5),
                ))
            },
        )
        .ok()?;
    drop(conn);

    let mut turns = Vec::new();
    if !rpath_s.is_empty()
        && let Ok(file) = File::open(&rpath_s)
    {
        let reader = BufReader::new(file);
        let mut pending_tools: Vec<String> = Vec::new();
        for line in reader.lines().map_while(Result::ok) {
            let Ok(obj) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if obj.get("type").and_then(|v| v.as_str()) != Some("response_item") {
                continue;
            }
            let Some(pl) = obj.get("payload") else {
                continue;
            };
            match pl.get("type").and_then(|v| v.as_str()) {
                Some("custom_tool_call" | "function_call") => {
                    if let Some(name) = pl.get("name").and_then(|v| v.as_str()) {
                        pending_tools.push(name.to_string());
                    }
                }
                Some("message") => {
                    let Some(role) = pl.get("role").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    if role != "user" && role != "assistant" {
                        continue;
                    }
                    let mut texts = Vec::new();
                    if let Some(arr) = pl.get("content").and_then(|v| v.as_array()) {
                        for blk in arr {
                            let bt = blk.get("type").and_then(|v| v.as_str()).unwrap_or("");
                            if matches!(bt, "input_text" | "output_text" | "text")
                                && let Some(t) = blk.get("text").and_then(|v| v.as_str())
                                && !t.trim().is_empty()
                            {
                                texts.push(t.trim().to_string());
                            }
                        }
                    }
                    let txt = texts.join("\n").trim().to_string();
                    if !txt.is_empty() || !pending_tools.is_empty() {
                        let tools = if role == "assistant" {
                            std::mem::take(&mut pending_tools)
                        } else {
                            Vec::new()
                        };
                        let ts = obj
                            .get("timestamp")
                            .and_then(|v| v.as_str())
                            .map(|s| TsVal::Str(s.to_string()))
                            .unwrap_or(TsVal::None);
                        turns.push(SessionTurn {
                            role: role.to_string(),
                            ts: fmt_ts(&ts),
                            text: txt,
                            tools,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    Some(SessionDetail {
        harness: "codex".to_string(),
        id,
        title: clean_raw_title(Some(&title)),
        project: cwd,
        updated: fmt_ts(&pick_ts(upd, cre)),
        turns,
    })
}

// ---------- OPENCODE ----------

fn fetch_opencode_recent(
    paths: &HearthPaths,
    limit: usize,
    project_filter: Option<&str>,
) -> Vec<SessionSummary> {
    let Some(conn) = open_ro(&paths.opencode_db()) else {
        return Vec::new();
    };
    let sql_limit = if project_filter.is_some() {
        (limit * 4) as i64
    } else {
        limit as i64
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, title, directory, time_updated, time_created
         FROM session
         WHERE time_archived IS NULL
         ORDER BY COALESCE(time_updated, time_created) DESC
         LIMIT ?1",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![sql_limit], |r| {
        Ok((
            get_opt_str(r, 0),
            get_opt_str(r, 1),
            get_opt_str(r, 2),
            read_ts_col(r, 3),
            read_ts_col(r, 4),
        ))
    }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (id, title, dir, upd, cre) in rows.flatten() {
        let ts = pick_ts(upd, cre);
        let safe_title = clean_redacted_title(Some(&title), 90);
        if !matches_project(project_filter, &dir, &safe_title) {
            continue;
        }
        out.push(SessionSummary {
            harness: "opencode".to_string(),
            id,
            title: safe_title,
            project: dir,
            ts: fmt_ts(&ts),
            epoch: norm_epoch(&ts),
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn search_opencode(paths: &HearthPaths, query: &str, limit: usize) -> Vec<SessionSummary> {
    let Some(conn) = open_ro(&paths.opencode_db()) else {
        return Vec::new();
    };
    let q = format!("%{}%", escape_like(query));
    let Ok(mut stmt) = conn.prepare(
        "SELECT DISTINCT s.id, s.title, s.directory, COALESCE(s.time_updated, s.time_created) AS ts
         FROM session s
         LEFT JOIN part p ON p.session_id = s.id
         WHERE s.time_archived IS NULL
           AND (s.title LIKE ?1 ESCAPE '\\' OR p.data LIKE ?2 ESCAPE '\\')
         ORDER BY ts DESC
         LIMIT ?3",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![q, q, limit as i64], |r| {
        Ok((
            get_opt_str(r, 0),
            get_opt_str(r, 1),
            get_opt_str(r, 2),
            read_ts_col(r, 3),
        ))
    }) else {
        return Vec::new();
    };
    rows.flatten()
        .map(|(id, title, dir, ts)| SessionSummary {
            harness: "opencode".to_string(),
            id,
            title: clean_redacted_title(Some(&title), 90),
            project: dir,
            ts: fmt_ts(&ts),
            epoch: norm_epoch(&ts),
        })
        .collect()
}

fn load_opencode_session(paths: &HearthPaths, target: &str) -> Option<SessionDetail> {
    let conn = open_ro(&paths.opencode_db())?;
    let prefix = format!("{}%", escape_like(target));
    let (id, title, dir, upd, cre) = conn
        .query_row(
            "SELECT id, title, directory, time_updated, time_created FROM session WHERE id = ?1 OR id LIKE ?2 ESCAPE '\\' LIMIT 1",
            params![target, prefix],
            |r| {
                Ok((
                    get_opt_str(r, 0),
                    get_opt_str(r, 1),
                    get_opt_str(r, 2),
                    read_ts_col(r, 3),
                    read_ts_col(r, 4),
                ))
            },
        )
        .ok()?;
    let mut parts_by_msg: HashMap<String, Vec<Value>> = HashMap::new();
    if let Ok(mut pstmt) = conn.prepare(
        "SELECT message_id, data FROM part WHERE session_id = ?1 ORDER BY time_created ASC",
    ) && let Ok(prows) = pstmt.query_map(params![&id], |r| Ok((get_opt_str(r, 0), get_opt_str(r, 1))))
    {
        for (mid, data) in prows.flatten() {
            if let Ok(v) = serde_json::from_str::<Value>(&data) {
                parts_by_msg.entry(mid).or_default().push(v);
            }
        }
    }

    let mut mstmt = conn
        .prepare("SELECT id, time_created, data FROM message WHERE session_id = ?1 ORDER BY time_created ASC")
        .ok()?;
    let mut turns = Vec::new();
    for (mid, ts, data) in mstmt
        .query_map(params![&id], |r| {
            Ok((get_opt_str(r, 0), read_ts_col(r, 1), get_opt_str(r, 2)))
        })
        .ok()?
        .flatten()
    {
        let Ok(mdata) = serde_json::from_str::<Value>(&data) else {
            continue;
        };
        let Some(role) = mdata.get("role").and_then(|v| v.as_str()) else {
            continue;
        };
        if role != "user" && role != "assistant" {
            continue;
        }
        let mut texts = Vec::new();
        let mut tools = Vec::new();
        if let Some(parts) = parts_by_msg.get(&mid) {
            for p in parts {
                match p.get("type").and_then(|v| v.as_str()) {
                    Some("text") => {
                        if let Some(t) = p.get("text").and_then(|v| v.as_str())
                            && !t.trim().is_empty()
                        {
                            texts.push(t.trim().to_string());
                        }
                    }
                    Some("tool") => {
                        if let Some(tool) = p.get("tool").and_then(|v| v.as_str()) {
                            tools.push(tool.to_string());
                        }
                    }
                    _ => {}
                }
            }
        }
        let txt = texts.join("\n").trim().to_string();
        if !txt.is_empty() || !tools.is_empty() {
            turns.push(SessionTurn {
                role: role.to_string(),
                ts: fmt_ts(&ts),
                text: txt,
                tools,
            });
        }
    }

    Some(SessionDetail {
        harness: "opencode".to_string(),
        id,
        title: clean_raw_title(Some(&title)),
        project: dir,
        updated: fmt_ts(&pick_ts(upd, cre)),
        turns,
    })
}

// ---------- UNIFIED API (parallelized across harnesses!) ----------

pub fn list_recent(
    paths: &HearthPaths,
    limit: usize,
    source: &str,
    project: Option<&str>,
) -> Vec<SessionSummary> {
    let mut items: Vec<SessionSummary> = std::thread::scope(|s| {
        let mut handles = Vec::new();
        if source == "all" || source == "hermes" {
            handles.push(s.spawn(move || fetch_hermes_recent(paths, limit, project)));
        }
        if source == "all" || source == "t3" {
            handles.push(s.spawn(move || fetch_t3_recent(paths, limit, project)));
        }
        if source == "all" || source == "claude" {
            handles.push(s.spawn(move || fetch_claude_recent(paths, limit, project)));
        }
        if source == "all" || source == "codex" {
            handles.push(s.spawn(move || fetch_codex_recent(paths, limit, project)));
        }
        if source == "all" || source == "opencode" {
            handles.push(s.spawn(move || fetch_opencode_recent(paths, limit, project)));
        }
        let mut acc = Vec::new();
        for h in handles {
            if let Ok(mut v) = h.join() {
                acc.append(&mut v);
            }
        }
        acc
    });
    items.sort_by(|a, b| {
        b.epoch
            .partial_cmp(&a.epoch)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    items.truncate(limit);
    items
}

pub fn search_sessions(
    paths: &HearthPaths,
    query: &str,
    limit: usize,
    source: &str,
) -> Vec<SessionSummary> {
    if let Some(hits) = crate::fts::search_sessions_fts(paths, query, limit, source) {
        return hits;
    }
    search_sessions_live(paths, query, limit, source)
}

pub fn search_sessions_live(
    paths: &HearthPaths,
    query: &str,
    limit: usize,
    source: &str,
) -> Vec<SessionSummary> {
    let mut results: Vec<SessionSummary> = std::thread::scope(|s| {
        let mut handles = Vec::new();
        if source == "all" || source == "hermes" {
            handles.push(s.spawn(move || search_hermes(paths, query, limit)));
        }
        if source == "all" || source == "t3" {
            handles.push(s.spawn(move || search_t3(paths, query, limit)));
        }
        if source == "all" || source == "claude" {
            handles.push(s.spawn(move || search_claude(paths, query, limit)));
        }
        if source == "all" || source == "codex" {
            handles.push(s.spawn(move || search_codex(paths, query, limit)));
        }
        if source == "all" || source == "opencode" {
            handles.push(s.spawn(move || search_opencode(paths, query, limit)));
        }
        let mut acc = Vec::new();
        for h in handles {
            if let Ok(mut v) = h.join() {
                acc.append(&mut v);
            }
        }
        acc
    });
    results.sort_by(|a, b| {
        b.epoch
            .partial_cmp(&a.epoch)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    results.truncate(limit);
    results
}

pub fn load_session(paths: &HearthPaths, target: &str, source: &str) -> Option<SessionDetail> {
    type Loader = fn(&HearthPaths, &str) -> Option<SessionDetail>;
    let loaders: [(&str, Loader); 5] = [
        ("t3", load_t3_session),
        ("hermes", load_hermes_session),
        ("opencode", load_opencode_session),
        ("codex", load_codex_session),
        ("claude", load_claude_session),
    ];
    for (name, f) in loaders {
        if source != "all" && source != name {
            continue;
        }
        if let Some(sess) = f(paths, target) {
            return Some(sess);
        }
    }
    None
}

pub fn redact_secrets(text: &str) -> String {
    use regex::Regex;
    use std::sync::OnceLock;
    static PATS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let pats = PATS.get_or_init(|| {
        vec![
            (
                Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
                    .unwrap(),
                "[REDACTED_PRIVATE_KEY]",
            ),
            (
                Regex::new(r"\b(ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b").unwrap(),
                "[REDACTED_GITHUB_TOKEN]",
            ),
            (
                Regex::new(r"\bgithub_pat_[A-Za-z0-9_]{20,}\b").unwrap(),
                "[REDACTED_GITHUB_TOKEN]",
            ),
            (
                Regex::new(r"\bsk-(?:ant-|proj-)?[A-Za-z0-9_-]{20,}\b").unwrap(),
                "[REDACTED_API_KEY]",
            ),
            (
                Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap(),
                "[REDACTED_AWS_KEY]",
            ),
            (
                Regex::new(r"\bAIza[0-9A-Za-z_-]{35}\b").unwrap(),
                "[REDACTED_GOOGLE_KEY]",
            ),
            (
                Regex::new(r"\bxox[baprs]-[0-9A-Za-z-]{10,}\b").unwrap(),
                "[REDACTED_SLACK_TOKEN]",
            ),
            (
                Regex::new(r"(?i)\b(Bearer\s+)[A-Za-z0-9._~+/=-]{20,}\b").unwrap(),
                "${1}[REDACTED_TOKEN]",
            ),
        ]
    });
    let mut out = text.to_string();
    for (re, rep) in pats {
        out = re.replace_all(&out, *rep).into_owned();
    }
    out
}

pub fn render_handoff_markdown(sess: &SessionDetail, tail: usize, max_chars: usize) -> String {
    render_handoff_markdown_opts(sess, tail, max_chars, true)
}

pub fn render_handoff_markdown_opts(
    sess: &SessionDetail,
    tail: usize,
    max_chars: usize,
    redact: bool,
) -> String {
    let total = sess.turns.len();
    let (turns, omitted) = if tail > 0 && total > tail {
        (&sess.turns[total - tail..], total - tail)
    } else {
        (sess.turns.as_slice(), 0)
    };

    let title = if redact {
        clean_redacted_title(Some(&sess.title), 90)
    } else {
        clean_title(Some(&sess.title), 90)
    };

    let mut lines = vec![
        format!("# Handoff Brief — {}", title),
        String::new(),
        format!("- **Origin harness:** `{}` (`{}`)", sess.harness, sess.id),
        format!("- **Project / CWD:** `{}`", sess.project),
        format!("- **Last updated:** {}", sess.updated),
        format!(
            "- **Turns included:** {} of {total} (thinking blocks & raw tool outputs stripped)",
            turns.len()
        ),
        String::new(),
        "> Continue this task from the context below without re-exploring the repo from scratch unless a file changed.".to_string(),
        String::new(),
    ];
    if omitted > 0 {
        lines.push(format!(
            "_(Earlier {omitted} turns omitted for token efficiency.)_\n"
        ));
    }

    for t in turns {
        let role = if t.role == "user" {
            "User"
        } else {
            "Assistant"
        };
        lines.push(format!("### {role} ({})", t.ts));
        if !t.tools.is_empty() {
            let mut seen = HashSet::new();
            let uniq: Vec<&str> = t
                .tools
                .iter()
                .filter(|x| seen.insert(x.as_str()))
                .map(|x| x.as_str())
                .collect();
            lines.push(format!("[tools: {}]", uniq.join(", ")));
        }
        let txt_raw = t.text.trim();
        if !txt_raw.is_empty() {
            let txt = if redact {
                redact_secrets(txt_raw)
            } else {
                txt_raw.to_string()
            };
            if txt.chars().count() > max_chars {
                let trunc: String = txt.chars().take(max_chars).collect();
                lines.push(format!("{}\n…[truncated]", trunc.trim_end()));
            } else {
                lines.push(txt);
            }
        }
        lines.push(String::new());
    }

    format!("{}\n", lines.join("\n").trim_end())
}
