//! Generate and optionally install Linux `systemd --user` units and macOS `launchd` LaunchAgent plists for live sync.

use crate::config::HearthPaths;
use std::env;
use std::process::Command;

pub struct SystemdResult {
    pub path_file: String,
    pub service_file: String,
    pub path_unit: String,
    pub service_unit: String,
}

fn sanitize_systemd_line(s: &str) -> String {
    s.replace(['\r', '\n'], "")
}

fn quote_systemd_exec(bin: &str) -> String {
    let clean = sanitize_systemd_line(bin);
    if clean.contains([' ', '\t', '"', '\\', '\'']) {
        let escaped = clean.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        clean
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn render_units(paths: &HearthPaths, exec_bin: &str) -> (String, String) {
    let mut path_lines = vec![
        "[Unit]".to_string(),
        "Description=Watch SkillHearth canonical memory, MCP, filters, and skill directories for live sync".to_string(),
        String::new(),
        "[Path]".to_string(),
        format!("PathModified={}", sanitize_systemd_line(&paths.soul_md.display().to_string())),
        format!("PathModified={}", sanitize_systemd_line(&paths.user_md.display().to_string())),
        format!("PathModified={}", sanitize_systemd_line(&paths.memory_md.display().to_string())),
        format!("PathModified={}", sanitize_systemd_line(&paths.mcp_file.display().to_string())),
        format!("PathModified={}", sanitize_systemd_line(&paths.filters_file.display().to_string())),
        format!("PathModified={}", sanitize_systemd_line(&paths.config_file.display().to_string())),
        format!("PathChanged={}", sanitize_systemd_line(&paths.skills_dir.display().to_string())),
    ];
    for (_, root, sdir) in paths.provider_skill_dirs() {
        if root.exists() {
            path_lines.push(format!(
                "PathChanged={}",
                sanitize_systemd_line(&sdir.display().to_string())
            ));
        }
    }
    path_lines.extend([
        "TriggerLimitIntervalSec=5s".to_string(),
        "TriggerLimitBurst=2".to_string(),
        "Unit=skillhearth.service".to_string(),
        String::new(),
        "[Install]".to_string(),
        "WantedBy=default.target".to_string(),
        String::new(),
    ]);

    let exec_quoted = quote_systemd_exec(exec_bin);
    let service_unit = format!(
        "[Unit]\nDescription=Sync rules, skills, and MCP servers via SkillHearth\nStartLimitIntervalSec=0\n\n[Service]\nType=oneshot\nExecStart={exec_quoted} sync\n"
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
        if let Err(e) = crate::sync::atomic_write(&path_file, &path_unit) {
            eprintln!("warning: failed to write {}: {e}", path_file.display());
        }
        if let Err(e) = crate::sync::atomic_write(&service_file, &service_unit) {
            eprintln!("warning: failed to write {}: {e}", service_file.display());
        }
        if let Ok(st) = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .status()
            && !st.success()
        {
            eprintln!("warning: systemctl --user daemon-reload exited with {st}");
        }
        if let Ok(st) = Command::new("systemctl")
            .args(["--user", "enable", "--now", "skillhearth.path"])
            .status()
            && !st.success()
        {
            eprintln!("warning: systemctl --user enable --now skillhearth.path exited with {st}");
        }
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
        .map(|p| format!("    <string>{}</string>\n", xml_escape(p)))
        .collect();
    let exec_xml = xml_escape(exec_bin);

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>io.skillhearth.sync</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exec_xml}</string>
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
        if let Err(e) = crate::sync::atomic_write(&plist_file, &plist_xml) {
            eprintln!("warning: failed to write {}: {e}", plist_file.display());
        }
        let _ = Command::new("launchctl")
            .args(["unload", &plist_file.display().to_string()])
            .status();
        if let Ok(st) = Command::new("launchctl")
            .args(["load", "-w", &plist_file.display().to_string()])
            .status()
            && !st.success()
        {
            eprintln!("warning: launchctl load exited with {st}");
        }
    }

    LaunchdResult {
        plist_file: plist_file.display().to_string(),
        plist_xml,
    }
}
