//! # SkillHearth
//!
//! One canonical home (`~/.skillhearth/`) for AI coding agent skills, memory
//! (`SOUL.md`, `USER.md`, `MEMORY.md`), MCP servers, security auditing, cross-harness
//! session search, and a subprocess-isolated Python Programmatic Tool Calling (PTC) sandbox.
//!
//! Supported harnesses out of the box: **Hermes**, **T3 Code**, **Claude Code**, **Codex**,
//! **Gemini / Antigravity**, and **OpenCode** (plus arbitrary custom harnesses via `config.json`).
//!
//! ## Architecture & Module Guide
//!
//! ### Sync, Configuration & Live Watchers
//! - [`config`] — Canonical hearth and per-harness path resolution (`SKILLHEARTH_HOME`, `~/.skillhearth/`, `~/.hermes/`).
//! - [`sync`] — Non-destructive rule blocks, bidirectional skill symlinks, per-harness filters, and canonical MCP translation.
//! - [`watch`] — Cross-platform native file watcher daemon built on `notify`.
//! - [`systemd`] — Linux `systemd --user` and macOS `launchd` background service generators.
//!
//! ### Cross-Harness Session Bridge & FTS5 Search
//! - [`sessions`] — Read-only (`?mode=ro`) session listing, searching, reading, secret redaction, and handoff export across 5 harnesses.
//! - [`fts`] — Local incremental SQLite FTS5 (`trigram`) search cache with WAL-aware freshness stamps.
//!
//! ### Security Auditing
//! - [`audit`] — Skill frontmatter token-budget estimator and static security scanner (prompt injection, hidden Unicode, pipe-to-shell, symlink escapes).
//!
//! ### MCP Server & Isolated Python PTC Sandbox
//! - [`mcp`] — Zero-bloat JSON-RPC 2.0 MCP server over stdio (`skillhearth mcp`) exposing 8 focused tools.
//! - [`sandbox`] — Subprocess-isolated, deny-by-default Rust Python sandbox powered by Pydantic Monty + `monty-alloc` hard memory caps.
//!
//! ### CLI
//! - [`cli`] — Unified `skillhearth` command-line entry point (`clap`).
//!
//! ## Quick Start (Library Usage)
//!
//! ```no_run
//! use skillhearth::{
//!     HearthPaths, SandboxOptions, audit_skills, run_python_sandbox, run_sync, search_sessions,
//! };
//!
//! let paths = HearthPaths::from_env();
//!
//! // 1. Dry-run cross-harness sync
//! let report = run_sync(&paths, true);
//! println!("pending skill links: {}", report.skills.source_to_harness);
//!
//! // 2. Static security audit across active skills
//! let findings = audit_skills(&paths);
//! println!("audit findings: {}", findings.len());
//!
//! // 3. Fast FTS5 cross-harness session search (read-only on live harness DBs)
//! let hits = search_sessions(&paths, "skillhearth", 10, "all");
//! println!("matching sessions: {}", hits.len());
//!
//! // 4. Execute Python inside the deny-by-default Rust Monty sandbox
//! //    (when embedding as a library, point `worker_bin` at the `skillhearth` binary
//! //    or set `SKILLHEARTH_WORKER_BIN`; the CLI/MCP binary wires isolation automatically)
//! let opts = SandboxOptions {
//!     worker_bin: Some(std::path::PathBuf::from("skillhearth")),
//!     ..SandboxOptions::default()
//! };
//! let res = run_python_sandbox(
//!     &paths,
//!     "sum(x * x for x in range(10))",
//!     None,
//!     &opts,
//! );
//! assert!(res.ok);
//! ```

#![warn(rustdoc::broken_intra_doc_links)]

pub mod audit;
pub mod cli;
pub mod config;
pub mod fts;
pub mod mcp;
pub mod sandbox;
pub mod sessions;
pub mod sync;
pub mod systemd;
pub mod watch;

// Curated top-level re-exports for common library entry points.
pub use audit::{AuditFinding, SkillBudget, SkillItem, audit_skills};
pub use config::{CustomHarness, HearthPaths, UserConfig};
pub use fts::{rebuild_index, search_sessions_fts};
pub use mcp::{handle_rpc_message, run_mcp_stdio, serve_stdio_with};
pub use sandbox::{SandboxOptions, SandboxResult, run_python_sandbox};
pub use sessions::{
    SessionDetail, SessionSummary, SessionTurn, list_recent, load_session, redact_secrets,
    render_handoff_markdown, search_sessions,
};
pub use sync::{McpSyncStats, SkillSyncStats, SyncReport, run_sync};
