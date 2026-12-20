//! Configurable paths and environment resolution for SkillHearth.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct HearthPaths {
    pub home: PathBuf,
    pub source_dir: PathBuf,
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

fn canonical_or_raw(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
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
            .or_else(|| env::var_os("HOME").map(PathBuf::from))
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

    pub fn is_hermes_source(&self) -> bool {
        canonical_or_raw(&self.source_dir) == canonical_or_raw(&self.hermes_dir)
    }

    pub fn provider_skill_dirs(&self) -> Vec<(String, PathBuf, PathBuf)> {
        let mut dirs = vec![
            (
                "claude".to_string(),
                self.claude_dir.clone(),
                self.claude_dir.join("skills"),
            ),
            (
                "gemini".to_string(),
                self.gemini_dir.clone(),
                self.gemini_dir.join("config").join("skills"),
            ),
            (
                "codex".to_string(),
                self.codex_dir.clone(),
                self.codex_dir.join("skills"),
            ),
            (
                "opencode".to_string(),
                self.opencode_config_dir.clone(),
                self.opencode_config_dir.join("skills"),
            ),
        ];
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
        let mut targets = vec![
            (
                "gemini".to_string(),
                self.gemini_dir.clone(),
                self.gemini_dir.join("GEMINI.md"),
                "~/.gemini/config/skills/".to_string(),
            ),
            (
                "codex".to_string(),
                self.codex_dir.clone(),
                self.codex_dir.join("AGENTS.md"),
                "~/.codex/skills/".to_string(),
            ),
            (
                "opencode".to_string(),
                self.opencode_config_dir.clone(),
                self.opencode_config_dir.join("AGENTS.md"),
                "~/.config/opencode/skills/".to_string(),
            ),
        ];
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
