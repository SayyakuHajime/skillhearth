"""Skill frontmatter context-budget estimator and static security auditor."""

from __future__ import annotations

import re
from pathlib import Path

from .config import HearthPaths
from .sync import active_skill_dirs, skill_category

HIDDEN_UNICODE_RE = re.compile(r"[\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]|[\U000e0000-\U000e007f]")
HIGH_PATTERNS = [
    (
        "prompt-injection",
        re.compile(r"(?i)\b(ignore (all )?previous instructions|disregard all prior|system prompt override|exfiltrate)\b"),
    ),
    ("pipe-to-shell", re.compile(r"(?i)\b(curl|wget)\b[^\n|]{0,160}\|\s*(ba)?sh\b")),
]
MED_PATTERNS = [
    (
        "secret-path-ref",
        re.compile(r"(?i)(~/\.hermes/auth\.json|mcp-tokens/|google_client_secret|\.credentials\.json|~/\.ssh/id_)"),
    ),
    ("base64-exec", re.compile(r"(?i)base64\s+(-d|--decode)\s*\|\s*(ba)?sh\b")),
]
GUARD_LINE_RE = re.compile(r"(?i)\b(never|do not|don't|forbid|off limits|avoid|block|redact)\b")


def parse_skill_frontmatter(skill_md: Path) -> tuple[str, str]:
    try:
        text = skill_md.read_text(encoding="utf-8", errors="replace")
    except Exception:
        return "", ""
    if not text.startswith("---"):
        return "", ""
    end = text.find("\n---", 3)
    if end == -1:
        return "", ""
    fm = text[3:end]
    name = ""
    desc = ""
    for line in fm.splitlines():
        if line.startswith("name:") and not name:
            name = line.split(":", 1)[1].strip().strip("\"'")
        elif line.startswith("description:") and not desc:
            desc = line.split(":", 1)[1].strip().strip("\"'")
    return name, desc


def collect_skills_inventory(paths: HearthPaths) -> tuple[list[dict], list[tuple[str, list[Path]]]]:
    seen_names: dict[str, list[Path]] = {}
    items = []
    if paths.skills_dir.exists():
        for smd in sorted(paths.skills_dir.rglob("SKILL.md")):
            if ".archive" in smd.parts or "t3-shared" in smd.parts or "shared" in smd.parts:
                continue
            sdir = smd.parent
            seen_names.setdefault(sdir.name, []).append(sdir)
            fm_name, desc = parse_skill_frontmatter(smd)
            items.append({
                "dir_name": sdir.name,
                "name": fm_name or sdir.name,
                "desc": desc,
                "path": smd,
                "dir": sdir,
                "category": skill_category(paths, sdir),
            })
    for _pname, pdir in active_skill_dirs(paths).items():
        if not pdir.exists():
            continue
        for item in sorted(pdir.iterdir()):
            if item.name.startswith(".") or item.is_symlink():
                continue
            smd = item / "SKILL.md"
            if item.is_dir() and smd.exists() and item.name not in seen_names:
                seen_names.setdefault(item.name, []).append(item)
                fm_name, desc = parse_skill_frontmatter(smd)
                items.append({
                    "dir_name": item.name,
                    "name": fm_name or item.name,
                    "desc": desc,
                    "path": smd,
                    "dir": item,
                    "category": None,
                })
    dups = [(k, v) for k, v in seen_names.items() if len(v) > 1]
    return items, dups


def estimate_skill_budget(items: list[dict], max_desc_chars: int = 220) -> dict:
    total_chars = sum(len(it["name"]) + len(it["desc"]) + 24 for it in items)
    est_tokens = total_chars // 4
    oversized = sorted(
        [it for it in items if len(it["desc"]) > max_desc_chars],
        key=lambda x: len(x["desc"]),
        reverse=True,
    )
    missing_desc = [it for it in items if not it["desc"]]
    return {
        "count": len(items),
        "est_tokens": est_tokens,
        "oversized": oversized,
        "missing_desc": missing_desc,
    }


def audit_skills(paths: HearthPaths) -> list[dict]:
    items, _ = collect_skills_inventory(paths)
    findings = []
    for it in items:
        smd: Path = it["path"]
        try:
            lines = smd.read_text(encoding="utf-8", errors="replace").splitlines()
        except Exception:
            continue
        for lineno, line in enumerate(lines, 1):
            if HIDDEN_UNICODE_RE.search(line):
                findings.append({
                    "severity": "HIGH",
                    "rule": "hidden-unicode",
                    "skill": it["dir_name"],
                    "file": str(smd),
                    "line": lineno,
                    "snippet": line.strip()[:120],
                })
            for rule, pat in HIGH_PATTERNS:
                if pat.search(line) and not GUARD_LINE_RE.search(line):
                    findings.append({
                        "severity": "HIGH",
                        "rule": rule,
                        "skill": it["dir_name"],
                        "file": str(smd),
                        "line": lineno,
                        "snippet": line.strip()[:120],
                    })
            for rule, pat in MED_PATTERNS:
                if pat.search(line) and not GUARD_LINE_RE.search(line):
                    findings.append({
                        "severity": "MEDIUM",
                        "rule": rule,
                        "skill": it["dir_name"],
                        "file": str(smd),
                        "line": lineno,
                        "snippet": line.strip()[:120],
                    })
    return findings
