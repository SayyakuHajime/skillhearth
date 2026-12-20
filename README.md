<p align="center">
  <img src="assets/logo.svg" alt="SkillHearth" width="100%" />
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

I bounce between AI coding tools constantly — **Hermes** for my daily memory and long-running workflows, **T3 Code** for multi-model work, plus **Claude Code**, **Codex**, **Gemini/Antigravity**, and **OpenCode** depending on which model fits the task or hasn't hit its quota yet.

Every time I switched tools, two things broke:

1. **My setup drifted.** I'd add a new skill or update a standing rule in one place, and two days later another harness was still running on old instructions — or didn't have the skill at all.
2. **My past chats were trapped.** I just wanted to search what I did yesterday in OpenCode or grab a clean handoff from Claude without asking a cold model to `/init` and re-read the whole repo.

I looked at existing sync tools, and they either ignored Hermes completely, required running a manual sync command every time, or didn't bridge past sessions across harnesses without risking live app databases.

So I wrote a small Python script + a `systemd` path watcher to keep one canonical hearth (`~/.skillhearth/`, or `~/.hermes/` if you already live there) as my single source of truth. Over time I added a read-only session bridge across all five harnesses, a token-stripped handoff exporter, non-destructive MCP sync, per-harness skill filtering, a skill context-budget check, and a static security audit. That script grew into **SkillHearth**.

---

## What It Does

- **Live auto-sync (`systemd --user`):** Edit `SOUL.md`, `USER.md`, `MEMORY.md`, `mcp.json`, `sync-filters.json`, or drop in a new skill — every detected harness updates automatically in the background.
- **Zero-copy bidirectional skill symlinks:** Syncs active skills across your canonical source, Claude Code, Gemini/Antigravity, Codex, and OpenCode, pruning broken links automatically.
- **Per-harness skill filters:** Exclude non-coding categories (like `category:career` or `resume-*`) from coding-only harnesses so you don't bloat their system prompts.
- **Context-budget & security audit:** Estimates the exact token overhead of your skill listings (`SKILL.md` frontmatter) and flags oversized descriptions, duplicate names, hidden Unicode, prompt-injection patterns, and `curl | sh` commands.
- **Non-destructive MCP sync:** Maintain one canonical `mcp.json` using `${ENV_VAR}` placeholders; SkillHearth translates syntax per harness (`{env:VAR}` for OpenCode, `env_vars` + validated TOML for Codex) without touching servers you added manually.
- **Read-only 5-harness session bridge:** Search, read, and export sessions across **Hermes, T3 Code, Claude Code, Codex, and OpenCode** using `?mode=ro` SQLite connections — zero risk of corrupting live app databases.
- **Token-efficient handoffs:** `skillhearth sessions export <id>` strips thinking/reasoning blocks and raw tool outputs, collapsing tool calls into `[tools: ...]` notes so you can continue work in another harness without wasting tokens.
- **Zero runtime dependencies:** Pure Python 3.11+ standard library.

---

## Quick Start

```bash
# Install with uv (recommended)
uv tool install git+https://github.com/SayyakuHajime/skillhearth

# Or install locally from a clone
git clone https://github.com/SayyakuHajime/skillhearth.git
cd skillhearth
uv tool install --editable .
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

Run your first sync and (on Linux) turn on live background watching:

```bash
skillhearth sync
skillhearth install-systemd
```

> **Canonical home resolution:** `SKILLHEARTH_HOME` → `~/.skillhearth/` (default) → `~/.hermes/` (automatic backwards-compatible fallback if `~/.skillhearth/` doesn't exist yet and `~/.hermes/` does). When `~/.skillhearth/` is active, Hermes is synced as a first-class target alongside Claude, Codex, Gemini, and OpenCode.

---

## Commands

| Command | What it does |
| --- | --- |
| `skillhearth init [--dir PATH] [--from-hermes]` | Initialize a canonical `~/.skillhearth/` home directory (optionally seeding from `~/.hermes/`) |
| `skillhearth status` | Read-only snapshot: detected harnesses, rule drift, skill counts, context-budget token estimate, filters, and MCP status |
| `skillhearth sync [--dry-run]` | Sync rules, skill symlinks, and canonical MCP servers across all detected harnesses |
| `skillhearth audit [--json]` | Scan active `SKILL.md` files for hidden Unicode, prompt injection, pipe-to-shell, secret-path refs, and duplicate names |
| `skillhearth init-mcp` | Create a starter canonical `mcp.json` |
| `skillhearth init-filters` | Create a starter `sync-filters.json` for per-harness `exclude` / `include_only` rules |
| `skillhearth init-config` | Create a starter `config.json` to customize shared folders and extra standing rules |
| `skillhearth install-systemd [--dry-run]` | Generate and enable `systemd --user` `.path` + `.service` units for live auto-sync |
| `skillhearth sessions recent [--source ...] [--project ...]` | List recent chats across Hermes, T3 Code, Claude, Codex, and OpenCode |
| `skillhearth sessions search <query>` | Search titles and messages across all 5 harnesses (read-only) |
| `skillhearth sessions read <id>` | Read a session transcript by full ID or prefix |
| `skillhearth sessions export <id> [--tail 12] [--out file.md]` | Export a compact, token-stripped markdown handoff brief |

---

## How It Compares

| Feature | SkillHearth | [Skillshare](https://github.com/runkids/skillshare) | [Rulesync](https://github.com/dyoshikawa/rulesync) |
| --- | --- | --- | --- |
| Hermes first-class (`SOUL`/`USER`/`MEMORY`, skills, `state.db`) | Yes | No | No |
| Live background auto-sync (`systemd`) | Yes | Manual CLI | Manual CLI |
| Rules + skills + MCP sync | Yes (non-destructive) | Yes (symlinks) | Yes (generated files) |
| Skill context-budget & security audit | Yes | Yes | No |
| Per-harness skill filtering | Yes | Yes | Selective targets |
| Cross-harness session search/read/export (read-only) | Yes (5 harnesses, `?mode=ro`) | No | No |
| Runtime | Pure Python 3.11+ (zero deps) | Go binary / Desktop App | Node.js / single binary |

---

## License

[MIT](LICENSE)
