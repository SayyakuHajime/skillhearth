//! Rules, bidirectional skill symlinks, per-harness filters, and non-destructive MCP sync.

use crate::config::{HearthPaths, load_user_config};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::os::unix::fs as unix_fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use walkdir::WalkDir;

pub const START_MARKER: &str = "<!-- HERMES-SYNC:START -->";
pub const END_MARKER: &str = "<!-- HERMES-SYNC:END -->";
pub const LEGACY_HEADER: &str = "\n---\n\n# Hermes Migration — User Profile, Memory & Standing Rules";

pub const CODEX_MCP_START: &str = "# BEGIN HERMES-SYNC MCP";
pub const CODEX_MCP_END: &str = "# END HERMES-SYNC MCP";

fn env_placeholder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}").unwrap())
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SyncState {
    #[serde(default)]
    pub managed_mcp: Vec<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SkillFilters {
    #[serde(default)]
    pub exclude: HashMap<String, Vec<String>>,
    #[serde(default)]
    pub include_only: HashMap<String, Vec<String>>,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct SkillSyncStats {
    pub source_to_harness: usize,
    pub harness_to_source: usize,
    pub pruned: usize,
    pub filtered: usize,
    pub actions: Vec<String>,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct McpSyncStats {
    pub enabled: bool,
    pub updated: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct SyncReport {
    pub rules_updated: Vec<String>,
    pub skills: SkillSyncStats,
    pub mcp: McpSyncStats,
}

pub fn read_clean(path: &Path) -> String {
    fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

pub fn load_state(paths: &HearthPaths) -> SyncState {
    fs::read_to_string(&paths.state_file)
        .ok()
        .and_then(|s| serde_json::from_str::<SyncState>(&s).ok())
        .unwrap_or_default()
}

pub fn atomic_write(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp_path = path.with_file_name(format!(".{fname}.skillhearth.tmp.{pid}.{nanos}"));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

pub fn save_state(paths: &HearthPaths, state: &SyncState, dry_run: bool) {
    if dry_run {
        return;
    }
    if let Ok(text) = serde_json::to_string_pretty(state) {
        let _ = atomic_write(&paths.state_file, &format!("{text}\n"));
    }
}

pub fn format_hermes_notes(raw: &str) -> String {
    let parts: Vec<String> = raw
        .split("\n§\n")
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .map(|p| format!("- {}", p.replace('\n', " ")))
        .collect();
    if parts.is_empty() {
        raw.trim().to_string()
    } else {
        parts.join("\n")
    }
}

pub fn build_sync_block(paths: &HearthPaths, skills_dir_label: &str) -> String {
    let raw_soul = read_clean(&paths.soul_md);
    let soul_re = Regex::new(r"^You are Hermes Agent, built by Nous Research\.\s*").unwrap();
    let soul = soul_re.replace(&raw_soul, "").to_string();
    let user_notes = format_hermes_notes(&read_clean(&paths.user_md));
    let mem_notes = format_hermes_notes(&read_clean(&paths.memory_md));
    let cfg = load_user_config(paths);

    let mut lines = vec![
        START_MARKER.to_string(),
        "# Shared Memory, Skills & Session Bridge (Auto-Synced by SkillHearth)".to_string(),
        String::new(),
        "> Auto-synced from your canonical source (`SOUL.md`, `memories/USER.md`, `memories/MEMORY.md`).".to_string(),
        "> **Single source of truth:** Edit your canonical memory files directly so every harness stays aligned.".to_string(),
        "> **Cross-harness sessions:** Use `skillhearth sessions recent|search|read|export` (read-only) to inspect or hand off chats across Hermes, T3 Code, Claude, Codex, and OpenCode.".to_string(),
    ];

    if !soul.is_empty() {
        lines.push(String::new());
        lines.push("## Communication & Working Style (`SOUL.md`)".to_string());
        lines.push(soul);
    }
    if !user_notes.is_empty() {
        lines.push(String::new());
        lines.push("## User Profile (`USER.md`)".to_string());
        lines.push(user_notes);
    }
    if !mem_notes.is_empty() {
        lines.push(String::new());
        lines.push("## Standing Memory (`MEMORY.md`)".to_string());
        lines.push(mem_notes);
    }

    lines.push(String::new());
    lines.push("## Shared Folders, Skills & Hard Rules".to_string());
    lines.push(format!(
        "- `{}`: Canonical memory, skills, MCP (`mcp.json`), and filters (`sync-filters.json`).",
        paths.source_dir.display()
    ));
    for folder in &cfg.shared_folders {
        lines.push(format!("- {folder}"));
    }
    lines.push(format!(
        "- **Skills:** Active skills are bidirectionally symlinked between `{}` and `{skills_dir_label}`. Place new skills under `<source>/skills/<category>/<name>/SKILL.md`.",
        paths.skills_dir.display()
    ));
    if !cfg.secrets_rule.is_empty() {
        lines.push(format!("- **Secrets off limits:** {}", cfg.secrets_rule));
    }
    for rule in &cfg.extra_rules {
        lines.push(format!("- {rule}"));
    }
    lines.push(END_MARKER.to_string());
    lines.join("\n")
}

pub fn compute_updated_rule_text(current: &str, block: &str) -> String {
    if let (Some(start), Some(end)) = (current.find(START_MARKER), current.find(END_MARKER))
        && end >= start
    {
        let end_pos = end + END_MARKER.len();
        let mut out = String::with_capacity(current.len() + block.len());
        out.push_str(&current[..start]);
        out.push_str(block);
        out.push_str(&current[end_pos..]);
        return out;
    }
    if let Some((prefix, _)) = current.split_once(LEGACY_HEADER) {
        return format!("{}\n\n---\n\n{block}\n", prefix.trim_end());
    }
    let prefix = current.trim_end();
    if prefix.is_empty() {
        format!("{block}\n")
    } else {
        format!("{prefix}\n\n---\n\n{block}\n")
    }
}

pub fn sync_rule_file(path: &Path, block: &str, dry_run: bool) -> bool {
    let current = fs::read_to_string(path).unwrap_or_default();
    let updated = compute_updated_rule_text(&current, block);
    if updated != current {
        if !dry_run {
            if let Err(e) = atomic_write(path, &updated) {
                eprintln!("warning: failed to write {}: {e}", path.display());
                return false;
            }
        }
        return true;
    }
    false
}

pub fn active_skill_dirs(paths: &HearthPaths) -> Vec<(String, PathBuf)> {
    paths
        .provider_skill_dirs()
        .into_iter()
        .filter(|(_, root, _)| root.exists())
        .map(|(name, _, sdir)| (name, sdir))
        .collect()
}

pub fn load_skill_filters(paths: &HearthPaths) -> SkillFilters {
    if !paths.filters_file.exists() {
        return SkillFilters::default();
    }
    fs::read_to_string(&paths.filters_file)
        .ok()
        .and_then(|s| serde_json::from_str::<SkillFilters>(&s).ok())
        .unwrap_or_default()
}

pub fn skill_category(paths: &HearthPaths, skill_dir: &Path) -> Option<String> {
    let resolved_skill = fs::canonicalize(skill_dir).ok()?;
    let resolved_root = fs::canonicalize(&paths.skills_dir).ok()?;
    let rel = resolved_skill.strip_prefix(&resolved_root).ok()?;
    let comps: Vec<_> = rel.components().collect();
    if comps.len() >= 2 {
        Some(comps[0].as_os_str().to_string_lossy().to_string())
    } else {
        None
    }
}

pub fn fnmatch(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_idx, mut match_idx) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn matches_filter(pattern: &str, name: &str, category: Option<&str>) -> bool {
    if let Some(cat_pat) = pattern.strip_prefix("category:") {
        category.is_some_and(|c| fnmatch(cat_pat, c))
    } else {
        fnmatch(pattern, name)
    }
}

pub fn is_skill_allowed(
    paths: &HearthPaths,
    harness: &str,
    name: &str,
    skill_dir: &Path,
    filters: &SkillFilters,
) -> bool {
    let cat = skill_category(paths, skill_dir);
    if let Some(inc) = filters.include_only.get(harness)
        && !inc.is_empty()
        && !inc.iter().any(|p| matches_filter(p, name, cat.as_deref()))
    {
        return false;
    }
    if let Some(exc) = filters.exclude.get(harness)
        && exc.iter().any(|p| matches_filter(p, name, cat.as_deref()))
    {
        return false;
    }
    true
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

fn is_managed_symlink(
    paths: &HearthPaths,
    link: &Path,
    skill_dirs: &[(String, PathBuf)],
) -> bool {
    if !is_symlink(link) {
        return false;
    }
    let Ok(target) = fs::canonicalize(link) else {
        return true;
    };
    let mut managed_roots: Vec<PathBuf> = Vec::new();
    if let Ok(r) = fs::canonicalize(&paths.skills_dir) {
        managed_roots.push(r);
    }
    if let Ok(r) = fs::canonicalize(paths.hermes_dir.join("skills")) {
        managed_roots.push(r);
    }
    for (_, d) in skill_dirs {
        if let Ok(r) = fs::canonicalize(d) {
            managed_roots.push(r);
        }
    }
    managed_roots.iter().any(|r| target.starts_with(r))
}

pub fn has_excluded_skill_part(path: &Path) -> bool {
    path.components().any(|c| {
        let s = c.as_os_str();
        s == ".archive" || s == "t3-shared" || s == "shared"
    })
}

pub fn sync_skills(paths: &HearthPaths, dry_run: bool) -> SkillSyncStats {
    let mut stats = SkillSyncStats::default();
    let skill_dirs = active_skill_dirs(paths);
    let filters = load_skill_filters(paths);

    if !dry_run {
        let _ = fs::create_dir_all(&paths.shared_skills_dir);
        for (_, d) in &skill_dirs {
            let _ = fs::create_dir_all(d);
        }
    }

    // 1. Prune broken symlinks
    let mut check_dirs: Vec<PathBuf> = skill_dirs.iter().map(|(_, d)| d.clone()).collect();
    if paths.shared_skills_dir.exists() {
        check_dirs.push(paths.shared_skills_dir.clone());
    }
    for d in check_dirs {
        let Ok(entries) = fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let item = entry.path();
            if is_symlink(&item) && !item.exists() {
                stats.pruned += 1;
                stats
                    .actions
                    .push(format!("prune broken symlink: {}", item.display()));
                if !dry_run {
                    let _ = fs::remove_file(&item);
                }
            }
        }
    }

    // 2. Collect native source active skills
    let mut source_active: BTreeMap<String, PathBuf> = BTreeMap::new();
    if paths.skills_dir.exists() {
        let mut skill_mds: Vec<PathBuf> = WalkDir::new(&paths.skills_dir)
            .follow_links(false)
            .into_iter()
            .filter_map(|e| e.ok())
            .map(|e| e.into_path())
            .filter(|p| p.file_name().is_some_and(|n| n == "SKILL.md") && !has_excluded_skill_part(p))
            .collect();
        skill_mds.sort();
        for smd in skill_mds {
            if let Some(sdir) = smd.parent()
                && let Some(name) = sdir.file_name().and_then(|n| n.to_str())
            {
                source_active
                    .entry(name.to_string())
                    .or_insert_with(|| sdir.to_path_buf());
            }
        }
    }

    // 3. Collect real (non-symlink) skills installed inside provider dirs
    let mut provider_native: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (_, pdir) in &skill_dirs {
        let Ok(entries) = fs::read_dir(pdir) else {
            continue;
        };
        let mut items: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        items.sort();
        for item in items {
            let Some(name) = item.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') || is_symlink(&item) {
                continue;
            }
            if item.is_dir() && item.join("SKILL.md").exists() && !source_active.contains_key(name) {
                provider_native.entry(name.to_string()).or_insert(item);
            }
        }
    }

    // 4. Symlink source active skills -> all detected providers
    for (name, src) in &source_active {
        for (pname, pdir) in &skill_dirs {
            let dst = pdir.join(name);
            if !is_skill_allowed(paths, pname, name, src, &filters) {
                stats.filtered += 1;
                if is_symlink(&dst) && is_managed_symlink(paths, &dst, &skill_dirs) {
                    stats.pruned += 1;
                    stats
                        .actions
                        .push(format!("prune filtered symlink ({pname}): {}", dst.display()));
                    if !dry_run {
                        let _ = fs::remove_file(&dst);
                    }
                }
                continue;
            }
            if !dst.exists() && !is_symlink(&dst) {
                stats.source_to_harness += 1;
                stats
                    .actions
                    .push(format!("symlink {} -> {}", dst.display(), src.display()));
                if !dry_run {
                    let _ = unix_fs::symlink(src, &dst);
                }
            } else if is_symlink(&dst) && is_managed_symlink(paths, &dst, &skill_dirs) {
                let current_target = fs::canonicalize(&dst).ok();
                let desired_target = fs::canonicalize(src).ok();
                if current_target != desired_target {
                    stats.source_to_harness += 1;
                    stats
                        .actions
                        .push(format!("repoint {} -> {}", dst.display(), src.display()));
                    if !dry_run {
                        let _ = fs::remove_file(&dst);
                        let _ = unix_fs::symlink(src, &dst);
                    }
                }
            }
        }
    }

    // 5. Symlink provider-native skills -> source shared dir & other providers
    for (name, src) in &provider_native {
        let h_dst = paths.shared_skills_dir.join(name);
        if !h_dst.exists() && !is_symlink(&h_dst) {
            stats.harness_to_source += 1;
            stats
                .actions
                .push(format!("symlink {} -> {}", h_dst.display(), src.display()));
            if !dry_run {
                let _ = unix_fs::symlink(src, &h_dst);
            }
        }
        for (pname, pdir) in &skill_dirs {
            let dst = pdir.join(name);
            if !is_skill_allowed(paths, pname, name, src, &filters) {
                stats.filtered += 1;
                if is_symlink(&dst) && is_managed_symlink(paths, &dst, &skill_dirs) {
                    stats.pruned += 1;
                    stats
                        .actions
                        .push(format!("prune filtered symlink ({pname}): {}", dst.display()));
                    if !dry_run {
                        let _ = fs::remove_file(&dst);
                    }
                }
                continue;
            }
            if !dst.exists() && !is_symlink(&dst) {
                stats.source_to_harness += 1;
                stats
                    .actions
                    .push(format!("symlink {} -> {}", dst.display(), src.display()));
                if !dry_run {
                    let _ = unix_fs::symlink(src, &dst);
                }
            } else if is_symlink(&dst) && is_managed_symlink(paths, &dst, &skill_dirs) {
                let current_target = fs::canonicalize(&dst).ok();
                let desired_target = fs::canonicalize(src).ok();
                if current_target != desired_target {
                    stats.source_to_harness += 1;
                    stats
                        .actions
                        .push(format!("repoint {} -> {}", dst.display(), src.display()));
                    if !dry_run {
                        let _ = fs::remove_file(&dst);
                        let _ = unix_fs::symlink(src, &dst);
                    }
                }
            }
        }
    }

    stats
}

// --- Non-destructive canonical MCP sync ---

pub fn strip_jsonc_comments(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let n = chars.len();
    let mut in_str = false;
    let mut escape = false;
    while i < n {
        let ch = chars[i];
        if in_str {
            out.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            in_str = true;
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == '/' && i + 1 < n && chars[i + 1] == '/' {
            i += 2;
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && i + 1 < n && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < n && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(n);
            continue;
        }
        out.push(ch);
        i += 1;
    }
    let trailing_comma = Regex::new(r",(\s*[}\]])").unwrap();
    trailing_comma.replace_all(&out, "$1").to_string()
}

pub fn load_canonical_mcp(paths: &HearthPaths) -> Option<Map<String, Value>> {
    if !paths.mcp_file.exists() {
        return None;
    }
    let raw = fs::read_to_string(&paths.mcp_file).ok()?;
    let data: Value = serde_json::from_str(&raw).ok()?;
    let servers = data
        .get("mcpServers")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    Some(servers)
}

pub fn translate_opencode_env(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(
            env_placeholder_re()
                .replace_all(s, "{env:$1}")
                .to_string(),
        ),
        Value::Array(arr) => Value::Array(arr.iter().map(translate_opencode_env).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), translate_opencode_env(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

pub fn to_opencode_entry(spec: &Value) -> Value {
    let mut entry = Map::new();
    if let Some(url) = spec.get("url") {
        entry.insert("type".to_string(), json!("remote"));
        entry.insert("url".to_string(), translate_opencode_env(url));
        entry.insert("enabled".to_string(), json!(true));
        if let Some(headers) = spec.get("headers")
            && !headers.is_null()
        {
            entry.insert("headers".to_string(), translate_opencode_env(headers));
        }
        return Value::Object(entry);
    }
    let mut cmd = Vec::new();
    if let Some(c) = spec.get("command") {
        cmd.push(translate_opencode_env(c));
    }
    if let Some(args) = spec.get("args").and_then(|v| v.as_array()) {
        for a in args {
            cmd.push(translate_opencode_env(a));
        }
    }
    entry.insert("type".to_string(), json!("local"));
    entry.insert("command".to_string(), Value::Array(cmd));
    entry.insert("enabled".to_string(), json!(true));
    if let Some(env) = spec.get("env")
        && env.as_object().is_some_and(|m| !m.is_empty())
    {
        entry.insert("environment".to_string(), translate_opencode_env(env));
    }
    Value::Object(entry)
}

fn toml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        key.to_string()
    } else {
        serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string())
    }
}

fn build_codex_mcp_block(
    servers: &Map<String, Value>,
    existing_unmanaged: &BTreeSet<String>,
) -> (String, Vec<String>) {
    let mut warnings = Vec::new();
    let mut lines = vec![CODEX_MCP_START.to_string()];
    let mut names: Vec<&String> = servers.keys().collect();
    names.sort();

    for name in names {
        if existing_unmanaged.contains(name) {
            warnings.push(format!("codex: skipped '{name}' (already manually defined)"));
            continue;
        }
        let spec = &servers[name];
        let kname = toml_key(name);
        lines.push(format!("[mcp_servers.{kname}]"));
        if let Some(url) = spec.get("url").and_then(|v| v.as_str()) {
            lines.push(format!("url = {}", serde_json::to_string(url).unwrap()));
        } else if let Some(cmd) = spec.get("command").and_then(|v| v.as_str()) {
            lines.push(format!("command = {}", serde_json::to_string(cmd).unwrap()));
            if let Some(args) = spec.get("args").and_then(|v| v.as_array())
                && !args.is_empty()
            {
                let args_str: Vec<String> = args
                    .iter()
                    .map(|a| {
                        let s = a.as_str().map(String::from).unwrap_or_else(|| a.to_string());
                        serde_json::to_string(&s).unwrap()
                    })
                    .collect();
                lines.push(format!("args = [{}]", args_str.join(", ")));
            }
        }
        let mut env_vars = BTreeSet::new();
        let mut static_env = BTreeMap::new();
        if let Some(env_map) = spec.get("env").and_then(|v| v.as_object()) {
            for (k, v) in env_map {
                let vs = v.as_str().map(String::from).unwrap_or_else(|| v.to_string());
                if let Some(caps) = env_placeholder_re().captures(&vs)
                    && caps.get(0).is_some_and(|m| m.as_str() == vs)
                {
                    let var_name = &caps[1];
                    if var_name == k {
                        env_vars.insert(k.clone());
                    } else {
                        warnings.push(format!(
                            "codex: '{name}' env '{k}' -> '${{{var_name}}}' cannot remap name in env_vars"
                        ));
                    }
                } else {
                    static_env.insert(k.clone(), vs);
                }
            }
        }
        if !env_vars.is_empty() {
            let ev_str: Vec<String> = env_vars
                .iter()
                .map(|e| serde_json::to_string(e).unwrap())
                .collect();
            lines.push(format!("env_vars = [{}]", ev_str.join(", ")));
        }
        if !static_env.is_empty() {
            lines.push(format!("[mcp_servers.{kname}.env]"));
            for (k, v) in static_env {
                lines.push(format!(
                    "{} = {}",
                    toml_key(&k),
                    serde_json::to_string(&v).unwrap()
                ));
            }
        }
        lines.push(String::new());
    }
    lines.push(CODEX_MCP_END.to_string());
    if lines.len() == 2 {
        (String::new(), warnings)
    } else {
        (lines.join("\n"), warnings)
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_json_mcp_target<F>(
    target_name: &str,
    path: &Path,
    top_key: &str,
    servers: &Map<String, Value>,
    prev_managed: &BTreeSet<String>,
    transform: F,
    dry_run: bool,
    is_jsonc: bool,
) -> (bool, Vec<String>)
where
    F: Fn(&Value) -> Value,
{
    let mut notes = Vec::new();
    if !path.parent().is_some_and(|p| p.exists()) {
        return (false, notes);
    }
    let raw = fs::read_to_string(path).unwrap_or_else(|_| "{}".to_string());
    let cleaned = if is_jsonc {
        strip_jsonc_comments(&raw)
    } else {
        raw.clone()
    };
    let mut data: Map<String, Value> = if cleaned.trim().is_empty() {
        Map::new()
    } else {
        match serde_json::from_str::<Value>(&cleaned) {
            Ok(Value::Object(m)) => m,
            Ok(_) => {
                notes.push(format!("{target_name}: skipped (root is not an object)"));
                return (false, notes);
            }
            Err(exc) => {
                notes.push(format!(
                    "{target_name}: skipped (parse error in {}: {exc})",
                    path.display()
                ));
                return (false, notes);
            }
        }
    };

    let existing: Map<String, Value> = match data.get(top_key) {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => {
            notes.push(format!("{target_name}: skipped ('{top_key}' is not an object)"));
            return (false, notes);
        }
    };

    let mut updated = existing.clone();
    let mut changed = false;

    for old_name in prev_managed {
        if !servers.contains_key(old_name) && updated.remove(old_name).is_some() {
            changed = true;
            notes.push(format!("{target_name}: remove managed MCP '{old_name}'"));
        }
    }

    for (name, spec) in servers {
        if existing.contains_key(name) && !prev_managed.contains(name) {
            notes.push(format!("{target_name}: kept manual MCP '{name}'"));
            continue;
        }
        let rendered = transform(spec);
        if updated.get(name) != Some(&rendered) {
            updated.insert(name.clone(), rendered);
            changed = true;
            notes.push(format!("{target_name}: sync MCP '{name}'"));
        }
    }

    if changed && !dry_run {
        if path.exists() {
            let mut bak = path.as_os_str().to_os_string();
            bak.push(".bak-skillhearth");
            let _ = fs::copy(path, PathBuf::from(bak));
        }
        if updated.is_empty() {
            data.remove(top_key);
        } else {
            data.insert(top_key.to_string(), Value::Object(updated));
        }
        if let Ok(out) = serde_json::to_string_pretty(&Value::Object(data))
            && let Err(e) = atomic_write(path, &format!("{out}\n"))
        {
            notes.push(format!(
                "{target_name}: write error for {}: {e}",
                path.display()
            ));
            return (false, notes);
        }
    }

    (changed, notes)
}

fn sync_codex_mcp(
    paths: &HearthPaths,
    servers: &Map<String, Value>,
    prev_managed: &BTreeSet<String>,
    dry_run: bool,
) -> (bool, Vec<String>) {
    let path = paths.codex_dir.join("config.toml");
    let mut notes = Vec::new();
    if !path.parent().is_some_and(|p| p.exists()) {
        return (false, notes);
    }
    let raw = fs::read_to_string(&path).unwrap_or_default();
    let block_re = Regex::new(&format!(
        r"(?s)\n?{}.*?{}\n?",
        regex::escape(CODEX_MCP_START),
        regex::escape(CODEX_MCP_END)
    ))
    .unwrap();
    let base_raw = block_re.replace(&raw, "\n").trim_end().to_string();

    let parsed_base: toml::Value = if base_raw.trim().is_empty() {
        toml::Value::Table(toml::map::Map::new())
    } else {
        match base_raw.parse::<toml::Value>() {
            Ok(v) => v,
            Err(exc) => {
                notes.push(format!("codex: skipped (TOML parse error: {exc})"));
                return (false, notes);
            }
        }
    };

    let mut manual_servers = BTreeSet::new();
    if let Some(tbl) = parsed_base.get("mcp_servers").and_then(|v| v.as_table()) {
        for k in tbl.keys() {
            if !prev_managed.contains(k) {
                manual_servers.insert(k.clone());
            }
        }
    }

    let (block, warnings) = build_codex_mcp_block(servers, &manual_servers);
    notes.extend(warnings);

    let new_raw = if !block.is_empty() {
        if base_raw.is_empty() {
            format!("{block}\n")
        } else {
            format!("{base_raw}\n\n{block}\n")
        }
    } else if !base_raw.is_empty() {
        format!("{base_raw}\n")
    } else {
        String::new()
    };

    if new_raw == raw {
        return (false, notes);
    }

    if let Err(exc) = new_raw.parse::<toml::Value>() {
        notes.push(format!("codex: aborted (generated TOML invalid: {exc})"));
        return (false, notes);
    }

    notes.push(format!(
        "codex: update managed MCP block ({} canonical)",
        servers.len()
    ));
    if !dry_run {
        if path.exists() {
            let mut bak = path.as_os_str().to_os_string();
            bak.push(".bak-skillhearth");
            let _ = fs::copy(&path, PathBuf::from(bak));
        }
        if let Err(e) = atomic_write(&path, &new_raw) {
            notes.push(format!("codex: write error for {}: {e}", path.display()));
            return (false, notes);
        }
    }
    (true, notes)
}

pub fn sync_mcp(paths: &HearthPaths, dry_run: bool) -> McpSyncStats {
    let Some(servers) = load_canonical_mcp(paths) else {
        return McpSyncStats::default();
    };
    let mut state = load_state(paths);
    let prev_managed: BTreeSet<String> = state.managed_mcp.iter().cloned().collect();
    let mut stats = McpSyncStats {
        enabled: true,
        updated: Vec::new(),
        notes: Vec::new(),
    };

    if servers.is_empty() && prev_managed.is_empty() {
        return stats;
    }

    if paths.claude_dir.exists() {
        let (ch, n) = sync_json_mcp_target(
            "claude",
            &paths.claude_json,
            "mcpServers",
            &servers,
            &prev_managed,
            |s| s.clone(),
            dry_run,
            false,
        );
        stats.notes.extend(n);
        if ch {
            stats.updated.push("claude".to_string());
        }
    }

    if paths.gemini_dir.join("config").exists() {
        let (ch, n) = sync_json_mcp_target(
            "gemini",
            &paths.gemini_dir.join("config").join("mcp_config.json"),
            "mcpServers",
            &servers,
            &prev_managed,
            |s| s.clone(),
            dry_run,
            false,
        );
        stats.notes.extend(n);
        if ch {
            stats.updated.push("gemini".to_string());
        }
    }

    if paths.opencode_config_dir.exists() {
        let jsonc_path = paths.opencode_config_dir.join("opencode.jsonc");
        let oc_file = if jsonc_path.exists() {
            jsonc_path
        } else {
            paths.opencode_config_dir.join("opencode.json")
        };
        let is_jsonc = oc_file.extension().is_some_and(|e| e == "jsonc");
        let (ch, n) = sync_json_mcp_target(
            "opencode",
            &oc_file,
            "mcp",
            &servers,
            &prev_managed,
            to_opencode_entry,
            dry_run,
            is_jsonc,
        );
        stats.notes.extend(n);
        if ch {
            stats.updated.push("opencode".to_string());
        }
    }

    if paths.codex_dir.exists() {
        let (ch, n) = sync_codex_mcp(paths, &servers, &prev_managed, dry_run);
        stats.notes.extend(n);
        if ch {
            stats.updated.push("codex".to_string());
        }
    }

    let cfg = load_user_config(paths);
    for ch in cfg.custom_harnesses {
        if let Some(mcp_file) = ch.mcp_file {
            let root = crate::config::expand_tilde(&ch.root, &paths.home);
            if root.exists() {
                let path = crate::config::expand_tilde(&mcp_file, &paths.home);
                let is_jsonc = path.extension().is_some_and(|e| e == "jsonc");
                let (changed, n) = sync_json_mcp_target(
                    &ch.name,
                    &path,
                    &ch.mcp_key,
                    &servers,
                    &prev_managed,
                    |s| s.clone(),
                    dry_run,
                    is_jsonc,
                );
                stats.notes.extend(n);
                if changed {
                    stats.updated.push(ch.name);
                }
            }
        }
    }

    let mut managed: Vec<String> = servers.keys().cloned().collect();
    managed.sort();
    state.managed_mcp = managed;
    save_state(paths, &state, dry_run);
    stats
}

pub fn sync_hermes_memory(paths: &HearthPaths, dry_run: bool) -> bool {
    if paths.is_hermes_source() || !paths.hermes_dir.exists() {
        return false;
    }
    let pairs = [
        (&paths.soul_md, paths.hermes_dir.join("SOUL.md")),
        (
            &paths.user_md,
            paths.hermes_dir.join("memories").join("USER.md"),
        ),
        (
            &paths.memory_md,
            paths.hermes_dir.join("memories").join("MEMORY.md"),
        ),
    ];
    let mut changed = false;
    for (src, dst) in pairs {
        if !src.exists() {
            continue;
        }
        if is_symlink(&dst)
            && let (Ok(rs), Ok(rd)) = (fs::canonicalize(src), fs::canonicalize(&dst))
            && rs == rd
        {
            continue;
        }
        if !dst.exists() && !is_symlink(&dst) {
            changed = true;
            if !dry_run {
                if let Some(parent) = dst.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = unix_fs::symlink(src, &dst);
            }
        } else if dst.exists() {
            let src_txt = fs::read_to_string(src).unwrap_or_default();
            let dst_txt = fs::read_to_string(&dst).unwrap_or_default();
            if src_txt != dst_txt {
                if !dry_run {
                    if let Err(e) = atomic_write(&dst, &src_txt) {
                        eprintln!("warning: failed to write {}: {e}", dst.display());
                        continue;
                    }
                }
                changed = true;
            }
        }
    }
    changed
}

pub fn run_sync(paths: &HearthPaths, dry_run: bool) -> SyncReport {
    let mut updated_rules = Vec::new();
    for (name, root, path, label) in paths.sync_rule_targets() {
        if !root.exists() {
            continue;
        }
        let block = build_sync_block(paths, &label);
        if sync_rule_file(&path, &block, dry_run) {
            updated_rules.push(name);
        }
    }
    if sync_hermes_memory(paths, dry_run) {
        updated_rules.push("hermes".to_string());
    }
    let skills = sync_skills(paths, dry_run);
    let mcp = sync_mcp(paths, dry_run);
    SyncReport {
        rules_updated: updated_rules,
        skills,
        mcp,
    }
}
