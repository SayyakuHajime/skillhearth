//! Cross-platform native file watcher daemon using `notify`.

use crate::config::HearthPaths;
use crate::sync::run_sync;
use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub fn watch_paths(paths: &HearthPaths) -> Vec<(PathBuf, RecursiveMode)> {
    let mut list = Vec::new();
    if paths.source_dir.exists() {
        list.push((paths.source_dir.clone(), RecursiveMode::Recursive));
    }
    for (_, root, sdir) in paths.provider_skill_dirs() {
        if root.exists() && sdir.exists() {
            list.push((sdir, RecursiveMode::NonRecursive));
        }
    }
    list
}

pub fn run_watch(paths: &HearthPaths, debounce_ms: u64, dry_run: bool) -> Result<(), String> {
    let targets = watch_paths(paths);
    if targets.is_empty() {
        return Err(format!(
            "Nothing to watch: {} does not exist (run `skillhearth init` first)",
            paths.source_dir.display()
        ));
    }

    let (tx, rx) = mpsc::channel::<notify::Result<Event>>();
    let mut watcher = RecommendedWatcher::new(tx, Config::default())
        .map_err(|e| format!("failed to create file watcher: {e}"))?;

    for (path, mode) in &targets {
        watcher
            .watch(path, *mode)
            .map_err(|e| format!("failed to watch {}: {e}", path.display()))?;
    }

    println!(
        "skillhearth watch active ({} paths, debounce={}ms). Press Ctrl+C to stop.",
        targets.len(),
        debounce_ms
    );

    let debounce = Duration::from_millis(debounce_ms);
    let mut last_sync = Instant::now() - debounce;

    // Initial sync on startup
    let init_res = run_sync(paths, dry_run);
    println!(
        "[init] rules={:?} skills(+{} / -{}) mcp={:?}",
        init_res.rules_updated,
        init_res.skills.source_to_harness + init_res.skills.harness_to_source,
        init_res.skills.pruned,
        init_res.mcp.updated
    );

    while let Ok(evt) = rx.recv() {
        let Ok(ev) = evt else { continue };
        // Ignore our own state/backup writes to avoid feedback loops
        let dominated_by_internal = !ev.paths.is_empty()
            && ev.paths.iter().all(|p| {
                let s = p.to_string_lossy();
                s.ends_with("state.json")
                    || s.ends_with(".t3-sync-state.json")
                    || s.contains(".bak-skillhearth")
                    || s.contains(".skillhearth.tmp.")
            });
        if dominated_by_internal {
            continue;
        }
        // Drain burst events
        while rx.recv_timeout(debounce).is_ok() {}
        if last_sync.elapsed() < debounce {
            continue;
        }
        last_sync = Instant::now();
        let res = run_sync(paths, dry_run);
        if !res.rules_updated.is_empty()
            || res.skills.source_to_harness > 0
            || res.skills.harness_to_source > 0
            || res.skills.pruned > 0
            || !res.mcp.updated.is_empty()
        {
            println!(
                "[sync] rules={:?} skills(+{} / -{}) mcp={:?}",
                res.rules_updated,
                res.skills.source_to_harness + res.skills.harness_to_source,
                res.skills.pruned,
                res.mcp.updated
            );
        }
    }
    Ok(())
}
