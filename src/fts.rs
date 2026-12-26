//! Incremental SQLite FTS5 (trigram) search cache for cross-harness sessions.
//!
//! - Reads all live harness databases strictly read-only (`?mode=ro`).
//! - Tracks `(mtime_ns, size)` on both each DB file and its `-wal` sibling (and per Claude `.jsonl`
//!   file), so unchanged sources cost a few `stat()` syscalls and searches complete in milliseconds.
//! - Uses SQLite's built-in `fts5(..., tokenize='trigram')` for exact case-insensitive substring
//!   parity with the fallback scanner, plus secret redaction before writing to the cache DB.

use crate::config::HearthPaths;
use crate::sessions::{
    SessionSummary, claude_jsonl_files, claude_meta, clean_redacted_title, escape_like,
    extract_claude_content, fmt_ts, get_opt_str, norm_epoch, open_ro, pick_ts, read_ts_col,
    redact_secrets,
};
use rusqlite::{Connection, params};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

const FTS_SCHEMA_VERSION: &str = "4";
const MAX_INDEXED_BODY_BYTES: usize = 128 * 1024;
const MAX_CLAUDE_INDEX_FILES: usize = 200;
const MAX_CODEX_INDEX_SESSIONS: usize = 200;

struct IndexedDoc {
    doc_key: String,
    doc_stamp: String,
    harness_group: String,
    harness: String,
    session_id: String,
    title: String,
    project: String,
    ts: String,
    epoch: f64,
    body: String,
}

struct IncrementalDelta {
    upserts: Vec<IndexedDoc>,
    deletes: Vec<String>,
}

fn cache_db_path(paths: &HearthPaths) -> std::path::PathBuf {
    paths.fts_cache_path()
}

fn file_stamp(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some(format!("{mtime_ns}:{}", meta.len()))
}

/// Combined stamp for a SQLite DB plus its `-wal` file (detects active WAL writes before checkpoint).
fn sqlite_db_stamp(path: &Path) -> Option<String> {
    let main = file_stamp(path)?;
    let mut wal_os = path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal = file_stamp(Path::new(&wal_os)).unwrap_or_else(|| "0:0".to_string());
    Some(format!("{main}|{wal}"))
}

fn cap_and_redact(raw: &str) -> String {
    let redacted = redact_secrets(raw);
    if redacted.len() <= MAX_INDEXED_BODY_BYTES {
        return redacted;
    }
    let half = MAX_INDEXED_BODY_BYTES / 2;
    let mut head_end = half.min(redacted.len());
    while head_end > 0 && !redacted.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = redacted.len().saturating_sub(half);
    while tail_start < redacted.len() && !redacted.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    format!("{}\n...\n{}", &redacted[..head_end], &redacted[tail_start..])
}

#[cfg(unix)]
fn tighten_cache_permissions(db_path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::Permissions::from_mode(0o600);
    let _ = fs::set_permissions(db_path, mode.clone());
    for suffix in ["-wal", "-shm"] {
        let mut os = db_path.as_os_str().to_os_string();
        os.push(suffix);
        let p = Path::new(&os);
        if p.exists() {
            let _ = fs::set_permissions(p, mode.clone());
        }
    }
}

fn open_cache_db(paths: &HearthPaths) -> Option<Connection> {
    let db_path = cache_db_path(paths);
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent).ok()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&db_path);
    }
    let conn = Connection::open(&db_path).ok()?;
    let _ = conn.busy_timeout(Duration::from_secs(5));
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         PRAGMA recursive_triggers=ON;
         PRAGMA cache_size=-64000;
         PRAGMA temp_store=MEMORY;
         CREATE TABLE IF NOT EXISTS schema_meta (
             key TEXT PRIMARY KEY,
             val TEXT NOT NULL
         );",
    )
    .ok()?;
    #[cfg(unix)]
    tighten_cache_permissions(&db_path);

    let current_ver: Option<String> = conn
        .query_row(
            "SELECT val FROM schema_meta WHERE key = 'version'",
            [],
            |r| r.get(0),
        )
        .ok();
    if current_ver.as_deref() != Some(FTS_SCHEMA_VERSION) {
        conn.execute_batch(
            "DROP TRIGGER IF EXISTS session_docs_ai;
             DROP TRIGGER IF EXISTS session_docs_ad;
             DROP TRIGGER IF EXISTS session_docs_au;
             DROP TABLE IF EXISTS session_fts;
             DROP TABLE IF EXISTS session_docs;
             DROP TABLE IF EXISTS source_stamp;
             CREATE TABLE source_stamp (
                 source_key TEXT PRIMARY KEY,
                 stamp TEXT NOT NULL
             );
             CREATE TABLE session_docs (
                 rowid INTEGER PRIMARY KEY,
                 doc_key TEXT UNIQUE NOT NULL,
                 doc_stamp TEXT NOT NULL DEFAULT '',
                 harness_group TEXT NOT NULL,
                 harness TEXT NOT NULL,
                 session_id TEXT NOT NULL,
                 title TEXT NOT NULL,
                 project TEXT NOT NULL,
                 ts TEXT NOT NULL,
                 epoch REAL NOT NULL,
                 body TEXT NOT NULL
             );
             CREATE INDEX idx_session_docs_group_epoch ON session_docs(harness_group, epoch DESC);
             CREATE VIRTUAL TABLE session_fts USING fts5(
                 title,
                 project,
                 body,
                 content='session_docs',
                 content_rowid='rowid',
                 tokenize='trigram'
             );
             CREATE TRIGGER session_docs_ai AFTER INSERT ON session_docs BEGIN
                 INSERT INTO session_fts(rowid, title, project, body)
                 VALUES (new.rowid, new.title, new.project, new.body);
             END;
             CREATE TRIGGER session_docs_ad AFTER DELETE ON session_docs BEGIN
                 INSERT INTO session_fts(session_fts, rowid, title, project, body)
                 VALUES ('delete', old.rowid, old.title, old.project, old.body);
             END;
             CREATE TRIGGER session_docs_au AFTER UPDATE ON session_docs BEGIN
                 INSERT INTO session_fts(session_fts, rowid, title, project, body)
                 VALUES ('delete', old.rowid, old.title, old.project, old.body);
                 INSERT INTO session_fts(rowid, title, project, body)
                 VALUES (new.rowid, new.title, new.project, new.body);
             END;",
        )
        .ok()?;
        conn.execute(
            "INSERT OR REPLACE INTO schema_meta(key, val) VALUES ('version', ?1)",
            params![FTS_SCHEMA_VERSION],
        )
        .ok()?;
    }
    Some(conn)
}

fn get_stamp(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row(
        "SELECT stamp FROM source_stamp WHERE source_key = ?1",
        params![key],
        |r| r.get(0),
    )
    .ok()
}

fn load_existing_doc_stamps(conn: &Connection, harness_group: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Ok(mut stmt) =
        conn.prepare("SELECT doc_key, doc_stamp FROM session_docs WHERE harness_group = ?1")
        && let Ok(rows) = stmt.query_map(params![harness_group], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
    {
        for (k, v) in rows.flatten() {
            map.insert(k, v);
        }
    }
    map
}

const UPSERT_DOC_SQL: &str = "INSERT INTO session_docs
     (doc_key, doc_stamp, harness_group, harness, session_id, title, project, ts, epoch, body)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
     ON CONFLICT(doc_key) DO UPDATE SET
         doc_stamp = excluded.doc_stamp,
         harness_group = excluded.harness_group,
         harness = excluded.harness,
         session_id = excluded.session_id,
         title = excluded.title,
         project = excluded.project,
         ts = excluded.ts,
         epoch = excluded.epoch,
         body = excluded.body";

fn apply_harness_delta(
    conn: &mut Connection,
    harness_group: &str,
    stamp_key: &str,
    new_stamp: Option<&str>,
    delta: &IncrementalDelta,
) {
    let Ok(tx) = conn.transaction() else {
        return;
    };
    match new_stamp {
        Some(s) => {
            if !delta.deletes.is_empty()
                && let Ok(mut del_stmt) =
                    tx.prepare("DELETE FROM session_docs WHERE doc_key = ?1")
            {
                for dk in &delta.deletes {
                    let _ = del_stmt.execute(params![dk]);
                }
            }
            if !delta.upserts.is_empty()
                && let Ok(mut stmt) = tx.prepare(UPSERT_DOC_SQL)
            {
                for d in &delta.upserts {
                    let _ = stmt.execute(params![
                        d.doc_key,
                        d.doc_stamp,
                        d.harness_group,
                        d.harness,
                        d.session_id,
                        d.title,
                        d.project,
                        d.ts,
                        d.epoch,
                        d.body
                    ]);
                }
            }
            let _ = tx.execute(
                "INSERT OR REPLACE INTO source_stamp(source_key, stamp) VALUES (?1, ?2)",
                params![stamp_key, s],
            );
        }
        None => {
            let _ = tx.execute(
                "DELETE FROM session_docs WHERE harness_group = ?1",
                params![harness_group],
            );
            let _ = tx.execute(
                "DELETE FROM source_stamp WHERE source_key = ?1",
                params![stamp_key],
            );
        }
    }
    let _ = tx.commit();
}

fn extract_hermes_delta(
    paths: &HearthPaths,
    existing: &HashMap<String, String>,
) -> Option<IncrementalDelta> {
    let conn = open_ro(&paths.hermes_db())?;
    let mut stmt = conn
        .prepare("SELECT id, title, cwd, COALESCE(last_activity_at, started_at) AS ts FROM sessions")
        .ok()?;
    let header_rows: Vec<_> = stmt
        .query_map([], |r| {
            Ok((
                get_opt_str(r, 0),
                get_opt_str(r, 1),
                get_opt_str(r, 2),
                read_ts_col(r, 3),
            ))
        })
        .ok()?
        .flatten()
        .collect();

    let mut live_keys = HashSet::with_capacity(header_rows.len());
    let mut changed = Vec::new();
    for (id, title, cwd, ts) in header_rows {
        let doc_key = format!("hermes:{id}");
        let epoch = norm_epoch(&ts);
        let doc_stamp = format!("{epoch:.6}|{}|{}", title.len(), cwd.len());
        live_keys.insert(doc_key.clone());
        if existing.get(&doc_key).map(String::as_str) != Some(doc_stamp.as_str()) {
            changed.push((id, doc_key, doc_stamp, title, cwd, ts, epoch));
        }
    }

    let deletes: Vec<String> = existing
        .keys()
        .filter(|k| !live_keys.contains(*k))
        .cloned()
        .collect();

    if changed.is_empty() {
        return Some(IncrementalDelta {
            upserts: Vec::new(),
            deletes,
        });
    }

    let mut bodies: HashMap<String, String> = HashMap::with_capacity(changed.len());
    let bulk_scan = existing.is_empty() || changed.len() * 4 >= live_keys.len().max(1);
    if bulk_scan {
        let changed_ids: HashSet<&str> = changed.iter().map(|c| c.0.as_str()).collect();
        let mut mstmt = conn
            .prepare(
                "SELECT session_id, content FROM messages WHERE role IN ('user', 'assistant') AND content IS NOT NULL ORDER BY id ASC",
            )
            .ok()?;
        let mrows = mstmt
            .query_map([], |r| Ok((get_opt_str(r, 0), get_opt_str(r, 1))))
            .ok()?;
        for (sid, content) in mrows.flatten() {
            if !changed_ids.contains(sid.as_str()) {
                continue;
            }
            let entry = bodies.entry(sid).or_default();
            if entry.len() < MAX_INDEXED_BODY_BYTES * 2 {
                if !entry.is_empty() {
                    entry.push('\n');
                }
                entry.push_str(content.trim());
            }
        }
    } else {
        let mut mstmt = conn
            .prepare(
                "SELECT content FROM messages WHERE session_id = ?1 AND role IN ('user', 'assistant') AND content IS NOT NULL ORDER BY id ASC",
            )
            .ok()?;
        for (id, ..) in &changed {
            let mut body = String::new();
            if let Ok(mrows) = mstmt.query_map(params![id], |r| Ok(get_opt_str(r, 0))) {
                for content in mrows.flatten() {
                    if body.len() >= MAX_INDEXED_BODY_BYTES * 2 {
                        break;
                    }
                    if !body.is_empty() {
                        body.push('\n');
                    }
                    body.push_str(content.trim());
                }
            }
            bodies.insert(id.clone(), body);
        }
    }

    let upserts = changed
        .into_iter()
        .map(|(id, doc_key, doc_stamp, title, cwd, ts, epoch)| {
            let body = bodies.remove(&id).unwrap_or_default();
            IndexedDoc {
                doc_key,
                doc_stamp,
                harness_group: "hermes".to_string(),
                harness: "hermes".to_string(),
                session_id: id,
                title: clean_redacted_title(Some(&title), 90),
                project: cwd,
                ts: fmt_ts(&ts),
                epoch,
                body: cap_and_redact(&body),
            }
        })
        .collect();

    Some(IncrementalDelta { upserts, deletes })
}

fn extract_t3_delta(
    paths: &HearthPaths,
    existing: &HashMap<String, String>,
) -> Option<IncrementalDelta> {
    let conn = open_ro(&paths.t3_db())?;
    let mut stmt = conn
        .prepare(
            "SELECT t.thread_id, t.title, t.default_provider,
                    COALESCE(t.updated_at, t.created_at) AS ts,
                    p.title AS project_title, p.workspace_root
             FROM orchestration_v2_projection_threads t
             LEFT JOIN projection_projects p ON p.project_id = t.project_id
             WHERE t.deleted_at IS NULL",
        )
        .ok()?;
    let header_rows: Vec<_> = stmt
        .query_map([], |r| {
            Ok((
                get_opt_str(r, 0),
                get_opt_str(r, 1),
                get_opt_str(r, 2),
                read_ts_col(r, 3),
                get_opt_str(r, 4),
                get_opt_str(r, 5),
            ))
        })
        .ok()?
        .flatten()
        .collect();

    let mut live_keys = HashSet::with_capacity(header_rows.len());
    let mut changed = Vec::new();
    for (id, title, prov, ts, ptitle, wroot) in header_rows {
        let doc_key = format!("t3:{id}");
        let epoch = norm_epoch(&ts);
        let doc_stamp = format!("{epoch:.6}|{}|{}|{}", title.len(), ptitle.len(), wroot.len());
        live_keys.insert(doc_key.clone());
        if existing.get(&doc_key).map(String::as_str) != Some(doc_stamp.as_str()) {
            changed.push((id, doc_key, doc_stamp, title, prov, ts, epoch, ptitle, wroot));
        }
    }

    let deletes: Vec<String> = existing
        .keys()
        .filter(|k| !live_keys.contains(*k))
        .cloned()
        .collect();

    if changed.is_empty() {
        return Some(IncrementalDelta {
            upserts: Vec::new(),
            deletes,
        });
    }

    let mut bodies: HashMap<String, String> = HashMap::with_capacity(changed.len());
    let bulk_scan = existing.is_empty() || changed.len() * 4 >= live_keys.len().max(1);
    if bulk_scan {
        let changed_ids: HashSet<&str> = changed.iter().map(|c| c.0.as_str()).collect();
        let mut mstmt = conn
            .prepare(
                "SELECT thread_id, payload_json FROM orchestration_v2_projection_messages
                 WHERE role IN ('user', 'assistant') AND payload_json IS NOT NULL
                 ORDER BY created_at ASC",
            )
            .ok()?;
        let mrows = mstmt
            .query_map([], |r| Ok((get_opt_str(r, 0), get_opt_str(r, 1))))
            .ok()?;
        for (tid, payload) in mrows.flatten() {
            if !changed_ids.contains(tid.as_str()) {
                continue;
            }
            let entry = bodies.entry(tid).or_default();
            if entry.len() < MAX_INDEXED_BODY_BYTES * 2 {
                if !entry.is_empty() {
                    entry.push('\n');
                }
                entry.push_str(&payload);
            }
        }
    } else {
        let mut mstmt = conn
            .prepare(
                "SELECT payload_json FROM orchestration_v2_projection_messages
                 WHERE thread_id = ?1 AND role IN ('user', 'assistant') AND payload_json IS NOT NULL
                 ORDER BY created_at ASC",
            )
            .ok()?;
        for (id, ..) in &changed {
            let mut body = String::new();
            if let Ok(mrows) = mstmt.query_map(params![id], |r| Ok(get_opt_str(r, 0))) {
                for payload in mrows.flatten() {
                    if body.len() >= MAX_INDEXED_BODY_BYTES * 2 {
                        break;
                    }
                    if !body.is_empty() {
                        body.push('\n');
                    }
                    body.push_str(&payload);
                }
            }
            bodies.insert(id.clone(), body);
        }
    }

    let upserts = changed
        .into_iter()
        .map(
            |(id, doc_key, doc_stamp, title, prov, ts, epoch, ptitle, wroot)| {
                let ptitle_s = if ptitle.is_empty() {
                    "No project".to_string()
                } else {
                    ptitle
                };
                let prov_s = if prov.is_empty() { "?".to_string() } else { prov };
                let body = bodies.remove(&id).unwrap_or_default();
                IndexedDoc {
                    doc_key,
                    doc_stamp,
                    harness_group: "t3".to_string(),
                    harness: format!("t3:{prov_s}"),
                    session_id: id,
                    title: clean_redacted_title(Some(&title), 90),
                    project: format!("{ptitle_s} ({wroot})"),
                    ts: fmt_ts(&ts),
                    epoch,
                    body: cap_and_redact(&body),
                }
            },
        )
        .collect();

    Some(IncrementalDelta { upserts, deletes })
}

fn extract_opencode_delta(
    paths: &HearthPaths,
    existing: &HashMap<String, String>,
) -> Option<IncrementalDelta> {
    let conn = open_ro(&paths.opencode_db())?;
    let mut stmt = conn
        .prepare(
            "SELECT id, title, directory, COALESCE(time_updated, time_created) AS ts
             FROM session
             WHERE time_archived IS NULL",
        )
        .ok()?;
    let header_rows: Vec<_> = stmt
        .query_map([], |r| {
            Ok((
                get_opt_str(r, 0),
                get_opt_str(r, 1),
                get_opt_str(r, 2),
                read_ts_col(r, 3),
            ))
        })
        .ok()?
        .flatten()
        .collect();

    let mut live_keys = HashSet::with_capacity(header_rows.len());
    let mut changed = Vec::new();
    for (id, title, dir, ts) in header_rows {
        let doc_key = format!("opencode:{id}");
        let epoch = norm_epoch(&ts);
        let doc_stamp = format!("{epoch:.6}|{}|{}", title.len(), dir.len());
        live_keys.insert(doc_key.clone());
        if existing.get(&doc_key).map(String::as_str) != Some(doc_stamp.as_str()) {
            changed.push((id, doc_key, doc_stamp, title, dir, ts, epoch));
        }
    }

    let deletes: Vec<String> = existing
        .keys()
        .filter(|k| !live_keys.contains(*k))
        .cloned()
        .collect();

    if changed.is_empty() {
        return Some(IncrementalDelta {
            upserts: Vec::new(),
            deletes,
        });
    }

    let mut bodies: HashMap<String, String> = HashMap::with_capacity(changed.len());
    let bulk_scan = existing.is_empty() || changed.len() * 4 >= live_keys.len().max(1);
    if bulk_scan {
        let changed_ids: HashSet<&str> = changed.iter().map(|c| c.0.as_str()).collect();
        let mut pstmt = conn
            .prepare("SELECT session_id, data FROM part WHERE data IS NOT NULL ORDER BY time_created ASC")
            .ok()?;
        let prows = pstmt
            .query_map([], |r| Ok((get_opt_str(r, 0), get_opt_str(r, 1))))
            .ok()?;
        for (sid, data) in prows.flatten() {
            if !changed_ids.contains(sid.as_str()) {
                continue;
            }
            let entry = bodies.entry(sid).or_default();
            if entry.len() < MAX_INDEXED_BODY_BYTES * 2 {
                if !entry.is_empty() {
                    entry.push('\n');
                }
                entry.push_str(&data);
            }
        }
    } else {
        let mut pstmt = conn
            .prepare(
                "SELECT data FROM part WHERE session_id = ?1 AND data IS NOT NULL ORDER BY time_created ASC",
            )
            .ok()?;
        for (id, ..) in &changed {
            let mut body = String::new();
            if let Ok(prows) = pstmt.query_map(params![id], |r| Ok(get_opt_str(r, 0))) {
                for data in prows.flatten() {
                    if body.len() >= MAX_INDEXED_BODY_BYTES * 2 {
                        break;
                    }
                    if !body.is_empty() {
                        body.push('\n');
                    }
                    body.push_str(&data);
                }
            }
            bodies.insert(id.clone(), body);
        }
    }

    let upserts = changed
        .into_iter()
        .map(|(id, doc_key, doc_stamp, title, dir, ts, epoch)| {
            let body = bodies.remove(&id).unwrap_or_default();
            IndexedDoc {
                doc_key,
                doc_stamp,
                harness_group: "opencode".to_string(),
                harness: "opencode".to_string(),
                session_id: id,
                title: clean_redacted_title(Some(&title), 90),
                project: dir,
                ts: fmt_ts(&ts),
                epoch,
                body: cap_and_redact(&body),
            }
        })
        .collect();

    Some(IncrementalDelta { upserts, deletes })
}

fn extract_codex_delta(
    paths: &HearthPaths,
    existing: &HashMap<String, String>,
) -> Option<IncrementalDelta> {
    let conn = open_ro(&paths.codex_db())?;
    let mut stmt = conn
        .prepare(
            "SELECT id, title, cwd, rollout_path, updated_at, created_at, first_user_message
             FROM threads
             ORDER BY COALESCE(updated_at, created_at) DESC
             LIMIT ?1",
        )
        .ok()?;
    let header_rows: Vec<_> = stmt
        .query_map(params![MAX_CODEX_INDEX_SESSIONS as i64], |r| {
            Ok((
                get_opt_str(r, 0),
                get_opt_str(r, 1),
                get_opt_str(r, 2),
                get_opt_str(r, 3),
                read_ts_col(r, 4),
                read_ts_col(r, 5),
                get_opt_str(r, 6),
            ))
        })
        .ok()?
        .flatten()
        .collect();

    let mut live_keys = HashSet::with_capacity(header_rows.len());
    let mut upserts = Vec::new();
    for (id, title, cwd, rollout, upd, cre, first_msg) in header_rows {
        let ts = pick_ts(upd, cre);
        let epoch = norm_epoch(&ts);
        let doc_key = format!("codex:{id}");
        let rstamp = if rollout.is_empty() {
            String::new()
        } else {
            file_stamp(Path::new(&rollout)).unwrap_or_default()
        };
        let doc_stamp = format!("{epoch:.6}|{}|{rstamp}", title.len());
        live_keys.insert(doc_key.clone());
        if existing.get(&doc_key).map(String::as_str) == Some(doc_stamp.as_str()) {
            continue;
        }
        let mut body = first_msg;
        if !rollout.is_empty()
            && let Ok(file) = File::open(&rollout)
        {
            let reader = BufReader::new(file);
            for line in reader.lines().map_while(Result::ok) {
                if body.len() >= MAX_INDEXED_BODY_BYTES * 2 {
                    break;
                }
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(&line);
            }
        }
        upserts.push(IndexedDoc {
            doc_key,
            doc_stamp,
            harness_group: "codex".to_string(),
            harness: "codex".to_string(),
            session_id: id,
            title: clean_redacted_title(Some(&title), 90),
            project: cwd,
            ts: fmt_ts(&ts),
            epoch,
            body: cap_and_redact(&body),
        });
    }

    let deletes: Vec<String> = existing
        .keys()
        .filter(|k| !live_keys.contains(*k))
        .cloned()
        .collect();

    Some(IncrementalDelta { upserts, deletes })
}

fn extract_claude_file_doc(path: &Path, mtime: f64, stamp: String) -> IndexedDoc {
    let meta = claude_meta(path, mtime);
    let mut body = String::new();
    if let Ok(file) = File::open(path) {
        let reader = BufReader::new(file);
        for line in reader.lines().map_while(Result::ok) {
            if body.len() >= MAX_INDEXED_BODY_BYTES * 2 {
                break;
            }
            let Ok(obj) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let Some(t) = obj.get("type").and_then(|v| v.as_str()) else {
                continue;
            };
            if t != "user" && t != "assistant" {
                continue;
            }
            let (txt, _) = extract_claude_content(obj.get("message").and_then(|m| m.get("content")));
            if !txt.is_empty() {
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(&txt);
            }
        }
    }
    IndexedDoc {
        doc_key: format!("claude:{}", path.display()),
        doc_stamp: stamp,
        harness_group: "claude".to_string(),
        harness: "claude".to_string(),
        session_id: meta.id,
        title: meta.title,
        project: meta.project,
        ts: meta.ts,
        epoch: meta.epoch,
        body: cap_and_redact(&body),
    }
}

fn sync_claude_incremental(conn: &mut Connection, paths: &HearthPaths) {
    let files: Vec<(std::path::PathBuf, f64)> = claude_jsonl_files(paths)
        .into_iter()
        .take(MAX_CLAUDE_INDEX_FILES)
        .collect();

    let mut existing_stamps: HashMap<String, String> = HashMap::new();
    if let Ok(mut stmt) =
        conn.prepare("SELECT source_key, stamp FROM source_stamp WHERE source_key LIKE 'claude:%'")
        && let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
    {
        for (k, v) in rows.flatten() {
            existing_stamps.insert(k, v);
        }
    }

    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut to_upsert: Vec<(String, String, IndexedDoc)> = Vec::new();
    for (fp, mtime) in files {
        let Some(stamp) = file_stamp(&fp) else {
            continue;
        };
        let key = format!("claude:{}", fp.display());
        seen_keys.insert(key.clone());
        if existing_stamps.get(&key).map(String::as_str) == Some(stamp.as_str()) {
            continue;
        }
        let doc = extract_claude_file_doc(&fp, mtime, stamp.clone());
        to_upsert.push((key, stamp, doc));
    }

    let stale_keys: Vec<String> = existing_stamps
        .keys()
        .filter(|k| !seen_keys.contains(*k))
        .cloned()
        .collect();

    if to_upsert.is_empty() && stale_keys.is_empty() {
        return;
    }

    let Ok(tx) = conn.transaction() else {
        return;
    };
    if !stale_keys.is_empty() {
        for sk in &stale_keys {
            let _ = tx.execute("DELETE FROM source_stamp WHERE source_key = ?1", params![sk]);
            let _ = tx.execute("DELETE FROM session_docs WHERE doc_key = ?1", params![sk]);
        }
    }
    if !to_upsert.is_empty()
        && let Ok(mut stmt) = tx.prepare(UPSERT_DOC_SQL)
    {
        for (key, stamp, d) in to_upsert {
            let _ = stmt.execute(params![
                d.doc_key,
                d.doc_stamp,
                d.harness_group,
                d.harness,
                d.session_id,
                d.title,
                d.project,
                d.ts,
                d.epoch,
                d.body
            ]);
            let _ = tx.execute(
                "INSERT OR REPLACE INTO source_stamp(source_key, stamp) VALUES (?1, ?2)",
                params![key, stamp],
            );
        }
    }
    let _ = tx.commit();
}

fn sync_sqlite_harness(
    conn: &mut Connection,
    harness_group: &str,
    db_path: &Path,
    extractor: impl FnOnce(&HashMap<String, String>) -> Option<IncrementalDelta>,
) {
    let stamp_key = format!("db:{harness_group}");
    let current = sqlite_db_stamp(db_path);
    let cached = get_stamp(conn, &stamp_key);
    if current == cached {
        return;
    }
    match current {
        Some(ref st) => {
            let existing = load_existing_doc_stamps(conn, harness_group);
            if let Some(delta) = extractor(&existing) {
                apply_harness_delta(conn, harness_group, &stamp_key, Some(st), &delta);
            }
        }
        None => {
            let empty = IncrementalDelta {
                upserts: Vec::new(),
                deletes: Vec::new(),
            };
            apply_harness_delta(conn, harness_group, &stamp_key, None, &empty);
        }
    }
}

fn ensure_synced(conn: &mut Connection, paths: &HearthPaths, source: &str) {
    if source == "all" || source == "hermes" {
        let p = paths.hermes_db();
        sync_sqlite_harness(conn, "hermes", &p, |existing| {
            extract_hermes_delta(paths, existing)
        });
    }
    if source == "all" || source == "t3" {
        let p = paths.t3_db();
        sync_sqlite_harness(conn, "t3", &p, |existing| extract_t3_delta(paths, existing));
    }
    if source == "all" || source == "opencode" {
        let p = paths.opencode_db();
        sync_sqlite_harness(conn, "opencode", &p, |existing| {
            extract_opencode_delta(paths, existing)
        });
    }
    if source == "all" || source == "codex" {
        let p = paths.codex_db();
        sync_sqlite_harness(conn, "codex", &p, |existing| {
            extract_codex_delta(paths, existing)
        });
    }
    if source == "all" || source == "claude" {
        sync_claude_incremental(conn, paths);
    }
    #[cfg(unix)]
    tighten_cache_permissions(&cache_db_path(paths));
}

/// Force a full parallel reindex of all 5 harnesses using bulk FTS5 `'rebuild'` and return
/// `(total_docs, db_path)`.
pub fn rebuild_index(paths: &HearthPaths) -> Option<(usize, std::path::PathBuf)> {
    let db_path = cache_db_path(paths);
    let remove_sqlite_triplet = |base: &Path| {
        let _ = fs::remove_file(base);
        for suffix in ["-wal", "-shm"] {
            let mut os = base.as_os_str().to_os_string();
            os.push(suffix);
            let _ = fs::remove_file(Path::new(&os));
        }
    };
    remove_sqlite_triplet(&db_path);
    // Clean up legacy pre-0.2.1 cache inside canonical source_dir if present.
    let legacy_db = paths.source_dir.join("sessions-fts.db");
    if legacy_db != db_path {
        remove_sqlite_triplet(&legacy_db);
    }

    let mut conn = open_cache_db(paths)?;
    let empty: HashMap<String, String> = HashMap::new();

    // Extract all 5 harnesses in parallel (each strictly read-only on its own live store).
    let (hermes_res, t3_res, opencode_res, codex_res, claude_docs) = std::thread::scope(|s| {
        let h_hermes = s.spawn(|| {
            let st = sqlite_db_stamp(&paths.hermes_db());
            let docs = st
                .as_ref()
                .and_then(|_| extract_hermes_delta(paths, &empty))
                .map(|d| d.upserts)
                .unwrap_or_default();
            (st, docs)
        });
        let h_t3 = s.spawn(|| {
            let st = sqlite_db_stamp(&paths.t3_db());
            let docs = st
                .as_ref()
                .and_then(|_| extract_t3_delta(paths, &empty))
                .map(|d| d.upserts)
                .unwrap_or_default();
            (st, docs)
        });
        let h_oc = s.spawn(|| {
            let st = sqlite_db_stamp(&paths.opencode_db());
            let docs = st
                .as_ref()
                .and_then(|_| extract_opencode_delta(paths, &empty))
                .map(|d| d.upserts)
                .unwrap_or_default();
            (st, docs)
        });
        let h_cx = s.spawn(|| {
            let st = sqlite_db_stamp(&paths.codex_db());
            let docs = st
                .as_ref()
                .and_then(|_| extract_codex_delta(paths, &empty))
                .map(|d| d.upserts)
                .unwrap_or_default();
            (st, docs)
        });
        let h_cl = s.spawn(|| {
            let files: Vec<(std::path::PathBuf, f64)> = claude_jsonl_files(paths)
                .into_iter()
                .take(MAX_CLAUDE_INDEX_FILES)
                .collect();
            let mut out = Vec::with_capacity(files.len());
            for (fp, mtime) in files {
                if let Some(stamp) = file_stamp(&fp) {
                    let key = format!("claude:{}", fp.display());
                    let doc = extract_claude_file_doc(&fp, mtime, stamp.clone());
                    out.push((key, stamp, doc));
                }
            }
            out
        });
        (
            h_hermes.join().unwrap_or((None, Vec::new())),
            h_t3.join().unwrap_or((None, Vec::new())),
            h_oc.join().unwrap_or((None, Vec::new())),
            h_cx.join().unwrap_or((None, Vec::new())),
            h_cl.join().unwrap_or_default(),
        )
    });

    // Drop triggers during bulk load and run one FTS5 'rebuild' pass at the end.
    let _ = conn.execute_batch(
        "DROP TRIGGER IF EXISTS session_docs_ai;
         DROP TRIGGER IF EXISTS session_docs_ad;
         DROP TRIGGER IF EXISTS session_docs_au;",
    );

    if let Ok(tx) = conn.transaction() {
        if let Ok(mut stmt) = tx.prepare(UPSERT_DOC_SQL) {
            for (stamp_key, (st, docs)) in [
                ("db:hermes", hermes_res),
                ("db:t3", t3_res),
                ("db:opencode", opencode_res),
                ("db:codex", codex_res),
            ] {
                for d in docs {
                    let _ = stmt.execute(params![
                        d.doc_key,
                        d.doc_stamp,
                        d.harness_group,
                        d.harness,
                        d.session_id,
                        d.title,
                        d.project,
                        d.ts,
                        d.epoch,
                        d.body
                    ]);
                }
                if let Some(s) = st {
                    let _ = tx.execute(
                        "INSERT OR REPLACE INTO source_stamp(source_key, stamp) VALUES (?1, ?2)",
                        params![stamp_key, s],
                    );
                }
            }
            for (key, stamp, d) in claude_docs {
                let _ = stmt.execute(params![
                    d.doc_key,
                    d.doc_stamp,
                    d.harness_group,
                    d.harness,
                    d.session_id,
                    d.title,
                    d.project,
                    d.ts,
                    d.epoch,
                    d.body
                ]);
                let _ = tx.execute(
                    "INSERT OR REPLACE INTO source_stamp(source_key, stamp) VALUES (?1, ?2)",
                    params![key, stamp],
                );
            }
        }
        let _ = tx.execute(
            "INSERT INTO session_fts(session_fts) VALUES('rebuild')",
            [],
        );
        let _ = tx.commit();
    }

    let _ = conn.execute_batch(
        "CREATE TRIGGER session_docs_ai AFTER INSERT ON session_docs BEGIN
             INSERT INTO session_fts(rowid, title, project, body)
             VALUES (new.rowid, new.title, new.project, new.body);
         END;
         CREATE TRIGGER session_docs_ad AFTER DELETE ON session_docs BEGIN
             INSERT INTO session_fts(session_fts, rowid, title, project, body)
             VALUES ('delete', old.rowid, old.title, old.project, old.body);
         END;
         CREATE TRIGGER session_docs_au AFTER UPDATE ON session_docs BEGIN
             INSERT INTO session_fts(session_fts, rowid, title, project, body)
             VALUES ('delete', old.rowid, old.title, old.project, old.body);
             INSERT INTO session_fts(rowid, title, project, body)
             VALUES (new.rowid, new.title, new.project, new.body);
         END;",
    );
    #[cfg(unix)]
    tighten_cache_permissions(&db_path);

    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM session_docs", [], |r| r.get(0))
        .unwrap_or(0);
    Some((count as usize, db_path))
}

/// Incremental FTS5 trigram search. Returns `None` only if the FTS5 cache cannot be opened
/// (allowing `search_sessions` to fall back transparently to live scanning).
pub fn search_sessions_fts(
    paths: &HearthPaths,
    query: &str,
    limit: usize,
    source: &str,
) -> Option<Vec<SessionSummary>> {
    if query.trim().is_empty() || limit == 0 {
        return Some(Vec::new());
    }
    let mut conn = open_cache_db(paths)?;
    ensure_synced(&mut conn, paths, source);

    let mut out = Vec::new();
    if query.chars().count() >= 3 {
        let escaped = format!("\"{}\"", query.replace('"', "\"\""));
        let sql = if source == "all" {
            "SELECT d.harness, d.session_id, d.title, d.project, d.ts, d.epoch
             FROM session_fts f
             CROSS JOIN session_docs d ON d.rowid = f.rowid
             WHERE session_fts MATCH ?1
             ORDER BY d.epoch DESC
             LIMIT ?2"
        } else {
            "SELECT d.harness, d.session_id, d.title, d.project, d.ts, d.epoch
             FROM session_fts f
             CROSS JOIN session_docs d ON d.rowid = f.rowid
             WHERE session_fts MATCH ?1 AND d.harness_group = ?3
             ORDER BY d.epoch DESC
             LIMIT ?2"
        };
        let mut stmt = conn.prepare(sql).ok()?;
        let row_fn = |r: &rusqlite::Row<'_>| -> rusqlite::Result<SessionSummary> {
            Ok(SessionSummary {
                harness: r.get(0)?,
                id: r.get(1)?,
                title: r.get(2)?,
                project: r.get(3)?,
                ts: r.get(4)?,
                epoch: r.get(5)?,
            })
        };
        if source == "all" {
            let rows = stmt.query_map(params![escaped, limit as i64], row_fn).ok()?;
            for s in rows.flatten() {
                out.push(s);
            }
        } else {
            let rows = stmt
                .query_map(params![escaped, limit as i64, source], row_fn)
                .ok()?;
            for s in rows.flatten() {
                out.push(s);
            }
        }
    } else {
        let like_pat = format!("%{}%", escape_like(query));
        let sql = if source == "all" {
            "SELECT harness, session_id, title, project, ts, epoch
             FROM session_docs
             WHERE title LIKE ?1 ESCAPE '\\' OR project LIKE ?1 ESCAPE '\\' OR body LIKE ?1 ESCAPE '\\'
             ORDER BY epoch DESC
             LIMIT ?2"
        } else {
            "SELECT harness, session_id, title, project, ts, epoch
             FROM session_docs
             WHERE harness_group = ?3
               AND (title LIKE ?1 ESCAPE '\\' OR project LIKE ?1 ESCAPE '\\' OR body LIKE ?1 ESCAPE '\\')
             ORDER BY epoch DESC
             LIMIT ?2"
        };
        let mut stmt = conn.prepare(sql).ok()?;
        let row_fn = |r: &rusqlite::Row<'_>| -> rusqlite::Result<SessionSummary> {
            Ok(SessionSummary {
                harness: r.get(0)?,
                id: r.get(1)?,
                title: r.get(2)?,
                project: r.get(3)?,
                ts: r.get(4)?,
                epoch: r.get(5)?,
            })
        };
        if source == "all" {
            let rows = stmt.query_map(params![like_pat, limit as i64], row_fn).ok()?;
            for s in rows.flatten() {
                out.push(s);
            }
        } else {
            let rows = stmt
                .query_map(params![like_pat, limit as i64, source], row_fn)
                .ok()?;
            for s in rows.flatten() {
                out.push(s);
            }
        }
    }
    Some(out)
}
