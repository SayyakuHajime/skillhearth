//! Generate and optionally install Linux `systemd --user` units and macOS `launchd` LaunchAgent plists for live sync.

use crate::config::HearthPaths;
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const LAUNCHD_BUNDLE_ID: &str = "io.skillhearth.sync";
const MACOS_APP_ICON_ICNS: &[u8] = include_bytes!("../assets/AppIcon.icns");

const LAUNCHD_ENV_KEYS: &[&str] = &[
    "SKILLHEARTH_HOME",
    "SKILLHEARTH_CACHE_DIR",
    "HERMES_HOME",
    "GEMINI_HOME",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "OPENCODE_CONFIG_DIR",
    "OPENCODE_DATA_DIR",
    "T3CODE_HOME",
];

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

fn collect_launchd_env() -> BTreeMap<String, String> {
    let mut vars = BTreeMap::new();
    for key in LAUNCHD_ENV_KEYS {
        if let Ok(val) = env::var(key)
            && !val.trim().is_empty()
        {
            vars.insert((*key).to_string(), val);
        }
    }
    vars
}

pub fn launchd_app_bundle_dir(paths: &HearthPaths) -> PathBuf {
    paths
        .home
        .join("Library")
        .join("Application Support")
        .join("SkillHearth")
        .join("SkillHearth.app")
}

pub fn render_app_bundle_info_plist() -> String {
    let ver = xml_escape(env!("CARGO_PKG_VERSION"));
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>SkillHearth</string>
  <key>CFBundleExecutable</key>
  <string>skillhearth</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>{LAUNCHD_BUNDLE_ID}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>SkillHearth</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>{ver}</string>
  <key>CFBundleVersion</key>
  <string>{ver}</string>
  <key>LSBackgroundOnly</key>
  <true/>
  <key>LSUIElement</key>
  <true/>
</dict>
</plist>
"#
    )
}

/// Materialize `~/Library/Application Support/SkillHearth/SkillHearth.app` with embedded
/// `AppIcon.icns`, `Info.plist`, and a local copy of `source_exe`, returning the path to
/// `Contents/MacOS/skillhearth` so macOS Login Items / Background App Activity displays the
/// SkillHearth name and icon instead of a generic Unix `exec` badge.
pub fn install_launchd_app_bundle(
    paths: &HearthPaths,
    source_exe: &Path,
) -> std::io::Result<PathBuf> {
    let bundle_dir = launchd_app_bundle_dir(paths);
    let contents_dir = bundle_dir.join("Contents");
    let macos_dir = contents_dir.join("MacOS");
    let resources_dir = contents_dir.join("Resources");
    fs::create_dir_all(&macos_dir)?;
    fs::create_dir_all(&resources_dir)?;

    crate::sync::atomic_write(&contents_dir.join("Info.plist"), &render_app_bundle_info_plist())?;

    let icon_path = resources_dir.join("AppIcon.icns");
    let icon_tmp = resources_dir.join(format!(".AppIcon.icns.tmp.{}", std::process::id()));
    fs::write(&icon_tmp, MACOS_APP_ICON_ICNS)?;
    fs::rename(&icon_tmp, &icon_path)?;

    let bundle_exec = macos_dir.join("skillhearth");
    let same_file = fs::canonicalize(source_exe)
        .ok()
        .zip(fs::canonicalize(&bundle_exec).ok())
        .is_some_and(|(a, b)| a == b);
    if !same_file {
        let exec_tmp = macos_dir.join(format!(".skillhearth.tmp.{}", std::process::id()));
        fs::copy(source_exe, &exec_tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&exec_tmp, fs::Permissions::from_mode(0o755));
        }
        fs::rename(&exec_tmp, &bundle_exec)?;
    }

    #[cfg(target_os = "macos")]
    {
        let bundle_str = bundle_dir.display().to_string();
        let _ = Command::new("codesign")
            .args([
                "--force",
                "--deep",
                "--sign",
                "-",
                "--identifier",
                LAUNCHD_BUNDLE_ID,
                &bundle_str,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = Command::new("/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister")
            .args(["-f", &bundle_str])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    Ok(bundle_exec)
}

pub fn render_launchd_plist_with_env(
    paths: &HearthPaths,
    exec_bin: &str,
    env_vars: &BTreeMap<String, String>,
) -> String {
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
            let s = sdir.display().to_string();
            if !watch_paths.contains(&s) {
                watch_paths.push(s);
            }
        }
    }
    let watch_xml: String = watch_paths
        .iter()
        .map(|p| format!("    <string>{}</string>\n", xml_escape(p)))
        .collect();
    let exec_xml = xml_escape(exec_bin);

    let env_xml = if env_vars.is_empty() {
        String::new()
    } else {
        let mut entries = String::from("  <key>EnvironmentVariables</key>\n  <dict>\n");
        for (k, v) in env_vars {
            entries.push_str(&format!(
                "    <key>{}</key>\n    <string>{}</string>\n",
                xml_escape(k),
                xml_escape(v)
            ));
        }
        entries.push_str("  </dict>\n");
        entries
    };

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LAUNCHD_BUNDLE_ID}</string>
  <key>AssociatedBundleIdentifiers</key>
  <array>
    <string>{LAUNCHD_BUNDLE_ID}</string>
  </array>
  <key>ProgramArguments</key>
  <array>
    <string>{exec_xml}</string>
    <string>sync</string>
  </array>
{env_xml}  <key>WatchPaths</key>
  <array>
{watch_xml}  </array>
  <key>RunAtLoad</key>
  <true/>
</dict>
</plist>
"#
    )
}

pub fn render_launchd_plist(paths: &HearthPaths, exec_bin: &str) -> String {
    let env_vars = collect_launchd_env();
    render_launchd_plist_with_env(paths, exec_bin, &env_vars)
}

#[cfg(unix)]
fn current_uid() -> u32 {
    unsafe { libc::getuid() }
}

pub fn install_launchd_agent(paths: &HearthPaths, dry_run: bool) -> LaunchdResult {
    let source_exe = env::current_exe().ok();
    let default_bundle_exec = launchd_app_bundle_dir(paths)
        .join("Contents")
        .join("MacOS")
        .join("skillhearth");

    let exec_bin = if dry_run {
        default_bundle_exec.display().to_string()
    } else if let Some(ref exe) = source_exe {
        match install_launchd_app_bundle(paths, exe) {
            Ok(bundle_exec) => bundle_exec.display().to_string(),
            Err(e) => {
                eprintln!(
                    "warning: failed to create SkillHearth.app bundle ({e}); falling back to {}",
                    exe.display()
                );
                exe.display().to_string()
            }
        }
    } else {
        "skillhearth".to_string()
    };

    let plist_xml = render_launchd_plist(paths, &exec_bin);
    let agents_dir = paths.home.join("Library").join("LaunchAgents");
    let plist_file = agents_dir.join("io.skillhearth.sync.plist");

    if !dry_run {
        if let Err(e) = crate::sync::atomic_write(&plist_file, &plist_xml) {
            eprintln!("warning: failed to write {}: {e}", plist_file.display());
        }
        #[cfg(unix)]
        {
            let uid = current_uid();
            let domain = format!("gui/{uid}");
            let service = format!("gui/{uid}/{LAUNCHD_BUNDLE_ID}");
            let plist_str = plist_file.display().to_string();

            // Cleanly unload any existing agent without noisy stderr on first install.
            let _ = Command::new("launchctl")
                .args(["bootout", &service])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = Command::new("launchctl")
                .args(["enable", &service])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            match Command::new("launchctl")
                .args(["bootstrap", &domain, &plist_str])
                .output()
            {
                Ok(out) if out.status.success() => {}
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    eprintln!(
                        "warning: launchctl bootstrap exited with {}: {}",
                        out.status,
                        stderr.trim()
                    );
                }
                Err(e) => eprintln!("warning: failed to execute launchctl: {e}"),
            }
        }
    }

    LaunchdResult {
        plist_file: plist_file.display().to_string(),
        plist_xml,
    }
}
