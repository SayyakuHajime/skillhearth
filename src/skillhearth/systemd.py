"""Generate and optionally install Linux systemd --user path/service units for live sync."""

from __future__ import annotations

import shutil
import subprocess
from pathlib import Path

from .config import HearthPaths


def render_units(paths: HearthPaths, exec_bin: str) -> tuple[str, str]:
    path_lines = [
        "[Unit]",
        "Description=Watch SkillHearth canonical memory, MCP, filters, and skill directories for live sync",
        "",
        "[Path]",
        f"PathModified={paths.soul_md}",
        f"PathModified={paths.user_md}",
        f"PathModified={paths.memory_md}",
        f"PathModified={paths.mcp_file}",
        f"PathModified={paths.filters_file}",
        f"PathModified={paths.config_file}",
        f"PathChanged={paths.skills_dir}",
    ]
    for _name, (root, sdir) in paths.provider_skill_dirs().items():
        if root.exists():
            path_lines.append(f"PathChanged={sdir}")
    path_lines.extend([
        "Unit=skillhearth.service",
        "",
        "[Install]",
        "WantedBy=default.target",
        "",
    ])

    service_unit = (
        "[Unit]\n"
        "Description=Sync rules, skills, and MCP servers via SkillHearth\n\n"
        "[Service]\n"
        "Type=oneshot\n"
        f"ExecStart={exec_bin} sync\n"
    )
    return "\n".join(path_lines), service_unit


def install_systemd_units(paths: HearthPaths, dry_run: bool = False) -> dict:
    exec_bin = shutil.which("skillhearth") or "skillhearth"
    path_unit, service_unit = render_units(paths, exec_bin)
    systemd_dir = paths.home / ".config" / "systemd" / "user"
    path_file = systemd_dir / "skillhearth.path"
    service_file = systemd_dir / "skillhearth.service"

    if not dry_run:
        systemd_dir.mkdir(parents=True, exist_ok=True)
        path_file.write_text(path_unit, encoding="utf-8")
        service_file.write_text(service_unit, encoding="utf-8")
        subprocess.run(["systemctl", "--user", "daemon-reload"], check=False)
        subprocess.run(["systemctl", "--user", "enable", "--now", "skillhearth.path"], check=False)

    return {
        "path_file": str(path_file),
        "service_file": str(service_file),
        "path_unit": path_unit,
        "service_unit": service_unit,
    }
