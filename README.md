<p align="center">
  <img src="https://raw.githubusercontent.com/SayyakuHajime/skillhearth/main/assets/logo.svg" alt="SkillHearth — Cross-harness AI agent skills, memory, MCP sync, audit, and read-only session bridge" width="100%" />
</p>

<h1 align="center">SkillHearth</h1>

<p align="center">
  <strong>One canonical skill hearth for all your AI coding agents.</strong><br />
  Fast Rust CLI & MCP server to live-sync skills, memory (<code>SOUL.md</code> / <code>USER.md</code> / <code>MEMORY.md</code>), and MCP configs across Hermes, T3 Code, Claude Code, Codex, Gemini, and OpenCode — with security auditing, incremental FTS5 session search, and an isolated Monty Python PTC sandbox.
</p>

<p align="center">
  <a href="#why-i-built-this">Story</a> ·
  <a href="#what-it-does">What It Does</a> ·
  <a href="#quick-start">Quick Start</a> ·
  <a href="#commands">Commands</a> ·
  <a href="#how-it-compares">Comparison</a>
</p>

---

## Why I Built This

I bounce between AI coding tools constantly — **Hermes** for daily memory and long-running workflows, **T3 Code** for multi-model work, plus **Claude Code**, **Codex**, **Gemini/Antigravity**, and **OpenCode** depending on which model fits the task or hasn't hit its quota yet.

Every time I switched tools, two things broke:

1. **My setup drifted.** I'd add a new skill or update a standing rule in one place, and two days later another harness was still running on old instructions — or didn't have the skill at all.
2. **My past chats were trapped.** I just wanted to search what I did yesterday in OpenCode or grab a clean handoff from Claude without asking a cold model to `/init` and re-read the whole repo.

I looked at existing sync tools, and they either ignored Hermes completely, required running a manual sync command every time, or didn't bridge past sessions across harnesses without risking live app databases.

So I built **SkillHearth** — a single, fast **Rust** binary (~19 MB stripped, zero runtime dependencies) that acts as the living **heart** of your AI coding setup: one canonical **skill hearth** (`~/.skillhearth/`, or `~/.hermes/` if you already live there) synced across all your AI coding harnesses, with live watching, a skill context-budget & security audit, an incremental SQLite FTS5 cross-harness session bridge, and a native MCP stdio server with an isolated Monty Python PTC sandbox.

---

## What It Does

- **Live auto-sync everywhere:** Built-in cross-platform `skillhearth watch` daemon (`notify`), plus native Linux `systemd --user` and macOS `launchd` generators.
- **Zero-copy bidirectional skill symlinks:** Syncs active skills across your canonical hearth and every detected harness (including custom harnesses declared in `config.json`), pruning broken links automatically.
- **Per-harness skill filters:** Exclude non-coding categories (like `category:career` or `resume-*`) from coding-only harnesses so you don't bloat their system prompts.
- **Context-budget & parallel security audit:** Estimates the exact token overhead of your skill listings (`SKILL.md` frontmatter) and scans in parallel for oversized descriptions, duplicate names, hidden Unicode, prompt-injection patterns, and `curl | sh` commands.
- **Non-destructive MCP sync:** Maintain one canonical `mcp.json` using `${ENV_VAR}` placeholders; SkillHearth translates syntax per harness (`{env:VAR}` for OpenCode, `env_vars` + validated TOML for Codex) without touching servers you added manually.
- **Read-only 5-harness session bridge + FTS5 index:** Incremental SQLite FTS5 trigram search, secret-redacted read, and export across **Hermes, T3 Code, Claude Code, Codex, and OpenCode** using `?mode=ro` SQLite connections — zero risk of corrupting live app databases.
- **Native Rust MCP server & isolated Monty Python PTC sandbox:** `skillhearth mcp` exposes all session, audit, sync, and `sandbox_python` tools over JSON-RPC 2.0 stdio; `skillhearth sandbox` executes Python inside a deny-by-default subprocess worker armed with `monty-alloc` hard memory caps and a parent-side watchdog kill timer.
- **Token-efficient handoffs:** `skillhearth sessions export <id>` strips thinking/reasoning blocks and raw tool outputs, collapsing tool calls into `[tools: ...]` notes so you can continue work in another harness without wasting tokens.
- **Single Rust binary (~19 MB stripped):** Bundled SQLite FTS5 + Monty Python sandbox, zero runtime dependencies.

---

## Quick Start

```bash
# Install from crates.io
cargo install skillhearth

# Or download a prebuilt binary from GitHub Releases
# https://github.com/SayyakuHajime/skillhearth/releases

# Or build locally from source
git clone https://github.com/SayyakuHajime/skillhearth.git
cd skillhearth
cargo install --path .
```

### Install as an Agent Skill / Plugin

Let your AI harnesses discover and use `skillhearth` automatically:

```bash
# Claude Code plugin marketplace
/plugin install skillhearth --marketplace SayyakuHajime/skillhearth

# skills.sh (Claude Code, Codex, Cursor, OpenCode, Gemini, etc.)
npx skills add SayyakuHajime/skillhearth

# Hermes Agent
hermes skills install SayyakuHajime/skillhearth
```

Initialize your canonical `~/.skillhearth/` home (or seed it from an existing `~/.hermes/`):

```bash
skillhearth init               # fresh ~/.skillhearth/
skillhearth init --from-hermes # copy SOUL/USER/MEMORY/MCP from ~/.hermes/
```

Check what SkillHearth detects on your machine (read-only):

```bash
skillhearth status
skillhearth sync --dry-run
```

Run your first sync and turn on live watching:

```bash
skillhearth sync
skillhearth watch              # cross-platform foreground watcher
skillhearth install-systemd    # Linux systemd --user path watcher
skillhearth install-launchd    # macOS LaunchAgent watcher
```

> **Canonical home resolution:** `SKILLHEARTH_HOME` → `~/.skillhearth/` (default) → `~/.hermes/` (automatic backwards-compatible fallback if `~/.skillhearth/` doesn't exist yet and `~/.hermes/` does). When `~/.skillhearth/` is active, Hermes is synced as a first-class target alongside Claude, Codex, Gemini, and OpenCode.

### Adding Custom Harnesses

Add any additional harness (Cursor, Windsurf, Pi, Aider, etc.) in `~/.skillhearth/config.json` without touching code:

```json
{
  "custom_harnesses": [
    {
      "name": "cursor",
      "root": "~/.cursor",
      "skills_dir": "~/.cursor/skills",
      "rules_file": "~/.cursor/RULES.md",
      "mcp_file": "~/.cursor/mcp.json",
      "mcp_key": "mcpServers"
    }
  ]
}
```

---

## Commands

| Command | What it does |
| --- | --- |
| `skillhearth init [--dir PATH] [--from-hermes]` | Initialize a canonical `~/.skillhearth/` home directory (optionally seeding from `~/.hermes/`) |
| `skillhearth status [--json]` | Read-only snapshot: detected harnesses, rule drift, skill counts, context-budget token estimate, filters, and MCP status |
| `skillhearth sync [--dry-run] [--json]` | Sync rules, skill symlinks, and canonical MCP servers across all detected + custom harnesses |
| `skillhearth watch [--debounce-ms 300] [--dry-run]` | Cross-platform live file watcher daemon |
| `skillhearth audit [--json]` | Parallel scan of active `SKILL.md` files for hidden Unicode, prompt injection, pipe-to-shell, secret-path refs, and duplicate names |
| `skillhearth init-mcp` | Create a starter canonical `mcp.json` |
| `skillhearth init-filters` | Create a starter `sync-filters.json` for per-harness `exclude` / `include_only` rules |
| `skillhearth init-config` | Create a starter `config.json` for shared folders, extra rules, and custom harnesses |
| `skillhearth install-systemd [--dry-run]` | Generate and enable Linux `systemd --user` `.path` + `.service` units |
| `skillhearth install-launchd [--dry-run]` | Generate and load a macOS `LaunchAgent` watcher plist |
| `skillhearth sessions recent [--source ...] [--project ...] [--json]` | List recent chats across Hermes, T3 Code, Claude, Codex, and OpenCode |
| `skillhearth sessions search <query> [--source ...] [--json]` | Search titles and messages across all 5 harnesses (incremental SQLite FTS5 trigram index, read-only on live DBs) |
| `skillhearth sessions reindex` | Force-rebuild the local incremental SQLite FTS5 session search index |
| `skillhearth sessions read <id> [--no-redact]` | Read a session transcript by full ID or prefix (secret-redacted by default) |
| `skillhearth sessions export <id> [--tail 12] [--out file.md]` | Export a compact, token-stripped markdown handoff brief |
| `skillhearth mcp` | Run SkillHearth's native Rust MCP JSON-RPC 2.0 server over stdio (sessions, audit, sync, and isolated Monty Python PTC sandbox) |
| `skillhearth sandbox [code] [--inputs JSON] [--timeout-ms 5000] [--max-memory-mb 64] [--max-calls 32] [--json]` | Run Python in a subprocess-isolated Rust Monty sandbox (`monty-alloc` hard memory cap + read-only SkillHearth PTC tools) |

---

## How It Compares

| Feature | SkillHearth | [Skillshare](https://github.com/runkids/skillshare) | [Rulesync](https://github.com/dyoshikawa/rulesync) |
| --- | --- | --- | --- |
| Hermes first-class (`SOUL`/`USER`/`MEMORY`, skills, `state.db`) | Yes | No | No |
| Live background auto-sync (`watch` / `systemd` / `launchd`) | Yes | Manual CLI | Manual CLI |
| Rules + skills + MCP sync (+ custom harnesses via JSON) | Yes (non-destructive) | Yes (symlinks) | Yes (generated files) |
| Skill context-budget & security audit | Yes | Yes | No |
| Per-harness skill filtering | Yes | Yes | Selective targets |
| Cross-harness session search/read/export (read-only) | Yes (5 harnesses, `?mode=ro`) | No | No |
| Runtime | Single Rust binary (~19 MB stripped) | Go binary / Desktop App | Node.js / single binary |

---

## License

[MIT](LICENSE)
