//! Unified CLI for SkillHearth.

use crate::audit::{audit_skills, collect_skills_inventory, estimate_skill_budget};
use crate::config::{HearthPaths, expand_tilde};
use crate::mcp::run_mcp_stdio;
use crate::sandbox::{
    DEFAULT_MAX_MEMORY_MB, DEFAULT_MAX_TOOL_CALLS, DEFAULT_TIMEOUT_MS, SandboxOptions,
    build_audit_payload, build_status_payload, run_python_sandbox, run_sandbox_worker_stdio,
};
use crate::sessions::{
    list_recent, load_session, render_handoff_markdown_opts, search_sessions,
};
use crate::sync::{
    active_skill_dirs, build_sync_block, compute_updated_rule_text, has_excluded_skill_part,
    load_canonical_mcp, load_skill_filters, run_sync, sync_hermes_memory, sync_mcp, sync_skills,
};
use crate::systemd::{install_launchd_agent, install_systemd_units};
use crate::watch::run_watch;
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process;
use walkdir::WalkDir;

#[derive(Parser)]
#[command(
    name = "skillhearth",
    version,
    about = "One home for your AI coding harnesses: live sync, audits, and read-only session bridge."
)]
struct Cli {
    /// Preview sync changes without writing
    #[arg(long)]
    dry_run: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Sync rules, skills, and MCP across detected harnesses
    Sync {
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show read-only sync status, skill context budget, and filters
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Scan active SKILL.md files for security issues & duplicates
    Audit {
        #[arg(long)]
        json: bool,
    },
    /// Watch canonical hearth and harness skill dirs for live cross-platform auto-sync
    Watch {
        #[arg(long, default_value_t = 300)]
        debounce_ms: u64,
        #[arg(long)]
        dry_run: bool,
    },
    /// Initialize a canonical ~/.skillhearth home directory
    Init {
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        from_hermes: bool,
    },
    /// Create starter canonical mcp.json
    InitMcp,
    /// Create starter per-harness sync-filters.json
    InitFilters,
    /// Create starter config.json for shared folders, extra rules & custom harnesses
    InitConfig,
    /// Install Linux systemd --user watcher units
    InstallSystemd {
        #[arg(long)]
        dry_run: bool,
    },
    /// Install macOS launchd LaunchAgent watcher plist
    InstallLaunchd {
        #[arg(long)]
        dry_run: bool,
    },
    /// Read-only cross-harness session bridge
    Sessions {
        #[command(subcommand)]
        command: SessionCommands,
    },
    /// Run SkillHearth MCP JSON-RPC 2.0 server over stdio
    Mcp,
    /// Execute Python inside the subprocess-isolated Rust Monty sandbox (with read-only SkillHearth PTC tools)
    Sandbox {
        /// Python code to execute (reads from stdin if omitted)
        code: Option<String>,
        /// Optional JSON object bound as global variables in Python
        #[arg(long)]
        inputs: Option<String>,
        /// Wall-clock timeout in milliseconds (50..=30000)
        #[arg(long, default_value_t = DEFAULT_TIMEOUT_MS)]
        timeout_ms: u64,
        /// Hard memory limit in MiB enforced by monty-alloc in the worker subprocess (4..=256)
        #[arg(long, default_value_t = DEFAULT_MAX_MEMORY_MB)]
        max_memory_mb: usize,
        /// Maximum host tool calls allowed per run (0..=64)
        #[arg(long, default_value_t = DEFAULT_MAX_TOOL_CALLS)]
        max_calls: usize,
        /// Output full JSON result envelope
        #[arg(long)]
        json: bool,
    },
    /// Internal isolated Monty sandbox worker subprocess
    #[command(hide = true, name = "__sandbox-worker")]
    SandboxWorker,
}

#[derive(Subcommand)]
enum SessionCommands {
    /// List recent sessions across harnesses
    Recent {
        #[arg(long, default_value_t = 15)]
        limit: usize,
        #[arg(long, default_value = "all")]
        source: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Search titles and messages across harnesses
    Search {
        query: String,
        #[arg(long, default_value_t = 15)]
        limit: usize,
        #[arg(long, default_value = "all")]
        source: String,
        #[arg(long)]
        json: bool,
    },
    /// Read transcript of a session by ID or prefix (secret-redacted by default)
    Read {
        id: String,
        #[arg(long, default_value = "all")]
        source: String,
        #[arg(long, default_value_t = 20)]
        tail: usize,
        #[arg(long, default_value_t = 4000)]
        max_chars: usize,
        /// Disable automatic secret redaction in printed transcript
        #[arg(long)]
        no_redact: bool,
    },
    /// Export a compact, token-efficient markdown handoff brief
    Export {
        id: String,
        #[arg(long, default_value = "all")]
        source: String,
        #[arg(long, default_value_t = 12)]
        tail: usize,
        #[arg(long, default_value_t = 1500)]
        max_chars: usize,
        #[arg(long)]
        out: Option<String>,
        /// Disable automatic secret redaction in exported handoff text
        #[arg(long)]
        no_redact: bool,
    },
    /// Rebuild the local incremental SQLite FTS5 session search index
    Reindex,
}

fn fmt_num(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub fn cmd_status(paths: &HearthPaths, as_json: bool) {
    let harnesses: [(&str, &Path); 7] = [
        ("source", &paths.source_dir),
        ("hermes", &paths.hermes_dir),
        ("t3", &paths.t3_dir),
        ("claude", &paths.claude_dir),
        ("gemini", &paths.gemini_dir),
        ("codex", &paths.codex_dir),
        ("opencode", &paths.opencode_config_dir),
    ];

    if as_json {
        let payload = build_status_payload(paths);
        println!("{}", serde_json::to_string_pretty(&payload).unwrap());
        return;
    }

    println!("=== Harness Detection ===");
    for (name, path) in harnesses {
        let suffix = if name == "hermes" && paths.is_hermes_source() {
            " (canonical source)"
        } else {
            ""
        };
        let state = if path.exists() { "present" } else { "missing" };
        println!("  {name:10}: {state} ({}){suffix}", path.display());
    }

    println!("\n=== Rules Sync ===");
    let claude_md = paths.claude_md();
    if claude_md.exists() {
        let txt = fs::read_to_string(&claude_md).unwrap_or_default();
        let expected = [
            format!("@{}", paths.soul_md.display()),
            format!("@{}", paths.user_md.display()),
            format!("@{}", paths.memory_md.display()),
        ];
        let missing: Vec<&str> = expected
            .iter()
            .filter(|imp| !txt.contains(imp.as_str()))
            .map(String::as_str)
            .collect();
        let st = if missing.is_empty() {
            "live-@linked".to_string()
        } else {
            format!("custom (missing: {})", missing.join(", "))
        };
        println!("  {:10}: {st} ({})", "claude", claude_md.display());
    } else {
        println!("  {:10}: missing ({})", "claude", claude_md.display());
    }

    for (name, root, path, label) in paths.sync_rule_targets() {
        if !root.exists() {
            println!("  {name:10}: harness not installed");
            continue;
        }
        let block = build_sync_block(paths, &label);
        let current = fs::read_to_string(&path).unwrap_or_default();
        let updated = compute_updated_rule_text(&current, &block);
        let st = if updated == current {
            "in-sync"
        } else if !path.exists() {
            "missing"
        } else {
            "drifted"
        };
        println!("  {name:10}: {st} ({})", path.display());
    }

    if !paths.is_hermes_source() && paths.hermes_dir.exists() {
        let hst = if sync_hermes_memory(paths, true) {
            "drifted"
        } else {
            "in-sync"
        };
        println!("  {:10}: {hst} ({})", "hermes", paths.hermes_dir.display());
    }

    println!("\n=== Skills Symlinks ===");
    let skill_preview = sync_skills(paths, true);
    let source_count = if paths.skills_dir.exists() {
        WalkDir::new(&paths.skills_dir)
            .follow_links(false)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.path().file_name().is_some_and(|n| n == "SKILL.md")
                    && !has_excluded_skill_part(e.path())
            })
            .count()
    } else {
        0
    };
    println!("  source active skills : {source_count}");
    for (name, sdir) in active_skill_dirs(paths) {
        let cnt = fs::read_dir(&sdir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                    .count()
            })
            .unwrap_or(0);
        println!("  {name:10} skills    : {cnt} ({})", sdir.display());
    }
    println!(
        "  pending actions      : source_to_harness={}, harness_to_source={}, pruned={}, filtered={}",
        skill_preview.source_to_harness,
        skill_preview.harness_to_source,
        skill_preview.pruned,
        skill_preview.filtered
    );

    let (items, dups) = collect_skills_inventory(paths);
    let budget = estimate_skill_budget(&items, 220);
    println!("\n=== Skill Context Budget ===");
    println!(
        "  listing overhead     : ~{} tokens across {} skills",
        fmt_num(budget.est_tokens),
        budget.count
    );
    let dup_suffix = if dups.is_empty() {
        String::new()
    } else {
        let names: Vec<&str> = dups.iter().take(5).map(|(k, _)| k.as_str()).collect();
        format!(" ({})", names.join(", "))
    };
    println!("  duplicate skill dirs : {}{dup_suffix}", dups.len());
    println!("  missing description  : {}", budget.missing_desc.len());
    println!("  oversized (>220ch)   : {}", budget.oversized.len());
    for it in budget.oversized.iter().take(5) {
        println!("    - {} ({} chars)", it.dir_name, it.desc.chars().count());
    }

    println!(
        "\n=== Per-Harness Filters ({}) ===",
        paths.filters_file.display()
    );
    if !paths.filters_file.exists() {
        println!("  status: not configured (run `skillhearth init-filters` to exclude skills per harness)");
    } else {
        let flt = load_skill_filters(paths);
        for (mode, map) in [("exclude", &flt.exclude), ("include_only", &flt.include_only)] {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for h in keys {
                let pats = &map[h];
                if !pats.is_empty() {
                    println!("  {mode:12} {h:9}: {}", pats.join(", "));
                }
            }
        }
    }

    println!("\n=== Canonical MCP ({}) ===", paths.mcp_file.display());
    if !paths.mcp_file.exists() {
        println!("  status: not initialized (run `skillhearth init-mcp` to create canonical mcp.json)");
    } else {
        let servers = load_canonical_mcp(paths).unwrap_or_default();
        let mcp_preview = sync_mcp(paths, true);
        let mut names: Vec<&str> = servers.keys().map(String::as_str).collect();
        names.sort();
        let names_str = if names.is_empty() {
            "none".to_string()
        } else {
            names.join(", ")
        };
        let upd_str = if mcp_preview.updated.is_empty() {
            "none".to_string()
        } else {
            mcp_preview.updated.join(", ")
        };
        println!("  canonical servers: {} ({names_str})", servers.len());
        println!("  pending updates  : {upd_str}");
        for note in mcp_preview.notes {
            println!("    - {note}");
        }
    }
}

pub fn cmd_audit(paths: &HearthPaths, as_json: bool) {
    let findings = audit_skills(paths);
    let (items, dups) = collect_skills_inventory(paths);
    let budget = estimate_skill_budget(&items, 220);
    let high_cnt = findings.iter().filter(|f| f.severity == "HIGH").count();
    let med_cnt = findings.iter().filter(|f| f.severity == "MEDIUM").count();

    if as_json {
        let payload = build_audit_payload(paths);
        println!("{}", serde_json::to_string_pretty(&payload).unwrap());
    } else {
        println!(
            "Audited {} skills (~{} listing tokens): HIGH={high_cnt}, MEDIUM={med_cnt}, duplicates={}",
            items.len(),
            fmt_num(budget.est_tokens),
            dups.len()
        );
        for f in &findings {
            println!("  [{}] {} | {} ({}:{})", f.severity, f.rule, f.skill, f.file, f.line);
            println!("         {}", f.snippet);
        }
        if !dups.is_empty() {
            println!("  [INFO] Duplicate skill directory names:");
            for (name, dpaths) in &dups {
                let ps: Vec<String> = dpaths.iter().map(|p| p.display().to_string()).collect();
                println!("         {name}: {}", ps.join(", "));
            }
        }
    }
    if high_cnt > 0 {
        process::exit(2);
    }
}

pub fn cmd_sync(paths: &HearthPaths, dry_run: bool, as_json: bool) {
    let res = run_sync(paths, dry_run);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&res).unwrap());
        return;
    }
    let prefix = if dry_run { "[dry-run] " } else { "" };
    let rules_str = if res.rules_updated.is_empty() {
        "none".to_string()
    } else {
        format!("{:?}", res.rules_updated)
    };
    let mcp_str = if res.mcp.updated.is_empty() {
        "none".to_string()
    } else {
        format!("{:?}", res.mcp.updated)
    };
    println!(
        "{prefix}skillhearth sync complete: rules_updated={rules_str}, source_to_harness={}, harness_to_source={}, pruned={}, filtered={}, mcp_updated={mcp_str}",
        res.skills.source_to_harness,
        res.skills.harness_to_source,
        res.skills.pruned,
        res.skills.filtered
    );
    if dry_run {
        for act in res.skills.actions.iter().take(25) {
            println!("  [skill] {act}");
        }
        if res.skills.actions.len() > 25 {
            println!("  [skill] ... and {} more", res.skills.actions.len() - 25);
        }
        for note in &res.mcp.notes {
            println!("  [mcp]   {note}");
        }
    }
}

fn cmd_init_file(path: &Path, payload: &Value, hint: &str) {
    if path.exists() {
        println!("Already exists: {}", path.display());
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(
        path,
        format!("{}\n", serde_json::to_string_pretty(payload).unwrap()),
    );
    println!("Created {} ({hint}).", path.display());
}

pub fn cmd_init_hearth(base_paths: &HearthPaths, target_dir: Option<&Path>, from_hermes: bool) {
    let target = target_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| base_paths.home.join(".skillhearth"));
    let mut env = HashMap::new();
    env.insert("SKILLHEARTH_HOME".to_string(), target.display().to_string());
    env.insert(
        "HERMES_HOME".to_string(),
        base_paths.hermes_dir.display().to_string(),
    );
    let paths = HearthPaths::from_env_map(Some(&base_paths.home), Some(&env));

    let mut created = Vec::new();
    let mut seeded = Vec::new();

    for d in [
        paths.source_dir.clone(),
        paths.source_dir.join("memories"),
        paths.skills_dir.clone(),
    ] {
        if !d.exists() {
            let _ = fs::create_dir_all(&d);
            created.push(d.display().to_string());
        }
    }

    let seed_map = [
        (
            &paths.soul_md,
            base_paths.hermes_dir.join("SOUL.md"),
            "# Communication & Working Style\n\nBe direct, concise, and evidence-grounded.\n",
        ),
        (
            &paths.user_md,
            base_paths.hermes_dir.join("memories").join("USER.md"),
            "- Add durable user preferences here.\n",
        ),
        (
            &paths.memory_md,
            base_paths.hermes_dir.join("memories").join("MEMORY.md"),
            "- Add standing technical facts and environment notes here.\n",
        ),
    ];
    for (dst, hermes_src, default_text) in seed_map {
        if dst.exists() {
            continue;
        }
        if from_hermes && hermes_src.exists() {
            let _ = fs::copy(&hermes_src, dst);
            seeded.push(dst.file_name().unwrap().to_string_lossy().to_string());
        } else {
            let _ = fs::write(dst, default_text);
            created.push(dst.display().to_string());
        }
    }

    let json_defaults = [
        (
            &paths.mcp_file,
            base_paths.hermes_dir.join("mcp.json"),
            json!({"mcpServers": {}}),
        ),
        (
            &paths.filters_file,
            base_paths.hermes_dir.join("sync-filters.json"),
            json!({"exclude": {"codex": [], "opencode": [], "claude": [], "gemini": [], "hermes": []}, "include_only": {}}),
        ),
        (
            &paths.config_file,
            base_paths.hermes_dir.join("skillhearth.json"),
            json!({"shared_folders": ["`~/projects`: code workspaces"], "extra_rules": []}),
        ),
    ];
    for (dst, hermes_src, default_obj) in json_defaults {
        if dst.exists() {
            continue;
        }
        if from_hermes && hermes_src.exists() {
            let _ = fs::copy(&hermes_src, dst);
            seeded.push(dst.file_name().unwrap().to_string_lossy().to_string());
        } else {
            let _ = fs::write(
                dst,
                format!("{}\n", serde_json::to_string_pretty(&default_obj).unwrap()),
            );
            created.push(dst.display().to_string());
        }
    }

    println!("Initialized SkillHearth home at {}", paths.source_dir.display());
    if !seeded.is_empty() {
        println!(
            "  seeded from {}: {}",
            base_paths.hermes_dir.display(),
            seeded.join(", ")
        );
    }
    if !created.is_empty() {
        println!("  created {} item(s)", created.len());
    }
    if created.is_empty() && seeded.is_empty() {
        println!("  already initialized (no files overwritten)");
    }
}

pub fn run() {
    let cli = Cli::parse();
    let paths = match HearthPaths::try_from_env() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            process::exit(1);
        }
    };

    match cli.command {
        Some(Commands::Status { json }) => cmd_status(&paths, json),
        Some(Commands::Audit { json }) => cmd_audit(&paths, json),
        Some(Commands::Watch {
            debounce_ms,
            dry_run,
        }) => {
            if let Err(e) = run_watch(&paths, debounce_ms, dry_run || cli.dry_run) {
                eprintln!("{e}");
                process::exit(1);
            }
        }
        Some(Commands::Init { dir, from_hermes }) => {
            cmd_init_hearth(&paths, dir.as_deref(), from_hermes)
        }
        Some(Commands::InitMcp) => cmd_init_file(
            &paths.mcp_file,
            &json!({"mcpServers": {}}),
            "add servers under 'mcpServers'; use ${ENV_VAR} for secrets",
        ),
        Some(Commands::InitFilters) => cmd_init_file(
            &paths.filters_file,
            &json!({"exclude": {"codex": [], "opencode": [], "claude": [], "gemini": [], "hermes": []}, "include_only": {}}),
            "supports exact names, globs like 'resume-*', or 'category:<folder>'",
        ),
        Some(Commands::InitConfig) => cmd_init_file(
            &paths.config_file,
            &json!({"shared_folders": ["`~/projects`: code workspaces"], "extra_rules": [], "custom_harnesses": []}),
            "customize shared folders, extra standing rules, and custom harnesses",
        ),
        Some(Commands::InstallSystemd { dry_run }) => {
            let res = install_systemd_units(&paths, dry_run);
            if dry_run {
                println!(
                    "# {}\n{}\n# {}\n{}",
                    res.path_file, res.path_unit, res.service_file, res.service_unit
                );
            } else {
                println!(
                    "Installed and enabled {} + {}",
                    res.path_file, res.service_file
                );
            }
        }
        Some(Commands::InstallLaunchd { dry_run }) => {
            let res = install_launchd_agent(&paths, dry_run);
            if dry_run {
                println!("# {}\n{}", res.plist_file, res.plist_xml);
            } else {
                println!("Installed and loaded {}", res.plist_file);
            }
        }
        Some(Commands::Sessions { command }) => match command {
            SessionCommands::Recent {
                limit,
                source,
                project,
                json,
            } => {
                let items = list_recent(&paths, limit, &source, project.as_deref());
                if json {
                    println!("{}", serde_json::to_string_pretty(&items).unwrap());
                } else {
                    for it in items {
                        println!(
                            "[{}] [{}] {} | {} | {}",
                            it.ts, it.harness, it.id, it.title, it.project
                        );
                    }
                }
            }
            SessionCommands::Search {
                query,
                limit,
                source,
                json,
            } => {
                let res = search_sessions(&paths, &query, limit, &source);
                if json {
                    println!("{}", serde_json::to_string_pretty(&res).unwrap());
                } else if res.is_empty() {
                    println!("No matching sessions found.");
                } else {
                    for it in res {
                        println!(
                            "[{}] [{}] {} | {} | {}",
                            it.ts, it.harness, it.id, it.title, it.project
                        );
                    }
                }
            }
            SessionCommands::Read {
                id,
                source,
                tail,
                max_chars,
                no_redact,
            } => {
                let Some(sess) = load_session(&paths, &id, &source) else {
                    eprintln!("Session not found: {id}");
                    process::exit(1);
                };
                let title = if no_redact {
                    crate::sessions::clean_title(Some(&sess.title), 90)
                } else {
                    crate::sessions::clean_redacted_title(Some(&sess.title), 90)
                };
                println!(
                    "# [{}] {}\nID: {}\nProject: {}\nUpdated: {}\n",
                    sess.harness, title, sess.id, sess.project, sess.updated
                );
                let total = sess.turns.len();
                let turns = if tail > 0 && total > tail {
                    &sess.turns[total - tail..]
                } else {
                    sess.turns.as_slice()
                };
                for t in turns {
                    println!("## {} ({})", t.role.to_uppercase(), t.ts);
                    if !t.tools.is_empty() {
                        let mut seen = HashSet::new();
                        let uniq: Vec<&str> = t
                            .tools
                            .iter()
                            .filter(|x| seen.insert(x.as_str()))
                            .map(String::as_str)
                            .collect();
                        println!("_Tools used: {}_", uniq.join(", "));
                    }
                    if !t.text.is_empty() {
                        let text = if no_redact {
                            t.text.clone()
                        } else {
                            crate::sessions::redact_secrets(&t.text)
                        };
                        let slice: String = text.chars().take(max_chars).collect();
                        println!("{slice}");
                    }
                    println!();
                }
            }
            SessionCommands::Export {
                id,
                source,
                tail,
                max_chars,
                out,
                no_redact,
            } => {
                let Some(sess) = load_session(&paths, &id, &source) else {
                    eprintln!("Session not found: {id}");
                    process::exit(1);
                };
                let md = render_handoff_markdown_opts(&sess, tail, max_chars, !no_redact);
                if let Some(out_s) = out {
                    let out_path = expand_tilde(&out_s, &paths.home);
                    if let Err(e) = crate::sync::atomic_write(&out_path, &md) {
                        eprintln!("Failed to write {}: {e}", out_path.display());
                        process::exit(1);
                    }
                    println!(
                        "Exported handoff brief ({} chars) to {}",
                        md.chars().count(),
                        out_path.display()
                    );
                } else {
                    print!("{md}");
                }
            }
            SessionCommands::Reindex => match crate::fts::rebuild_index(&paths) {
                Some((count, db_path)) => {
                    println!(
                        "Rebuilt SQLite FTS5 session index: {count} sessions indexed at {}",
                        db_path.display()
                    );
                }
                None => {
                    eprintln!("Failed to rebuild SQLite FTS5 session index");
                    process::exit(1);
                }
            },
        },
        Some(Commands::Mcp) => {
            if let Err(e) = run_mcp_stdio(&paths) {
                eprintln!("skillhearth mcp error: {e}");
                process::exit(1);
            }
        }
        Some(Commands::SandboxWorker) => {
            if let Err(e) = run_sandbox_worker_stdio() {
                eprintln!("skillhearth sandbox worker error: {e}");
                process::exit(1);
            }
        }
        Some(Commands::Sandbox {
            code,
            inputs,
            timeout_ms,
            max_memory_mb,
            max_calls,
            json: as_json,
        }) => {
            let src = match code {
                Some(c) => c,
                None => {
                    let mut buf = String::new();
                    if let Err(e) = std::io::stdin().read_to_string(&mut buf) {
                        eprintln!("Failed to read code from stdin: {e}");
                        process::exit(1);
                    }
                    buf
                }
            };
            let parsed_inputs = match inputs {
                Some(raw) => match serde_json::from_str::<Value>(&raw) {
                    Ok(Value::Object(m)) => Some(m),
                    Ok(_) => {
                        eprintln!("--inputs must be a JSON object");
                        process::exit(2);
                    }
                    Err(e) => {
                        eprintln!("Invalid --inputs JSON: {e}");
                        process::exit(2);
                    }
                },
                None => None,
            };
            let opts = SandboxOptions {
                timeout_ms,
                max_memory_mb,
                max_tool_calls: max_calls,
                ..SandboxOptions::default()
            };
            let res = run_python_sandbox(&paths, &src, parsed_inputs.as_ref(), &opts);
            if as_json {
                println!("{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                if !res.stdout.is_empty() {
                    print!("{}", res.stdout);
                }
                if !res.ok {
                    eprintln!(
                        "{}",
                        res.error
                            .as_deref()
                            .unwrap_or("Sandbox execution failed")
                    );
                    process::exit(1);
                } else if !res.result.is_null() {
                    println!("{}", serde_json::to_string_pretty(&res.result).unwrap());
                }
            }
            if !res.ok {
                process::exit(1);
            }
        }
        Some(Commands::Sync { dry_run, json }) => cmd_sync(&paths, dry_run || cli.dry_run, json),
        None => cmd_sync(&paths, cli.dry_run, false),
    }
}
