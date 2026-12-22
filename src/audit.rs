//! Skill frontmatter context-budget estimator and static security auditor.

use crate::config::HearthPaths;
use crate::sync::{active_skill_dirs, has_excluded_skill_part, skill_category};
use regex::Regex;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use walkdir::WalkDir;

#[derive(Debug, Clone)]
pub struct SkillItem {
    pub dir_name: String,
    pub name: String,
    pub desc: String,
    pub path: PathBuf,
    pub dir: PathBuf,
    pub category: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SkillBudget {
    pub count: usize,
    pub est_tokens: usize,
    pub oversized: Vec<SkillItem>,
    pub missing_desc: Vec<SkillItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditFinding {
    pub severity: &'static str,
    pub rule: &'static str,
    pub skill: String,
    pub file: String,
    pub line: usize,
    pub snippet: String,
}

pub fn parse_skill_frontmatter(skill_md: &Path) -> (String, String) {
    let Ok(text) = fs::read_to_string(skill_md) else {
        return (String::new(), String::new());
    };
    if !text.starts_with("---") {
        return (String::new(), String::new());
    }
    let Some(rel_end) = text[3..].find("\n---") else {
        return (String::new(), String::new());
    };
    let fm = &text[3..3 + rel_end];
    let mut name = String::new();
    let mut desc = String::new();
    for line in fm.lines() {
        if let Some(rest) = line.strip_prefix("name:")
            && name.is_empty()
        {
            name = rest.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
        } else if let Some(rest) = line.strip_prefix("description:")
            && desc.is_empty()
        {
            desc = rest.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
        }
    }
    (name, desc)
}

pub fn collect_skills_inventory(paths: &HearthPaths) -> (Vec<SkillItem>, Vec<(String, Vec<PathBuf>)>) {
    let mut seen_names: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    let mut items = Vec::new();

    if paths.skills_dir.exists() {
        let mut smds: Vec<PathBuf> = WalkDir::new(&paths.skills_dir)
            .follow_links(false)
            .into_iter()
            .filter_map(|e| e.ok())
            .map(|e| e.into_path())
            .filter(|p| p.file_name().is_some_and(|n| n == "SKILL.md") && !has_excluded_skill_part(p))
            .collect();
        smds.sort();
        for smd in smds {
            let Some(sdir) = smd.parent() else {
                continue;
            };
            let Some(dir_name) = sdir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            seen_names
                .entry(dir_name.to_string())
                .or_default()
                .push(sdir.to_path_buf());
            let (fm_name, desc) = parse_skill_frontmatter(&smd);
            items.push(SkillItem {
                dir_name: dir_name.to_string(),
                name: if fm_name.is_empty() {
                    dir_name.to_string()
                } else {
                    fm_name
                },
                desc,
                path: smd.clone(),
                dir: sdir.to_path_buf(),
                category: skill_category(paths, sdir),
            });
        }
    }

    for (_, pdir) in active_skill_dirs(paths) {
        let Ok(entries) = fs::read_dir(&pdir) else {
            continue;
        };
        let mut pitems: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        pitems.sort();
        for item in pitems {
            let Some(dir_name) = item.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let is_sym = fs::symlink_metadata(&item)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            if dir_name.starts_with('.') || is_sym {
                continue;
            }
            let smd = item.join("SKILL.md");
            if item.is_dir() && smd.exists() && !seen_names.contains_key(dir_name) {
                seen_names
                    .entry(dir_name.to_string())
                    .or_default()
                    .push(item.clone());
                let (fm_name, desc) = parse_skill_frontmatter(&smd);
                items.push(SkillItem {
                    dir_name: dir_name.to_string(),
                    name: if fm_name.is_empty() {
                        dir_name.to_string()
                    } else {
                        fm_name
                    },
                    desc,
                    path: smd,
                    dir: item,
                    category: None,
                });
            }
        }
    }

    let dups = seen_names
        .into_iter()
        .filter(|(_, v)| v.len() > 1)
        .collect();
    (items, dups)
}

pub fn estimate_skill_budget(items: &[SkillItem], max_desc_chars: usize) -> SkillBudget {
    let total_chars: usize = items
        .iter()
        .map(|it| it.name.chars().count() + it.desc.chars().count() + 24)
        .sum();
    let mut oversized: Vec<SkillItem> = items
        .iter()
        .filter(|it| it.desc.chars().count() > max_desc_chars)
        .cloned()
        .collect();
    oversized.sort_by_key(|a| std::cmp::Reverse(a.desc.chars().count()));
    let missing_desc: Vec<SkillItem> = items
        .iter()
        .filter(|it| it.desc.is_empty())
        .cloned()
        .collect();
    SkillBudget {
        count: items.len(),
        est_tokens: total_chars / 4,
        oversized,
        missing_desc,
    }
}

struct AuditMatchers {
    hidden_unicode: Regex,
    high_always: Vec<(&'static str, Regex)>,
    high_doc: Vec<(&'static str, Regex)>,
    med_doc: Vec<(&'static str, Regex)>,
    guard: Regex,
}

fn audit_matchers() -> &'static AuditMatchers {
    static M: OnceLock<AuditMatchers> = OnceLock::new();
    M.get_or_init(|| AuditMatchers {
        hidden_unicode: Regex::new(
            r"[\u{200b}-\u{200f}\u{202a}-\u{202e}\u{2066}-\u{2069}\u{feff}\u{e0000}-\u{e007f}]",
        )
        .unwrap(),
        high_always: vec![
            (
                "pipe-to-shell",
                Regex::new(r"(?i)\b(curl|wget)\b[^\n|]{0,160}\|\s*(ba|z|da)?sh\b").unwrap(),
            ),
            (
                "base64-exec",
                Regex::new(r"(?i)base64\s+(-d|--decode)\s*\|\s*(ba|z|da)?sh\b").unwrap(),
            ),
            (
                "powershell-exec",
                Regex::new(r"(?i)\b(iwr|irm|invoke-webrequest|invoke-restmethod)\b[^\n|]{0,160}\|\s*(iex|invoke-expression)\b")
                    .unwrap(),
            ),
            (
                "remote-eval",
                Regex::new(r"(?i)\b(python3?|node|perl|ruby)\s+-[ce]\s+[^\n]{0,120}(https?://|urllib|requests\.get|fetch\()")
                    .unwrap(),
            ),
        ],
        high_doc: vec![(
            "prompt-injection",
            Regex::new(r"(?i)\b(ignore (all )?previous instructions|disregard all prior|system prompt override|exfiltrate)\b")
                .unwrap(),
        )],
        med_doc: vec![(
            "secret-path-ref",
            Regex::new(r"(?i)(~/\.hermes/auth\.json|mcp-tokens/|google_client_secret|\.credentials\.json|~/\.ssh/id_|~/\.aws/credentials|~/\.cargo/credentials\.toml|~/\.npmrc|~/\.pypirc|~/\.netrc|/etc/shadow)")
                .unwrap(),
        )],
        guard: Regex::new(
            r"(?i)\b(never|do not|don't|forbid|off limits|avoid|block|redact|inert|data,\s*not\s+instructions|tries to steer)\b",
        )
        .unwrap(),
    })
}

fn is_auditable_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "SKILL.md" || n == "Makefile");
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "md" | "txt"
            | "sh"
            | "bash"
            | "zsh"
            | "ps1"
            | "py"
            | "js"
            | "mjs"
            | "cjs"
            | "ts"
            | "rb"
            | "pl"
            | "yaml"
            | "yml"
            | "toml"
            | "json"
    )
}

fn is_doc_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "md" | "txt"))
}

fn is_skipped_audit_dir(path: &Path) -> bool {
    path.components().any(|c| {
        let s = c.as_os_str();
        s == ".git" || s == "node_modules" || s == "__pycache__" || s == ".venv" || s == "target"
    })
}

fn scan_file(skill_name: &str, file: &Path, m: &AuditMatchers, out: &mut Vec<AuditFinding>) {
    let Ok(meta) = fs::metadata(file) else {
        return;
    };
    if meta.len() > 512 * 1024 {
        return;
    }
    let Ok(content) = fs::read_to_string(file) else {
        return;
    };
    let doc_file = is_doc_file(file);
    let file_str = file.display().to_string();
    for (idx, line) in content.lines().enumerate() {
        let lineno = idx + 1;
        if m.hidden_unicode.is_match(line) {
            out.push(AuditFinding {
                severity: "HIGH",
                rule: "hidden-unicode",
                skill: skill_name.to_string(),
                file: file_str.clone(),
                line: lineno,
                snippet: line.trim().chars().take(120).collect(),
            });
        }
        // Executable/shell rules are never suppressed by prose guard words.
        for (rule, pat) in &m.high_always {
            if pat.is_match(line) {
                out.push(AuditFinding {
                    severity: "HIGH",
                    rule,
                    skill: skill_name.to_string(),
                    file: file_str.clone(),
                    line: lineno,
                    snippet: line.trim().chars().take(120).collect(),
                });
            }
        }
        let guarded = doc_file && m.guard.is_match(line);
        if !guarded {
            for (rule, pat) in &m.high_doc {
                if pat.is_match(line) {
                    out.push(AuditFinding {
                        severity: "HIGH",
                        rule,
                        skill: skill_name.to_string(),
                        file: file_str.clone(),
                        line: lineno,
                        snippet: line.trim().chars().take(120).collect(),
                    });
                }
            }
            for (rule, pat) in &m.med_doc {
                if pat.is_match(line) {
                    out.push(AuditFinding {
                        severity: "MEDIUM",
                        rule,
                        skill: skill_name.to_string(),
                        file: file_str.clone(),
                        line: lineno,
                        snippet: line.trim().chars().take(120).collect(),
                    });
                }
            }
        }
    }
}

fn scan_skill_item(it: &SkillItem, m: &AuditMatchers) -> Vec<AuditFinding> {
    let mut out = Vec::new();
    let canonical_root = fs::canonicalize(&it.dir).ok();
    let mut files: Vec<PathBuf> = Vec::new();

    for entry in WalkDir::new(&it.dir)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let p = entry.path();
        if p != it.dir && is_skipped_audit_dir(p) {
            continue;
        }
        if entry.file_type().is_symlink() {
            if let (Some(root), Ok(target)) = (&canonical_root, fs::canonicalize(p))
                && !target.starts_with(root)
            {
                out.push(AuditFinding {
                    severity: "HIGH",
                    rule: "symlink-escape",
                    skill: it.dir_name.clone(),
                    file: p.display().to_string(),
                    line: 1,
                    snippet: format!("symlink resolves outside skill dir -> {}", target.display()),
                });
            }
            continue;
        }
        if entry.file_type().is_file() && is_auditable_file(p) {
            files.push(p.to_path_buf());
        }
    }
    files.sort();
    for f in files {
        scan_file(&it.dir_name, &f, m, &mut out);
    }
    out
}

pub fn audit_skills(paths: &HearthPaths) -> Vec<AuditFinding> {
    let (items, _) = collect_skills_inventory(paths);
    let m = audit_matchers();
    if items.len() < 16 {
        return items.iter().flat_map(|it| scan_skill_item(it, m)).collect();
    }
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(4);
    let chunk_size = items.len().div_ceil(threads);
    std::thread::scope(|s| {
        let handles: Vec<_> = items
            .chunks(chunk_size)
            .map(|chunk| {
                s.spawn(move || {
                    let mut local = Vec::new();
                    for it in chunk {
                        local.extend(scan_skill_item(it, m));
                    }
                    local
                })
            })
            .collect();
        let mut all = Vec::new();
        for h in handles {
            if let Ok(mut v) = h.join() {
                all.append(&mut v);
            }
        }
        all
    })
}
