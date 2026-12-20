//! Generate and optionally install Linux systemd --user path/service units for live sync.

use crate::config::HearthPaths;
use std::env;
use std::fs;
use std::process::Command;

pub struct SystemdResult {
    pub path_file: String,
    pub service_file: String,
    pub path_unit: String,
    pub service_unit: String,
}

pub fn render_units(paths: &HearthPaths, exec_bin: &str) -> (String, String) {
    let mut path_lines = vec![
        "[Unit]".to_string(),
        "Description=Watch SkillHearth canonical memory, MCP, filters, and skill directories for live sync".to_string(),
        String::new(),
        "[Path]".to_string(),
        format!("PathModified={}", paths.soul_md.display()),
        format!("PathModified={}", paths.user_md.display()),
        format!("PathModified={}", paths.memory_md.display()),
        format!("PathModified={}", paths.mcp_file.display()),
        format!("PathModified={}", paths.filters_file.display()),
        format!("PathModified={}", paths.config_file.display()),
        format!("PathChanged={}", paths.skills_dir.display()),
    ];
    for (_, root, sdir) in paths.provider_skill_dirs() {
        if root.exists() {
            path_lines.push(format!("PathChanged={}", sdir.display()));
        }
    }
    path_lines.extend([
        "Unit=skillhearth.service".to_string(),
        String::new(),
        "[Install]".to_string(),
        "WantedBy=default.target".to_string(),
        String::new(),
    ]);

    let service_unit = format!(
        "[Unit]\nDescription=Sync rules, skills, and MCP servers via SkillHearth\n\n[Service]\nType=oneshot\nExecStart={exec_bin} sync\n"
    );
    (path_lines.join("\n"), service_unit)
}

pub fn install_systemd_units(paths: &HearthPaths, dry_run: bool) -> SystemdResult {
    let exec_bin = env::current_exe()
        .ok()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "skillhearth".to_string());
    let (path_unit, service_unit) = render_units(paths, &exec_bin);
    let systemd_dir = paths.home.join(".config").join("systemd").join("user");
    let path_file = systemd_dir.join("skillhearth.path");
    let service_file = systemd_dir.join("skillhearth.service");

    if !dry_run {
        let _ = fs::create_dir_all(&systemd_dir);
        let _ = fs::write(&path_file, &path_unit);
        let _ = fs::write(&service_file, &service_unit);
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .status();
        let _ = Command::new("systemctl")
            .args(["--user", "enable", "--now", "skillhearth.path"])
            .status();
    }

    SystemdResult {
        path_file: path_file.display().to_string(),
        service_file: service_file.display().to_string(),
        path_unit,
        service_unit,
    }
}

pub struct LaunchdResult {
    pub plist_file: String,
    pub plist_xml: String,
}

pub fn render_launchd_plist(paths: &HearthPaths, exec_bin: &str) -> String {
    let mut watch_paths = vec![
        paths.soul_md.display().to_string(),
        paths.user_md.display().to_string(),
        paths.memory_md.display().to_string(),
        paths.mcp_file.display().to_string(),
        paths.filters_file.display().to_string(),
        paths.config_file.display().to_string(),
        paths.skills_dir.display().to_string(),
    ];
    for (_, root, sdir) in paths.provider_skill_dirs() {
        if root.exists() {
            watch_paths.push(sdir.display().to_string());
        }
    }
    let watch_xml: String = watch_paths
        .iter()
        .map(|p| format!("    <string>{p}</string>\n"))
        .collect();

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>io.skillhearth.sync</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exec_bin}</string>
    <string>sync</string>
  </array>
  <key>WatchPaths</key>
  <array>
{watch_xml}  </array>
  <key>RunAtLoad</key>
  <true/>
</dict>
</plist>
"#
    )
}

pub fn install_launchd_agent(paths: &HearthPaths, dry_run: bool) -> LaunchdResult {
    let exec_bin = env::current_exe()
        .ok()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "skillhearth".to_string());
    let plist_xml = render_launchd_plist(paths, &exec_bin);
    let agents_dir = paths.home.join("Library").join("LaunchAgents");
    let plist_file = agents_dir.join("io.skillhearth.sync.plist");

    if !dry_run {
        let _ = fs::create_dir_all(&agents_dir);
        let _ = fs::write(&plist_file, &plist_xml);
        let _ = Command::new("launchctl")
            .args(["unload", &plist_file.display().to_string()])
            .status();
        let _ = Command::new("launchctl")
            .args(["load", "-w", &plist_file.display().to_string()])
            .status();
    }

    LaunchdResult {
        plist_file: plist_file.display().to_string(),
        plist_xml,
    }
}
