//! Configurable paths and environment resolution for SkillHearth.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct HearthPaths {
    pub home: PathBuf,
    pub source_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub hermes_dir: PathBuf,
    pub soul_md: PathBuf,
    pub user_md: PathBuf,
    pub memory_md: PathBuf,
    pub skills_dir: PathBuf,
    pub shared_skills_dir: PathBuf,
    pub mcp_file: PathBuf,
    pub filters_file: PathBuf,
    pub config_file: PathBuf,
    pub state_file: PathBuf,
    pub claude_dir: PathBuf,
    pub claude_json: PathBuf,
    pub gemini_dir: PathBuf,
    pub codex_dir: PathBuf,
    pub opencode_config_dir: PathBuf,
    pub opencode_data_dir: PathBuf,
    pub t3_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomHarness {
    pub name: String,
    pub root: String,
    #[serde(default)]
    pub skills_dir: Option<String>,
    #[serde(default)]
    pub rules_file: Option<String>,
    #[serde(default)]
    pub mcp_file: Option<String>,
    #[serde(default = "default_mcp_key")]
    pub mcp_key: String,
}

fn default_mcp_key() -> String {
    "mcpServers".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserConfig {
    #[serde(default)]
    pub shared_folders: Vec<String>,
    #[serde(default)]
    pub extra_rules: Vec<String>,
    #[serde(default = "default_secrets_rule")]
    pub secrets_rule: String,
    #[serde(default)]
    pub custom_harnesses: Vec<CustomHarness>,
}

fn default_secrets_rule() -> String {
    "Never read or print auth.json, credentials/, vault/, mcp-tokens/, google_*token*.json, google_client_secret.json, or any .env.".to_string()
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            shared_folders: Vec::new(),
            extra_rules: Vec::new(),
            secrets_rule: default_secrets_rule(),
            custom_harnesses: Vec::new(),
        }
    }
}

pub fn expand_tilde(path: &str, home: &Path) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else if path == "~" {
        home.to_path_buf()
    } else {
        PathBuf::from(path)
    }
}

pub fn display_with_tilde(path: &Path, home: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(home) {
        if rel.as_os_str().is_empty() {
            return "~/".to_string();
        }
        return format!("~/{}/", rel.display());
    }
    let ch = canonical_or_raw(home);
    let cp = canonical_or_raw(path);
    if let Ok(rel) = cp.strip_prefix(&ch) {
        if rel.as_os_str().is_empty() {
            return "~/".to_string();
        }
        return format!("~/{}/", rel.display());
    }
    format!("{}/", path.display())
}

fn canonical_or_raw(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Resolve the current user's home directory from `HOME`, falling back to POSIX `getpwuid_r`
/// on Unix when `HOME` is unset or empty (for example under `env -i` or `launchd`).
pub fn resolve_system_home() -> Option<PathBuf> {
    if let Some(h) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(h));
    }
    #[cfg(unix)]
    {
        use std::ffi::{CStr, OsStr};
        use std::os::unix::ffi::OsStrExt;

        let uid = unsafe { libc::getuid() };
        let mut buf_len: usize = 1024;
        loop {
            let mut buf = vec![0u8; buf_len];
            let mut pwd = std::mem::MaybeUninit::<libc::passwd>::zeroed();
            let mut res: *mut libc::passwd = std::ptr::null_mut();
            let rc = unsafe {
                libc::getpwuid_r(
                    uid,
                    pwd.as_mut_ptr(),
                    buf.as_mut_ptr().cast::<libc::c_char>(),
                    buf.len(),
                    &mut res,
                )
            };
            if rc == 0 {
                if res.is_null() {
                    return None;
                }
                let pw_dir = unsafe { (*res).pw_dir };
                if pw_dir.is_null() {
                    return None;
                }
                let bytes = unsafe { CStr::from_ptr(pw_dir) }.to_bytes();
                if bytes.is_empty() {
                    return None;
                }
                return Some(PathBuf::from(OsStr::from_bytes(bytes)));
            }
            if rc == libc::ERANGE && buf_len < 1024 * 1024 {
                buf_len *= 2;
                continue;
            }
            return None;
        }
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn default_cache_dir(home: &Path, e: &HashMap<String, String>) -> PathBuf {
    if let Some(v) = e.get("SKILLHEARTH_CACHE_DIR").filter(|v| !v.is_empty()) {
        return expand_tilde(v, home);
    }
    if let Some(v) = e.get("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return expand_tilde(v, home).join("skillhearth");
    }
    #[cfg(target_os = "macos")]
    {
        home.join("Library").join("Caches").join("skillhearth")
    }
    #[cfg(not(target_os = "macos"))]
    {
        home.join(".cache").join("skillhearth")
    }
}

impl HearthPaths {
    pub fn from_env_map(home: Option<&Path>, env_map: Option<&HashMap<String, String>>) -> Self {
        let sys_env: HashMap<String, String> = if env_map.is_none() && home.is_none() {
            env::vars().collect()
        } else {
            HashMap::new()
        };
        let e = env_map.unwrap_or(&sys_env);

        let raw_home = home
            .map(Path::to_path_buf)
            .or_else(|| {
                e.get("HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(resolve_system_home)
            .unwrap_or_else(|| PathBuf::from("."));
        let h = canonical_or_raw(&raw_home);

        let get_path = |key: &str, default: PathBuf| -> PathBuf {
            match e.get(key).filter(|v| !v.is_empty()) {
                Some(v) => expand_tilde(v, &h),
                None => default,
            }
        };

        let skillhearth_default = h.join(".skillhearth");
        let hermes = get_path("HERMES_HOME", h.join(".hermes"));

        let source = if let Some(v) = e.get("SKILLHEARTH_HOME").filter(|v| !v.is_empty()) {
            expand_tilde(v, &h)
        } else if skillhearth_default.exists() {
            skillhearth_default.clone()
        } else if e.get("HERMES_HOME").is_some_and(|v| !v.is_empty()) || hermes.exists() {
            hermes.clone()
        } else {
            skillhearth_default
        };

        let cache_dir = default_cache_dir(&h, e);

        let claude = get_path("CLAUDE_CONFIG_DIR", h.join(".claude"));
        let codex = get_path("CODEX_HOME", h.join(".codex"));
        let gemini = get_path("GEMINI_HOME", h.join(".gemini"));
        let opencode_cfg = get_path("OPENCODE_CONFIG_DIR", h.join(".config").join("opencode"));
        let opencode_data = get_path(
            "OPENCODE_DATA_DIR",
            h.join(".local").join("share").join("opencode"),
        );
        let t3 = get_path("T3CODE_HOME", h.join(".t3"));

        let using_hermes = canonical_or_raw(&source) == canonical_or_raw(&hermes);
        let shared_dir = if using_hermes || source.join("skills").join("t3-shared").exists() {
            source.join("skills").join("t3-shared")
        } else {
            source.join("skills").join("shared")
        };
        let config_file = if using_hermes
            || (!source.join("config.json").exists() && source.join("skillhearth.json").exists())
        {
            source.join("skillhearth.json")
        } else {
            source.join("config.json")
        };
        let state_file = if using_hermes
            || (!source.join("state.json").exists() && source.join(".t3-sync-state.json").exists())
        {
            source.join(".t3-sync-state.json")
        } else {
            source.join("state.json")
        };

        Self {
            home: h.clone(),
            soul_md: source.join("SOUL.md"),
            user_md: source.join("memories").join("USER.md"),
            memory_md: source.join("memories").join("MEMORY.md"),
            skills_dir: source.join("skills"),
            shared_skills_dir: shared_dir,
            mcp_file: source.join("mcp.json"),
            filters_file: source.join("sync-filters.json"),
            config_file,
            state_file,
            source_dir: source,
            cache_dir,
            hermes_dir: hermes,
            claude_dir: claude,
            claude_json: h.join(".claude.json"),
            gemini_dir: gemini,
            codex_dir: codex,
            opencode_config_dir: opencode_cfg,
            opencode_data_dir: opencode_data,
            t3_dir: t3,
        }
    }

    pub fn from_env() -> Self {
        Self::from_env_map(None, None)
    }

    /// Resolve paths from the process environment, returning an error instead of silently falling
    /// back to `.` if neither `HOME` nor a system passwd entry can be resolved (and no explicit
    /// `SKILLHEARTH_HOME` was given).
    pub fn try_from_env() -> Result<Self, String> {
        let has_home = resolve_system_home().is_some();
        let has_explicit_source = env::var_os("SKILLHEARTH_HOME").is_some_and(|v| !v.is_empty());
        if !has_home && !has_explicit_source {
            return Err(
                "cannot determine home directory: HOME is unset and system user lookup failed; set HOME or SKILLHEARTH_HOME"
                    .to_string(),
            );
        }
        Ok(Self::from_env())
    }

    pub fn is_hermes_source(&self) -> bool {
        canonical_or_raw(&self.source_dir) == canonical_or_raw(&self.hermes_dir)
    }

    /// Return the platform-local SQLite FTS5 session search cache path (outside `~/.skillhearth/`
    /// so canonical config/skills stay lightweight and portable across Linux/macOS).
    pub fn fts_cache_path(&self) -> PathBuf {
        self.cache_dir.join("sessions-fts.db")
    }

    /// Return all Gemini / Antigravity root directories to sync:
    /// - `self.gemini_dir` (`GEMINI_HOME` or `~/.gemini`)
    /// - `~/.gemini` if it exists and differs from `GEMINI_HOME`
    /// - Any T3 Code Antigravity provider roots under `~/.t3/userdata/providers/antigravity/*`
    ///   (so background `launchd`/`systemd` runs without `GEMINI_HOME` still sync T3 Antigravity).
    pub fn gemini_roots(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut push_unique = |p: PathBuf| {
            let key = canonical_or_raw(&p);
            if seen.insert(key) {
                out.push(p);
            }
        };

        push_unique(self.gemini_dir.clone());

        let default_gemini = self.home.join(".gemini");
        if default_gemini.exists() {
            push_unique(default_gemini);
        }

        let t3_ag_dir = self
            .t3_dir
            .join("userdata")
            .join("providers")
            .join("antigravity");
        if let Ok(entries) = fs::read_dir(&t3_ag_dir) {
            let mut discovered: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir() && (p.join("config").is_dir() || p.join("antigravity-acp").is_dir())
                })
                .collect();
            discovered.sort();
            for p in discovered {
                push_unique(p);
            }
        }

        out
    }

    pub fn provider_skill_dirs(&self) -> Vec<(String, PathBuf, PathBuf)> {
        let mut dirs = vec![(
            "claude".to_string(),
            self.claude_dir.clone(),
            self.claude_dir.join("skills"),
        )];
        for groot in self.gemini_roots() {
            dirs.push((
                "gemini".to_string(),
                groot.clone(),
                groot.join("config").join("skills"),
            ));
        }
        dirs.push((
            "codex".to_string(),
            self.codex_dir.clone(),
            self.codex_dir.join("skills"),
        ));
        dirs.push((
            "opencode".to_string(),
            self.opencode_config_dir.clone(),
            self.opencode_config_dir.join("skills"),
        ));
        if !self.is_hermes_source() {
            dirs.push((
                "hermes".to_string(),
                self.hermes_dir.clone(),
                self.hermes_dir.join("skills"),
            ));
        }
        let cfg = load_user_config(self);
        for ch in cfg.custom_harnesses {
            if let Some(sdir) = ch.skills_dir {
                let root = expand_tilde(&ch.root, &self.home);
                let skills = expand_tilde(&sdir, &self.home);
                dirs.push((ch.name, root, skills));
            }
        }
        dirs
    }

    pub fn sync_rule_targets(&self) -> Vec<(String, PathBuf, PathBuf, String)> {
        let mut targets = Vec::new();
        for groot in self.gemini_roots() {
            let skills_label = display_with_tilde(&groot.join("config").join("skills"), &self.home);
            targets.push((
                "gemini".to_string(),
                groot.clone(),
                groot.join("GEMINI.md"),
                skills_label,
            ));
        }
        targets.push((
            "codex".to_string(),
            self.codex_dir.clone(),
            self.codex_dir.join("AGENTS.md"),
            display_with_tilde(&self.codex_dir.join("skills"), &self.home),
        ));
        targets.push((
            "opencode".to_string(),
            self.opencode_config_dir.clone(),
            self.opencode_config_dir.join("AGENTS.md"),
            display_with_tilde(&self.opencode_config_dir.join("skills"), &self.home),
        ));
        let cfg = load_user_config(self);
        for ch in cfg.custom_harnesses {
            if let Some(rfile) = ch.rules_file {
                let root = expand_tilde(&ch.root, &self.home);
                let rules = expand_tilde(&rfile, &self.home);
                let label = ch.skills_dir.unwrap_or_else(|| format!("{}/skills/", ch.root));
                targets.push((ch.name, root, rules, label));
            }
        }
        targets
    }

    pub fn claude_md(&self) -> PathBuf {
        self.claude_dir.join("CLAUDE.md")
    }

    pub fn hermes_db(&self) -> PathBuf {
        self.hermes_dir.join("state.db")
    }

    pub fn hermes_projects_db(&self) -> PathBuf {
        self.hermes_dir.join("projects.db")
    }

    pub fn t3_db(&self) -> PathBuf {
        self.t3_dir.join("userdata").join("statev2.sqlite")
    }

    pub fn codex_db(&self) -> PathBuf {
        self.codex_dir.join("state_5.sqlite")
    }

    pub fn opencode_db(&self) -> PathBuf {
        self.opencode_data_dir.join("opencode.db")
    }
}

pub fn load_user_config(paths: &HearthPaths) -> UserConfig {
    if !paths.config_file.exists() {
        return UserConfig::default();
    }
    fs::read_to_string(&paths.config_file)
        .ok()
        .and_then(|s| serde_json::from_str::<UserConfig>(&s).ok())
        .unwrap_or_default()
}
