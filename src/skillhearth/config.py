"""Configurable paths and environment resolution for SkillHearth."""

from __future__ import annotations

import json
import os
from dataclasses import dataclass
from pathlib import Path


@dataclass(frozen=True)
class HearthPaths:
    home: Path
    source_dir: Path
    soul_md: Path
    user_md: Path
    memory_md: Path
    skills_dir: Path
    shared_skills_dir: Path
    mcp_file: Path
    filters_file: Path
    config_file: Path
    state_file: Path
    claude_dir: Path
    claude_json: Path
    gemini_dir: Path
    codex_dir: Path
    opencode_config_dir: Path
    opencode_data_dir: Path
    t3_dir: Path

    @classmethod
    def from_env(cls, home: Path | None = None, env: dict[str, str] | None = None) -> "HearthPaths":
        e = env if env is not None else ({} if home is not None else os.environ)
        h = (home or Path(os.path.expanduser("~"))).resolve()
        source = Path(
            e.get("SKILLHEARTH_HOME")
            or e.get("HERMES_HOME")
            or (h / ".hermes")
        ).expanduser()
        claude = Path(e.get("CLAUDE_CONFIG_DIR") or (h / ".claude")).expanduser()
        codex = Path(e.get("CODEX_HOME") or (h / ".codex")).expanduser()
        gemini = Path(e.get("GEMINI_HOME") or (h / ".gemini")).expanduser()
        opencode_cfg = Path(
            e.get("OPENCODE_CONFIG_DIR") or (h / ".config" / "opencode")
        ).expanduser()
        opencode_data = Path(
            e.get("OPENCODE_DATA_DIR") or (h / ".local" / "share" / "opencode")
        ).expanduser()
        t3 = Path(e.get("T3CODE_HOME") or (h / ".t3")).expanduser()

        return cls(
            home=h,
            source_dir=source,
            soul_md=source / "SOUL.md",
            user_md=source / "memories" / "USER.md",
            memory_md=source / "memories" / "MEMORY.md",
            skills_dir=source / "skills",
            shared_skills_dir=source / "skills" / "t3-shared",
            mcp_file=source / "mcp.json",
            filters_file=source / "sync-filters.json",
            config_file=source / "skillhearth.json",
            state_file=source / ".t3-sync-state.json",
            claude_dir=claude,
            claude_json=h / ".claude.json",
            gemini_dir=gemini,
            codex_dir=codex,
            opencode_config_dir=opencode_cfg,
            opencode_data_dir=opencode_data,
            t3_dir=t3,
        )

    def provider_skill_dirs(self) -> dict[str, tuple[Path, Path]]:
        return {
            "claude": (self.claude_dir, self.claude_dir / "skills"),
            "gemini": (self.gemini_dir, self.gemini_dir / "config" / "skills"),
            "codex": (self.codex_dir, self.codex_dir / "skills"),
            "opencode": (self.opencode_config_dir, self.opencode_config_dir / "skills"),
        }

    def sync_rule_targets(self) -> list[tuple[str, Path, Path, str]]:
        return [
            ("gemini", self.gemini_dir, self.gemini_dir / "GEMINI.md", "~/.gemini/config/skills/"),
            ("codex", self.codex_dir, self.codex_dir / "AGENTS.md", "~/.codex/skills/"),
            (
                "opencode",
                self.opencode_config_dir,
                self.opencode_config_dir / "AGENTS.md",
                "~/.config/opencode/skills/",
            ),
        ]

    @property
    def claude_md(self) -> Path:
        return self.claude_dir / "CLAUDE.md"

    @property
    def hermes_db(self) -> Path:
        return self.source_dir / "state.db"

    @property
    def hermes_projects_db(self) -> Path:
        return self.source_dir / "projects.db"

    @property
    def t3_db(self) -> Path:
        return self.t3_dir / "userdata" / "statev2.sqlite"

    @property
    def codex_db(self) -> Path:
        return self.codex_dir / "state_5.sqlite"

    @property
    def opencode_db(self) -> Path:
        return self.opencode_data_dir / "opencode.db"


def load_user_config(paths: HearthPaths) -> dict:
    """Load optional ~/.hermes/skillhearth.json for custom shared folders and extra rules."""
    defaults = {
        "shared_folders": [],
        "extra_rules": [],
        "secrets_rule": (
            "Never read or print auth.json, credentials/, vault/, mcp-tokens/, "
            "google_*token*.json, google_client_secret.json, or any .env."
        ),
    }
    if not paths.config_file.exists():
        return defaults
    try:
        data = json.loads(paths.config_file.read_text(encoding="utf-8"))
        if isinstance(data, dict):
            merged = dict(defaults)
            merged.update(data)
            return merged
    except Exception:
        pass
    return defaults
