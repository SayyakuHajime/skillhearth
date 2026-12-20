"""Unified CLI for SkillHearth."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from . import __version__
from .audit import audit_skills, collect_skills_inventory, estimate_skill_budget
from .config import HearthPaths
from .sessions import SOURCES, list_recent, load_session, render_handoff_markdown, search_sessions
from .sync import (
    active_skill_dirs,
    build_sync_block,
    compute_updated_rule_text,
    load_canonical_mcp,
    load_skill_filters,
    run_sync,
    sync_mcp,
    sync_skills,
)
from .systemd import install_systemd_units


def cmd_status(paths: HearthPaths) -> None:
    print("=== Harness Detection ===")
    harnesses = {
        "source": paths.source_dir,
        "hermes": paths.hermes_dir,
        "t3": paths.t3_dir,
        "claude": paths.claude_dir,
        "gemini": paths.gemini_dir,
        "codex": paths.codex_dir,
        "opencode": paths.opencode_config_dir,
    }
    for name, path in harnesses.items():
        suffix = " (canonical source)" if name == "hermes" and paths.is_hermes_source else ""
        print(f"  {name:10s}: {'present' if path.exists() else 'missing'} ({path}){suffix}")

    print("\n=== Rules Sync ===")
    if paths.claude_md.exists():
        txt = paths.claude_md.read_text(encoding="utf-8")
        expected = [f"@{paths.soul_md}", f"@{paths.user_md}", f"@{paths.memory_md}"]
        missing_imports = [imp for imp in expected if imp not in txt]
        st = "live-@linked" if not missing_imports else f"custom (missing: {', '.join(missing_imports)})"
        print(f"  {'claude':10s}: {st} ({paths.claude_md})")
    else:
        print(f"  {'claude':10s}: missing ({paths.claude_md})")

    for name, root, path, label in paths.sync_rule_targets():
        if not root.exists():
            print(f"  {name:10s}: harness not installed")
            continue
        block = build_sync_block(paths, label)
        current = path.read_text(encoding="utf-8") if path.exists() else ""
        updated = compute_updated_rule_text(current, block)
        st = "in-sync" if updated == current else ("missing" if not path.exists() else "drifted")
        print(f"  {name:10s}: {st} ({path})")

    if not paths.is_hermes_source and paths.hermes_dir.exists():
        from .sync import sync_hermes_memory
        hst = "drifted" if sync_hermes_memory(paths, dry_run=True) else "in-sync"
        print(f"  {'hermes':10s}: {hst} ({paths.hermes_dir})")

    print("\n=== Skills Symlinks ===")
    skill_preview = sync_skills(paths, dry_run=True)
    source_count = (
        sum(
            1
            for p in paths.skills_dir.rglob("SKILL.md")
            if ".archive" not in p.parts and "t3-shared" not in p.parts
        )
        if paths.skills_dir.exists()
        else 0
    )
    print(f"  source active skills : {source_count}")
    for name, sdir in active_skill_dirs(paths).items():
        cnt = sum(1 for x in sdir.iterdir() if not x.name.startswith(".")) if sdir.exists() else 0
        print(f"  {name:10s} skills    : {cnt} ({sdir})")
    print(
        f"  pending actions      : source_to_harness={skill_preview['source_to_harness']}, "
        f"harness_to_source={skill_preview['harness_to_source']}, pruned={skill_preview['pruned']}, "
        f"filtered={skill_preview['filtered']}"
    )

    items, dups = collect_skills_inventory(paths)
    budget = estimate_skill_budget(items)
    print("\n=== Skill Context Budget ===")
    print(f"  listing overhead     : ~{budget['est_tokens']:,} tokens across {budget['count']} skills")
    print(f"  duplicate skill dirs : {len(dups)}" + (f" ({', '.join(k for k, _ in dups[:5])})" if dups else ""))
    print(f"  missing description  : {len(budget['missing_desc'])}")
    print(f"  oversized (>220ch)   : {len(budget['oversized'])}")
    for it in budget["oversized"][:5]:
        print(f"    - {it['dir_name']} ({len(it['desc'])} chars)")

    print(f"\n=== Per-Harness Filters ({paths.filters_file}) ===")
    if not paths.filters_file.exists():
        print("  status: not configured (run `skillhearth init-filters` to exclude skills per harness)")
    else:
        flt = load_skill_filters(paths)
        for mode in ("exclude", "include_only"):
            for h, pats in sorted(flt[mode].items()):
                if pats:
                    print(f"  {mode:12s} {h:9s}: {', '.join(pats)}")

    print(f"\n=== Canonical MCP ({paths.mcp_file}) ===")
    if not paths.mcp_file.exists():
        print("  status: not initialized (run `skillhearth init-mcp` to create canonical mcp.json)")
    else:
        servers = load_canonical_mcp(paths) or {}
        mcp_preview = sync_mcp(paths, dry_run=True)
        print(f"  canonical servers: {len(servers)} ({', '.join(sorted(servers.keys())) or 'none'})")
        print(f"  pending updates  : {', '.join(mcp_preview['updated']) or 'none'}")
        for note in mcp_preview["notes"]:
            print(f"    - {note}")


def cmd_audit(paths: HearthPaths, as_json: bool) -> None:
    findings = audit_skills(paths)
    items, dups = collect_skills_inventory(paths)
    budget = estimate_skill_budget(items)
    high_cnt = sum(1 for f in findings if f["severity"] == "HIGH")
    med_cnt = sum(1 for f in findings if f["severity"] == "MEDIUM")

    if as_json:
        print(
            json.dumps(
                {
                    "skills_scanned": len(items),
                    "est_listing_tokens": budget["est_tokens"],
                    "duplicates": [k for k, _ in dups],
                    "high": high_cnt,
                    "medium": med_cnt,
                    "findings": findings,
                },
                indent=2,
            )
        )
    else:
        print(
            f"Audited {len(items)} skills (~{budget['est_tokens']:,} listing tokens): "
            f"HIGH={high_cnt}, MEDIUM={med_cnt}, duplicates={len(dups)}"
        )
        for f in findings:
            print(f"  [{f['severity']}] {f['rule']} | {f['skill']} ({f['file']}:{f['line']})")
            print(f"         {f['snippet']}")
        if dups:
            print("  [INFO] Duplicate skill directory names:")
            for name, dpaths in dups:
                print(f"         {name}: {', '.join(str(p) for p in dpaths)}")
    if high_cnt > 0:
        sys.exit(2)


def cmd_sync(paths: HearthPaths, dry_run: bool) -> None:
    res = run_sync(paths, dry_run=dry_run)
    prefix = "[dry-run] " if dry_run else ""
    sk = res["skills"]
    print(
        f"{prefix}skillhearth sync complete: rules_updated={res['rules_updated'] or 'none'}, "
        f"source_to_harness={sk['source_to_harness']}, "
        f"harness_to_source={sk['harness_to_source']}, "
        f"pruned={sk['pruned']}, filtered={sk['filtered']}, "
        f"mcp_updated={res['mcp']['updated'] or 'none'}"
    )
    if dry_run:
        for act in sk["actions"][:25]:
            print(f"  [skill] {act}")
        if len(sk["actions"]) > 25:
            print(f"  [skill] ... and {len(sk['actions']) - 25} more")
        for note in res["mcp"]["notes"]:
            print(f"  [mcp]   {note}")


def cmd_init_file(path: Path, payload: dict, hint: str) -> None:
    if path.exists():
        print(f"Already exists: {path}")
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    print(f"Created {path} ({hint}).")


def cmd_init_hearth(base_paths: HearthPaths, target_dir: Path | None, from_hermes: bool) -> None:
    import shutil

    target = (target_dir or (base_paths.home / ".skillhearth")).expanduser()
    env = {"SKILLHEARTH_HOME": str(target), "HERMES_HOME": str(base_paths.hermes_dir)}
    paths = HearthPaths.from_env(home=base_paths.home, env=env)

    created: list[str] = []
    seeded: list[str] = []

    for d in (paths.source_dir, paths.source_dir / "memories", paths.skills_dir):
        if not d.exists():
            d.mkdir(parents=True, exist_ok=True)
            created.append(str(d))

    seed_map = [
        (paths.soul_md, base_paths.hermes_dir / "SOUL.md", "# Communication & Working Style\n\nBe direct, concise, and evidence-grounded.\n"),
        (paths.user_md, base_paths.hermes_dir / "memories" / "USER.md", "- Add durable user preferences here.\n"),
        (paths.memory_md, base_paths.hermes_dir / "memories" / "MEMORY.md", "- Add standing technical facts and environment notes here.\n"),
    ]
    for dst, hermes_src, default_text in seed_map:
        if dst.exists():
            continue
        if from_hermes and hermes_src.exists():
            shutil.copy2(hermes_src, dst)
            seeded.append(dst.name)
        else:
            dst.write_text(default_text, encoding="utf-8")
            created.append(str(dst))

    json_defaults = [
        (paths.mcp_file, base_paths.hermes_dir / "mcp.json", {"mcpServers": {}}),
        (
            paths.filters_file,
            base_paths.hermes_dir / "sync-filters.json",
            {"exclude": {"codex": [], "opencode": [], "claude": [], "gemini": [], "hermes": []}, "include_only": {}},
        ),
        (
            paths.config_file,
            base_paths.hermes_dir / "skillhearth.json",
            {"shared_folders": ["`~/projects`: code workspaces"], "extra_rules": []},
        ),
    ]
    for dst, hermes_src, default_obj in json_defaults:
        if dst.exists():
            continue
        if from_hermes and hermes_src.exists():
            shutil.copy2(hermes_src, dst)
            seeded.append(dst.name)
        else:
            dst.write_text(json.dumps(default_obj, indent=2) + "\n", encoding="utf-8")
            created.append(str(dst))

    print(f"Initialized SkillHearth home at {paths.source_dir}")
    if seeded:
        print(f"  seeded from {base_paths.hermes_dir}: {', '.join(seeded)}")
    if created:
        print(f"  created {len(created)} item(s)")
    if not created and not seeded:
        print("  already initialized (no files overwritten)")


def main(argv: list[str] | None = None) -> None:
    paths = HearthPaths.from_env()
    p = argparse.ArgumentParser(
        prog="skillhearth",
        description="One home for your AI coding harnesses: live sync, audits, and read-only session bridge.",
    )
    p.add_argument("--version", action="version", version=f"skillhearth {__version__}")
    p.add_argument("--dry-run", action="store_true", help="Preview sync changes without writing")
    sub = p.add_subparsers(dest="cmd")

    p_sync = sub.add_parser("sync", help="Sync rules, skills, and MCP across detected harnesses")
    p_sync.add_argument("--dry-run", action="store_true", help="Preview changes without writing")

    sub.add_parser("status", help="Show read-only sync status, skill context budget, and filters")

    p_aud = sub.add_parser("audit", help="Scan active SKILL.md files for security issues & duplicates")
    p_aud.add_argument("--json", action="store_true", help="Output audit results as JSON")

    p_init = sub.add_parser("init", help="Initialize a canonical ~/.skillhearth home directory")
    p_init.add_argument("--dir", default=None, help="Target directory (defaults to ~/.skillhearth)")
    p_init.add_argument("--from-hermes", action="store_true", help="Copy existing SOUL/USER/MEMORY/MCP files from ~/.hermes")

    sub.add_parser("init-mcp", help="Create starter canonical mcp.json")
    sub.add_parser("init-filters", help="Create starter per-harness sync-filters.json")
    sub.add_parser("init-config", help="Create starter config.json for shared folders & extra rules")

    p_sysd = sub.add_parser("install-systemd", help="Install Linux systemd --user watcher units")
    p_sysd.add_argument("--dry-run", action="store_true", help="Print unit files without installing")

    p_sess = sub.add_parser("sessions", help="Read-only cross-harness session bridge")
    ssub = p_sess.add_subparsers(dest="scmd", required=True)

    p_rec = ssub.add_parser("recent", help="List recent sessions across harnesses")
    p_rec.add_argument("--limit", type=int, default=15)
    p_rec.add_argument("--source", choices=SOURCES, default="all")
    p_rec.add_argument("--project", default=None)

    p_srch = ssub.add_parser("search", help="Search titles and messages across harnesses")
    p_srch.add_argument("query")
    p_srch.add_argument("--limit", type=int, default=15)
    p_srch.add_argument("--source", choices=SOURCES, default="all")

    p_rd = ssub.add_parser("read", help="Read transcript of a session by ID or prefix")
    p_rd.add_argument("id")
    p_rd.add_argument("--source", choices=SOURCES, default="all")
    p_rd.add_argument("--tail", type=int, default=20)
    p_rd.add_argument("--max-chars", type=int, default=4000)

    p_exp = ssub.add_parser("export", help="Export a compact, token-efficient markdown handoff brief")
    p_exp.add_argument("id")
    p_exp.add_argument("--source", choices=SOURCES, default="all")
    p_exp.add_argument("--tail", type=int, default=12)
    p_exp.add_argument("--max-chars", type=int, default=1500)
    p_exp.add_argument("--out", default=None)

    args = p.parse_args(argv)

    if args.cmd == "status":
        cmd_status(paths)
    elif args.cmd == "init":
        cmd_init_hearth(paths, Path(args.dir) if args.dir else None, from_hermes=bool(args.from_hermes))
    elif args.cmd == "audit":
        cmd_audit(paths, as_json=bool(args.json))
    elif args.cmd == "init-mcp":
        cmd_init_file(paths.mcp_file, {"mcpServers": {}}, "add servers under 'mcpServers'; use ${ENV_VAR} for secrets")
    elif args.cmd == "init-filters":
        cmd_init_file(
            paths.filters_file,
            {"exclude": {"codex": [], "opencode": [], "claude": [], "gemini": []}, "include_only": {}},
            "supports exact names, globs like 'resume-*', or 'category:<folder>'",
        )
    elif args.cmd == "init-config":
        cmd_init_file(
            paths.config_file,
            {"shared_folders": ["`~/projects`: code workspaces"], "extra_rules": []},
            "customize shared folders and extra standing rules",
        )
    elif args.cmd == "install-systemd":
        res = install_systemd_units(paths, dry_run=bool(args.dry_run))
        if args.dry_run:
            print(f"# {res['path_file']}\n{res['path_unit']}\n# {res['service_file']}\n{res['service_unit']}")
        else:
            print(f"Installed and enabled {res['path_file']} + {res['service_file']}")
    elif args.cmd == "sessions":
        if args.scmd == "recent":
            for it in list_recent(paths, args.limit, args.source, args.project):
                print(f"[{it['ts']}] [{it['harness']}] {it['id']} | {it['title']} | {it['project']}")
        elif args.scmd == "search":
            res = search_sessions(paths, args.query, args.limit, args.source)
            if not res:
                print("No matching sessions found.")
            else:
                for it in res:
                    print(f"[{it['ts']}] [{it['harness']}] {it['id']} | {it['title']} | {it['project']}")
        elif args.scmd == "read":
            sess = load_session(paths, args.id, args.source)
            if not sess:
                print(f"Session not found: {args.id}", file=sys.stderr)
                sys.exit(1)
            print(f"# [{sess['harness']}] {sess['title']}\nID: {sess['id']}\nProject: {sess['project']}\nUpdated: {sess['updated']}\n")
            turns = sess["turns"][-args.tail :] if args.tail else sess["turns"]
            for t in turns:
                print(f"## {t['role'].upper()} ({t['ts']})")
                if t.get("tools"):
                    print(f"_Tools used: {', '.join(dict.fromkeys(t['tools']))}_")
                if t["text"]:
                    print(t["text"][: args.max_chars])
                print()
        elif args.scmd == "export":
            sess = load_session(paths, args.id, args.source)
            if not sess:
                print(f"Session not found: {args.id}", file=sys.stderr)
                sys.exit(1)
            out = render_handoff_markdown(sess, tail=args.tail, max_chars=args.max_chars)
            if args.out:
                out_path = Path(args.out).expanduser()
                out_path.parent.mkdir(parents=True, exist_ok=True)
                out_path.write_text(out, encoding="utf-8")
                print(f"Exported handoff brief ({len(out)} chars) to {out_path}")
            else:
                print(out, end="")
    else:
        cmd_sync(paths, dry_run=bool(args.dry_run))
