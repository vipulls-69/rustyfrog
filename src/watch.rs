//! Automatic checkpoints: watches the repo folder and saves a checkpoint once
//! changes settle, so edits from any agent (Copilot, etc.) are captured even
//! when the agent never calls Frog.

use crate::db::{self, AgentMeta};
use crate::git;
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::time::Duration;

const POLL: Duration = Duration::from_secs(2);

/// One poll: if there are unsaved changes, save a checkpoint. Returns the summary if saved.
fn tick(repo_root: &Path, frog_path: &Path) -> Result<Option<String>> {
    let branch = git::current_branch_name(repo_root)?;
    let dbc = db::open_db(frog_path)?;
    let (changed, _) = db::unsaved_files(&dbc, repo_root, frog_path, &branch)?;
    drop(dbc);
    if changed.is_empty() {
        return Ok(None);
    }
    // Wait for edits to settle; if the set of changed files moved, try again next poll.
    std::thread::sleep(POLL);
    let dbc = db::open_db(frog_path)?;
    let (again, _) = db::unsaved_files(&dbc, repo_root, frog_path, &branch)?;
    drop(dbc);
    if again != changed {
        return Ok(None);
    }
    let shown: Vec<&str> = changed.iter().take(3).map(|s| s.as_str()).collect();
    let more = if changed.len() > 3 { format!(" +{} more", changed.len() - 3) } else { String::new() };
    let summary = db::shorten_line(&format!("auto: edited {}{}", shown.join(", "), more), 100);
    let meta = AgentMeta {
        agent_name: Some("Frog auto-watch".to_string()),
        ..Default::default()
    };
    db::save_commit(repo_root, frog_path, &summary, &[], &[], None, &meta)?;
    Ok(Some(summary))
}

/// Run forever, auto-saving checkpoints. Logs to stderr only (stdout may be the MCP channel).
pub fn run(repo_root: &Path, frog_path: &Path) -> ! {
    loop {
        match tick(repo_root, frog_path) {
            Ok(Some(s)) => eprintln!("frog watch: saved checkpoint — {}", s),
            Ok(None) => {}
            Err(e) => eprintln!("frog watch: {:#}", e),
        }
        std::thread::sleep(POLL);
    }
}

/// Start the watcher on a background thread.
pub fn spawn(repo_root: &Path, frog_path: &Path) {
    let (r, f): (PathBuf, PathBuf) = (repo_root.to_path_buf(), frog_path.to_path_buf());
    std::thread::spawn(move || run(&r, &f));
}
