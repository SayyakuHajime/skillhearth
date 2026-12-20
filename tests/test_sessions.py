"""Unit tests for SkillHearth read-only cross-harness session bridge."""

from __future__ import annotations

import json
import sqlite3
from pathlib import Path

from skillhearth.config import HearthPaths
from skillhearth.sessions import list_recent, load_session, render_handoff_markdown, search_sessions


def test_claude_and_opencode_sessions_and_export(tmp_path: Path):
    paths = HearthPaths.from_env(home=tmp_path)

    # Create a Claude JSONL session with thinking + tool_use + text
    cproj = paths.claude_dir / "projects" / "-tmp-demo"
    cproj.mkdir(parents=True)
    cfile = cproj / "11111111-aaaa-bbbb-cccc-222222222222.jsonl"
    cfile.write_text(
        "\n".join([
            json.dumps({
                "type": "user",
                "cwd": "/tmp/demo",
                "sessionId": "11111111-aaaa-bbbb-cccc-222222222222",
                "timestamp": "2026-12-20T10:00:00Z",
                "message": {"role": "user", "content": "Fix login timeout bug"},
            }),
            json.dumps({
                "type": "assistant",
                "cwd": "/tmp/demo",
                "sessionId": "11111111-aaaa-bbbb-cccc-222222222222",
                "timestamp": "2026-12-20T10:01:00Z",
                "message": {
                    "role": "assistant",
                    "content": [
                        {"type": "thinking", "thinking": "SECRET INTERNAL REASONING BLOAT"},
                        {"type": "tool_use", "name": "Read", "input": {"path": "auth.py"}},
                        {"type": "text", "text": "Increased timeout from 5s to 15s."},
                    ],
                },
            }),
        ])
        + "\n",
        encoding="utf-8",
    )

    # Create a minimal OpenCode SQLite DB
    paths.opencode_data_dir.mkdir(parents=True)
    conn = sqlite3.connect(paths.opencode_db)
    conn.executescript(
        """
        CREATE TABLE session (id TEXT PRIMARY KEY, title TEXT, directory TEXT, time_created INT, time_updated INT, time_archived INT);
        CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INT, data TEXT);
        CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INT, data TEXT);
        """
    )
    conn.execute("INSERT INTO session VALUES ('ses_demo1', 'Refactor API', '/tmp/api', 1766200000000, 1766200060000, NULL)")
    conn.execute("INSERT INTO message VALUES ('m1', 'ses_demo1', 1766200000000, ?)", (json.dumps({"role": "user"}),))
    conn.execute("INSERT INTO part VALUES ('p1', 'm1', 'ses_demo1', 1766200000000, ?)", (json.dumps({"type": "text", "text": "Clean up router"}),))
    conn.commit()
    conn.close()

    rec = list_recent(paths, limit=10, source="all")
    assert {r["harness"] for r in rec} == {"claude", "opencode"}

    hits = search_sessions(paths, "timeout", limit=10, source="all")
    assert len(hits) == 1
    assert hits[0]["harness"] == "claude"

    sess = load_session(paths, "11111111", source="all")
    assert sess is not None
    md = render_handoff_markdown(sess, tail=10, max_chars=500)
    assert "Fix login timeout bug" in md
    assert "[tools: Read]" in md
    assert "Increased timeout from 5s to 15s." in md
    assert "SECRET INTERNAL REASONING BLOAT" not in md
