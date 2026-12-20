"""Rules, bidirectional skill symlinks, per-harness filters, and non-destructive MCP sync."""

from __future__ import annotations

import fnmatch
import json
import os
import re
import shutil
import tomllib
from pathlib import Path

from .config import HearthPaths, load_user_config

START_MARKER = "<!-- HERMES-SYNC:START -->"
END_MARKER = "<!-- HERMES-SYNC:END -->"
LEGACY_HEADER = "\n---\n\n# Hermes Migration — User Profile, Memory & Standing Rules"

CODEX_MCP_START = "# BEGIN HERMES-SYNC MCP"
CODEX_MCP_END = "# END HERMES-SYNC MCP"

ENV_PLACEHOLDER_RE = re.compile(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}")


def read_clean(path: Path) -> str:
    if not path.exists():
        return ""
    return path.read_text(encoding="utf-8").strip()


def load_state(paths: HearthPaths) -> dict:
    if not paths.state_file.exists():
        return {"managed_mcp": []}
    try:
        data = json.loads(paths.state_file.read_text(encoding="utf-8"))
        if isinstance(data, dict):
            data.setdefault("managed_mcp", [])
            return data
    except Exception:
        pass
    return {"managed_mcp": []}


def save_state(paths: HearthPaths, state: dict, dry_run: bool) -> None:
    if dry_run:
        return
    paths.state_file.parent.mkdir(parents=True, exist_ok=True)
    paths.state_file.write_text(json.dumps(state, indent=2) + "\n", encoding="utf-8")


def format_hermes_notes(raw: str) -> str:
    parts = [p.strip() for p in raw.split("\n§\n") if p.strip()]
    if not parts:
        return raw.strip()
    return "\n".join(f"- {p.replace(chr(10), ' ')}" for p in parts)


def build_sync_block(paths: HearthPaths, skills_dir_label: str) -> str:
    soul = read_clean(paths.soul_md)
    soul = re.sub(r"^You are Hermes Agent, built by Nous Research\.\s*", "", soul)
    user_notes = format_hermes_notes(read_clean(paths.user_md))
    mem_notes = format_hermes_notes(read_clean(paths.memory_md))
    cfg = load_user_config(paths)

    lines = [
        START_MARKER,
        "# Shared Memory, Skills & Session Bridge (Auto-Synced by SkillHearth)",
        "",
        "> Auto-synced from your canonical source (`SOUL.md`, `memories/USER.md`, `memories/MEMORY.md`).",
        "> **Single source of truth:** Edit your canonical memory files directly so every harness stays aligned.",
        "> **Cross-harness sessions:** Use `skillhearth sessions recent|search|read|export` (read-only) to inspect or hand off chats across Hermes, T3 Code, Claude, Codex, and OpenCode.",
    ]

    if soul:
        lines.extend(["", "## Communication & Working Style (`SOUL.md`)", soul])
    if user_notes:
        lines.extend(["", "## User Profile (`USER.md`)", user_notes])
    if mem_notes:
        lines.extend(["", "## Standing Memory (`MEMORY.md`)", mem_notes])

    lines.extend(["", "## Shared Folders, Skills & Hard Rules"])
    lines.append(f"- `{paths.source_dir}`: Canonical memory, skills, MCP (`mcp.json`), and filters (`sync-filters.json`).")
    for folder in cfg.get("shared_folders") or []:
        lines.append(f"- {folder}")
    lines.append(
        f"- **Skills:** Active skills are bidirectionally symlinked between `{paths.skills_dir}` and `{skills_dir_label}`. "
        "Place new skills under `<source>/skills/<category>/<name>/SKILL.md`."
    )
    if cfg.get("secrets_rule"):
        lines.append(f"- **Secrets off limits:** {cfg['secrets_rule']}")
    for rule in cfg.get("extra_rules") or []:
        lines.append(f"- {rule}")
    lines.append(END_MARKER)
    return "\n".join(lines)


def compute_updated_rule_text(current: str, block: str) -> str:
    if START_MARKER in current and END_MARKER in current:
        pattern = re.compile(re.escape(START_MARKER) + r".*?" + re.escape(END_MARKER), re.DOTALL)
        return pattern.sub(lambda _: block, current, count=1)
    if LEGACY_HEADER in current:
        prefix = current.split(LEGACY_HEADER, 1)[0].rstrip()
        return f"{prefix}\n\n---\n\n{block}\n"
    prefix = current.rstrip()
    return f"{prefix}\n\n---\n\n{block}\n" if prefix else f"{block}\n"


def sync_rule_file(path: Path, block: str, dry_run: bool) -> bool:
    current = path.read_text(encoding="utf-8") if path.exists() else ""
    updated = compute_updated_rule_text(current, block)
    if updated != current:
        if not dry_run:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(updated, encoding="utf-8")
        return True
    return False


def active_skill_dirs(paths: HearthPaths) -> dict[str, Path]:
    return {name: sdir for name, (root, sdir) in paths.provider_skill_dirs().items() if root.exists()}


def load_skill_filters(paths: HearthPaths) -> dict:
    if not paths.filters_file.exists():
        return {"exclude": {}, "include_only": {}}
    try:
        data = json.loads(paths.filters_file.read_text(encoding="utf-8"))
        if isinstance(data, dict):
            return {
                "exclude": data.get("exclude") or {},
                "include_only": data.get("include_only") or {},
            }
    except Exception:
        pass
    return {"exclude": {}, "include_only": {}}


def skill_category(paths: HearthPaths, skill_dir: Path) -> str | None:
    try:
        rel = skill_dir.resolve().relative_to(paths.skills_dir.resolve())
        if len(rel.parts) >= 2:
            return rel.parts[0]
    except Exception:
        pass
    return None


def _matches_filter(pattern: str, name: str, category: str | None) -> bool:
    if pattern.startswith("category:"):
        cat_pat = pattern[len("category:") :]
        return category is not None and fnmatch.fnmatch(category, cat_pat)
    return fnmatch.fnmatch(name, pattern)


def is_skill_allowed(paths: HearthPaths, harness: str, name: str, skill_dir: Path, filters: dict) -> bool:
    cat = skill_category(paths, skill_dir)
    inc = filters.get("include_only", {}).get(harness)
    if inc and not any(_matches_filter(p, name, cat) for p in inc):
        return False
    exc = filters.get("exclude", {}).get(harness) or []
    if any(_matches_filter(p, name, cat) for p in exc):
        return False
    return True


def _is_managed_symlink(paths: HearthPaths, link: Path, skill_dirs: dict[str, Path]) -> bool:
    if not link.is_symlink():
        return False
    try:
        target = link.resolve()
    except Exception:
        return True
    managed_roots = [paths.skills_dir.resolve()] + [d.resolve() for d in skill_dirs.values() if d.exists()]
    return any(str(target).startswith(str(r) + os.sep) for r in managed_roots)


def sync_skills(paths: HearthPaths, dry_run: bool) -> dict:
    stats = {"source_to_harness": 0, "harness_to_source": 0, "pruned": 0, "filtered": 0, "actions": []}
    skill_dirs = active_skill_dirs(paths)
    filters = load_skill_filters(paths)

    if not dry_run:
        paths.shared_skills_dir.mkdir(parents=True, exist_ok=True)
        for d in skill_dirs.values():
            d.mkdir(parents=True, exist_ok=True)

    # 1. Prune broken symlinks
    check_dirs = list(skill_dirs.values()) + ([paths.shared_skills_dir] if paths.shared_skills_dir.exists() else [])
    for d in check_dirs:
        if not d.exists():
            continue
        for item in list(d.iterdir()):
            if item.is_symlink() and not item.exists():
                stats["pruned"] += 1
                stats["actions"].append(f"prune broken symlink: {item}")
                if not dry_run:
                    item.unlink()

    # 2. Collect native source active skills (excluding .archive, shared, and t3-shared)
    source_active: dict[str, Path] = {}
    if paths.skills_dir.exists():
        for skill_md in sorted(paths.skills_dir.rglob("SKILL.md")):
            if ".archive" in skill_md.parts or "t3-shared" in skill_md.parts or "shared" in skill_md.parts:
                continue
            skill_dir = skill_md.parent
            source_active.setdefault(skill_dir.name, skill_dir)

    # 3. Collect real (non-symlink) skills installed inside provider dirs
    provider_native: dict[str, Path] = {}
    for _pname, pdir in skill_dirs.items():
        if not pdir.exists():
            continue
        for item in sorted(pdir.iterdir()):
            if item.name.startswith(".") or item.is_symlink():
                continue
            if item.is_dir() and (item / "SKILL.md").exists():
                if item.name not in source_active:
                    provider_native.setdefault(item.name, item)

    # 4. Symlink source active skills -> all detected providers (respecting filters)
    for name, src in source_active.items():
        for pname, pdir in skill_dirs.items():
            dst = pdir / name
            if not is_skill_allowed(paths, pname, name, src, filters):
                stats["filtered"] += 1
                if dst.is_symlink() and _is_managed_symlink(paths, dst, skill_dirs):
                    stats["pruned"] += 1
                    stats["actions"].append(f"prune filtered symlink ({pname}): {dst}")
                    if not dry_run:
                        dst.unlink()
                continue
            if not dst.exists() and not dst.is_symlink():
                stats["source_to_harness"] += 1
                stats["actions"].append(f"symlink {dst} -> {src}")
                if not dry_run:
                    os.symlink(src, dst)

    # 5. Symlink provider-native skills -> source shared dir & other providers
    for name, src in provider_native.items():
        h_dst = paths.shared_skills_dir / name
        if not h_dst.exists() and not h_dst.is_symlink():
            stats["harness_to_source"] += 1
            stats["actions"].append(f"symlink {h_dst} -> {src}")
            if not dry_run:
                os.symlink(src, h_dst)
        for pname, pdir in skill_dirs.items():
            dst = pdir / name
            if not is_skill_allowed(paths, pname, name, src, filters):
                stats["filtered"] += 1
                if dst.is_symlink() and _is_managed_symlink(paths, dst, skill_dirs):
                    stats["pruned"] += 1
                    stats["actions"].append(f"prune filtered symlink ({pname}): {dst}")
                    if not dry_run:
                        dst.unlink()
                continue
            if not dst.exists() and not dst.is_symlink():
                stats["source_to_harness"] += 1
                stats["actions"].append(f"symlink {dst} -> {src}")
                if not dry_run:
                    os.symlink(src, dst)

    return stats


# --- Non-destructive canonical MCP sync ---

def strip_jsonc_comments(text: str) -> str:
    """Strip // and /* */ comments from JSONC while preserving strings."""
    out = []
    i = 0
    n = len(text)
    in_str = False
    escape = False
    while i < n:
        ch = text[i]
        if in_str:
            out.append(ch)
            if escape:
                escape = False
            elif ch == "\\":
                escape = True
            elif ch == '"':
                in_str = False
            i += 1
            continue
        if ch == '"':
            in_str = True
            out.append(ch)
            i += 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            i += 2
            while i < n and text[i] != "\n":
                i += 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "*":
            i += 2
            while i + 1 < n and not (text[i] == "*" and text[i + 1] == "/"):
                i += 1
            i += 2
            continue
        out.append(ch)
        i += 1
    return re.sub(r",(\s*[}\]])", r"\1", "".join(out))


def load_canonical_mcp(paths: HearthPaths) -> dict | None:
    if not paths.mcp_file.exists():
        return None
    data = json.loads(paths.mcp_file.read_text(encoding="utf-8"))
    servers = data.get("mcpServers", {})
    if not isinstance(servers, dict):
        raise ValueError(f"{paths.mcp_file}: 'mcpServers' must be an object")
    return servers


def translate_opencode_env(value):
    if isinstance(value, str):
        return ENV_PLACEHOLDER_RE.sub(lambda m: f"{{env:{m.group(1)}}}", value)
    if isinstance(value, list):
        return [translate_opencode_env(v) for v in value]
    if isinstance(value, dict):
        return {k: translate_opencode_env(v) for k, v in value.items()}
    return value


def to_opencode_entry(spec: dict) -> dict:
    if "url" in spec:
        entry = {"type": "remote", "url": translate_opencode_env(spec["url"]), "enabled": True}
        if spec.get("headers"):
            entry["headers"] = translate_opencode_env(spec["headers"])
        return entry
    cmd = [spec["command"]] + list(spec.get("args", []))
    entry = {"type": "local", "command": translate_opencode_env(cmd), "enabled": True}
    if spec.get("env"):
        entry["environment"] = translate_opencode_env(spec["env"])
    return entry


def build_codex_mcp_block(servers: dict, existing_unmanaged: set[str]) -> tuple[str, list[str]]:
    warnings = []
    lines = [CODEX_MCP_START]
    for name, spec in sorted(servers.items()):
        if name in existing_unmanaged:
            warnings.append(f"codex: skipped '{name}' (already manually defined)")
            continue
        lines.append(f"[mcp_servers.{name}]")
        if "url" in spec:
            lines.append(f"url = {json.dumps(spec['url'])}")
        else:
            lines.append(f"command = {json.dumps(spec['command'])}")
            if spec.get("args"):
                args_str = ", ".join(json.dumps(str(a)) for a in spec["args"])
                lines.append(f"args = [{args_str}]")
        env = spec.get("env") or {}
        env_vars = []
        static_env = {}
        for k, v in env.items():
            m = ENV_PLACEHOLDER_RE.fullmatch(str(v))
            if m and m.group(1) == k:
                env_vars.append(k)
            elif m:
                warnings.append(f"codex: '{name}' env '{k}' -> '${{{m.group(1)}}}' cannot remap name in env_vars")
            else:
                static_env[k] = str(v)
        if env_vars:
            ev_str = ", ".join(json.dumps(e) for e in sorted(env_vars))
            lines.append(f"env_vars = [{ev_str}]")
        if static_env:
            lines.append(f"[mcp_servers.{name}.env]")
            for k, v in sorted(static_env.items()):
                lines.append(f"{k} = {json.dumps(v)}")
        lines.append("")
    lines.append(CODEX_MCP_END)
    if len(lines) == 2:
        return "", warnings
    return "\n".join(lines), warnings


def sync_json_mcp_target(
    target_name: str,
    path: Path,
    top_key: str,
    servers: dict,
    prev_managed: set[str],
    transform,
    dry_run: bool,
    is_jsonc: bool = False,
) -> tuple[bool, list[str]]:
    notes = []
    if not path.parent.exists():
        return False, notes

    raw = path.read_text(encoding="utf-8") if path.exists() else "{}"
    try:
        data = json.loads(strip_jsonc_comments(raw) if is_jsonc else raw) if raw.strip() else {}
    except Exception as exc:
        notes.append(f"{target_name}: skipped (parse error in {path}: {exc})")
        return False, notes

    existing = data.get(top_key)
    if existing is None:
        existing = {}
    if not isinstance(existing, dict):
        notes.append(f"{target_name}: skipped ('{top_key}' is not an object)")
        return False, notes

    updated = dict(existing)
    changed = False

    for old_name in prev_managed - set(servers.keys()):
        if old_name in updated:
            del updated[old_name]
            changed = True
            notes.append(f"{target_name}: remove managed MCP '{old_name}'")

    for name, spec in servers.items():
        if name in existing and name not in prev_managed:
            notes.append(f"{target_name}: kept manual MCP '{name}'")
            continue
        rendered = transform(spec)
        if updated.get(name) != rendered:
            updated[name] = rendered
            changed = True
            notes.append(f"{target_name}: sync MCP '{name}'")

    if changed and not dry_run:
        if path.exists():
            shutil.copy2(path, path.with_suffix(path.suffix + ".bak-skillhearth"))
        if updated:
            data[top_key] = updated
        elif top_key in data:
            del data[top_key]
        path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")

    return changed, notes


def sync_codex_mcp(paths: HearthPaths, servers: dict, prev_managed: set[str], dry_run: bool) -> tuple[bool, list[str]]:
    path = paths.codex_dir / "config.toml"
    notes = []
    if not path.parent.exists():
        return False, notes
    raw = path.read_text(encoding="utf-8") if path.exists() else ""

    block_re = re.compile(
        r"\n?" + re.escape(CODEX_MCP_START) + r".*?" + re.escape(CODEX_MCP_END) + r"\n?",
        re.DOTALL,
    )
    base_raw = block_re.sub("\n", raw).rstrip()

    try:
        parsed_base = tomllib.loads(base_raw) if base_raw.strip() else {}
    except Exception as exc:
        notes.append(f"codex: skipped (TOML parse error: {exc})")
        return False, notes

    manual_servers = set((parsed_base.get("mcp_servers") or {}).keys()) - prev_managed
    block, warnings = build_codex_mcp_block(servers, manual_servers)
    notes.extend(warnings)

    new_raw = f"{base_raw}\n\n{block}\n" if block else (f"{base_raw}\n" if base_raw else "")
    if new_raw == raw:
        return False, notes

    try:
        tomllib.loads(new_raw)
    except Exception as exc:
        notes.append(f"codex: aborted (generated TOML invalid: {exc})")
        return False, notes

    notes.append(f"codex: update managed MCP block ({len(servers)} canonical)")
    if not dry_run:
        if path.exists():
            shutil.copy2(path, path.with_suffix(".toml.bak-skillhearth"))
        path.write_text(new_raw, encoding="utf-8")
    return True, notes


def sync_mcp(paths: HearthPaths, dry_run: bool) -> dict:
    servers = load_canonical_mcp(paths)
    if servers is None:
        return {"enabled": False, "updated": [], "notes": []}

    state = load_state(paths)
    prev_managed = set(state.get("managed_mcp", []))
    updated = []
    notes = []

    if not servers and not prev_managed:
        return {"enabled": True, "updated": [], "notes": []}

    if paths.claude_dir.exists():
        ch, n = sync_json_mcp_target(
            "claude", paths.claude_json, "mcpServers", servers, prev_managed, lambda s: s, dry_run
        )
        notes.extend(n)
        if ch:
            updated.append("claude")

    if (paths.gemini_dir / "config").exists():
        ch, n = sync_json_mcp_target(
            "gemini",
            paths.gemini_dir / "config" / "mcp_config.json",
            "mcpServers",
            servers,
            prev_managed,
            lambda s: s,
            dry_run,
        )
        notes.extend(n)
        if ch:
            updated.append("gemini")

    if paths.opencode_config_dir.exists():
        oc_file = (
            paths.opencode_config_dir / "opencode.jsonc"
            if (paths.opencode_config_dir / "opencode.jsonc").exists()
            else paths.opencode_config_dir / "opencode.json"
        )
        ch, n = sync_json_mcp_target(
            "opencode",
            oc_file,
            "mcp",
            servers,
            prev_managed,
            to_opencode_entry,
            dry_run,
            is_jsonc=(oc_file.suffix == ".jsonc"),
        )
        notes.extend(n)
        if ch:
            updated.append("opencode")

    if paths.codex_dir.exists():
        ch, n = sync_codex_mcp(paths, servers, prev_managed, dry_run)
        notes.extend(n)
        if ch:
            updated.append("codex")

    state["managed_mcp"] = sorted(servers.keys())
    save_state(paths, state, dry_run)
    return {"enabled": True, "updated": updated, "notes": notes}


def sync_hermes_memory(paths: HearthPaths, dry_run: bool) -> bool:
    """When ~/.skillhearth is canonical and ~/.hermes exists separately, sync SOUL/USER/MEMORY to Hermes."""
    if paths.is_hermes_source or not paths.hermes_dir.exists():
        return False
    pairs = [
        (paths.soul_md, paths.hermes_dir / "SOUL.md"),
        (paths.user_md, paths.hermes_dir / "memories" / "USER.md"),
        (paths.memory_md, paths.hermes_dir / "memories" / "MEMORY.md"),
    ]
    changed = False
    for src, dst in pairs:
        if not src.exists():
            continue
        if dst.is_symlink():
            try:
                if dst.resolve() == src.resolve():
                    continue
            except Exception:
                pass
        if not dst.exists() and not dst.is_symlink():
            changed = True
            if not dry_run:
                dst.parent.mkdir(parents=True, exist_ok=True)
                os.symlink(src, dst)
        elif dst.exists():
            src_txt = src.read_text(encoding="utf-8")
            dst_txt = dst.read_text(encoding="utf-8")
            if src_txt != dst_txt:
                changed = True
                if not dry_run:
                    dst.write_text(src_txt, encoding="utf-8")
    return changed


def run_sync(paths: HearthPaths, dry_run: bool = False) -> dict:
    updated_rules = []
    for name, root, path, label in paths.sync_rule_targets():
        if not root.exists():
            continue
        block = build_sync_block(paths, label)
        if sync_rule_file(path, block, dry_run=dry_run):
            updated_rules.append(name)

    if sync_hermes_memory(paths, dry_run=dry_run):
        updated_rules.append("hermes")

    skill_stats = sync_skills(paths, dry_run=dry_run)
    mcp_stats = sync_mcp(paths, dry_run=dry_run)
    return {"rules_updated": updated_rules, "skills": skill_stats, "mcp": mcp_stats}
