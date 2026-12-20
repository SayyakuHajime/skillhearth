---
name: skillhearth
description: Sync AI agent skills, memory, and MCP across Hermes, T3 Code, Claude Code, Codex, Gemini, and OpenCode, audit skills, and search cross-harness sessions read-only.
---

# SkillHearth

Use the `skillhearth` CLI to keep one canonical home (`~/.skillhearth/`, or `~/.hermes/` fallback) synced across local AI coding harnesses, audit active skills, and search or export past sessions read-only.

## Prerequisites

If `skillhearth` is not on `PATH`, install it with:

```bash
cargo install skillhearth
```

## Core Workflows

### 1. Inspect Status (Read-Only)
Check detected harnesses, rule drift, skill counts, context-budget overhead, active filters, and MCP sync status:

```bash
skillhearth status
skillhearth status --json
```

### 2. Sync Rules, Skills, and MCP
Preview changes first, then apply:

```bash
skillhearth sync --dry-run
skillhearth sync
```

- Canonical files live in `~/.skillhearth/` (`SOUL.md`, `memories/USER.md`, `memories/MEMORY.md`, `skills/`, `mcp.json`, `sync-filters.json`, `config.json`).
- Always edit canonical files in `~/.skillhearth/` rather than editing generated harness copies (`AGENTS.md`, `GEMINI.md`, etc.).
- For continuous background sync, use `skillhearth watch`, `skillhearth install-systemd` (Linux), or `skillhearth install-launchd` (macOS).

### 3. Audit Skills & Context Budget
Scan active `SKILL.md` files for duplicate names, oversized descriptions, hidden Unicode, prompt-injection strings, or unsafe shell commands:

```bash
skillhearth audit
skillhearth audit --json
```

### 4. Read-Only Cross-Harness Session Bridge
Search, inspect, or hand off past chats across Hermes, T3 Code, Claude Code, Codex, and OpenCode without touching live databases (`?mode=ro`):

```bash
skillhearth sessions recent --limit 20
skillhearth sessions search "<query>"
skillhearth sessions read <session-id-or-prefix>
skillhearth sessions export <session-id-or-prefix> --tail 12
```

Use `sessions export` when handing off context from another harness — it strips reasoning blocks and raw tool output for token efficiency.
