"""Read-only cross-harness session browser, searcher, reader, and compact handoff exporter."""

from __future__ import annotations

import datetime
import json
import sqlite3
from pathlib import Path

from .config import HearthPaths

SOURCES = ["all", "hermes", "t3", "claude", "codex", "opencode"]


def open_ro(path: Path) -> sqlite3.Connection | None:
    if not path.exists():
        return None
    conn = sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=5.0)
    conn.row_factory = sqlite3.Row
    return conn


def norm_epoch(val) -> float:
    if val is None:
        return 0.0
    if isinstance(val, (int, float)):
        v = float(val)
        return v / 1000.0 if v > 1e12 else v
    try:
        s = str(val).replace("Z", "+00:00")
        return datetime.datetime.fromisoformat(s).timestamp()
    except Exception:
        return 0.0


def fmt_ts(val) -> str:
    if val is None:
        return "?"
    if isinstance(val, (int, float)):
        try:
            return datetime.datetime.fromtimestamp(norm_epoch(val)).strftime("%Y-%m-%d %H:%M")
        except Exception:
            return str(val)
    return str(val)[:16].replace("T", " ")


def clean_title(text: str | None, max_len: int = 90) -> str:
    line = " ".join((text or "").split())
    if not line:
        return "(untitled)"
    return line[: max_len - 1] + "…" if len(line) > max_len else line


# ---------- HERMES ----------

def _load_hermes_projects(paths: HearthPaths) -> dict[str, str]:
    conn = open_ro(paths.hermes_projects_db)
    if not conn:
        return {}
    try:
        return {
            r["id"]: f"{r['name']} ({r['primary_path']})"
            for r in conn.execute("SELECT id, name, primary_path FROM projects")
        }
    except Exception:
        return {}
    finally:
        conn.close()


def fetch_hermes_recent(paths: HearthPaths, limit: int, project_filter: str | None) -> list[dict]:
    conn = open_ro(paths.hermes_db)
    if not conn:
        return []
    pmap = _load_hermes_projects(paths)
    try:
        rows = conn.execute(
            """
            SELECT id, title, cwd, project_id, started_at, last_activity_at
            FROM sessions
            WHERE COALESCE(hidden, 0) = 0
            ORDER BY COALESCE(last_activity_at, started_at) DESC
            LIMIT ?
            """,
            (limit * 4 if project_filter else limit,),
        ).fetchall()
        out = []
        for r in rows:
            ts = r["last_activity_at"] or r["started_at"]
            proj = pmap.get(r["project_id"], r["cwd"] or "")
            if project_filter and project_filter.lower() not in proj.lower() and project_filter.lower() not in (r["title"] or "").lower():
                continue
            out.append({
                "harness": "hermes",
                "id": r["id"],
                "title": clean_title(r["title"]),
                "project": proj,
                "ts": fmt_ts(ts),
                "epoch": norm_epoch(ts),
            })
            if len(out) >= limit:
                break
        return out
    finally:
        conn.close()


def search_hermes(paths: HearthPaths, query: str, limit: int) -> list[dict]:
    conn = open_ro(paths.hermes_db)
    if not conn:
        return []
    q = f"%{query}%"
    try:
        rows = conn.execute(
            """
            SELECT DISTINCT s.id, s.title, s.cwd, COALESCE(s.last_activity_at, s.started_at) AS ts
            FROM sessions s
            LEFT JOIN messages m ON m.session_id = s.id AND m.role IN ('user', 'assistant')
            WHERE s.title LIKE ? OR m.content LIKE ?
            ORDER BY ts DESC
            LIMIT ?
            """,
            (q, q, limit),
        ).fetchall()
        return [
            {
                "harness": "hermes",
                "id": r["id"],
                "title": clean_title(r["title"]),
                "project": r["cwd"] or "",
                "ts": fmt_ts(r["ts"]),
                "epoch": norm_epoch(r["ts"]),
            }
            for r in rows
        ]
    finally:
        conn.close()


def load_hermes_session(paths: HearthPaths, target: str) -> dict | None:
    conn = open_ro(paths.hermes_db)
    if not conn:
        return None
    try:
        row = conn.execute(
            "SELECT id, title, cwd, started_at, last_activity_at FROM sessions WHERE id = ? OR id LIKE ? LIMIT 1",
            (target, f"{target}%"),
        ).fetchone()
        if not row:
            return None
        msgs = conn.execute(
            "SELECT role, timestamp, content FROM messages WHERE session_id = ? AND role IN ('user', 'assistant') ORDER BY id ASC",
            (row["id"],),
        ).fetchall()
        turns = [
            {"role": m["role"], "ts": fmt_ts(m["timestamp"]), "text": (m["content"] or "").strip(), "tools": []}
            for m in msgs
            if (m["content"] or "").strip()
        ]
        return {
            "harness": "hermes",
            "id": row["id"],
            "title": clean_title(row["title"]),
            "project": row["cwd"] or "",
            "updated": fmt_ts(row["last_activity_at"] or row["started_at"]),
            "turns": turns,
        }
    finally:
        conn.close()


# ---------- T3 CODE ----------

def fetch_t3_recent(paths: HearthPaths, limit: int, project_filter: str | None) -> list[dict]:
    conn = open_ro(paths.t3_db)
    if not conn:
        return []
    try:
        rows = conn.execute(
            """
            SELECT t.thread_id, t.title, t.default_provider, t.updated_at, t.created_at,
                   p.title AS project_title, p.workspace_root
            FROM orchestration_v2_projection_threads t
            LEFT JOIN projection_projects p ON p.project_id = t.project_id
            WHERE t.deleted_at IS NULL
              AND t.thread_id NOT LIKE 'thread:subagent:%'
            ORDER BY COALESCE(t.updated_at, t.created_at) DESC
            LIMIT ?
            """,
            (limit * 4 if project_filter else limit,),
        ).fetchall()
        out = []
        for r in rows:
            ts = r["updated_at"] or r["created_at"]
            proj = f"{r['project_title'] or 'No project'} ({r['workspace_root'] or ''})"
            if project_filter and project_filter.lower() not in proj.lower() and project_filter.lower() not in (r["title"] or "").lower():
                continue
            out.append({
                "harness": f"t3:{r['default_provider'] or '?'}",
                "id": r["thread_id"],
                "title": clean_title(r["title"]),
                "project": proj,
                "ts": fmt_ts(ts),
                "epoch": norm_epoch(ts),
            })
            if len(out) >= limit:
                break
        return out
    finally:
        conn.close()


def search_t3(paths: HearthPaths, query: str, limit: int) -> list[dict]:
    conn = open_ro(paths.t3_db)
    if not conn:
        return []
    q = f"%{query}%"
    try:
        rows = conn.execute(
            """
            SELECT DISTINCT t.thread_id, t.title, t.default_provider,
                   COALESCE(t.updated_at, t.created_at) AS ts,
                   p.title AS project_title, p.workspace_root
            FROM orchestration_v2_projection_threads t
            LEFT JOIN projection_projects p ON p.project_id = t.project_id
            LEFT JOIN orchestration_v2_projection_messages m
              ON m.thread_id = t.thread_id AND m.role IN ('user', 'assistant')
            WHERE t.deleted_at IS NULL
              AND (t.title LIKE ? OR json_extract(m.payload_json, '$.text') LIKE ?)
            ORDER BY ts DESC
            LIMIT ?
            """,
            (q, q, limit),
        ).fetchall()
        return [
            {
                "harness": f"t3:{r['default_provider'] or '?'}",
                "id": r["thread_id"],
                "title": clean_title(r["title"]),
                "project": f"{r['project_title'] or 'No project'} ({r['workspace_root'] or ''})",
                "ts": fmt_ts(r["ts"]),
                "epoch": norm_epoch(r["ts"]),
            }
            for r in rows
        ]
    finally:
        conn.close()


def load_t3_session(paths: HearthPaths, target: str) -> dict | None:
    conn = open_ro(paths.t3_db)
    if not conn:
        return None
    try:
        row = conn.execute(
            """
            SELECT t.thread_id, t.title, t.default_provider, t.updated_at,
                   p.title AS project_title, p.workspace_root
            FROM orchestration_v2_projection_threads t
            LEFT JOIN projection_projects p ON p.project_id = t.project_id
            WHERE t.thread_id = ? OR t.thread_id LIKE ?
            LIMIT 1
            """,
            (target, f"{target}%"),
        ).fetchone()
        if not row:
            return None
        msgs = conn.execute(
            "SELECT role, created_at, payload_json FROM orchestration_v2_projection_messages WHERE thread_id = ? AND role IN ('user', 'assistant') ORDER BY created_at ASC",
            (row["thread_id"],),
        ).fetchall()
        turns = []
        for m in msgs:
            try:
                text = (json.loads(m["payload_json"]).get("text") or "").strip()
            except Exception:
                text = ""
            if text:
                turns.append({"role": m["role"], "ts": fmt_ts(m["created_at"]), "text": text, "tools": []})
        return {
            "harness": f"t3:{row['default_provider'] or '?'}",
            "id": row["thread_id"],
            "title": clean_title(row["title"]),
            "project": f"{row['project_title'] or 'No project'} ({row['workspace_root'] or ''})",
            "updated": fmt_ts(row["updated_at"]),
            "turns": turns,
        }
    finally:
        conn.close()


# ---------- CLAUDE CODE ----------

def _claude_jsonl_files(paths: HearthPaths) -> list[Path]:
    pdir = paths.claude_dir / "projects"
    if not pdir.exists():
        return []
    files = [p for p in pdir.glob("*/*.jsonl") if p.is_file()]
    files.sort(key=lambda p: p.stat().st_mtime, reverse=True)
    return files


def _extract_claude_content(content) -> tuple[str, list[str]]:
    if isinstance(content, str):
        return content.strip(), []
    texts, tools = [], []
    if isinstance(content, list):
        for blk in content:
            if not isinstance(blk, dict):
                continue
            bt = blk.get("type")
            if bt == "text" and blk.get("text"):
                texts.append(blk["text"].strip())
            elif bt == "tool_use" and blk.get("name"):
                tools.append(blk["name"])
    return "\n".join(texts).strip(), tools


def _claude_meta(path: Path) -> dict:
    title, cwd, session_id = "", "", path.stem
    mtime = path.stat().st_mtime
    try:
        with path.open(encoding="utf-8", errors="replace") as f:
            for i, line in enumerate(f):
                if i > 120 and title and cwd:
                    break
                try:
                    obj = json.loads(line)
                except Exception:
                    continue
                if not cwd and obj.get("cwd"):
                    cwd = obj["cwd"]
                if obj.get("sessionId"):
                    session_id = obj["sessionId"]
                t = obj.get("type")
                if t == "custom-title" and obj.get("customTitle"):
                    title = obj["customTitle"]
                elif t == "user" and not title:
                    txt, _ = _extract_claude_content((obj.get("message") or {}).get("content"))
                    if txt and not txt.startswith("<"):
                        title = txt
    except Exception:
        pass
    return {
        "harness": "claude",
        "id": session_id,
        "title": clean_title(title),
        "project": cwd or path.parent.name,
        "ts": fmt_ts(mtime),
        "epoch": mtime,
    }


def fetch_claude_recent(paths: HearthPaths, limit: int, project_filter: str | None) -> list[dict]:
    out = []
    for path in _claude_jsonl_files(paths)[: (limit * 8 if project_filter else limit * 2)]:
        meta = _claude_meta(path)
        if project_filter and project_filter.lower() not in meta["project"].lower() and project_filter.lower() not in meta["title"].lower():
            continue
        out.append(meta)
        if len(out) >= limit:
            break
    return out


def search_claude(paths: HearthPaths, query: str, limit: int) -> list[dict]:
    ql = query.lower()
    out = []
    for path in _claude_jsonl_files(paths)[:200]:
        try:
            if ql not in path.read_text(encoding="utf-8", errors="replace").lower():
                continue
        except Exception:
            continue
        out.append(_claude_meta(path))
        if len(out) >= limit:
            break
    return out


def load_claude_session(paths: HearthPaths, target: str) -> dict | None:
    match = next((p for p in _claude_jsonl_files(paths) if p.stem == target or p.stem.startswith(target)), None)
    if not match:
        return None
    meta = _claude_meta(match)
    turns = []
    with match.open(encoding="utf-8", errors="replace") as f:
        for line in f:
            try:
                obj = json.loads(line)
            except Exception:
                continue
            t = obj.get("type")
            if t not in ("user", "assistant"):
                continue
            text, tools = _extract_claude_content((obj.get("message") or {}).get("content"))
            if text or tools:
                turns.append({"role": t, "ts": fmt_ts(obj.get("timestamp")), "text": text, "tools": tools})
    return {
        "harness": "claude",
        "id": meta["id"],
        "title": meta["title"],
        "project": meta["project"],
        "updated": meta["ts"],
        "turns": turns,
    }


# ---------- CODEX ----------

def fetch_codex_recent(paths: HearthPaths, limit: int, project_filter: str | None) -> list[dict]:
    conn = open_ro(paths.codex_db)
    if not conn:
        return []
    try:
        rows = conn.execute(
            "SELECT id, title, cwd, updated_at, created_at FROM threads WHERE COALESCE(archived, 0) = 0 ORDER BY COALESCE(updated_at, created_at) DESC LIMIT ?",
            (limit * 4 if project_filter else limit,),
        ).fetchall()
        out = []
        for r in rows:
            ts = r["updated_at"] or r["created_at"]
            proj = r["cwd"] or ""
            if project_filter and project_filter.lower() not in proj.lower() and project_filter.lower() not in (r["title"] or "").lower():
                continue
            out.append({
                "harness": "codex",
                "id": r["id"],
                "title": clean_title(r["title"]),
                "project": proj,
                "ts": fmt_ts(ts),
                "epoch": norm_epoch(ts),
            })
            if len(out) >= limit:
                break
        return out
    finally:
        conn.close()


def search_codex(paths: HearthPaths, query: str, limit: int) -> list[dict]:
    conn = open_ro(paths.codex_db)
    if not conn:
        return []
    ql = query.lower()
    out = []
    try:
        rows = conn.execute(
            "SELECT id, title, cwd, rollout_path, updated_at, created_at, first_user_message FROM threads ORDER BY COALESCE(updated_at, created_at) DESC LIMIT 150"
        ).fetchall()
        for r in rows:
            matched = ql in (r["title"] or "").lower() or ql in (r["first_user_message"] or "").lower()
            if not matched and r["rollout_path"] and Path(r["rollout_path"]).exists():
                try:
                    matched = ql in Path(r["rollout_path"]).read_text(encoding="utf-8", errors="replace").lower()
                except Exception:
                    pass
            if matched:
                ts = r["updated_at"] or r["created_at"]
                out.append({
                    "harness": "codex",
                    "id": r["id"],
                    "title": clean_title(r["title"]),
                    "project": r["cwd"] or "",
                    "ts": fmt_ts(ts),
                    "epoch": norm_epoch(ts),
                })
                if len(out) >= limit:
                    break
        return out
    finally:
        conn.close()


def load_codex_session(paths: HearthPaths, target: str) -> dict | None:
    conn = open_ro(paths.codex_db)
    if not conn:
        return None
    try:
        row = conn.execute(
            "SELECT id, title, cwd, rollout_path, updated_at, created_at FROM threads WHERE id = ? OR id LIKE ? LIMIT 1",
            (target, f"{target}%"),
        ).fetchone()
        if not row:
            return None
    finally:
        conn.close()

    turns = []
    rpath = Path(row["rollout_path"]) if row["rollout_path"] else None
    if rpath and rpath.exists():
        pending_tools: list[str] = []
        with rpath.open(encoding="utf-8", errors="replace") as f:
            for line in f:
                try:
                    obj = json.loads(line)
                except Exception:
                    continue
                if obj.get("type") != "response_item":
                    continue
                pl = obj.get("payload") or {}
                pt = pl.get("type")
                if pt in ("custom_tool_call", "function_call") and pl.get("name"):
                    pending_tools.append(pl["name"])
                elif pt == "message" and pl.get("role") in ("user", "assistant"):
                    role = pl["role"]
                    texts = [
                        blk["text"].strip()
                        for blk in (pl.get("content") or [])
                        if isinstance(blk, dict) and blk.get("type") in ("input_text", "output_text", "text") and blk.get("text")
                    ]
                    txt = "\n".join(texts).strip()
                    if txt or pending_tools:
                        turns.append({
                            "role": role,
                            "ts": fmt_ts(obj.get("timestamp")),
                            "text": txt,
                            "tools": pending_tools if role == "assistant" else [],
                        })
                        if role == "assistant":
                            pending_tools = []
    return {
        "harness": "codex",
        "id": row["id"],
        "title": clean_title(row["title"]),
        "project": row["cwd"] or "",
        "updated": fmt_ts(row["updated_at"] or row["created_at"]),
        "turns": turns,
    }


# ---------- OPENCODE ----------

def fetch_opencode_recent(paths: HearthPaths, limit: int, project_filter: str | None) -> list[dict]:
    conn = open_ro(paths.opencode_db)
    if not conn:
        return []
    try:
        rows = conn.execute(
            "SELECT id, title, directory, time_updated, time_created FROM session WHERE time_archived IS NULL ORDER BY COALESCE(time_updated, time_created) DESC LIMIT ?",
            (limit * 4 if project_filter else limit,),
        ).fetchall()
        out = []
        for r in rows:
            ts = r["time_updated"] or r["time_created"]
            proj = r["directory"] or ""
            if project_filter and project_filter.lower() not in proj.lower() and project_filter.lower() not in (r["title"] or "").lower():
                continue
            out.append({
                "harness": "opencode",
                "id": r["id"],
                "title": clean_title(r["title"]),
                "project": proj,
                "ts": fmt_ts(ts),
                "epoch": norm_epoch(ts),
            })
            if len(out) >= limit:
                break
        return out
    finally:
        conn.close()


def search_opencode(paths: HearthPaths, query: str, limit: int) -> list[dict]:
    conn = open_ro(paths.opencode_db)
    if not conn:
        return []
    q = f"%{query}%"
    try:
        rows = conn.execute(
            """
            SELECT DISTINCT s.id, s.title, s.directory, COALESCE(s.time_updated, s.time_created) AS ts
            FROM session s
            LEFT JOIN part p ON p.session_id = s.id AND json_extract(p.data, '$.type') = 'text'
            WHERE s.time_archived IS NULL
              AND (s.title LIKE ? OR json_extract(p.data, '$.text') LIKE ?)
            ORDER BY ts DESC
            LIMIT ?
            """,
            (q, q, limit),
        ).fetchall()
        return [
            {
                "harness": "opencode",
                "id": r["id"],
                "title": clean_title(r["title"]),
                "project": r["directory"] or "",
                "ts": fmt_ts(r["ts"]),
                "epoch": norm_epoch(r["ts"]),
            }
            for r in rows
        ]
    finally:
        conn.close()


def load_opencode_session(paths: HearthPaths, target: str) -> dict | None:
    conn = open_ro(paths.opencode_db)
    if not conn:
        return None
    try:
        row = conn.execute(
            "SELECT id, title, directory, time_updated, time_created FROM session WHERE id = ? OR id LIKE ? LIMIT 1",
            (target, f"{target}%"),
        ).fetchone()
        if not row:
            return None
        msgs = conn.execute(
            "SELECT id, time_created, data FROM message WHERE session_id = ? ORDER BY time_created ASC",
            (row["id"],),
        ).fetchall()
        parts_by_msg: dict[str, list[dict]] = {}
        for p in conn.execute(
            "SELECT message_id, data FROM part WHERE session_id = ? ORDER BY time_created ASC",
            (row["id"],),
        ):
            try:
                parts_by_msg.setdefault(p["message_id"], []).append(json.loads(p["data"]))
            except Exception:
                pass
        turns = []
        for m in msgs:
            try:
                mdata = json.loads(m["data"])
            except Exception:
                continue
            role = mdata.get("role")
            if role not in ("user", "assistant"):
                continue
            texts, tools = [], []
            for p in parts_by_msg.get(m["id"], []):
                pt = p.get("type")
                if pt == "text" and p.get("text"):
                    texts.append(p["text"].strip())
                elif pt == "tool" and p.get("tool"):
                    tools.append(p["tool"])
            txt = "\n".join(texts).strip()
            if txt or tools:
                turns.append({"role": role, "ts": fmt_ts(m["time_created"]), "text": txt, "tools": tools})
        return {
            "harness": "opencode",
            "id": row["id"],
            "title": clean_title(row["title"]),
            "project": row["directory"] or "",
            "updated": fmt_ts(row["time_updated"] or row["time_created"]),
            "turns": turns,
        }
    finally:
        conn.close()


# ---------- UNIFIED API ----------

def list_recent(paths: HearthPaths, limit: int = 15, source: str = "all", project: str | None = None) -> list[dict]:
    items = []
    if source in ("all", "hermes"):
        items.extend(fetch_hermes_recent(paths, limit, project))
    if source in ("all", "t3"):
        items.extend(fetch_t3_recent(paths, limit, project))
    if source in ("all", "claude"):
        items.extend(fetch_claude_recent(paths, limit, project))
    if source in ("all", "codex"):
        items.extend(fetch_codex_recent(paths, limit, project))
    if source in ("all", "opencode"):
        items.extend(fetch_opencode_recent(paths, limit, project))
    items.sort(key=lambda x: x["epoch"], reverse=True)
    return items[:limit]


def search_sessions(paths: HearthPaths, query: str, limit: int = 15, source: str = "all") -> list[dict]:
    results = []
    if source in ("all", "hermes"):
        results.extend(search_hermes(paths, query, limit))
    if source in ("all", "t3"):
        results.extend(search_t3(paths, query, limit))
    if source in ("all", "claude"):
        results.extend(search_claude(paths, query, limit))
    if source in ("all", "codex"):
        results.extend(search_codex(paths, query, limit))
    if source in ("all", "opencode"):
        results.extend(search_opencode(paths, query, limit))
    results.sort(key=lambda x: x["epoch"], reverse=True)
    return results[:limit]


def load_session(paths: HearthPaths, target: str, source: str = "all") -> dict | None:
    loaders = [
        ("t3", load_t3_session),
        ("hermes", load_hermes_session),
        ("opencode", load_opencode_session),
        ("codex", load_codex_session),
        ("claude", load_claude_session),
    ]
    for name, fn in loaders:
        if source != "all" and source != name:
            continue
        sess = fn(paths, target)
        if sess is not None:
            return sess
    return None


def render_handoff_markdown(sess: dict, tail: int = 12, max_chars: int = 1500) -> str:
    turns = sess["turns"]
    omitted = 0
    if tail and len(turns) > tail:
        omitted = len(turns) - tail
        turns = turns[-tail:]

    lines = [
        f"# Handoff Brief — {sess['title']}",
        "",
        f"- **Origin harness:** `{sess['harness']}` (`{sess['id']}`)",
        f"- **Project / CWD:** `{sess['project']}`",
        f"- **Last updated:** {sess['updated']}",
        f"- **Turns included:** {len(turns)} of {len(sess['turns'])} (thinking blocks & raw tool outputs stripped)",
        "",
        "> Continue this task from the context below without re-exploring the repo from scratch unless a file changed.",
        "",
    ]
    if omitted:
        lines.append(f"_(Earlier {omitted} turns omitted for token efficiency.)_\n")

    for t in turns:
        role = "User" if t["role"] == "user" else "Assistant"
        lines.append(f"### {role} ({t['ts']})")
        if t.get("tools"):
            uniq = list(dict.fromkeys(t["tools"]))
            lines.append(f"[tools: {', '.join(uniq)}]")
        txt = t["text"].strip()
        if txt:
            if len(txt) > max_chars:
                txt = txt[:max_chars].rstrip() + "\n…[truncated]"
            lines.append(txt)
        lines.append("")

    return "\n".join(lines).rstrip() + "\n"
